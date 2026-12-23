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
use axum::middleware::{self, Next};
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
pub(crate) mod anhaenge;
mod appearance;
mod archiv;
mod assets;
mod auth;
mod benachrichtigung;
mod bilder;
mod codex_kollaboration;
mod desktop_starter;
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
pub(crate) use modelle::backend_liste_sync;

/// Standard-Port der Arbeitsflaeche.
const STANDARD_PORT: u16 = 8741;
/// Content-Security-Policy laut Architektur.
const CSP: &str = "default-src 'none'; font-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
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
const KONTEXT_KOPF_PRAEFIX: &str = "[Bisheriger Gesprächsverlauf — ";
/// Trennmarke vor dem neuen Auftrag im Brueckentext.
const KONTEXT_ANFRAGE_MARKE: &str = "[Aktuelle Anfrage]";
/// Anweisung fuer Komprimierungs-Auftraege (`/compact`) unmittelbar vor `KONTEXT_ANFRAGE_MARKE`.
const COMPACT_PROMPT_ANWEISUNG: &str = "\n\n[Komprimierung] Fasse den bisherigen Gesprächsstand kompakt für die Fortsetzung in dieser frischen Sitzung zusammen (1. Ziel & Rahmenbedingungen, 2. Getroffene Entscheidungen, 3. Geänderte Dateien & Stand, 4. Offene nächste Schritte).";
/// Hinweis, wenn eine Warteschlange nach Abbruch/Fehler gestoppt wurde.
const MELDUNG_QUEUE_GESTOPPT: &str =
    "Warteschlange gestoppt, da der laufende Auftrag nicht regulär abgeschlossen wurde.";

const MELDUNG_NICHT_ANGEMELDET: &str = "nicht angemeldet";
const MELDUNG_HOST: &str = "ungültiger Host-Header";
const MELDUNG_ABGELEHNT: &str = "Aktion abgelehnt";
const MELDUNG_START_FEHLGESCHLAGEN: &str = "Start fehlgeschlagen";
const CWD_GESCHUETZT_PRAEFIX: &str = "cwd liegt in Geschütztem";
const MELDUNG_CWD_GESCHUETZT: &str = "Eingabe ungültig: cwd liegt in geschützten Daten oder ist ein solcher Ordner (Kalnor-Daten, Konfiguration, Registry-Repo mit secrets/ oder Schlüssel). Wähle einen anderen Ordner; Ordner, die sie nur enthalten, sind erlaubt (die Hülle blendet sie aus).";
const MELDUNG_ALLGEMEIN_GESCHUETZT: &str = "Eingabe ungültig: cwd – der Ordner für Gespräche ohne Projekt (web.v1.json, general_dir) liegt in geschützten Daten (Kalnor-Daten, Konfiguration, Registry-Repo mit secrets/ oder Schlüssel). Wähle einen anderen Ort.";
const MELDUNG_ALLGEMEIN_UNGUELTIG: &str = "Eingabe ungültig: cwd – der Ordner für Gespräche ohne Projekt ist nicht nutzbar (web.v1.json, general_dir: absoluter Pfad unter $HOME).";
const MELDUNG_AKTION_FEHLGESCHLAGEN: &str = "Aktion fehlgeschlagen";
const MELDUNG_SERVERFEHLER: &str = "Serverfehler";
const MELDUNG_ZU_VIELE_KINDER: &str = "Zu viele laufende Laeufe";
const MELDUNG_ANFRAGE_ZU_GROSS: &str = "Anfrage zu groß";
const MELDUNG_ABGEMELDET: &str = "abgemeldet";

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
            return Err("Sitzungsdatei nach fehlgeschlagenem Widerruf gesperrt".to_owned());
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
            let mut liste = self
                .innere
                .lock()
                .map_err(|_| "Sitzungsspeicher gesperrt")?;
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
        let ordner = self.pfad.parent().ok_or("Sitzungsordner fehlt")?;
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
        .map_err(|_| "Lauf-Cache-Sperre vergiftet".to_owned())?;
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
            .map_err(|_| "Lauf-Cache vergiftet".to_owned())?;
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

/// Formular-JSON von `POST /api/runs`.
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
            "Es läuft kein `kalnor web` (Port-Datei fehlt: {})",
            port_pfad.display()
        ))
    })?;
    let port: u16 = port_text.trim().parse().map_err(|_| {
        WebFehler::Sonstiges(format!(
            "Es läuft kein `kalnor web` (Port-Datei ungültig: {})",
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
                "Der lokale Kalnor-Webdienst konnte nicht gestartet werden: {fehler}"
            ))
        })?;
    let frist = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < frist {
        if let Ok(Some(status)) = kind.try_wait() {
            return Err(WebFehler::Sonstiges(format!(
                "Der lokale Kalnor-Webdienst wurde beim Start beendet ({status})."
            )));
        }
        if aktiver_web_port().is_some() {
            return erzeuge_anmelde_url();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(WebFehler::Sonstiges(
        "Der lokale Kalnor-Webdienst konnte nicht gestartet werden.".to_owned(),
    ))
}

/// Erzeugt ein Einmal-Token und öffnet die Arbeitsfläche direkt im Browser oder in der Desktop-Shell.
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
                    "Desktop-Shell `{}` konnte nicht gestartet werden: {fehler}",
                    electron.display()
                ))
            })?;
            println!("Kalnor Desktop wird geöffnet …");
            return Ok(0);
        }
        eprintln!("Hinweis: Electron/desktop-shell nicht gefunden, öffne im App-Browser (--app).");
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
            WebFehler::Sonstiges(format!(
                "Browser `{prog}` konnte nicht gestartet werden: {fehler}"
            ))
        })?;
    println!("Arbeitsfläche wird geöffnet …");
    Ok(0)
}

async fn web_async(args: WebArgs) -> Result<i32, WebFehler> {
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
    let _token_guard = TokenDatei::neu(token_pfad.clone());

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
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
    let _port_guard = PortDatei::neu(port_pfad.clone(), tatsaechlicher_port);

    let vorschau_port_gewuenscht = match args.vorschau_port {
        Some(gewuenscht) => gewuenscht,
        None if port == 0 => 0,
        None => port.checked_add(1).ok_or_else(|| {
            WebFehler::Bedienung("Vorschau-Port außerhalb des Bereichs".to_owned())
        })?,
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
        token_pfad: token_pfad.clone(),
        anmeldungs_sperre: Arc::new(Mutex::new(())),
        login_throttle: Arc::new(Mutex::new(auth::LoginThrottle::default())),
        audit_sperre: Arc::new(Mutex::new(())),
        sitzungen: Sitzungen::neu_with_idle(sitzungen_pfad, tatsaechlicher_port, idle_timeout_secs),
        kinder: LaufendeKinder::neu(),
        abweisungs_drossel: AbweisungsDrossel::default(),
        port: tatsaechlicher_port,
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
    let _sitzungs_lock_guard = SitzungsSperre::neu(zustand.sitzungen.sperr_pfad());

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
    let pfad_beim_signal = token_pfad.clone();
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

fn router(zustand: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.css", get(app_css))
        .route("/app.js", get(app_js))
        .route("/favicon.svg", get(favicon_ruhig))
        .route("/favicon-aktiv.svg", get(favicon_aktiv))
        .route("/favicon-wartet.svg", get(favicon_wartet))
        .route("/schrift/{name}", get(schrift))
        .route("/terminal/{name}", get(terminal_datei))
        .route(
            "/api/terminal/settings",
            get(shell::einstellung_lesen).post(shell::einstellung_setzen),
        )
        .route("/api/terminal", get(shell::verbinden))
        .route("/login", get(anmelden))
        .route("/logout", post(abmelden))
        .route("/api/runs", get(laeufe).post(start_lauf))
        .route("/api/inbox", get(inbox::lesen))
        .route("/api/search", get(suche::suchen))
        .route(
            "/api/speech/transcribe",
            post(sprache::diktat).layer(DefaultBodyLimit::max(crate::sprache::MAX_WAV_BYTES)),
        )
        .route("/api/quotas", get(kontingente))
        .route("/api/runs/{id}", get(lauf_detail))
        .route("/api/runs/{id}/live", get(live::lauf_live))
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
        .route("/api/catalog", get(werkzeuge::katalog))
        .route(
            "/api/runs/{id}/approvals/{aid}",
            post(werkzeuge::freigabe_entscheiden),
        )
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
        .route(
            "/api/runs/{id}/preview",
            get(vorschau::liste).post(vorschau::starten),
        )
        .route("/api/runs/{id}/preview/close", post(vorschau::schliessen))
        .merge(ketten::routen())
        .merge(verwaltung::routen())
        .merge(anhaenge::routen())
        .merge(schreiben::routen())
        .merge(assets::routen())
        .fallback(fehler_404)
        .with_state(zustand.clone())
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY))
        .layer(middleware::from_fn_with_state(zustand, schutz))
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

async fn schutz(State(zustand): State<AppState>, anfrage: Request, next: Next) -> Response {
    let pfad = anfrage.uri().path().to_owned();
    if !host_ok(&zustand, &anfrage) {
        audit_abgewiesen(
            &zustand,
            StatusCode::MISDIRECTED_REQUEST,
            "Host-Header ungültig",
            &pfad,
        );
        return abweisung_haupt(&zustand, StatusCode::MISDIRECTED_REQUEST, MELDUNG_HOST);
    }

    let mut erneuern: Option<(String, u64)> = None;
    if anfrage.uri().path() != "/login" {
        let sitzung = anfrage
            .headers()
            .get(header::COOKIE)
            .and_then(|wert| wert.to_str().ok())
            .and_then(|cookie| sitzung_aus_cookie(cookie, zustand.port))
            .map(str::to_owned);
        let (ok, neue_max_age) = sitzung.as_deref().map_or((false, None), |wert| {
            zustand.sitzungen.pruefen_und_verlaengern(wert)
        });
        if !ok {
            audit_abgewiesen(
                &zustand,
                StatusCode::UNAUTHORIZED,
                "nicht angemeldet",
                &pfad,
            );
            return abweisung_haupt(&zustand, StatusCode::UNAUTHORIZED, MELDUNG_NICHT_ANGEMELDET);
        }
        if let (Some(wert), Some(max_age)) = (sitzung, neue_max_age)
            && pfad != "/logout"
            && max_age > 0
        {
            erneuern = Some((wert, max_age));
        }
    }

    if matches!(
        anfrage.method(),
        &Method::POST | &Method::PATCH | &Method::DELETE
    ) && (!x_kalnor_ok(&anfrage) || !origin_ok(&zustand, &anfrage))
    {
        audit_abgewiesen(
            &zustand,
            StatusCode::FORBIDDEN,
            "fehlender X-Kalnor-Header oder fremder Origin",
            &pfad,
        );
        return abweisung_haupt(&zustand, StatusCode::FORBIDDEN, MELDUNG_ABGELEHNT);
    }

    if ueberschreitet_body_limit(&anfrage) {
        audit_abgewiesen(
            &zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            "Body über dem Limit",
            &pfad,
        );
        return abweisung_haupt(
            &zustand,
            StatusCode::PAYLOAD_TOO_LARGE,
            MELDUNG_ANFRAGE_ZU_GROSS,
        );
    }

    let anzeige_filtern = anfrage.method() == Method::GET && anzeige_wird_gefiltert(&pfad);
    let mut antwort = next.run(anfrage).await;
    if anzeige_filtern {
        antwort = anzeige_filtern_antwort(antwort).await;
    }
    if let Some((sitzung, max_age)) = erneuern
        && !antwort.headers().contains_key(header::SET_COOKIE)
        && let Ok(wert) = HeaderValue::from_str(&sitzungs_cookie(zustand.port, &sitzung, max_age))
    {
        antwort.headers_mut().insert(header::SET_COOKIE, wert);
    }
    setze_sicherheits_header_haupt(antwort.headers_mut(), zustand.vorschau_port);
    antwort
}

/// Pfade, deren Antworttext Modelltext oder Werkzeugausgaben zeigt und vor der
/// Anzeige durch den Geheimnisfilter laeuft (auch fuer Altbestand im Ledger).
/// Bewusst nicht dabei: Projektdateien, Diffs, Ergebnis-Downloads und
/// Codebloecke; sie bleiben bytegenau, damit Hashes und `apply` stimmen.
fn anzeige_wird_gefiltert(pfad: &str) -> bool {
    let teile: Vec<&str> = pfad.trim_matches('/').split('/').collect();
    matches!(
        teile.as_slice(),
        ["api", "runs"]
            | ["api", "inbox"]
            | ["api", "runs", _, "answer"]
            | ["api", "runs", _, "export"]
            | ["api", "chains", ..]
    )
}

/// Groesste Antwort, die gefiltert wird. Das Filtern braucht den ganzen Text;
/// groessere Antworten werden bewusst nicht ungefiltert durchgereicht, sondern
/// mit klarem Fehler beantwortet (413).
const ANZEIGE_FILTER_MAX: usize = 32 * 1024 * 1024;

async fn anzeige_filtern_antwort(antwort: Response) -> Response {
    anzeige_filtern_antwort_mit(antwort, ANZEIGE_FILTER_MAX).await
}

async fn anzeige_filtern_antwort_mit(antwort: Response, grenze: usize) -> Response {
    let typ = antwort
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|wert| wert.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let json = typ.starts_with("application/json");
    if !json && !typ.starts_with("text/") {
        return antwort;
    }
    let (mut teile, body) = antwort.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, grenze).await else {
        return json_fehler(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Response too large for secret filter (over 32 MiB); refusing to display unfiltered",
        );
    };
    // JSON stringweise filtern: Schluesselreihenfolge, Zahlen und Leerraum
    // bleiben bytegenau.
    let gefiltert: Vec<u8> = match std::str::from_utf8(&bytes) {
        Err(_) => bytes.to_vec(),
        Ok(text) if json => kalnor_security::filtern_json_text(text).into_bytes(),
        Ok(text) => kalnor_security::filtern(text).into_bytes(),
    };
    teile.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(teile, Body::from(gefiltert))
}

fn ueberschreitet_body_limit(anfrage: &Request) -> bool {
    let grenze = if anfrage.uri().path() == "/api/usage/archive" {
        MAX_ARCHIV_BODY
    } else if anfrage.uri().path() == "/api/speech/transcribe" {
        crate::sprache::MAX_WAV_BYTES
    } else if anfrage.uri().path() == "/api/attachments" {
        anhaenge::MAX_DATEI
    } else if anfrage.method() == Method::POST
        && anfrage.uri().path().starts_with("/api/knowledge/")
    {
        wissen::SCHREIB_LIMIT
    } else {
        MAX_REQUEST_BODY
    };
    anfrage
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|wert| wert.to_str().ok())
        .and_then(|wert| wert.parse::<usize>().ok())
        .is_some_and(|laenge| laenge > grenze)
}

fn host_ok(zustand: &AppState, anfrage: &Request) -> bool {
    auth::host_ok(zustand.port, anfrage.headers())
}

fn x_kalnor_ok(anfrage: &Request) -> bool {
    auth::x_kalnor_ok(anfrage.headers())
}

fn origin_ok(zustand: &AppState, anfrage: &Request) -> bool {
    auth::origin_ok(zustand.port, anfrage.headers())
}

fn sitzung_aus_cookie(cookie: &str, port: u16) -> Option<&str> {
    auth::session_from_cookie(cookie, port)
}

fn setze_sicherheits_header(kopf: &mut axum::http::HeaderMap) {
    kopf.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    kopf.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    kopf.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    kopf.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    kopf.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
}

fn csp_haupt(vorschau_port: u16) -> String {
    format!("{CSP}; frame-src http://*.preview.localhost:{vorschau_port}")
}

fn setze_sicherheits_header_haupt(kopf: &mut HeaderMap, vorschau_port: u16) {
    setze_sicherheits_header(kopf);
    let csp = csp_haupt(vorschau_port);
    if let Ok(wert) = HeaderValue::from_str(&csp) {
        kopf.insert(header::CONTENT_SECURITY_POLICY, wert);
    }
}

fn abweisung_haupt(zustand: &AppState, status: StatusCode, text: &str) -> Response {
    let mut antwort = json_fehler(status, text);
    setze_sicherheits_header_haupt(antwort.headers_mut(), zustand.vorschau_port);
    antwort
}

/// Stable English snake_case error code derived from an HTTP status code.
pub(super) fn status_error_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::MISDIRECTED_REQUEST => "misdirected_request",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::LOCKED => "locked",
        StatusCode::TOO_MANY_REQUESTS => "too_many_requests",
        StatusCode::INTERNAL_SERVER_ERROR => "internal_error",
        StatusCode::BAD_GATEWAY => "bad_gateway",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        StatusCode::GATEWAY_TIMEOUT => "gateway_timeout",
        _ => "http_error",
    }
}

fn json_fehler(status: StatusCode, text: impl Into<String>) -> Response {
    let mut antwort = (
        status,
        Json(json!({"error": text.into(), "code": status_error_code(status)})),
    )
        .into_response();
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}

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
        "<html lang=\"en\" data-theme=\"{}\" data-palette-light=\"{}\" data-palette-dark=\"{}\" data-appearance-configured=\"{configured}\">",
        appearance.theme, appearance.palette_light, appearance.palette_dark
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
            audit_anmeldung(&zustand, "failed", "Token ungültig oder bereits verwendet");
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

async fn start_lauf(
    State(zustand): State<AppState>,
    koerper: Result<Json<StartFormular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/runs";
    let Json(mut formular) = match koerper {
        Ok(formular) => formular,
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Body über dem Limit",
                PFAD,
            );
            return json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ANFRAGE_ZU_GROSS);
        }
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", PFAD);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };

    if enthaelt_nul(&formular.prompt) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.cwd.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "cwd enthaelt NUL", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd");
    }
    if formular.modell.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "modell enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: modell");
    }
    if formular.zugriff.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "zugriff enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: zugriff");
    }
    if formular.agent.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "agent enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: agent");
    }
    if formular.backend.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "backend enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
    }
    if formular.project_id.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "project_id enthaelt NUL",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: project_id");
    }
    if let Some(branch) = formular.worktree_branch.as_deref() {
        if enthaelt_nul(branch) || !crate::git_worktree::branch_name_gueltig(branch) {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "worktree_branch ungültig",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: worktree_branch");
        }
        if !formular.worktree {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "worktree_branch ohne worktree",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: worktree_branch");
        }
    }

    let explizites_backend = match formular.backend.as_deref() {
        Some(wert) => match Backend::parsen(Some(wert)) {
            Ok(backend) => Some(backend),
            Err(_) => {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "backend unbekannt", PFAD);
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
            }
        },
        None => None,
    };

    let mut projekt_kontext: Option<verwaltung::Projekt> = None;
    if let Some(pid) = formular.project_id.as_deref() {
        if !verwaltung::projekt_id_gueltig(pid) {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "project_id ungültig",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: project_id");
        }
        let daten = zustand.daten.clone();
        let pid_suche = pid.to_owned();
        let gefunden = tokio::task::spawn_blocking(move || {
            verwaltung::projekt_finden_nach_id(&daten, &pid_suche)
        })
        .await;
        match gefunden {
            Ok(Ok(Some(p))) => projekt_kontext = Some(p),
            Ok(Ok(None)) => {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Projekt unbekannt", PFAD);
                return json_fehler(StatusCode::BAD_REQUEST, "Unknown project");
            }
            _ => {
                audit_fehler(&zustand, "start_lauf", "Projekte nicht lesbar", Some(PFAD));
                return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
            }
        }
    }

    let home = match std::env::var_os("HOME").filter(|wert| !wert.is_empty()) {
        Some(home) => PathBuf::from(home),
        None => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "HOME fehlt", PFAD);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd");
        }
    };
    let cwd_roh = formular
        .cwd
        .clone()
        .or_else(|| projekt_kontext.as_ref().and_then(|p| p.folder.clone()));
    // Ohne cwd: Gespraech ohne Projekt, nur mit Zugriff none. Der Ordner wird erst
    // angelegt, wenn alles andere geprueft ist.
    let mut allgemein_wurzel: Option<PathBuf> = None;
    let cwd = match cwd_roh.as_deref() {
        None => {
            let zugriff_eff = formular.zugriff.as_deref().or_else(|| {
                projekt_kontext
                    .as_ref()
                    .and_then(|p| p.default_access.as_deref())
            });
            if zugriff_eff != Some("none") {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "cwd fehlt ohne zugriff none",
                    PFAD,
                );
                return json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: cwd missing; without a workspace folder (General) only access none is allowed",
                );
            }
            match allgemein::wurzel(&home, &zustand.daten) {
                Ok(wurzel) => {
                    allgemein_wurzel = Some(wurzel);
                    PathBuf::new()
                }
                Err(grund) => {
                    audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, &grund, PFAD);
                    let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                        MELDUNG_ALLGEMEIN_GESCHUETZT
                    } else {
                        MELDUNG_ALLGEMEIN_UNGUELTIG
                    };
                    return json_fehler(StatusCode::BAD_REQUEST, meldung);
                }
            }
        }
        Some(wert) => match pruefe_cwd(wert, &home, &zustand.daten) {
            Ok(cwd) => {
                if projekt_kontext.is_none() {
                    let daten = zustand.daten.clone();
                    let cwd_suche = cwd.clone();
                    if let Ok(gefunden) = tokio::task::spawn_blocking(move || {
                        verwaltung::projekt_finden_nach_ordner(&daten, &cwd_suche)
                    })
                    .await
                    {
                        projekt_kontext = gefunden;
                    }
                }
                cwd
            }
            Err(grund) => {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, &grund, PFAD);
                let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                    MELDUNG_CWD_GESCHUETZT
                } else {
                    "Eingabe ungültig: cwd"
                };
                return json_fehler(StatusCode::BAD_REQUEST, meldung);
            }
        },
    };
    let backend = match explizites_backend {
        Some(backend) => backend,
        None => {
            let standard = projekt_kontext
                .as_ref()
                .and_then(|p| p.default_backend.as_deref());
            match standard.and_then(|b| Backend::parsen(Some(b)).ok()) {
                Some(backend) => backend,
                None => {
                    audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "backend unbekannt", PFAD);
                    return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
                }
            }
        }
    };
    let klasse = modelle::klasse_name(backend);
    if formular.local_only && backend != Backend::Lokal {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "local_only mit Online-Backend abgelehnt",
            PFAD,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Strict local lock is only available with a local backend.",
        );
    }
    if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt fehlt ohne Anhang oder überschreitet 20000 Zeichen",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.prompt.starts_with('-') {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt beginnt mit '-'",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    let zugriff = formular
        .zugriff
        .as_deref()
        .or_else(|| {
            projekt_kontext
                .as_ref()
                .and_then(|p| p.default_access.as_deref())
        })
        .unwrap_or("read");
    if !modelle::zugriff_erlaubt(backend, zugriff) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "zugriff für Backend unbekannt",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: zugriff");
    }
    if formular.modell.is_none()
        && let Some(ref projekt) = projekt_kontext
        && let Some(ref standard_modell) = projekt.default_model
        && (explizites_backend.is_none()
            || projekt.default_backend.is_none()
            || projekt.default_backend.as_deref() == Some(backend.name()))
    {
        formular.modell = Some(standard_modell.clone());
    }
    if formular.mcp.is_empty()
        && zugriff != "none"
        && !formular.research_browser
        && let Some(ref projekt) = projekt_kontext
        && !projekt.default_mcp.is_empty()
    {
        formular.mcp = projekt.default_mcp.clone();
    }
    if let Some(modell) = &formular.modell
        && (modell.is_empty() || modell.starts_with('-') || modell.chars().count() > 128)
    {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "modell ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: modell");
    }

    let verfügbare_modelle = modelle::modelle_fuer(backend, &zustand.preise).await;
    // Unpraefixierte lokale Modelle bleiben Ollama (bisheriges Verhalten).
    let modell_zum_pruefen = match (&formular.modell, backend) {
        (Some(modell), Backend::Lokal) => lokal::id_normalisieren(modell).ok(),
        (Some(modell), _) => Some(modell.clone()),
        (None, _) => None,
    };
    if let Some(modell) = &modell_zum_pruefen
        && !verfügbare_modelle
            .iter()
            .any(|eintrag| eintrag.enthaelt(modell))
    {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "modell nicht in der Backend-Liste",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: modell");
    }

    if let Some(timeout_s) = formular.timeout_s
        && !(1..=86_400).contains(&timeout_s)
    {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "timeout_s außerhalb 1..86400",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: timeout_s");
    }
    // Effort: `reasoning` ist bei local ein Alias; Abbildung und Fehler wie `kalnor run`.
    let effort = match backend {
        Backend::Lokal => {
            match crate::effort::zusammenfuehren(
                formular.effort.as_deref(),
                formular.reasoning.as_deref(),
            ) {
                Ok(wert) => wert,
                Err(_) => {
                    audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "effort ungültig", PFAD);
                    return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: effort");
                }
            }
        }
        _ => {
            if formular.reasoning.is_some() {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "reasoning ungültig",
                    PFAD,
                );
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: reasoning");
            }
            formular.effort.clone()
        }
    };
    if let Some(stufe) = &effort
        && crate::effort::pruefen_modell(backend, formular.modell.as_deref(), stufe).is_err()
    {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "effort ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: effort");
    }
    if let Some(stufe) = &effort
        && let Some(modell) = &modell_zum_pruefen
        && let Some(eintrag) = verfügbare_modelle.iter().find(|e| e.enthaelt(modell))
        && !eintrag.effort_erlaubt(stufe)
    {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "effort ungültig", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: effort");
    }
    if backend == Backend::Agy {
        formular.modell = modelle::agy_modell_aufloesen(
            &verfügbare_modelle,
            formular.modell.as_deref(),
            effort.as_deref(),
        );
    }
    let service_tier = match pruefe_service_tier_eingabe(backend, formular.service_tier.as_deref())
    {
        Ok(wert) => wert,
        Err(meldung) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "service_tier ungültig",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, meldung);
        }
    };
    let fallback_model =
        match pruefe_fallback_model_eingabe(backend, formular.fallback_model.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "fallback_model ungültig",
                    PFAD,
                );
                return json_fehler(StatusCode::BAD_REQUEST, meldung);
            }
        };
    let max_budget_usd =
        match pruefe_max_budget_eingabe(backend, formular.max_budget_usd.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "max_budget_usd ungültig",
                    PFAD,
                );
                return json_fehler(StatusCode::BAD_REQUEST, meldung);
            }
        };
    formular.reasoning = if backend == Backend::Lokal {
        effort.clone()
    } else {
        None
    };
    if let Some(stufe) = formular.reasoning.clone() {
        let modell = formular.modell.clone();
        let gueltig = backend == Backend::Lokal
            && tokio::task::spawn_blocking(move || {
                let ziel = lokal::aufloesen(modell.as_deref())?;
                lokal::reasoning_pruefen(&ziel.server, &stufe)
            })
            .await
            .is_ok_and(|ergebnis| ergebnis.is_ok());
        if !gueltig {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "reasoning ungültig",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: reasoning");
        }
    }

    let agent = match pruefe_agent_eingabe(backend, formular.agent.as_deref()) {
        Ok(agent) => agent,
        Err(meldung) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "agent ungültig", PFAD);
            return json_fehler(StatusCode::BAD_REQUEST, meldung);
        }
    };

    let mut werkzeug_wahl = match werkzeuge::WerkzeugWahl::aus_formular(
        formular.mcp,
        formular.mcp_write,
        formular.allow_risk,
        formular.skills,
        backend,
    ) {
        Ok(wahl) => wahl,
        Err(feld) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "Werkzeugauswahl ungültig",
                PFAD,
            );
            return json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"));
        }
    };
    if let Err(feld) = werkzeug_wahl.desktop_setzen(formular.desktop_session.take(), backend) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Desktop-Sitzung ungültig",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"));
    }
    if let Err(feld) = werkzeug_wahl.target_setzen(formular.target_session.take(), backend) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Ziel-Sitzung ungültig",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"));
    }
    if matches!(zugriff, "none" | "read") && !werkzeug_wahl.mcp_schreiben.is_empty() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "mcp_write bei read oder none",
            PFAD,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: mcp_write requires access write or exec (read is a write ceiling)",
        );
    }
    if formular.research_browser {
        if let Err((status, grund, meldung)) = recherche_start_pruefen(
            allgemein_wurzel.is_some(),
            backend,
            !werkzeug_wahl.ist_leer(),
            !formular.attachments.is_empty()
                || !formular.notes.is_empty()
                || !formular.withheld_notes.is_empty(),
        ) {
            audit_abgewiesen(&zustand, status, grund, PFAD);
            return json_fehler(status, meldung);
        }
        werkzeug_wahl.recherche = true;
    }
    if zugriff == "none" && !werkzeug_wahl.recherche && !werkzeug_wahl.ist_leer() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "werkzeuge bei zugriff none",
            PFAD,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: none means no tools (mcp, skills)",
        );
    }
    if let Err(meldung) = werkzeug_wahl.pruefen(backend, &cwd).await {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Werkzeugauswahl abgelehnt",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, meldung);
    }

    let vision_ok = if formular.attachments.is_empty() {
        true
    } else if backend == Backend::Agy && zugriff == "none" {
        false
    } else {
        modelle::vision_unterstuetzt(&verfügbare_modelle, modell_zum_pruefen.as_deref())
    };
    let vorbereitet = match anhaenge::vorbereiten(
        &zustand.daten,
        &formular.prompt,
        &formular.attachments,
        backend,
        klasse,
        formular.attachments_external_ok,
        vision_ok,
    ) {
        Ok(vorbereitet) => vorbereitet,
        Err((status, meldung)) => {
            audit_abgewiesen(&zustand, status, "Anhänge abgelehnt", PFAD);
            let meldung = if backend == Backend::Agy && zugriff == "none" && !vision_ok {
                "Bildanhänge bei agy erfordern mindestens Lesezugriff (read, write oder exec)."
                    .to_owned()
            } else {
                meldung
            };
            return anhaenge::fehlerantwort(status, meldung, backend);
        }
    };

    let (prompt_mit_projekt, hat_projekt_kontext) = match projekt_kontext
        .as_ref()
        .and_then(|p| p.instructions.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        Some(instr) => (
            verwaltung::projekt_kontext_anhaengen(vorbereitet.prompt, instr),
            true,
        ),
        None => (vorbereitet.prompt, false),
    };
    let gesamt_zeichen = prompt_mit_projekt.chars().count();

    let (prompt, hat_notizen) = match notizen_fuer_auftrag(
        &zustand,
        PFAD,
        prompt_mit_projekt,
        formular.notes,
        formular.withheld_notes,
        backend,
        klasse,
        gesamt_zeichen,
    )
    .await
    {
        Ok(ergebnis) => ergebnis,
        Err(antwort) => return antwort,
    };

    let ist_allgemein = allgemein_wurzel.is_some();
    let cwd = match allgemein_wurzel {
        Some(wurzel) => match allgemein::gespraech_anlegen(&wurzel, &home, &zustand.daten) {
            Ok(ordner) => ordner,
            Err(grund) => {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, &grund, PFAD);
                let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                    MELDUNG_ALLGEMEIN_GESCHUETZT
                } else {
                    MELDUNG_ALLGEMEIN_UNGUELTIG
                };
                return json_fehler(StatusCode::BAD_REQUEST, meldung);
            }
        },
        None => cwd,
    };
    let plan = StartPlan {
        backend,
        klasse,
        cwd,
        modell: formular.modell,
        zugriff: zugriff.to_owned(),
        timeout_s: formular.timeout_s,
        resume: None,
        folgt_auf: None,
        unterhaltung_fortsetzen: false,
        prompt_stdin: !vorbereitet.kennungen.is_empty() || hat_notizen || hat_projekt_kontext,
        anhaenge: vorbereitet.kennungen,
        bild_kennungen: vorbereitet.bilder.into_iter().map(|b| b.id).collect(),
        prompt,
        zugriff_im_audit: if werkzeug_wahl.recherche {
            Some("none+research".to_owned())
        } else {
            zugriff_fuer_audit(zugriff)
        },
        reasoning: formular.reasoning,
        effort: if backend == Backend::Lokal {
            None
        } else {
            effort
        },
        agent,
        service_tier,
        fallback_model,
        max_budget_usd,
        werkzeuge: werkzeug_wahl,
        worktree: formular.worktree && !ist_allgemein,
        worktree_branch: formular.worktree_branch,
        local_only: formular.local_only,
    };
    starte_lauf_kind(&zustand, plan, PFAD).await
}

#[allow(clippy::result_large_err)]
async fn folge(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<FolgeFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/follow-up");
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Body über dem Limit",
                &pfad,
            );
            return json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ANFRAGE_ZU_GROSS);
        }
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };

    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "ungültige Lauf-ID",
                &pfad,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
        }
    };

    if enthaelt_nul(&formular.prompt) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.zugriff.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "zugriff enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: zugriff");
    }
    if formular.backend.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "backend enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
    }
    if formular.modell.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "modell enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: modell");
    }
    if formular.effort.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "effort enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: effort");
    }
    if formular.agent.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "agent enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: agent");
    }
    if formular.reasoning.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "reasoning enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: reasoning");
    }
    if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt fehlt ohne Anhang oder überschreitet 20000 Zeichen",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.prompt.starts_with('-') {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt beginnt mit '-'",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.enqueue && formular.interrupt {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "enqueue und interrupt schließen sich aus",
            &pfad,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: enqueue and interrupt are mutually exclusive",
        );
    }

    let chain_id = match folge_chain_id(&zustand, &run_id, &id, &pfad).await {
        Ok(chain_id) => chain_id,
        Err(antwort) => return antwort,
    };
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;

    if formular.interrupt {
        return folge_unterbrechen_und_starten(&zustand, &run_id, &chain_id, formular, &pfad, None)
            .await;
    }

    let (letzter_id, lauf_aktiv, letzte_ereignisse, lauf_zustand) =
        match folge_kettenstand(&zustand, &run_id, &pfad, false).await {
            Ok(stand) => stand,
            Err(antwort) => return antwort,
        };
    let (queue_len, letzte_queue_vorgabe) = {
        let karte = zustand.warteschlange.innere.lock().await;
        match karte.get(&chain_id) {
            Some(q) if q.ziel().is_some_and(|ziel| ziel != letzter_id) => {
                return folge_konflikt("queue_other_branch");
            }
            Some(q) => (
                q.eintraege.len(),
                q.eintraege.back().map(|e| e.naechste_vorgabe.clone()),
            ),
            None => (0, None),
        }
    };

    if !formular.enqueue && (lauf_aktiv || queue_len > 0) {
        audit_abgewiesen(
            &zustand,
            StatusCode::CONFLICT,
            "Lauf ist nicht beendet",
            &pfad,
        );
        return folge_konflikt("run_active");
    }

    if !lauf_aktiv && queue_len == 0 {
        let Ok(ziel) = RunId::parse(&letzter_id) else {
            return folge_konflikt("not_resumable");
        };
        let plan = match folge_vorbereiten(&zustand, &ziel, &letzter_id, &formular, &pfad).await {
            Ok(plan) => plan,
            Err(antwort) => return antwort,
        };
        {
            let mut karte = zustand.warteschlange.innere.lock().await;
            if let Some(q) = karte.get_mut(&chain_id) {
                q.hinweis = None;
            }
        }
        return starte_lauf_kind(&zustand, plan, &pfad).await;
    }

    if queue_len >= MAX_QUEUE_PRO_KETTE {
        audit_abgewiesen(
            &zustand,
            StatusCode::TOO_MANY_REQUESTS,
            "Warteschlange voll",
            &pfad,
        );
        return json_fehler(
            StatusCode::TOO_MANY_REQUESTS,
            "Queue full (at most 10 pending tasks)",
        );
    }

    let vorgabe = match letzte_queue_vorgabe {
        Some(v) => v,
        None => {
            let home = std::env::var_os("HOME")
                .filter(|wert| !wert.is_empty())
                .map(PathBuf::from);
            let fallback = zustand.warteschlange.vorgabe_lesen(&letzter_id);
            let daten = zustand.daten.clone();
            let pfad_kopie = pfad.clone();
            let zustand_kopie = zustand.clone();
            let lid = letzter_id.clone();
            let lz = lauf_zustand.clone();
            let ergebnis = tokio::task::spawn_blocking(move || {
                vorgabe_aus_lauf_oder_fallback(
                    &zustand_kopie,
                    &daten,
                    &lid,
                    &letzte_ereignisse,
                    &lz,
                    home.as_deref(),
                    fallback,
                    &pfad_kopie,
                )
            })
            .await;
            match ergebnis {
                Ok(Ok(v)) => v,
                Ok(Err(antwort)) => return antwort,
                Err(_) => {
                    return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
                }
            }
        }
    };

    let (mut plan, naechste_vorgabe) =
        match folge_plan_aus_vorgabe(&zustand, &vorgabe, false, &formular, &pfad, false).await {
            Ok(ergebnis) => ergebnis,
            Err(antwort) => return antwort,
        };
    if let Err(antwort) = folge_anhaenge_notizen_werkzeuge(
        &zustand,
        &mut plan,
        formular.attachments.clone(),
        formular.attachments_external_ok,
        formular.notes.clone(),
        formular.withheld_notes.clone(),
        &pfad,
    )
    .await
    {
        return antwort;
    }

    let mut formular_effektiv = formular;
    formular_effektiv.backend = Some(plan.backend.name().to_owned());
    if let Some(ref m) = plan.modell {
        formular_effektiv.modell = Some(m.clone());
    }
    formular_effektiv.zugriff = Some(plan.zugriff.clone());
    if plan.backend == Backend::Lokal {
        formular_effektiv.effort = None;
        formular_effektiv.reasoning =
            Some(plan.reasoning.clone().unwrap_or_else(|| "off".to_owned()));
    } else {
        formular_effektiv.reasoning = None;
        if let Some(ref e) = plan.effort {
            formular_effektiv.effort = Some(e.clone());
        }
    }
    if !plan.werkzeuge.recherche && formular_effektiv.research_browser.is_none() {
        formular_effektiv.research_browser = Some(false);
    }

    let queue_id = zustand.warteschlange.neue_eintrag_id();
    let preview_roh: String = formular_effektiv
        .prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let prompt_preview = kalnor_security::filtern(&kuerzen_zeichen(&preview_roh, 160));
    let ansicht = WarteschlangenEintragAnsicht {
        id: queue_id,
        target_run_id: letzter_id.clone(),
        prompt_preview,
        backend: plan.backend.name().to_owned(),
        model: plan.modell.clone(),
        effort: plan.effort.clone().or_else(|| {
            plan.reasoning
                .as_deref()
                .filter(|r| *r != "off")
                .map(str::to_owned)
        }),
        access: plan.zugriff.clone(),
        notes_count: formular_effektiv.notes.len() + formular_effektiv.withheld_notes.len(),
        attachments_count: formular_effektiv.attachments.len(),
    };
    let eintrag = WarteschlangenEintrag {
        id: queue_id,
        revision: 0,
        formular: formular_effektiv,
        ansicht,
        naechste_vorgabe,
    };

    let (queued_items, beobachte_extern) = {
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.entry(chain_id.clone()).or_default();
        if q.eintraege.len() >= MAX_QUEUE_PRO_KETTE {
            audit_abgewiesen(
                &zustand,
                StatusCode::TOO_MANY_REQUESTS,
                "Warteschlange voll",
                &pfad,
            );
            return json_fehler(
                StatusCode::TOO_MANY_REQUESTS,
                "Queue full (at most 10 pending tasks)",
            );
        }
        let beobachte_extern = q.eintraege.is_empty()
            && lauf_aktiv
            && zustand.warteschlange.vorgabe_lesen(&letzter_id).is_none();
        q.hinweis = None;
        q.eintraege.push_back(eintrag);
        (q.ansichten(), beobachte_extern)
    };

    if beobachte_extern {
        tokio::spawn(warteschlange_extern_beobachten(
            zustand.clone(),
            chain_id.clone(),
            letzter_id,
        ));
    }

    (
        StatusCode::ACCEPTED,
        Json(json!({
            "queued": true,
            "chain_id": chain_id,
            "queue_id": queue_id,
            "queued_items": queued_items,
        })),
    )
        .into_response()
}

/// `POST /api/runs/{id}/fork`: startet einen neuen Zweig ausgehend vom selben Vorgaenger
/// (`parent_run_id` des gewaehlten Runs) oder ab `{id}` selbst (`from_here: true`),
/// ohne den bestehenden Zweig oder dessen Sitzung zu zerstoeren.
#[allow(clippy::result_large_err)]
async fn fork_lauf(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<ForkFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/fork");
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Body über dem Limit",
                &pfad,
            );
            return json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ANFRAGE_ZU_GROSS);
        }
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };

    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "ungültige Lauf-ID",
                &pfad,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
        }
    };

    if enthaelt_nul(&formular.prompt) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.zugriff.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "zugriff enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: zugriff");
    }
    if formular.backend.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "backend enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
    }
    if formular.modell.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "modell enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: modell");
    }
    if formular.effort.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "effort enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: effort");
    }
    if formular.agent.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "agent enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: agent");
    }
    if formular.reasoning.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "reasoning enthaelt NUL",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: reasoning");
    }
    if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt fehlt ohne Anhang oder überschreitet 20000 Zeichen",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }
    if formular.prompt.starts_with('-') {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "prompt beginnt mit '-'",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: prompt");
    }

    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    let arbeit = zustand.clone();
    let pfad_kopie = pfad.clone();
    let id_kopie = id.clone();
    let from_here = formular.from_here;
    let (vorgabe, eltern, vorfahren) = match tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(|detail| {
            audit_fehler(&arbeit, "fork", &detail, Some(&pfad_kopie));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?
        else {
            return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
        };
        let lauf = ledger
            .zustand(&run_id)
            .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Unknown run"))?;
        let ereignisse = ledger.ereignisse(&run_id).map_err(|detail| {
            audit_fehler(&arbeit, "fork", &detail.to_string(), Some(&pfad_kopie));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
        let eltern: Option<String> = if from_here {
            Some(id_kopie.clone())
        } else {
            folge_vorgaenger(&ledger, &ereignisse)
        };
        let vorfahren = if let Some(ref basis_str) = eltern {
            let basis_id = RunId::parse(basis_str).map_err(|_| folge_konflikt("not_resumable"))?;
            let basis_lauf = ledger
                .zustand(&basis_id)
                .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Unknown predecessor run"))?;
            if !ist_terminal_zustand(&basis_lauf.zustand) {
                audit_abgewiesen(
                    &arbeit,
                    StatusCode::CONFLICT,
                    "Vorgängerlauf ist nicht beendet",
                    &pfad_kopie,
                );
                return Err(folge_konflikt("run_active"));
            }
            vorfahren_ids(&ledger, &basis_id).map_err(|detail| {
                audit_fehler(&arbeit, "fork", &detail, Some(&pfad_kopie));
                json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
            })?
        } else {
            Vec::new()
        };
        let fallback = arbeit.warteschlange.vorgabe_lesen(&id_kopie);
        let vorgabe = vorgabe_aus_lauf_oder_fallback(
            &arbeit,
            &arbeit.daten,
            &id_kopie,
            &ereignisse,
            &lauf.zustand,
            home.as_deref(),
            fallback,
            &pfad_kopie,
        )?;
        Ok((vorgabe, eltern, vorfahren))
    })
    .await
    .unwrap_or_else(|_| {
        Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ))
    }) {
        Ok(daten) => daten,
        Err(antwort) => return antwort,
    };

    let folge_form = formular.als_folge_formular();
    let (mut plan, _) = match folge_plan_aus_vorgabe_mit_modus(
        &zustand,
        &vorgabe,
        true,
        &folge_form,
        &pfad,
        true,
        FolgeModus::Fork {
            eltern: eltern.clone(),
            vorfahren,
        },
    )
    .await
    {
        Ok(ergebnis) => ergebnis,
        Err(antwort) => return antwort,
    };
    if let Err(antwort) = folge_anhaenge_notizen_werkzeuge(
        &zustand,
        &mut plan,
        formular.attachments,
        formular.attachments_external_ok,
        formular.notes,
        formular.withheld_notes,
        &pfad,
    )
    .await
    {
        return antwort;
    }

    match starte_lauf_kind_intern(&zustand, plan, &pfad).await {
        Ok(neue_id) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "run_id": neue_id,
                "parent_run_id": eltern,
            })),
        )
            .into_response(),
        Err(antwort) => antwort,
    }
}

#[allow(clippy::result_large_err)]
async fn folge_chain_id(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    pfad: &str,
) -> Result<String, Response> {
    let arbeit = zustand.clone();
    let run_id = run_id.clone();
    let id = id.to_owned();
    let pfad = pfad.to_owned();
    tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(|detail| {
            audit_fehler(&arbeit, "folge", &detail, Some(&pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?
        else {
            return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
        };
        if ledger.zustand(&run_id).is_err() {
            return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
        }
        let kette = vorfahren_ids(&ledger, &run_id)
            .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?;
        Ok(kette.into_iter().next().unwrap_or(id))
    })
    .await
    .unwrap_or_else(|_| {
        Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ))
    })
}

#[allow(clippy::result_large_err)]
async fn folge_kettenstand(
    zustand: &AppState,
    run_id: &RunId,
    pfad: &str,
    festes_ziel: bool,
) -> Result<(String, bool, Vec<Ereignis>, String), Response> {
    let arbeit = zustand.clone();
    let run_id = run_id.clone();
    let pfad = pfad.to_owned();
    tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(|detail| {
            audit_fehler(&arbeit, "folge", &detail, Some(&pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?
        else {
            return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
        };
        // Eingereihte Auftraege behalten ihr Ziel auch bei einem spaeteren
        // Fork ab diesem Lauf. Regulaere Folgen verwenden das Ende des Zweigs.
        let letzter = if festes_ziel {
            run_id
        } else {
            let kette = kette_ids(&ledger, &run_id).map_err(|_| {
                json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
            })?;
            let id = kette
                .last()
                .ok_or_else(|| folge_konflikt("not_resumable"))?;
            RunId::parse(id).map_err(|_| folge_konflikt("not_resumable"))?
        };
        let id = letzter.as_str().to_owned();
        let lauf = ledger
            .zustand(&letzter)
            .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Unknown run"))?;
        let ereignisse = ledger.ereignisse(&letzter).map_err(|detail| {
            audit_fehler(&arbeit, "folge", &detail.to_string(), Some(&pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
        let aktiv = !ist_terminal_zustand(&lauf.zustand);
        Ok((id, aktiv, ereignisse, lauf.zustand))
    })
    .await
    .unwrap_or_else(|_| {
        Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ))
    })
}

#[allow(clippy::result_large_err)]
async fn folge_vorbereiten(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    formular: &FolgeFormular,
    pfad: &str,
) -> Result<StartPlan, Response> {
    folge_vorbereiten_mit_option(zustand, run_id, id, formular, pfad, None).await
}

#[allow(clippy::result_large_err)]
async fn folge_vorbereiten_mit_option(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    formular: &FolgeFormular,
    pfad: &str,
    fallback_vorgabe: Option<FolgeVorgabe>,
) -> Result<StartPlan, Response> {
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    let fallback_bruecke = fallback_vorgabe.is_some();
    let mut plan = folge_plan_mit_home_und_option(
        zustand,
        run_id,
        id,
        formular,
        pfad,
        home.as_deref(),
        fallback_bruecke,
        fallback_vorgabe,
    )
    .await?;
    folge_anhaenge_notizen_werkzeuge(
        zustand,
        &mut plan,
        formular.attachments.clone(),
        formular.attachments_external_ok,
        formular.notes.clone(),
        formular.withheld_notes.clone(),
        pfad,
    )
    .await?;
    Ok(plan)
}

async fn warte_auf_laufende_terminal(daten: &Path, run_id: &RunId, max_warten: Duration) -> bool {
    let frist = tokio::time::Instant::now() + max_warten;
    loop {
        let daten = daten.to_path_buf();
        let rid = run_id.clone();
        let terminal = tokio::task::spawn_blocking(move || {
            let Ok(Some(ledger)) = ledger_lesen(&daten) else {
                return false;
            };
            ledger
                .zustand(&rid)
                .is_ok_and(|lauf| ist_terminal_zustand(&lauf.zustand))
        })
        .await
        .unwrap_or(false);
        if terminal {
            return true;
        }
        if tokio::time::Instant::now() >= frist {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn auftrag_ergaenzen(vorher: &str, ergaenzung: &str) -> String {
    let auftrag = verlaufsauftrag(vorher);
    let eingabe = kalnor_security::filtern(auftrag.eingabe.trim());
    if eingabe.is_empty() {
        ergaenzung.to_owned()
    } else if ergaenzung.trim().is_empty() {
        eingabe
    } else {
        format!("{eingabe}\n\nErgänzung:\n{ergaenzung}")
    }
}

async fn folge_unterbrechen_und_starten(
    zustand: &AppState,
    run_id: &RunId,
    chain_id: &str,
    mut formular: FolgeFormular,
    pfad: &str,
    queue_eintrag: Option<u64>,
) -> Response {
    let (letzter_id, lauf_aktiv, letzte_ereignisse, lauf_zustand) =
        match folge_kettenstand(zustand, run_id, pfad, queue_eintrag.is_some()).await {
            Ok(stand) => stand,
            Err(antwort) => return antwort,
        };
    if zustand
        .warteschlange
        .innere
        .lock()
        .await
        .get(chain_id)
        .and_then(KettenQueueZustand::ziel)
        .is_some_and(|ziel| ziel != letzter_id)
    {
        return folge_konflikt("queue_other_branch");
    }
    let Ok(letzter_run_id) = RunId::parse(&letzter_id) else {
        return folge_konflikt("not_resumable");
    };
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    let fallback_vorgabe = zustand.warteschlange.vorgabe_lesen(&letzter_id);
    if lauf_aktiv {
        if queue_eintrag.is_none() {
            formular.prompt = auftrag_ergaenzen(
                auftrag(&letzte_ereignisse).unwrap_or_default(),
                &formular.prompt,
            );
            if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "Ergänzter Auftrag zu lang",
                    pfad,
                );
                return json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Prompt and supplement together may contain at most 20,000 characters.",
                );
            }
        }
        // Eingabe, Modell, Zugriff und Anhaenge erst pruefen, bevor der laufende Job gestoppt wird.
        let vorgabe = {
            let daten = zustand.daten.clone();
            let pfad_kopie = pfad.to_owned();
            let zustand_kopie = zustand.clone();
            let lid = letzter_id.clone();
            let lz = lauf_zustand.clone();
            let fb = fallback_vorgabe.clone();
            let home_kopie = home.clone();
            match tokio::task::spawn_blocking(move || {
                vorgabe_aus_lauf_oder_fallback(
                    &zustand_kopie,
                    &daten,
                    &lid,
                    &letzte_ereignisse,
                    &lz,
                    home_kopie.as_deref(),
                    fb,
                    &pfad_kopie,
                )
                .map_err(Box::new)
            })
            .await
            {
                Ok(Ok(v)) => v,
                Ok(Err(antwort)) => return *antwort,
                Err(_) => {
                    return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
                }
            }
        };
        let (mut pruef_plan, _) =
            match folge_plan_aus_vorgabe(zustand, &vorgabe, false, &formular, pfad, true).await {
                Ok(ergebnis) => ergebnis,
                Err(antwort) => return antwort,
            };
        if let Err(antwort) = folge_anhaenge_notizen_werkzeuge(
            zustand,
            &mut pruef_plan,
            formular.attachments.clone(),
            formular.attachments_external_ok,
            formular.notes.clone(),
            formular.withheld_notes.clone(),
            pfad,
        )
        .await
        {
            return antwort;
        }
        zustand.warteschlange.als_unterbrochen_merken(&letzter_id);
        if let Err(antwort) = lauf_beenden_per_kill(zustand, &letzter_run_id, &letzter_id).await {
            zustand.warteschlange.unterbrochen_verbrauchen(&letzter_id);
            return antwort;
        }
        if !warte_auf_laufende_terminal(&zustand.daten, &letzter_run_id, Duration::from_secs(5))
            .await
        {
            zustand.warteschlange.unterbrochen_verbrauchen(&letzter_id);
            audit_abgewiesen(
                zustand,
                StatusCode::CONFLICT,
                "Lauf ließ sich nicht rechtzeitig stoppen",
                pfad,
            );
            return folge_konflikt("run_active");
        }
    }

    {
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.entry(chain_id.to_owned()).or_default();
        if queue_eintrag.is_none() {
            q.eintraege.clear();
        }
        q.hinweis = None;
    }

    let plan = match folge_vorbereiten_mit_option(
        zustand,
        &letzter_run_id,
        &letzter_id,
        &formular,
        pfad,
        fallback_vorgabe.or_else(|| zustand.warteschlange.vorgabe_lesen(&letzter_id)),
    )
    .await
    {
        Ok(plan) => plan,
        Err(antwort) => return antwort,
    };
    match starte_lauf_kind_intern(zustand, plan, pfad).await {
        Ok(neue_id) => {
            zustand
                .warteschlange
                .ziel_weitersetzen(chain_id, &neue_id, queue_eintrag)
                .await;
            (StatusCode::ACCEPTED, Json(json!({"run_id": neue_id}))).into_response()
        }
        Err(antwort) => antwort,
    }
}

#[allow(clippy::result_large_err)]
async fn folge_anhaenge_notizen_werkzeuge(
    zustand: &AppState,
    plan: &mut StartPlan,
    anhaenge_ids: Vec<String>,
    extern_ok: bool,
    notizen_ids: Vec<String>,
    zurueck_ids: Vec<String>,
    pfad: &str,
) -> Result<(), Response> {
    let vision_ok = if anhaenge_ids.is_empty() {
        true
    } else if plan.backend == Backend::Agy && plan.zugriff == "none" {
        false
    } else {
        let modelle = modelle::modelle_fuer(plan.backend, &zustand.preise).await;
        modelle::vision_unterstuetzt(&modelle, plan.modell.as_deref())
    };
    let vorbereitet = match anhaenge::vorbereiten(
        &zustand.daten,
        &plan.prompt,
        &anhaenge_ids,
        plan.backend,
        plan.klasse,
        extern_ok,
        vision_ok,
    ) {
        Ok(vorbereitet) => vorbereitet,
        Err((status, meldung)) => {
            audit_abgewiesen(zustand, status, "Anhänge abgelehnt", pfad);
            let meldung = if plan.backend == Backend::Agy && plan.zugriff == "none" && !vision_ok {
                "Bildanhänge bei agy erfordern mindestens Lesezugriff (read, write oder exec)."
                    .to_owned()
            } else {
                meldung
            };
            return Err(anhaenge::fehlerantwort(status, meldung, plan.backend));
        }
    };
    let (prompt, hat_notizen) = notizen_fuer_auftrag(
        zustand,
        pfad,
        vorbereitet.prompt,
        notizen_ids,
        zurueck_ids,
        plan.backend,
        plan.klasse,
        vorbereitet.zeichen,
    )
    .await?;
    plan.prompt_stdin = plan.prompt_stdin || !vorbereitet.kennungen.is_empty() || hat_notizen;
    plan.anhaenge = vorbereitet.kennungen;
    plan.bild_kennungen = vorbereitet.bilder.into_iter().map(|b| b.id).collect();
    plan.prompt = prompt;
    // Die Auswahl des Vorlaufs wird erneut geprueft (Einstufung kann sich geaendert haben).
    if let Err(meldung) = plan.werkzeuge.pruefen(plan.backend, &plan.cwd).await {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Werkzeugauswahl abgelehnt",
            pfad,
        );
        return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn vorgabe_aus_lauf_oder_fallback(
    zustand: &AppState,
    daten: &Path,
    letzter_id: &str,
    ereignisse: &[Ereignis],
    lauf_zustand: &str,
    home: Option<&Path>,
    fallback: Option<FolgeVorgabe>,
    pfad: &str,
) -> Result<FolgeVorgabe, Response> {
    let start_ereignisse = if lauf_start(ereignisse).is_some() {
        std::borrow::Cow::Borrowed(ereignisse)
    } else if let Ok(Some(ledger)) = ledger_lesen(daten)
        && let Ok(rid) = RunId::parse(letzter_id)
        && let Ok(kette) = kette_ids(&ledger, &rid)
    {
        kette_start_ereignisse(&ledger, &kette, letzter_id, ereignisse)
    } else {
        std::borrow::Cow::Borrowed(ereignisse)
    };
    if let Some(gestartet) = lauf_start(&start_ereignisse) {
        let backend = match Backend::parsen(Some(externer_backend_name(&gestartet.backend))) {
            Ok(backend) => backend,
            Err(_) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::CONFLICT,
                    "Backend des Laufs unbekannt",
                    pfad,
                );
                return Err(folge_konflikt("not_resumable"));
            }
        };
        let cwd = match gestartet.cwd.bekannt() {
            Some(cwd) => cwd,
            None => {
                audit_abgewiesen(zustand, StatusCode::CONFLICT, "Lauf hat keinen cwd", pfad);
                return Err(folge_konflikt("not_resumable"));
            }
        };
        let home = home.ok_or_else(|| {
            audit_abgewiesen(zustand, StatusCode::CONFLICT, "HOME fehlt", pfad);
            folge_konflikt("not_resumable")
        })?;
        let cwd = pruefe_cwd(cwd, home, daten).map_err(|grund| {
            audit_abgewiesen(zustand, StatusCode::CONFLICT, &grund, pfad);
            folge_konflikt("not_resumable")
        })?;
        let allgemein = allgemein::ist_allgemein(&cwd);
        let modell = match (backend, &gestartet.server) {
            (Backend::Lokal, Some(server)) => gestartet
                .model
                .bekannt()
                .map(|modell| format!("{server}:{modell}")),
            _ => gestartet.model.bekannt().cloned(),
        };
        let session_id = gestartet
            .session_id
            .bekannt()
            .filter(|s| !s.is_empty())
            .cloned();
        let hat_sitzung = if ist_terminal_zustand(lauf_zustand) {
            lauf_fortsetzbar(daten, &start_ereignisse, lauf_zustand)
        } else {
            true
        };
        let hat_worktree = RunId::parse(letzter_id)
            .ok()
            .and_then(|rid| {
                ledger_lesen(daten)
                    .ok()
                    .flatten()
                    .and_then(|l| crate::befehle::worktree_fuer_run_in_ledger(daten, &l, &rid))
            })
            .is_some();
        let sitzung_beschaedigt =
            ereignisse
                .iter()
                .rev()
                .find_map(|e| match &e.payload {
                    Payload::RunFinished(b) => Some(b),
                    _ => None,
                })
                .is_some_and(|b| {
                    b.status == kalnor_protocol::ereignis::LaufEndStatus::Error
                        && (b.failure.as_ref().is_some_and(|f| {
                            f.class == kalnor_protocol::FehlerKlasse::ContextLength
                        }) || (!ereignisse
                            .iter()
                            .any(|ev| matches!(ev.payload, Payload::AssistantText(_)))
                            && b.exit_code.is_some_and(|code| code != 0)))
                });
        return Ok(FolgeVorgabe {
            backend,
            modell,
            effort: gestartet.effort.clone(),
            reasoning: gestartet.reasoning.clone(),
            service_tier: None,
            cwd,
            allgemein,
            werkzeuge: werkzeuge::WerkzeugWahl::vom_vorlauf(gestartet),
            recherche_aktiv: recherche_vorlauf_aktiv(gestartet),
            hat_sitzung,
            sitzung_beschaedigt,
            session_id,
            letzter_lauf_id: letzter_id.to_owned(),
            worktree: hat_worktree,
            local_only: false,
        });
    }
    if let Some(fb) = fallback {
        return Ok(fb);
    }
    audit_abgewiesen(
        zustand,
        StatusCode::CONFLICT,
        "Lauf hat kein run_started",
        pfad,
    );
    Err(folge_konflikt("not_resumable"))
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
async fn folge_plan_mit_home(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    formular: &FolgeFormular,
    pfad: &str,
    home: Option<&Path>,
) -> Result<StartPlan, Response> {
    folge_plan_mit_home_und_option(zustand, run_id, id, formular, pfad, home, false, None).await
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
async fn folge_plan_mit_home_und_option(
    zustand: &AppState,
    run_id: &RunId,
    _id: &str,
    formular: &FolgeFormular,
    pfad: &str,
    home: Option<&Path>,
    fallback_bruecke: bool,
    vorgabe_fallback: Option<FolgeVorgabe>,
) -> Result<StartPlan, Response> {
    let arbeit = zustand.clone();
    let run_id = run_id.clone();
    let pfad_kopie = pfad.to_owned();
    let home = home.map(Path::to_path_buf);
    let vorgabe = tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(|detail| {
            audit_fehler(&arbeit, "folge", &detail, Some(&pfad_kopie));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?
        else {
            return Err(json_fehler(StatusCode::NOT_FOUND, "Lauf unbekannt"));
        };
        // Der Aufrufer hat das Blatt schon unter der Kettensperre festgelegt.
        // Ein zwischenzeitlicher Fork darf dieses Ziel nicht verschieben.
        let letzter = run_id;
        let letzter_id = letzter.as_str().to_owned();
        let lauf = ledger
            .zustand(&letzter)
            .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Lauf unbekannt"))?;
        if !ist_terminal_zustand(&lauf.zustand) {
            audit_abgewiesen(
                &arbeit,
                StatusCode::CONFLICT,
                "Lauf ist nicht beendet",
                &pfad_kopie,
            );
            return Err(folge_konflikt("run_active"));
        }
        let ereignisse = ledger.ereignisse(&letzter).map_err(|detail| {
            audit_fehler(&arbeit, "folge", &detail.to_string(), Some(&pfad_kopie));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
        let fallback = vorgabe_fallback.or_else(|| arbeit.warteschlange.vorgabe_lesen(&letzter_id));
        vorgabe_aus_lauf_oder_fallback(
            &arbeit,
            &arbeit.daten,
            &letzter_id,
            &ereignisse,
            &lauf.zustand,
            home.as_deref(),
            fallback,
            &pfad_kopie,
        )
    })
    .await
    .unwrap_or_else(|_| {
        Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ))
    })?;

    let (plan, _) =
        folge_plan_aus_vorgabe(zustand, &vorgabe, true, formular, pfad, fallback_bruecke).await?;
    Ok(plan)
}

#[allow(clippy::result_large_err)]
async fn folge_plan_aus_vorgabe(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    mit_kontext: bool,
    formular: &FolgeFormular,
    pfad: &str,
    fallback_bruecke: bool,
) -> Result<(StartPlan, FolgeVorgabe), Response> {
    folge_plan_aus_vorgabe_mit_modus(
        zustand,
        vorgabe,
        mit_kontext,
        formular,
        pfad,
        fallback_bruecke,
        FolgeModus::Folge,
    )
    .await
}

#[allow(clippy::result_large_err)]
async fn folge_plan_aus_vorgabe_mit_modus(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    mit_kontext: bool,
    formular: &FolgeFormular,
    pfad: &str,
    fallback_bruecke: bool,
    modus: FolgeModus,
) -> Result<(StartPlan, FolgeVorgabe), Response> {
    let ziel_backend = match formular.backend.as_deref() {
        Some(wert) => {
            if wert.is_empty() {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "backend leer", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Eingabe ungültig: backend",
                ));
            }
            match Backend::parsen(Some(wert)) {
                Ok(backend) => backend,
                Err(_) => {
                    audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "backend unbekannt", pfad);
                    return Err(json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Eingabe ungültig: backend",
                    ));
                }
            }
        }
        None => vorgabe.backend,
    };
    let backend_wechsel = ziel_backend != vorgabe.backend;

    // Serverseitiges „Strikt lokal“-Schloss pruefen (live aus gespraeche.v1.json + Vorgabe,
    // fail-closed bei unlesbarer Verwaltungsdatei).
    let daten_lock = zustand.daten.clone();
    let lauf_id_lock = vorgabe.letzter_lauf_id.clone();
    let vorgabe_lock = vorgabe.local_only;
    let gespraech_local_only =
        tokio::task::spawn_blocking(move || -> Result<bool, &'static str> {
            if vorgabe_lock {
                return Ok(true);
            }
            let Ok(run_id) = RunId::parse(&lauf_id_lock) else {
                return Ok(false);
            };
            let Some(ledger) = ledger_lesen(&daten_lock).map_err(|_| "Ledger nicht lesbar")? else {
                return Ok(false);
            };
            verwaltung::ist_local_only(&ledger, &daten_lock, &run_id)
        })
        .await
        .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?
        .map_err(|grund| {
            audit_fehler(zustand, "local_only_check", grund, Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
    if gespraech_local_only && ziel_backend != Backend::Lokal {
        audit_abgewiesen(
            zustand,
            StatusCode::CONFLICT,
            "local_only gesperrt: Online-Backend abgelehnt",
            pfad,
        );
        return Err(folge_konflikt_mit_text(
            "local_only_locked",
            "Dieses Gespräch ist als „Nur lokal“ gesperrt. Ein Wechsel auf ein Online-Backend ist nicht erlaubt.",
        ));
    }

    if let Some(modell) = &formular.modell
        && (modell.is_empty() || modell.starts_with('-') || modell.chars().count() > 128)
    {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "modell ungültig", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Eingabe ungültig: modell",
        ));
    }

    let mut agy_modelle_cache: Option<Vec<modelle::Modell>> = None;
    let ziel_modell = match formular.modell.as_deref() {
        Some(modell) if !backend_wechsel && Some(modell) == vorgabe.modell.as_deref() => {
            vorgabe.modell.clone()
        }
        Some(modell) => {
            let normalisiert = if ziel_backend == Backend::Lokal {
                match lokal::id_normalisieren(modell) {
                    Ok(norm) => norm,
                    Err(_) => {
                        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "modell ungültig", pfad);
                        return Err(json_fehler(
                            StatusCode::BAD_REQUEST,
                            "Eingabe ungültig: modell",
                        ));
                    }
                }
            } else {
                modell.to_owned()
            };
            let verfuegbare_modelle = modelle::modelle_fuer(ziel_backend, &zustand.preise).await;
            if !verfuegbare_modelle
                .iter()
                .any(|eintrag| eintrag.enthaelt(&normalisiert))
            {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "modell nicht in der Backend-Liste",
                    pfad,
                );
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Eingabe ungültig: modell",
                ));
            }
            if ziel_backend == Backend::Agy {
                agy_modelle_cache = Some(verfuegbare_modelle);
            }
            if ziel_backend == Backend::Lokal {
                let pruef_modell = normalisiert.clone();
                let lokal_ok =
                    tokio::task::spawn_blocking(move || lokal::aufloesen(Some(&pruef_modell)))
                        .await
                        .is_ok_and(|res| res.is_ok());
                if !lokal_ok {
                    audit_abgewiesen(
                        zustand,
                        StatusCode::BAD_REQUEST,
                        "lokales modell nicht aufloesbar",
                        pfad,
                    );
                    return Err(json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Eingabe ungültig: modell",
                    ));
                }
            }
            Some(normalisiert)
        }
        None if backend_wechsel => match ziel_backend.standard_modell() {
            Some(modell) => Some(modell),
            None => modelle::standard_oder_erstes(
                &modelle::modelle_fuer(ziel_backend, &zustand.preise).await,
            ),
        },
        None => vorgabe.modell.clone(),
    };

    // Gespraeche ohne Projekt bleiben bei none (Standard des Folgeauftrags dort).
    let zugriff =
        formular
            .zugriff
            .as_deref()
            .unwrap_or(if vorgabe.allgemein { "none" } else { "read" });
    if vorgabe.allgemein && zugriff != "none" {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "zugriff über none bei Gespräch ohne Projekt",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Eingabe ungültig: zugriff – ein Gespräch ohne Projekt (Allgemein) bleibt bei Kein Zugriff. Starte für Dateizugriff einen neuen Lauf mit Arbeitsordner.",
        ));
    }
    if !modelle::zugriff_erlaubt(ziel_backend, zugriff) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "zugriff für Backend unbekannt",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Eingabe ungültig: zugriff",
        ));
    }
    if let Some(timeout_s) = formular.timeout_s
        && !(1..=86_400).contains(&timeout_s)
    {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "timeout_s außerhalb 1..86400",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Eingabe ungültig: timeout_s",
        ));
    }

    let (effort, reasoning) = if ziel_backend == Backend::Lokal {
        let zusammen = match crate::effort::zusammenfuehren(
            formular.effort.as_deref(),
            formular.reasoning.as_deref(),
        ) {
            Ok(wert) => wert,
            Err(_) => {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "effort ungültig", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Eingabe ungültig: effort",
                ));
            }
        };
        if let Some(stufe) = zusammen {
            if crate::effort::pruefen_modell(ziel_backend, ziel_modell.as_deref(), &stufe).is_err()
            {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "effort ungültig", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Eingabe ungültig: effort",
                ));
            }
            let pruef_modell = ziel_modell.clone();
            let pruef_stufe = stufe.clone();
            let lokal_ok = tokio::task::spawn_blocking(move || {
                let ziel = lokal::aufloesen(pruef_modell.as_deref())?;
                lokal::reasoning_pruefen(&ziel.server, &pruef_stufe)
            })
            .await
            .is_ok_and(|res| res.is_ok());
            if !lokal_ok {
                let feld = if formular.reasoning.is_some() && formular.effort.is_none() {
                    "reasoning"
                } else {
                    "effort"
                };
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    &format!("{feld} ungültig"),
                    pfad,
                );
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    format!("Eingabe ungültig: {feld}"),
                ));
            }
            (None, Some(stufe))
        } else if formular.reasoning.as_deref() == Some("off") {
            let aus = if !backend_wechsel && vorgabe.reasoning.is_some() {
                Some("off".to_owned())
            } else {
                None
            };
            (None, aus)
        } else if !backend_wechsel {
            let geerbt = match vorgabe.reasoning.clone() {
                Some(stufe) => {
                    let pruef_modell = ziel_modell.clone();
                    let pruef_stufe = stufe.clone();
                    let ok = tokio::task::spawn_blocking(move || {
                        lokal::aufloesen(pruef_modell.as_deref())
                            .and_then(|ziel| lokal::reasoning_pruefen(&ziel.server, &pruef_stufe))
                    })
                    .await
                    .is_ok_and(|res| res.is_ok());
                    ok.then_some(stufe)
                }
                None => None,
            };
            (None, geerbt)
        } else {
            (None, None)
        }
    } else {
        if formular.reasoning.is_some() {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "reasoning ungültig", pfad);
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Eingabe ungültig: reasoning",
            ));
        }
        let agy_modelle = if ziel_backend == Backend::Agy {
            if let Some(liste) = agy_modelle_cache.take() {
                Some(liste)
            } else {
                Some(modelle::modelle_fuer(Backend::Agy, &zustand.preise).await)
            }
        } else {
            None
        };
        let agy_eintrag = agy_modelle.as_ref().and_then(|liste| {
            ziel_modell
                .as_deref()
                .and_then(|id| liste.iter().find(|e| e.enthaelt(id)))
        });
        let gewaehlt = if let Some(stufe) = formular.effort.as_deref() {
            if crate::effort::pruefen_modell(ziel_backend, ziel_modell.as_deref(), stufe).is_err()
                || agy_eintrag.is_some_and(|e| !e.effort_erlaubt(stufe))
            {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "effort ungültig", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Eingabe ungültig: effort",
                ));
            }
            Some(stufe.to_owned())
        } else if !backend_wechsel {
            vorgabe.effort.clone().filter(|stufe| {
                crate::effort::pruefen_modell(ziel_backend, ziel_modell.as_deref(), stufe).is_ok()
                    && agy_eintrag.is_none_or(|e| e.effort_erlaubt(stufe))
            })
        } else {
            None
        };
        agy_modelle_cache = agy_modelle;
        (gewaehlt, None)
    };
    let ziel_modell = if ziel_backend == Backend::Agy
        && let Some(liste) = agy_modelle_cache.as_deref()
    {
        modelle::agy_modell_aufloesen(liste, ziel_modell.as_deref(), effort.as_deref())
    } else {
        ziel_modell
    };

    let agent = match pruefe_agent_eingabe(ziel_backend, formular.agent.as_deref()) {
        Ok(agent) => agent,
        Err(meldung) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "agent ungültig", pfad);
            return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
        }
    };
    let service_tier = match formular.service_tier.as_deref() {
        Some(roh) => match pruefe_service_tier_eingabe(ziel_backend, Some(roh)) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "service_tier ungültig",
                    pfad,
                );
                return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
            }
        },
        None if !backend_wechsel => vorgabe
            .service_tier
            .clone()
            .filter(|tier| service_tier_erlaubt(ziel_backend, tier)),
        None => None,
    };
    let fallback_model =
        match pruefe_fallback_model_eingabe(ziel_backend, formular.fallback_model.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "fallback_model ungültig",
                    pfad,
                );
                return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
            }
        };
    let max_budget_usd =
        match pruefe_max_budget_eingabe(ziel_backend, formular.max_budget_usd.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "max_budget_usd ungültig",
                    pfad,
                );
                return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
            }
        };

    // read ist eine Schreibobergrenze: schreibende MCP-Werkzeuge des Vorlaufs gehen dort nicht.
    let werkzeuge = if zugriff == "none" {
        // Stufe none: keine Werkzeuge, auch keine MCP-Server und Skills des Vorlaufs; einzige
        // Ausnahme ist der Recherche-Modus (Gespraech ohne Projekt, eingeschaltet).
        let mut wahl = werkzeuge::WerkzeugWahl::default();
        let geerbt =
            recherche_folge_status(vorgabe.recherche_aktiv, formular.research_browser).map_err(
                |()| {
                    audit_abgewiesen(
                        zustand,
                        StatusCode::BAD_REQUEST,
                        "research_browser mitten im gespraech",
                        pfad,
                    );
                    json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Recherche im Browser lässt sich nur beim Start eines Gesprächs einschalten, nicht in einem laufenden (der Verlauf könnte Anhänge oder anderes Privates enthalten). Starte ein neues Gespräch.",
                    )
                },
            )?;
        if vorgabe.allgemein && geerbt == Some(true) {
            if let Err((status, grund, meldung)) = recherche_start_pruefen(
                true,
                ziel_backend,
                false,
                !formular.attachments.is_empty()
                    || !formular.notes.is_empty()
                    || !formular.withheld_notes.is_empty(),
            ) {
                audit_abgewiesen(zustand, status, grund, pfad);
                return Err(json_fehler(status, meldung));
            }
            wahl.recherche = true;
        }
        wahl
    } else {
        let mut wahl = vorgabe.werkzeuge.clone();
        wahl.desktop = None;
        wahl.recherche = false;
        wahl
    };
    if zugriff == "read" && !werkzeuge.mcp_schreiben.is_empty() {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "mcp_write bei read", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Der Vorlauf hatte schreibende MCP-Werkzeuge; sie gehen nur mit write oder exec (read ist eine Schreibobergrenze)",
        ));
    }

    let unterhaltung_fortsetzen = matches!(&modus, FolgeModus::Folge);
    let (resume, folgt_auf, prompt, prompt_stdin) = match modus {
        FolgeModus::Fork { eltern, vorfahren } => {
            // Verzweigung: nie die Sitzung des bestehenden Zweigs mutieren.
            let (prompt, stdin) = if mit_kontext && eltern.is_some() && !vorfahren.is_empty() {
                let daten = zustand.daten.clone();
                let modell_fuer_kontext = ziel_modell.clone();
                let kontext = tokio::task::spawn_blocking(move || {
                    let ledger = ledger_lesen(&daten)?.ok_or_else(|| "Ledger fehlt".to_owned())?;
                    baue_gespraechskontext(
                        &ledger,
                        &vorfahren,
                        ziel_backend,
                        modell_fuer_kontext.as_deref(),
                    )
                })
                .await
                .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?
                .map_err(|detail| {
                    audit_fehler(zustand, "fork", &detail, Some(pfad));
                    json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
                })?;
                (
                    format!("{kontext}\n\n{KONTEXT_ANFRAGE_MARKE}\n{}", formular.prompt),
                    true,
                )
            } else {
                (formular.prompt.clone(), false)
            };
            (None, eltern, prompt, stdin)
        }
        FolgeModus::Folge => {
            let selber_cli_pfad =
                !ziel_backend.ist_provider() && ziel_backend != Backend::Lokal && !backend_wechsel;
            let selber_provider_modell = (ziel_backend.ist_provider()
                || ziel_backend == Backend::Lokal)
                && !backend_wechsel
                && ziel_modell == vorgabe.modell;
            let braucht_resume = selber_cli_pfad || selber_provider_modell;
            let kann_resume = vorgabe.hat_sitzung
                && (!mit_kontext || vorgabe.session_id.as_deref().is_some_and(|s| !s.is_empty()));
            let nutze_resume = braucht_resume
                && !formular.compact
                && !formular.skip_context
                && !vorgabe.sitzung_beschaedigt
                && (kann_resume || !fallback_bruecke);

            let (resume, prompt, prompt_stdin) = if nutze_resume {
                if !vorgabe.hat_sitzung {
                    audit_abgewiesen(
                        zustand,
                        StatusCode::CONFLICT,
                        "Lauf nicht fortsetzbar",
                        pfad,
                    );
                    return Err(folge_konflikt("not_resumable"));
                }
                let session = if mit_kontext {
                    let Some(session) = vorgabe.session_id.as_deref().filter(|s| !s.is_empty())
                    else {
                        audit_abgewiesen(
                            zustand,
                            StatusCode::CONFLICT,
                            "Lauf hat keine Sitzung",
                            pfad,
                        );
                        return Err(folge_konflikt("not_resumable"));
                    };
                    Some(session.to_owned())
                } else {
                    vorgabe.session_id.clone()
                };
                (session, formular.prompt.clone(), false)
            } else if formular.skip_context {
                (None, formular.prompt.clone(), false)
            } else {
                let prompt = if mit_kontext {
                    let daten = zustand.daten.clone();
                    let letzter_id = vorgabe.letzter_lauf_id.clone();
                    let modell_fuer_kontext = ziel_modell.clone();
                    let kontext = tokio::task::spawn_blocking(move || {
                        let run_id = RunId::parse(&letzter_id).map_err(|e| e.to_string())?;
                        let ledger =
                            ledger_lesen(&daten)?.ok_or_else(|| "Ledger fehlt".to_owned())?;
                        let kette = vorfahren_ids(&ledger, &run_id)?;
                        baue_gespraechskontext(
                            &ledger,
                            &kette,
                            ziel_backend,
                            modell_fuer_kontext.as_deref(),
                        )
                    })
                    .await
                    .map_err(|_| {
                        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
                    })?
                    .map_err(|detail| {
                        audit_fehler(zustand, "folge", &detail, Some(pfad));
                        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
                    })?;
                    if formular.compact {
                        format!(
                            "{kontext}{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\n{}",
                            formular.prompt
                        )
                    } else {
                        format!("{kontext}\n\n{KONTEXT_ANFRAGE_MARKE}\n{}", formular.prompt)
                    }
                } else {
                    formular.prompt.clone()
                };
                (None, prompt, true)
            };
            (
                resume,
                Some(vorgabe.letzter_lauf_id.clone()),
                prompt,
                prompt_stdin,
            )
        }
    };

    let neue_wurzel_local_only = gespraech_local_only && folgt_auf.is_none();
    let plan = StartPlan {
        backend: ziel_backend,
        klasse: modelle::klasse_name(ziel_backend),
        cwd: vorgabe.cwd.clone(),
        modell: ziel_modell,
        zugriff: zugriff.to_owned(),
        timeout_s: formular.timeout_s,
        resume,
        folgt_auf,
        unterhaltung_fortsetzen,
        prompt,
        zugriff_im_audit: Some(if werkzeuge.recherche {
            "none+research".to_owned()
        } else {
            zugriff.to_owned()
        }),
        reasoning,
        effort,
        agent,
        service_tier,
        fallback_model,
        max_budget_usd,
        werkzeuge,
        prompt_stdin,
        anhaenge: Vec::new(),
        bild_kennungen: Vec::new(),
        worktree: formular.worktree.unwrap_or(vorgabe.worktree) && !vorgabe.allgemein,
        worktree_branch: None,
        local_only: neue_wurzel_local_only,
    };
    let mut naechste = FolgeVorgabe::aus_plan(&vorgabe.letzter_lauf_id, &plan);
    naechste.local_only = gespraech_local_only;
    Ok((plan, naechste))
}

/// Getrennte Nutzereingabe und Metadaten. Nur die Eingabe darf beim
/// Wiederholen, beim Export oder in einem neuen Abschnitt erneut erscheinen.
pub(crate) struct Verlaufsauftrag<'a> {
    pub(crate) eingabe: &'a str,
    pub(crate) anhaenge: Vec<String>,
    notizen: wissen::notiz_anhaenge::Verlaufsnotizen<'a>,
}

/// Entfernt die Bloecke in umgekehrter Reihenfolge zum Aufbau in start_lauf.
/// Die erste Projektmarke begrenzt auch Anweisungen mit verschachtelter Marke.
pub(crate) fn verlaufsauftrag(roh: &str) -> Verlaufsauftrag<'_> {
    let notizen = wissen::notiz_anhaenge::verlaufsnotizen(roh);
    let projekt_start = format!("\n\n{}\n", verwaltung::PROJEKT_KONTEXT_START);
    let ohne_projekt = notizen
        .prompt
        .split_once(&projekt_start)
        .map_or(notizen.prompt, |(davor, _)| davor);
    let (sauber, anhaenge) = anhaenge::trennen(ohne_projekt);
    let eingabe = if sauber.starts_with(KONTEXT_KOPF_PRAEFIX) {
        sauber
            .rsplit_once(&format!("\n{KONTEXT_ANFRAGE_MARKE}\n"))
            .map_or("", |(_, rest)| rest)
    } else {
        sauber
    };
    Verlaufsauftrag {
        eingabe,
        anhaenge,
        notizen,
    }
}

/// Entfernt Notiz-, Projekt- und Anhang-Huelle und liefert den inneren Auftragstext.
fn bereinige_auftrag_huelle(roh: &str) -> &str {
    let notizen = wissen::notiz_anhaenge::verlaufsnotizen(roh);
    let projekt_start = format!("\n\n{}\n", verwaltung::PROJEKT_KONTEXT_START);
    let ohne_projekt = notizen
        .prompt
        .split_once(&projekt_start)
        .map_or(notizen.prompt, |(davor, _)| davor);
    let (sauber, _) = anhaenge::trennen(ohne_projekt);
    sauber
}

/// Prueft, ob ein Roh-Auftrag eine Kontext-Bruecke (`KONTEXT_KOPF_PRAEFIX`) enthaelt.
fn roh_hat_kontext_kopf(roh: &str) -> bool {
    bereinige_auftrag_huelle(roh).starts_with(KONTEXT_KOPF_PRAEFIX)
}

/// Erkennt, ob ein Roh-Auftrag aus dem Ledger ein Komprimierungs-Auftrag (`/compact`) ist.
/// Prueft ausschliesslich das exakte Ende des Brueckenkopfes unmittelbar vor
/// `KONTEXT_ANFRAGE_MARKE`, sodass fruehere Zuege oder Nutzertext mit `[Komprimierung]`
/// nicht faelschlich als Checkpoint gelten.
pub(super) fn ist_compact_auftrag(roh: &str) -> bool {
    let sauber = bereinige_auftrag_huelle(roh);
    if !sauber.starts_with(KONTEXT_KOPF_PRAEFIX) {
        return false;
    }
    sauber
        .rsplit_once(&format!("\n{KONTEXT_ANFRAGE_MARKE}\n"))
        .and_then(|(kopf, _)| kopf.strip_suffix('\n'))
        .is_some_and(|kopf| kopf.ends_with(COMPACT_PROMPT_ANWEISUNG))
}

fn baue_gespraechskontext(
    ledger: &SqliteLedger,
    kette: &[String],
    ziel_backend: Backend,
    ziel_modell: Option<&str>,
) -> Result<String, String> {
    let mut zuege: Vec<String> = Vec::new();
    let ziel_extern = modelle::klasse_name(ziel_backend) == "external";
    let mut interne_antworten = false;
    let mut bisher_nur_lokal = true;
    for id in kette {
        let Ok(run_id) = RunId::parse(id) else {
            continue;
        };
        let Ok(lauf) = ledger.zustand(&run_id) else {
            continue;
        };
        if !ist_terminal_zustand(&lauf.zustand) {
            continue;
        }
        let ereignisse = ledger
            .ereignisse_gefiltert(&run_id)
            .map_err(|fehler| fehler.to_string())?;
        let roh = auftrag(&ereignisse).unwrap_or_default();
        let lauf_backend = lauf_start(&ereignisse)
            .and_then(|start| Backend::parsen(Some(externer_backend_name(&start.backend))).ok());
        let ist_online = lauf_backend.is_some_and(|backend| backend != Backend::Lokal);
        // Wurde beim Wechsel Lokal -> Online bewusst `skip_context` gewaehlt (frischer
        // Online-Abschnitt ohne Kontext-Bruecke), darf der zurueckgehaltene lokale Verlauf
        // auch bei spaeteren Kontext-Bruecken nicht nachtraeglich abfliessen.
        if ist_online {
            if bisher_nur_lokal && !zuege.is_empty() && !roh_hat_kontext_kopf(roh) {
                zuege.clear();
            }
            bisher_nur_lokal = false;
        }
        let teile = verlaufsauftrag(roh);
        let nutzer = kalnor_security::filtern(teile.eingabe.trim());
        // Auch spaetere Antworten derselben Sitzung koennen interne Notizen
        // zitieren. Erst ein bereits externer Abschnitt beginnt ohne sie.
        if ziel_extern {
            let externer_abschnitt =
                lauf_backend.is_some_and(|backend| modelle::klasse_name(backend) == "external");
            interne_antworten = teile.notizen.intern || (interne_antworten && !externer_abschnitt);
        }
        let assistent = letzter_assistent_text(&ereignisse)
            .filter(|_| !interne_antworten)
            .map(|t| kalnor_security::filtern(t.trim()))
            .unwrap_or_default();
        // Abgeschlossener Compact-Checkpoint mit gueltiger Zusammenfassung:
        // alle aelteren Runden davor verwerfen und ab hier nur die kompakte
        // Zusammenfassung plus alle spaeteren Zuege weitergeben.
        if lauf.zustand == "succeeded" && ist_compact_auftrag(roh) && !assistent.is_empty() {
            zuege.clear();
            zuege.push(format!("[Komprimierter Gesprächsstand]\n{assistent}"));
            continue;
        }
        if nutzer.is_empty() && assistent.is_empty() {
            continue;
        }
        let mut teil = String::new();
        if !nutzer.is_empty() {
            teil.push_str("Nutzer: ");
            teil.push_str(&nutzer);
        }
        if !assistent.is_empty() {
            if !teil.is_empty() {
                teil.push('\n');
            }
            teil.push_str("Assistent: ");
            teil.push_str(&assistent);
        }
        zuege.push(teil);
    }
    let modell_info = ziel_modell.map(|m| format!(" ({m})")).unwrap_or_default();
    let kopf = format!(
        "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit {}{modell_info}]",
        ziel_backend.name()
    );
    if zuege.is_empty() {
        return Ok(kopf);
    }
    let hinweis_gekuerzt = "[... ältere Züge gekürzt ...]";
    let reserve = kopf.chars().count() + hinweis_gekuerzt.chars().count() + 16;
    let budget = MAX_KONTEXT_ZEICHEN.saturating_sub(reserve);
    let mut ausgewaehlt: Vec<String> = Vec::new();
    let mut gesamt_zeichen = 0_usize;
    let mut gekuerzt = false;
    for zug in zuege.iter().rev() {
        let laenge = zug.chars().count();
        let trenner = if ausgewaehlt.is_empty() { 0 } else { 2 };
        if gesamt_zeichen + trenner + laenge <= budget {
            ausgewaehlt.push(zug.clone());
            gesamt_zeichen += trenner + laenge;
        } else if ausgewaehlt.is_empty() && budget > 0 {
            ausgewaehlt.push(kuerzen_zeichen(zug, budget));
            gekuerzt = zuege.len() > 1;
            break;
        } else {
            gekuerzt = true;
            break;
        }
    }
    ausgewaehlt.reverse();
    let mut aus = kopf;
    if gekuerzt {
        aus.push('\n');
        aus.push_str(hinweis_gekuerzt);
    }
    aus.push_str("\n\n");
    aus.push_str(&ausgewaehlt.join("\n\n"));
    Ok(aus)
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
async fn notizen_fuer_auftrag(
    zustand: &AppState,
    pfad: &str,
    prompt: String,
    notes: Vec<String>,
    withheld_notes: Vec<String>,
    backend: Backend,
    klasse: &'static str,
    bestehende_zeichen: usize,
) -> Result<(String, bool), Response> {
    if notes.is_empty() && withheld_notes.is_empty() {
        return Ok((prompt, false));
    }
    let ergebnis = tokio::task::spawn_blocking(move || {
        wissen::notiz_anhaenge::vorbereiten_notizen(
            &prompt,
            &notes,
            &withheld_notes,
            backend,
            klasse,
            bestehende_zeichen,
        )
    })
    .await;
    match ergebnis {
        Ok(Ok(vorbereitet)) => Ok((vorbereitet.prompt, true)),
        Ok(Err(fehler)) => Err(wissen::notiz_anhaenge::fehlerantwort(zustand, pfad, fehler)),
        Err(_) => Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        )),
    }
}

/// Regeln des Recherche-Modus beim Start: nur Gespraech ohne Projekt, nur eingeschaltet, nur
/// claude und codex (Gateway), keine anderen Werkzeuge und KEINE Anhaenge (ueber URLs koennten
/// private Dokumente abfliessen). Ergebnis im Fehlerfall: Status, Audit-Grund, Meldung.
fn recherche_start_pruefen(
    ohne_projekt: bool,
    backend: Backend,
    andere_werkzeuge: bool,
    anhaenge: bool,
) -> Result<(), (StatusCode, &'static str, &'static str)> {
    if !ohne_projekt {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser mit Projekt",
            "Eingabe ungültig: research_browser gibt es nur in Gesprächen ohne Projekt",
        ));
    }
    if !allgemein::recherche_erlaubt() {
        return Err((
            StatusCode::FORBIDDEN,
            "recherche ohne projekt ausgeschaltet",
            "Recherche im Browser ist für Gespräche ohne Projekt ausgeschaltet. Einschalten unter Einstellungen, Bedienung.",
        ));
    }
    if !matches!(backend, Backend::Claude | Backend::Codex) {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser backend",
            "Eingabe ungültig: Recherche im Browser gibt es nur mit claude und codex",
        ));
    }
    if andere_werkzeuge {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser mit werkzeugen",
            "Eingabe ungültig: Recherche im Browser geht nicht zusammen mit mcp oder skills",
        ));
    }
    if anhaenge {
        return Err((
            StatusCode::BAD_REQUEST,
            "research_browser mit anhaengen",
            "Anhänge und Recherche im Browser gehen nicht zusammen: über Adressen könnten Inhalte der Anhänge abfließen. Entferne die Anhänge oder schalte die Recherche aus.",
        ));
    }
    Ok(())
}

fn recherche_vorlauf_aktiv(gestartet: &kalnor_protocol::ereignis::LaufGestartet) -> bool {
    gestartet.mcp.as_deref() == Some(&[crate::recherche::SERVER.to_owned()][..])
        && gestartet.mcp_write.as_ref().is_none_or(Vec::is_empty)
}

/// Recherche im Folgeauftrag: `Ok(None)` heisst "nicht geerbt"; `Ok(Some(an))` mit Recherche, `an`
/// ist die aktuelle Einstellung. Geerbt wird sie vom Vorlauf (Zugriff none mit genau dem
/// Recherche-Server, nur so entsteht diese Kombination). Mitten im Gespraech einschalten geht nie
/// (`Err`): der bisherige Verlauf koennte private Inhalte (etwa Anhaenge) enthalten. Ist die
/// Einstellung inzwischen aus, bekommt der Folgeauftrag keinen Browser.
fn recherche_folge_status(vorher: bool, gewuenscht: Option<bool>) -> Result<Option<bool>, ()> {
    match (vorher, gewuenscht) {
        (true, None | Some(true)) => Ok(Some(allgemein::recherche_erlaubt())),
        (false, Some(true)) => Err(()),
        _ => Ok(None),
    }
}

async fn starte_lauf_kind(zustand: &AppState, plan: StartPlan, pfad: &str) -> Response {
    match starte_lauf_kind_intern(zustand, plan, pfad).await {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({"run_id": id}))).into_response(),
        Err(antwort) => antwort,
    }
}

#[allow(clippy::result_large_err)]
async fn starte_lauf_kind_intern(
    zustand: &AppState,
    plan: StartPlan,
    pfad: &str,
) -> Result<String, Response> {
    // Kettenreservierung: Laeufe mit write/exec auf einen reservierten Arbeitsordner
    // starten nicht (`kalnor run` prueft dasselbe; hier die klare Antwort).
    if matches!(plan.zugriff.as_str(), "write" | "exec")
        && let Err(fehler) = crate::kette::reservierung::pruefen_frei(&zustand.daten, &plan.cwd)
    {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, &fehler.to_string(), pfad);
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "The working directory is reserved by a chain",
                "reason": "chain_reserved",
                "code": "chain_reserved"
            })),
        )
            .into_response());
    }
    let platz = match zustand.kinder.belegen() {
        Ok(platz) => platz,
        Err(()) => {
            audit_abgewiesen(
                zustand,
                StatusCode::TOO_MANY_REQUESTS,
                "zu viele laufende Kinder",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::TOO_MANY_REQUESTS,
                MELDUNG_ZU_VIELE_KINDER,
            ));
        }
    };
    let programm = match start_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_start(
                zustand,
                &start_kontext(&plan),
                None,
                "failed",
                Some("current_exe"),
                Some(&fehler),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            ));
        }
    };

    let mut befehl = baue_befehl(&programm, &zustand.daten, &plan);
    let mut kind = match befehl.spawn() {
        Ok(kind) => kind,
        Err(fehler) => {
            audit_start(
                zustand,
                &start_kontext(&plan),
                None,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            ));
        }
    };
    if plan.prompt_stdin
        && let Some(mut stdin) = kind.stdin.take()
    {
        let text = plan.prompt.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            // Bricht das Kind früher ab, ist ein Schreibfehler erwartet; sein Ende meldet der Kindbetreuer.
            let _ = stdin.write_all(text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stderr = match kind.stderr.take() {
        Some(stderr) => stderr,
        None => {
            beende_kind(&mut kind, zustand, None).await;
            audit_start(
                zustand,
                &start_kontext(&plan),
                None,
                "failed",
                Some("stderr"),
                Some("stderr fehlt"),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            ));
        }
    };
    let (id_sender, id_empfaenger) = tokio::sync::oneshot::channel::<Result<String, ()>>();
    // Eine Frist fuer Handler und Kind-Task: Verwirft der Handler den Empfaenger vor ihr,
    // hat der Client getrennt, nicht die Frist ihn beendet.
    let frist = tokio::time::Instant::now() + START_FRIST;
    tokio::spawn(betreue_lauf_kind(
        zustand.clone(),
        start_kontext(&plan),
        platz,
        kind,
        stderr,
        id_sender,
        frist,
    ));

    match tokio::time::timeout_at(frist, id_empfaenger).await {
        Ok(Ok(Ok(id))) => {
            if plan.local_only {
                let daten = zustand.daten.clone();
                let id_lock = id.clone();
                let gesetzt = tokio::task::spawn_blocking(move || {
                    verwaltung::local_only_setzen(&daten, &id_lock)
                })
                .await;
                if !matches!(gesetzt, Ok(Ok(()))) {
                    audit_fehler(
                        zustand,
                        "local_only_set",
                        "Schloss local_only konnte nicht gespeichert werden",
                        Some(pfad),
                    );
                    return Err(json_fehler(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Gespräch konnte nicht als „Nur lokal“ gesperrt werden",
                    ));
                }
                audit_lokal(zustand, "conversation_local_lock", "ok", &id, None);
            }
            zustand
                .warteschlange
                .vorgabe_setzen(&id, FolgeVorgabe::aus_plan(&id, &plan));
            anhaenge::verbrauchen(&zustand.daten, &plan.anhaenge);
            Ok(id)
        }
        Ok(Ok(Err(()))) => Err(folge_konflikt("not_resumable")),
        Ok(Err(_)) | Err(_) => Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_START_FEHLGESCHLAGEN,
        )),
    }
}

fn start_kontext(plan: &StartPlan) -> StartKontext {
    StartKontext {
        backend: plan.backend.name().to_owned(),
        klasse: plan.klasse.to_owned(),
        cwd: plan.cwd.clone(),
        zugriff: plan.zugriff_im_audit.clone(),
        vorgaenger: plan.folgt_auf.clone(),
    }
}

fn baue_befehl(programm: &Path, daten: &Path, plan: &StartPlan) -> tokio::process::Command {
    let mut befehl = tokio::process::Command::new(programm);
    befehl
        .arg("run")
        .arg("--cwd")
        .arg(&plan.cwd)
        .arg("--backend")
        .arg(plan.backend.name())
        .arg("--class")
        .arg(plan.klasse);
    if let Some(session) = &plan.resume {
        befehl.arg("--resume").arg(session);
    }
    if let Some(vorgaenger) = &plan.folgt_auf {
        befehl.arg("--follows").arg(vorgaenger);
        if plan.unterhaltung_fortsetzen {
            befehl.arg("--continue-conversation");
        }
    }
    if let Some(modell) = &plan.modell {
        befehl.arg("--model").arg(modell);
    }
    // Alle Backends kennen dieselben Stufen; `run` setzt sie je Backend um.
    befehl.arg("--access").arg(&plan.zugriff);
    if let Some(stufe) = &plan.reasoning {
        befehl.arg("--reasoning").arg(stufe);
    }
    if let Some(stufe) = &plan.effort {
        befehl.arg("--effort").arg(stufe);
    }
    if let Some(agent) = &plan.agent {
        befehl.arg("--agent").arg(agent);
    }
    if let Some(tier) = &plan.service_tier {
        befehl.arg("--service-tier").arg(tier);
    }
    if let Some(fallback) = &plan.fallback_model {
        befehl.arg("--fallback-model").arg(fallback);
    }
    if let Some(budget) = &plan.max_budget_usd {
        befehl.arg("--max-budget-usd").arg(budget);
    }
    if plan.worktree {
        befehl.arg("--worktree");
        if let Some(branch) = &plan.worktree_branch {
            befehl.arg("--worktree-branch").arg(branch);
        }
    }
    plan.werkzeuge.argumente(&mut befehl);
    if let Some(timeout_s) = plan.timeout_s {
        befehl.arg("--timeout").arg(timeout_s.to_string());
    }
    for bild_id in &plan.bild_kennungen {
        befehl.arg("--image-attachment").arg(bild_id);
    }
    if plan.prompt_stdin {
        // Anhaenge: der Prompt ist gross und privat; er steht weder in der Argumentliste
        // noch in der Prozessliste.
        befehl.arg("--prompt-stdin");
    } else {
        befehl.arg("--").arg(&plan.prompt);
    }
    befehl.env("KALNOR_DATA", daten);
    befehl
        .stdin(if plan.prompt_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    befehl
}

/// Bereinigt das Linux-Kernel-Suffix ` (deleted)` aus `/proc/self/exe`, wenn der laufende
/// Webserver-Prozess waehrend eines atomaren Binary-Updates (`mv kalnor.new kalnor`) noch
/// aktiv ist und das neue Binary am selben Pfad liegt.
fn bereinige_geloeschten_exe_pfad(pfad: PathBuf) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        const SUFFIX: &[u8] = b" (deleted)";
        let bytes = pfad.as_os_str().as_bytes();
        if let Some(ohne) = bytes.strip_suffix(SUFFIX) {
            let kandidat = PathBuf::from(std::ffi::OsString::from_vec(ohne.to_vec()));
            if kandidat.is_file() {
                return kandidat;
            }
        }
    }
    pfad
}

pub(super) fn aktuelles_programm() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map(bereinige_geloeschten_exe_pfad)
        .map_err(|fehler| fehler.to_string())
}

fn start_programm() -> Result<PathBuf, String> {
    if let Some(pfad) =
        std::env::var_os("KALNOR_WEB_TEST_START_BIN").filter(|wert| !wert.is_empty())
    {
        return Ok(PathBuf::from(pfad));
    }
    aktuelles_programm()
}

fn enthaelt_nul(wert: &str) -> bool {
    wert.contains('\0')
}

fn pruefe_agent_eingabe(
    backend: Backend,
    agent: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = agent else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Agy {
        return Err("Eingabe ungültig: agent gilt nur für agy");
    }
    if getrimmt.starts_with('-')
        || getrimmt.len() > 64
        || !getrimmt
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Eingabe ungültig: agent");
    }
    Ok(Some(getrimmt.to_owned()))
}

fn service_tier_erlaubt(backend: Backend, tier: &str) -> bool {
    matches!(
        (backend, tier),
        (Backend::Codex, "fast" | "flex") | (Backend::Claude, "fast")
    )
}

fn pruefe_service_tier_eingabe(
    backend: Backend,
    tier: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = tier else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if !matches!(getrimmt, "fast" | "flex") {
        return Err("Eingabe ungültig: service_tier");
    }
    if !service_tier_erlaubt(backend, getrimmt) {
        return Err("Eingabe ungültig: service_tier für dieses Backend nicht unterstützt");
    }
    Ok(Some(getrimmt.to_owned()))
}

fn pruefe_fallback_model_eingabe(
    backend: Backend,
    modell: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = modell else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Claude {
        return Err("Eingabe ungültig: fallback_model gilt nur für claude");
    }
    if getrimmt.starts_with('-') || getrimmt.len() > 128 {
        return Err("Eingabe ungültig: fallback_model");
    }
    Ok(Some(getrimmt.to_owned()))
}

fn pruefe_max_budget_eingabe(
    backend: Backend,
    budget: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let Some(roh) = budget else {
        return Ok(None);
    };
    let getrimmt = roh.trim();
    if getrimmt.is_empty() {
        return Ok(None);
    }
    if backend != Backend::Claude {
        return Err("Eingabe ungültig: max_budget_usd gilt nur für claude");
    }
    kalnor_runner::claude_pruefe_budget("max_budget_usd", getrimmt)
        .map_err(|_| "Eingabe ungültig: max_budget_usd")?;
    Ok(Some(getrimmt.to_owned()))
}

/// Zugriffsstufe, die im Start-Audit namentlich erscheint. `lesen` ist die
/// unausgesprochene Standardstufe und bleibt weg; `schreiben` und
/// `ausfuehren` werden protokolliert.
fn zugriff_fuer_audit(zugriff: &str) -> Option<String> {
    (zugriff == "write" || zugriff == "exec").then(|| zugriff.to_owned())
}

/// Besitzt ein gestartetes Kind bis zum Ende, haelt dessen Platz im Laufzaehler
/// und sammelt es ein. Der Startpfad wartet nur ueber den `id_sender`.
#[allow(clippy::too_many_arguments)]
fn betreue_lauf_kind(
    zustand: AppState,
    kontext: StartKontext,
    platz: KinderPlatz,
    mut kind: tokio::process::Child,
    stderr: tokio::process::ChildStderr,
    mut id_sender: tokio::sync::oneshot::Sender<Result<String, ()>>,
    frist: tokio::time::Instant,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let mut stderr = BufReader::new(stderr);
        let mut erste_zeile = String::new();
        // Trennt der Client waehrend des Starts, verwirft der HTTP-Server den Handler und mit
        // ihm den Empfaenger der Lauf-ID. Der Lauf laeuft weiter; das Audit haelt den Abbruch
        // fest, sobald er geschieht, nicht erst mit der Lauf-ID. Nach der gemeinsamen Frist
        // verwirft auch der Handler selbst den Empfaenger; das ist kein Client-Abbruch.
        let client_getrennt = || tokio::time::Instant::now() < frist;
        let mut client_weg = false;
        let erste = async {
            let lesen = stderr.read_line(&mut erste_zeile);
            tokio::pin!(lesen);
            tokio::select! {
                gelesen = &mut lesen => gelesen,
                () = id_sender.closed() => {
                    if client_getrennt() {
                        client_weg = true;
                        audit_client_getrennt(&zustand, &kontext, None);
                    }
                    lesen.await
                }
            }
        };
        match tokio::time::timeout_at(frist, erste).await {
            Err(_) => {
                audit_start(
                    &zustand,
                    &kontext,
                    None,
                    "failed",
                    Some("run_id_timeout"),
                    Some("keine Lauf-ID-Zeile innerhalb von 15 s"),
                );
                beende_kind(&mut kind, &zustand, None).await;
                return;
            }
            Ok(Err(fehler)) => {
                audit_start(
                    &zustand,
                    &kontext,
                    None,
                    "failed",
                    Some("stderr_lesen"),
                    Some(&fehler.to_string()),
                );
                beende_kind(&mut kind, &zustand, None).await;
                return;
            }
            Ok(Ok(0)) => {
                if kontext.vorgaenger.is_some()
                    && matches!(tokio::time::timeout(START_FRIST, kind.wait()).await, Ok(Ok(status)) if status.code() == Some(2))
                {
                    audit_start(
                        &zustand,
                        &kontext,
                        None,
                        "failed",
                        Some("not_resumable"),
                        Some("Kind beendet mit Exit 2 vor Lauf-ID"),
                    );
                    let _ = id_sender.send(Err(()));
                    return;
                }
                audit_start(
                    &zustand,
                    &kontext,
                    None,
                    "failed",
                    Some("kind_beendet"),
                    Some("Kind beendet ohne Lauf-ID"),
                );
                beende_kind(&mut kind, &zustand, None).await;
                return;
            }
            Ok(Ok(_)) => {}
        }

        let zeile = erste_zeile.trim();
        match zeile.strip_prefix("run: ").map(str::trim) {
            Some(id) if RunId::parse(id).is_ok() => {
                if id_sender.send(Ok(id.to_owned())).is_err() && !client_weg && client_getrennt() {
                    audit_client_getrennt(&zustand, &kontext, Some(id));
                }
                audit_start(&zustand, &kontext, Some(id), "gestartet", None, None);
                let waechter = benachrichtigung::starte_wartezustand_waechter(
                    zustand.daten.clone(),
                    id.to_owned(),
                    "waiting_input",
                    benachrichtigung::EreignisArt::FreigabeBenoetigt,
                );
                let mut senke = tokio::io::sink();
                let _ = tokio::io::copy(&mut stderr, &mut senke).await;
                let exit_status = kind.wait().await;
                if let Some(handle) = waechter {
                    handle.abort();
                }
                // Erst den Platz freigeben, dann protokollieren: Wer die Zeile liest, findet
                // den Platz frei.
                drop(platz);
                zustand.warteschlange.vorgabe_nehmen(id);
                audit_kind_eingesammelt(&zustand, id);
                benachrichtigung::melde_laufende(zustand.daten.clone(), id.to_owned(), false).await;
                warteschlange_nach_laufende(
                    &zustand,
                    id,
                    exit_status.as_ref().is_ok_and(|s| s.success()),
                )
                .await;
            }
            _ => {
                // Drain stderr while waiting, so a diagnostic cannot block the child.
                let mut senke = tokio::io::sink();
                let ausgang = tokio::time::timeout(START_FRIST, async {
                    let _ = tokio::io::copy(&mut stderr, &mut senke).await;
                    kind.wait().await
                })
                .await;
                if kontext.vorgaenger.is_some()
                    && matches!(ausgang, Ok(Ok(status)) if status.code() == Some(2))
                {
                    audit_start(
                        &zustand,
                        &kontext,
                        None,
                        "failed",
                        Some("not_resumable"),
                        Some("Kind beendet mit Exit 2 vor Lauf-ID"),
                    );
                    let _ = id_sender.send(Err(()));
                    return;
                }
                let detail = format!("unerwartete Ausgabe, {} Zeichen", zeile.chars().count());
                audit_start(
                    &zustand,
                    &kontext,
                    None,
                    "failed",
                    Some("unerwartete_erste_stderr_zeile"),
                    Some(&detail),
                );
                beende_kind(&mut kind, &zustand, None).await;
            }
        }
    })
}

/// Beendet ein Kind: zuerst SIGTERM, dann Wartefrist, erst danach SIGKILL.
async fn beende_kind(kind: &mut tokio::process::Child, zustand: &AppState, lauf_id: Option<&str>) {
    sende_sigterm(kind);
    match tokio::time::timeout(BEENDEN_WARTEFRIST, kind.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = kind.kill().await;
            let _ = kind.wait().await;
        }
    }
    if let Some(lauf_id) = lauf_id {
        kalnor_recover(zustand, lauf_id).await;
    }
}

fn sende_sigterm(kind: &tokio::process::Child) {
    let Some(pid) = kind.id() else {
        return;
    };
    let Some(pid) = Pid::from_raw(pid as i32) else {
        return;
    };
    let _ = kill_process(pid, Signal::TERM);
}

async fn kalnor_recover(zustand: &AppState, lauf_id: &str) {
    let Ok(programm) = aktuelles_programm() else {
        return;
    };
    let _ = tokio::process::Command::new(programm)
        .arg("recover")
        .arg("--run")
        .arg(lauf_id)
        .env("KALNOR_DATA", &zustand.daten)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[allow(clippy::result_large_err)]
async fn lauf_beenden_per_kill(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
) -> Result<(), Response> {
    let programm = match aktuelles_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_abbrechen(zustand, id, "failed", Some("current_exe"), Some(&fehler));
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            ));
        }
    };
    let ausgang = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new(programm)
            .arg("kill")
            .arg(run_id.as_str())
            .env("KALNOR_DATA", &zustand.daten)
            .stdin(Stdio::null())
            .output(),
    )
    .await;
    match ausgang {
        Err(_) => {
            audit_abbrechen(
                zustand,
                id,
                "failed",
                Some("zeitueberschreitung"),
                Some("kill lief in eine Zeitüberschreitung"),
            );
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            ))
        }
        Ok(Err(fehler)) => {
            audit_abbrechen(
                zustand,
                id,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            ))
        }
        Ok(Ok(ausgabe)) if ausgabe.status.success() => {
            audit_abbrechen(zustand, id, "abgebrochen", None, None);
            Ok(())
        }
        Ok(Ok(ausgabe)) => {
            let meldung = String::from_utf8_lossy(&ausgabe.stderr).trim().to_owned();
            let meldung = if meldung.is_empty() {
                String::from_utf8_lossy(&ausgabe.stdout).trim().to_owned()
            } else {
                meldung
            };
            let meldung = kuerzen_zeichen(&meldung, MAX_KILL_AUSGABE);
            audit_abbrechen(zustand, id, "failed", None, Some(&meldung));
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            ))
        }
    }
}

async fn abbrechen(State(zustand): State<AppState>, AxumPfad(id): AxumPfad<String>) -> Response {
    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            let pfad = format!("/api/runs/{id}/cancel");
            audit_abgewiesen(
                &zustand,
                StatusCode::BAD_REQUEST,
                "ungültige Lauf-ID",
                &pfad,
            );
            return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: id");
        }
    };
    if let Err(antwort) = lauf_beenden_per_kill(&zustand, &run_id, &id).await {
        return antwort;
    }
    let daten = zustand.daten.clone();
    let rid = run_id.clone();
    let chain_id = tokio::task::spawn_blocking(move || {
        ledger_lesen(&daten)
            .ok()
            .flatten()
            .and_then(|ledger| vorfahren_ids(&ledger, &rid).ok())
            .and_then(|k| k.into_iter().next())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| id.clone());
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    warteschlange_stoppen(&zustand, &chain_id, &id).await;
    Json(json!({"run_id": id})).into_response()
}

async fn warteschlange_stoppen(zustand: &AppState, chain_id: &str, ziel: &str) {
    let mut karte = zustand.warteschlange.innere.lock().await;
    if let Some(q) = karte.get_mut(chain_id)
        && q.ziel() == Some(ziel)
    {
        q.eintraege.clear();
        q.hinweis = Some(MELDUNG_QUEUE_GESTOPPT.to_owned());
    }
}

/// Bei einem CLI-Lauf gibt es im Web-Prozess keinen Kindbetreuer. Solange
/// Folgeaufträge daran hängen, löst sein Abschluss im Ledger dieselbe Queue aus.
async fn warteschlange_extern_beobachten(zustand: AppState, chain_id: String, id: String) {
    let Ok(run_id) = RunId::parse(&id) else {
        return;
    };
    loop {
        if zustand
            .warteschlange
            .innere
            .lock()
            .await
            .get(&chain_id)
            .and_then(KettenQueueZustand::ziel)
            != Some(id.as_str())
        {
            return;
        }
        let daten = zustand.daten.clone();
        let run_id = run_id.clone();
        let abgeschlossen = tokio::task::spawn_blocking(move || {
            let ledger = ledger_lesen(&daten).ok()??;
            let zustand = ledger.zustand(&run_id).ok()?.zustand;
            ist_terminal_zustand(&zustand).then_some(zustand == "succeeded")
        })
        .await
        .ok()
        .flatten();
        if let Some(erfolg) = abgeschlossen {
            warteschlange_nach_laufende(&zustand, &id, erfolg).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn warteschlange_nach_laufende(zustand: &AppState, id: &str, exit_ok: bool) {
    let Ok(run_id) = RunId::parse(id) else {
        return;
    };
    let daten = zustand.daten.clone();
    let rid = run_id.clone();
    let lauf_info = tokio::task::spawn_blocking(move || {
        let ledger = ledger_lesen(&daten).ok()??;
        let lauf = ledger.zustand(&rid).ok()?;
        let chain_id = vorfahren_ids(&ledger, &rid)
            .ok()
            .and_then(|k| k.into_iter().next())
            .unwrap_or_else(|| rid.as_str().to_owned());
        Some((chain_id, lauf.zustand))
    })
    .await
    .ok()
    .flatten();
    let Some((chain_id, lauf_zustand)) = lauf_info else {
        warteschlange_stoppen(zustand, id, id).await;
        return;
    };
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    if zustand.warteschlange.unterbrochen_verbrauchen(id) {
        return;
    }
    let regulaer_ok = exit_ok && lauf_zustand == "succeeded";
    if !regulaer_ok {
        warteschlange_stoppen(zustand, &chain_id, id).await;
        return;
    }
    let eintrag = {
        let mut karte = zustand.warteschlange.innere.lock().await;
        karte
            .get_mut(&chain_id)
            .filter(|q| q.ziel() == Some(id))
            .and_then(|q| q.eintraege.pop_front())
    };
    let Some(eintrag) = eintrag else {
        return;
    };
    const QUEUE_PFAD: &str = "/api/runs/follow-up/queued";
    let plan = match folge_vorbereiten(zustand, &run_id, id, &eintrag.formular, QUEUE_PFAD).await {
        Ok(plan) => plan,
        Err(_) => {
            let mut karte = zustand.warteschlange.innere.lock().await;
            let q = karte.entry(chain_id).or_default();
            q.eintraege.clear();
            q.hinweis = Some(
                "Warteschlange gestoppt, da der nächste Auftrag nicht vorbereitet werden konnte."
                    .to_owned(),
            );
            return;
        }
    };
    if let Ok(neue_id) = starte_lauf_kind_intern(zustand, plan, QUEUE_PFAD).await {
        zustand
            .warteschlange
            .ziel_weitersetzen(&chain_id, &neue_id, None)
            .await;
    } else {
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.entry(chain_id).or_default();
        q.eintraege.clear();
        q.hinweis = Some(
            "Warteschlange gestoppt, da der nächste Auftrag nicht gestartet werden konnte."
                .to_owned(),
        );
    }
}

async fn fehler_404() -> Response {
    json_fehler(StatusCode::NOT_FOUND, "Route unbekannt")
}

// ---------- Helfer ----------

fn ledger_lesen(daten: &Path) -> Result<Option<SqliteLedger>, String> {
    match SqliteLedger::oeffnen_nur_lesen(daten.join("ledger.sqlite")) {
        Ok(ledger) => Ok(Some(ledger)),
        Err(LedgerFehler::Fehlt { .. }) => Ok(None),
        Err(fehler) => Err(fehler.to_string()),
    }
}

fn lauf_start(ereignisse: &[Ereignis]) -> Option<&kalnor_protocol::ereignis::LaufGestartet> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::RunStarted(gestartet) => Some(gestartet),
            _ => None,
        })
}

fn externer_backend_name(name: &str) -> &str {
    Backend::name_normalisiert(name)
}

fn lauf_meta(ereignisse: &[Ereignis]) -> (String, Wert<String>, Wert<String>) {
    match lauf_start(ereignisse) {
        Some(gestartet) => (
            externer_backend_name(&gestartet.backend).to_owned(),
            gestartet.model.clone(),
            gestartet.cwd.clone(),
        ),
        None => ("unknown".to_owned(), Wert::Unbekannt, Wert::Unbekannt),
    }
}

/// `run_finished.failure` des Laufs mit deutscher Meldung (`message`); `null` ohne Fehlerursache.
fn fehler_json(ereignisse: &[Ereignis]) -> Value {
    let Some(ursache) = crate::befehle::letzte_fehlerursache(ereignisse) else {
        return Value::Null;
    };
    let mut wert = serde_json::to_value(&ursache).unwrap_or(Value::Null);
    wert["message"] = json!(crate::fehlermeldung::meldung_jetzt(&ursache));
    wert
}

fn dauer_ms(ereignisse: &[Ereignis], zustand: &str) -> Option<i64> {
    if !ist_terminal_zustand(zustand) {
        return None;
    }
    let von = konfig::parse_ts(&ereignisse.first()?.ts).ok()?;
    // Die Dauer endet mit `run_finished`. Spaeter angehaengte Ereignisse
    // (Uebernehmen, Verwerfen, Aufloesen) verlaengern sie nicht.
    let ende = ereignisse
        .iter()
        .rev()
        .find(|ereignis| matches!(ereignis.payload, Payload::RunFinished(_)))
        .or_else(|| ereignisse.last())?;
    let bis = konfig::parse_ts(&ende.ts).ok()?;
    i64::try_from((bis - von).whole_milliseconds()).ok()
}

fn vorgaenger_id(ereignisse: &[Ereignis]) -> Option<String> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => aufgabe.parent_run_id.clone(),
            _ => None,
        })
}

/// Ist der Lauf `id` eine Kette (Backend `chain`)?
fn ist_ketten_lauf(ledger: &SqliteLedger, id: &str) -> bool {
    RunId::parse(id)
        .ok()
        .and_then(|run| ledger.ereignisse(&run).ok())
        .is_some_and(|e| crate::kette::anzeige::ist_kette(&e))
}

/// Die Kette, zu der ein Schrittlauf gehoert (`parent_run_id` ist eine Kette), sonst `None`.
fn ketten_eltern(ledger: &SqliteLedger, ereignisse: &[Ereignis]) -> Option<String> {
    vorgaenger_id(ereignisse).filter(|eltern| ist_ketten_lauf(ledger, eltern))
}

/// Vorlauf einer Unterhaltung (`--follows`). Schrittlaeufe einer Kette sind keine
/// Folgeauftraege: ihr `parent_run_id` ist die Kette (siehe `ketten_eltern`).
fn folge_vorgaenger(ledger: &SqliteLedger, ereignisse: &[Ereignis]) -> Option<String> {
    vorgaenger_id(ereignisse).filter(|eltern| !ist_ketten_lauf(ledger, eltern))
}

fn auftrags_zugriff(ereignisse: &[Ereignis]) -> Value {
    let Some(access) = ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => aufgabe.access,
            _ => None,
        })
    else {
        return Value::Null;
    };
    match access {
        ZugriffArt::Kein => json!("none"),
        ZugriffArt::Lesen => json!("read"),
        ZugriffArt::Schreiben => json!("write"),
        ZugriffArt::Ausfuehren => json!("exec"),
    }
}

/// Liefert die Ereignisse des juengsten Laufs in `kette` (bis einschliesslich `aktueller_id`),
/// der ein `run_started` besitzt. Hat der aktuelle Lauf selbst `run_started`, werden dessen
/// Ereignisse direkt geliehen (kein Zusatz-Query).
fn kette_start_ereignisse<'a>(
    ledger: &SqliteLedger,
    kette: &[String],
    aktueller_id: &str,
    aktuelle_ereignisse: &'a [Ereignis],
) -> std::borrow::Cow<'a, [Ereignis]> {
    if lauf_start(aktuelle_ereignisse).is_some() {
        return std::borrow::Cow::Borrowed(aktuelle_ereignisse);
    }
    let ende = kette
        .iter()
        .position(|id| id == aktueller_id)
        .unwrap_or(kette.len());
    for id in kette[..ende].iter().rev() {
        let Ok(rid) = RunId::parse(id) else {
            continue;
        };
        if let Ok(ereignisse) = ledger.ereignisse(&rid)
            && lauf_start(&ereignisse).is_some()
        {
            return std::borrow::Cow::Owned(ereignisse);
        }
    }
    std::borrow::Cow::Borrowed(aktuelle_ereignisse)
}

fn lauf_fortsetzbar(daten: &Path, ereignisse: &[Ereignis], zustand: &str) -> bool {
    ist_terminal_zustand(zustand)
        && lauf_start(ereignisse).is_some_and(|gestartet| {
            gestartet.session_id.bekannt().is_some_and(|session| {
                !session.is_empty()
                    && (!Backend::parsen(Some(Backend::name_normalisiert(&gestartet.backend)))
                        .is_ok_and(Backend::ist_provider)
                        || (kalnor_workcopy::session_id_gueltig(session)
                            && daten
                                .join("sessions")
                                .join(format!("{session}.json"))
                                .is_file()))
            })
        })
}

fn folge_konflikt(grund: &str) -> Response {
    folge_konflikt_mit_text(grund, "Lauf nicht fortsetzbar")
}

fn folge_konflikt_mit_text(grund: &str, text: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": text, "reason": grund, "code": grund})),
    )
        .into_response()
}

fn token_gesamt(tokens: &TokenSummen) -> Value {
    let mut bekannt = 0_u64;
    let mut unbekannt = 0_u64;
    for feld in [
        &tokens.input_uncached,
        &tokens.cache_read,
        &tokens.cache_write,
        &tokens.output,
        &tokens.reasoning,
    ] {
        bekannt = bekannt.saturating_add(feld.bekannt);
        unbekannt = unbekannt.saturating_add(feld.unbekannt);
    }
    json!({"known": bekannt, "unknown": unbekannt})
}

fn token_kennzahlen(ereignisse: &[Ereignis], tokens: &TokenSummen) -> Result<Value, String> {
    let dauer_ms_summe: u64 = ereignisse
        .iter()
        .filter_map(|ereignis| match &ereignis.payload {
            Payload::Usage(nutzung) => nutzung
                .duration_ms
                .as_ref()
                .and_then(|wert| wert.bekannt())
                .copied(),
            _ => None,
        })
        .sum();
    let anfragen = ereignisse
        .iter()
        .filter(|ereignis| matches!(ereignis.payload, Payload::Usage(_)))
        .count() as u64;
    let ausgabe_pro_s = if dauer_ms_summe > 0 {
        Some(tokens.output.bekannt as f64 * 1000.0 / dauer_ms_summe as f64)
    } else {
        None
    };
    crate::befehle::bericht_json(&json!({
        "input": tokens.input_uncached,
        "cache_read": tokens.cache_read,
        "cache_write": tokens.cache_write,
        "output": tokens.output,
        "reasoning": tokens.reasoning,
        "output_per_s": ausgabe_pro_s,
        "requests": anfragen,
    }))
    .map_err(|fehler| fehler.to_string())
}

struct BeziehungsDaten {
    ist_kette: HashSet<String>,
    /// `run_id` -> `(parent_run_id, ts, title_preview)`
    kinder_roh: HashMap<String, (String, String, String)>,
}

fn beziehungs_daten(ledger: &SqliteLedger) -> Result<BeziehungsDaten, String> {
    let ereignisse = ledger
        .beziehungs_ereignisse()
        .map_err(|fehler| fehler.to_string())?;
    let mut ist_kette = HashSet::new();
    let mut kinder_roh: HashMap<String, (String, String, String)> = HashMap::new();
    let mut frueheste_ts: HashMap<String, String> = HashMap::new();
    for e in &ereignisse {
        let rid = e.run_id.as_str();
        frueheste_ts
            .entry(rid.to_owned())
            .or_insert_with(|| e.ts.clone());
        match &e.payload {
            Payload::RunStarted(g) if g.backend == "chain" => {
                ist_kette.insert(rid.to_owned());
            }
            Payload::TaskSubmitted(aufgabe) => {
                if let Some(eltern) = &aufgabe.parent_run_id {
                    let ts = frueheste_ts
                        .get(rid)
                        .cloned()
                        .unwrap_or_else(|| e.ts.clone());
                    let vorschau = auftrags_titel_aus_prompt(&aufgabe.prompt)
                        .map(|t| kalnor_security::filtern(&t))
                        .unwrap_or_default();
                    kinder_roh
                        .entry(rid.to_owned())
                        .or_insert_with(|| (eltern.clone(), ts, vorschau));
                }
            }
            _ => {}
        }
    }
    Ok(BeziehungsDaten {
        ist_kette,
        kinder_roh,
    })
}

/// Vorfahrenkette von der Wurzel bis einschliesslich `run_id` (`[wurzel, ..., run_id]`).
pub(super) fn vorfahren_ids(ledger: &SqliteLedger, run_id: &RunId) -> Result<Vec<String>, String> {
    let mut ids = vec![run_id.as_str().to_owned()];
    let mut aktuell = run_id.clone();
    loop {
        let ereignisse = ledger
            .ereignisse(&aktuell)
            .map_err(|fehler| fehler.to_string())?;
        let Some(vorgaenger) = folge_vorgaenger(ledger, &ereignisse) else {
            break;
        };
        let Ok(vorgaenger_id) = RunId::parse(&vorgaenger) else {
            break;
        };
        if ids.iter().any(|id| id == &vorgaenger) {
            break;
        }
        if ledger.zustand(&vorgaenger_id).is_err() {
            break;
        }
        ids.push(vorgaenger);
        aktuell = vorgaenger_id;
    }
    ids.reverse();
    Ok(ids)
}

/// Der adressierte Lauf bestimmt den Zweig. Nur unterhalb dieses Laufs
/// waehlt die Aufloesung jeweils das juengste direkte Kind.
pub(super) fn kette_ids(ledger: &SqliteLedger, run_id: &RunId) -> Result<Vec<String>, String> {
    let mut ids = vorfahren_ids(ledger, run_id)?;
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| fehler.to_string())?;
    let daten = beziehungs_daten(ledger)?;
    let mut kinder = Vec::new();
    for lauf in zustaende {
        let rid = lauf.run_id.as_str();
        if let Some((eltern, ts, _)) = daten.kinder_roh.get(rid)
            && !daten.ist_kette.contains(eltern)
        {
            kinder.push((eltern.clone(), ts.clone(), rid.to_owned()));
        }
    }
    while let Some((_, _, kind)) = kinder
        .iter()
        .filter(|(eltern, _, kind)| ids.last() == Some(eltern) && !ids.contains(kind))
        .max_by_key(|(_, ts, kind)| (ts, kind))
    {
        ids.push(kind.clone());
    }
    Ok(ids)
}

/// Loest den Gespraechspfad (optional gezielt ueber `branch`) sowie alle Verzweigungspunkte
/// (`branches`, Geschwister mit >= 2 Kindern am selben `parent_run_id`) auf.
fn kette_und_zweige(
    ledger: &SqliteLedger,
    run_id: &RunId,
    branch: Option<&RunId>,
) -> Result<(Vec<String>, Vec<ZweigEintrag>), DetailFehler> {
    let vorfahren_basis = vorfahren_ids(ledger, run_id).map_err(DetailFehler::Intern)?;
    let wurzel = vorfahren_basis
        .first()
        .cloned()
        .ok_or_else(|| DetailFehler::Intern("Unterhaltung leer".to_owned()))?;

    let vorfahren_zweig = if let Some(branch_id) = branch {
        if ledger.zustand(branch_id).is_err() {
            return Err(DetailFehler::Ungueltig("Eingabe ungültig: branch"));
        }
        let pfad = vorfahren_ids(ledger, branch_id).map_err(DetailFehler::Intern)?;
        if pfad.first() != Some(&wurzel) {
            return Err(DetailFehler::Ungueltig(
                "Zweig gehört nicht zu diesem Gespräch",
            ));
        }
        Some(pfad)
    } else {
        None
    };

    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?;
    let daten = beziehungs_daten(ledger).map_err(DetailFehler::Intern)?;
    let mut kinder_nach_eltern: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    for lauf in zustaende {
        let rid = lauf.run_id.as_str();
        if let Some((eltern, ts, vorschau)) = daten.kinder_roh.get(rid)
            && !daten.ist_kette.contains(eltern)
        {
            kinder_nach_eltern.entry(eltern.clone()).or_default().push((
                ts.clone(),
                rid.to_owned(),
                vorschau.clone(),
            ));
        }
    }
    for liste in kinder_nach_eltern.values_mut() {
        liste.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    }

    let mut ids = vorfahren_zweig.unwrap_or(vorfahren_basis);
    while let Some((_, kind, _)) = ids
        .last()
        .and_then(|aktuell| kinder_nach_eltern.get(aktuell))
        .and_then(|liste| liste.iter().rev().find(|(_, kind, _)| !ids.contains(kind)))
    {
        ids.push(kind.clone());
    }

    let mut branches = Vec::new();
    let mut besucht = std::collections::HashSet::new();
    let mut stapel = std::collections::VecDeque::new();
    besucht.insert(wurzel.clone());
    stapel.push_back(wurzel);
    while let Some(eltern) = stapel.pop_front() {
        let Some(kinder) = kinder_nach_eltern.get(&eltern) else {
            continue;
        };
        if kinder.len() >= 2 {
            let total = kinder.len();
            for (i, (ts, child_id, vorschau)) in kinder.iter().enumerate() {
                branches.push(ZweigEintrag {
                    parent_run_id: eltern.clone(),
                    run_id: child_id.clone(),
                    index: i + 1,
                    total,
                    created_at: ts.clone(),
                    title_preview: vorschau.clone(),
                });
            }
        }
        for (_, child_id, _) in kinder {
            if besucht.insert(child_id.clone()) {
                stapel.push_back(child_id.clone());
            }
        }
    }

    Ok((ids, branches))
}

fn auftrag(ereignisse: &[Ereignis]) -> Option<&str> {
    ereignisse
        .iter()
        .find_map(|ereignis| match &ereignis.payload {
            Payload::TaskSubmitted(aufgabe) => Some(aufgabe.prompt.as_str()),
            _ => None,
        })
}

/// Erzeugt die gekürzte Vorschau aus dem eigentlichen Auftrag für Desktop und CLI.
pub(crate) fn auftrags_titel_aus_prompt(roh: &str) -> Option<String> {
    verlaufsauftrag(roh)
        .eingabe
        .lines()
        .find(|zeile| !zeile.trim().is_empty())
        .map(|zeile| kuerzen_zeichen(zeile, 120))
}

fn auftrags_titel(ereignisse: &[Ereignis]) -> Option<String> {
    auftrags_titel_aus_prompt(auftrag(ereignisse)?)
}

fn zeitraum_json(bericht: &ZeitraumBericht, gemeldet: &FeldSumme) -> Result<Value, String> {
    crate::befehle::bericht_json(&json!({
        "run_count": bericht.anzahl_laeufe,
        "request_count": bericht.anzahl_requests,
        "duplicates_discarded": bericht.verworfen_duplikate,
        "tokens": bericht.tokens,
        "cost": bericht.kosten,
        "reported_run_cost": gemeldet,
    }))
    .map_err(|fehler| fehler.to_string())
}

fn kuerzen_zeichen(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut gekuerzt: String = text.chars().take(max.saturating_sub(3)).collect();
    gekuerzt.push_str("...");
    gekuerzt
}

#[derive(Default)]
struct AufgabenZustand {
    id: String,
    titel: String,
    active_form: Option<String>,
    status: String,
}

fn normalisiere_aufgaben_status(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" => "done",
        "in_progress" | "running" | "working" => "in_progress",
        "skipped" | "cancelled" | "canceled" => "skipped",
        "failed" | "error" => "failed",
        _ => "pending",
    }
}

fn swarm_anzahl_aus_add(input: &Value) -> u64 {
    if let Some(n) = input.get("n").and_then(Value::as_u64)
        && n > 1
    {
        return n.min(20);
    }
    if let Some(tasks) = input.get("tasks").and_then(Value::as_array)
        && !tasks.is_empty()
    {
        return (tasks.len() as u64).min(20);
    }
    1
}

fn arbeitslabel_fuer_aufruf(name: &str, input: &Value) -> String {
    let text = match name {
        "send_message" | "SendMessage" | "send_input" => {
            let ziel = input
                .get("Recipient")
                .or_else(|| input.get("to"))
                .or_else(|| input.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent");
            format!("Nachricht an {ziel}")
        }
        "swarm" => {
            let aktion = input.get("action").and_then(Value::as_str).unwrap_or("");
            let ziel = input
                .get("name")
                .or_else(|| input.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (aktion, ziel) {
                ("add", Some(z)) => format!("Schwarm: {z}"),
                ("title", Some(z)) => format!("Schwarm: {z}"),
                ("kill", Some(z)) => format!("Beendet {z}"),
                _ => "Schwarm-Aktion".to_owned(),
            }
        }
        "invoke_subagent" | "Agent" | "Task" | "spawn_agent" | "collab_agent" => {
            let rolle = input
                .get("Role")
                .or_else(|| input.get("role"))
                .or_else(|| input.get("description"))
                .or_else(|| input.get("name"))
                .or_else(|| input.get("subagent_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Subagent");
            format!("Subagent: {rolle}")
        }
        "execute_command" | "run_command" => {
            let cmd = input
                .get("CommandLine")
                .or_else(|| input.get("command"))
                .or_else(|| input.get("befehl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match cmd {
                Some(c) => format!("$ {c}"),
                None => "Befehl läuft".to_owned(),
            }
        }
        _ => name.to_owned(),
    };
    kuerzen_zeichen(&text, 96)
}

fn aktivitaets_kurzstand(ereignisse: &[Ereignis], lauf_aktiv: bool) -> Value {
    let kollaboration = codex_kollaboration::Projektion::lesen(ereignisse);
    let fertige_calls: std::collections::HashSet<&str> = ereignisse
        .iter()
        .filter_map(|ev| match kollaboration.payload(ev) {
            Payload::ToolResult(erg) if !erg.call_id.is_empty() => Some(erg.call_id.as_str()),
            _ => None,
        })
        .collect();

    let mut aufgaben: Vec<AufgabenZustand> = Vec::new();
    let mut naechste_task_id: u64 = 1;
    let mut subagents_total = kollaboration.anzahl();
    let mut subagents_active = if lauf_aktiv { kollaboration.aktiv() } else { 0 };
    let mut swarm_aktive: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut swarm_messages = kollaboration.nachrichten();
    let mut letzter_laufender_aufruf: Option<String> = None;
    let mut letzter_aufruf_label: Option<String> = None;

    for ev in ereignisse {
        let Payload::ToolCall(aufruf) = kollaboration.payload(ev) else {
            continue;
        };
        let name = aufruf.name.as_str();
        let input = &aufruf.input;
        let call_fertig =
            !aufruf.call_id.is_empty() && fertige_calls.contains(aufruf.call_id.as_str());
        let label = arbeitslabel_fuer_aufruf(name, input);
        letzter_set(&mut letzter_aufruf_label, label.clone());
        if !call_fertig {
            letzter_set(&mut letzter_laufender_aufruf, label);
        }

        if kollaboration.eigener_aufruf(name) {
            continue;
        }
        match name {
            "update_steps" | "update_plan" => {
                if let Some(steps) = input.get("steps").and_then(Value::as_array) {
                    aufgaben.clear();
                    for (idx, step) in steps.iter().enumerate() {
                        let Some(obj) = step.as_object() else {
                            continue;
                        };
                        let titel = obj
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let status = normalisiere_aufgaben_status(
                            obj.get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending"),
                        )
                        .to_owned();
                        aufgaben.push(AufgabenZustand {
                            id: format!("s-{}", idx + 1),
                            titel,
                            active_form: None,
                            status,
                        });
                    }
                }
            }
            "TodoWrite" => {
                if let Some(todos) = input.get("todos").and_then(Value::as_array) {
                    aufgaben.clear();
                    for (idx, todo) in todos.iter().enumerate() {
                        let Some(obj) = todo.as_object() else {
                            continue;
                        };
                        let titel = obj
                            .get("content")
                            .or_else(|| obj.get("title"))
                            .or_else(|| obj.get("subject"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let active_form = obj
                            .get("activeForm")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let status = normalisiere_aufgaben_status(
                            obj.get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("pending"),
                        )
                        .to_owned();
                        aufgaben.push(AufgabenZustand {
                            id: obj
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("t-{}", idx + 1)),
                            titel,
                            active_form,
                            status,
                        });
                    }
                }
            }
            "TaskCreate" => {
                let id = input
                    .get("taskId")
                    .or_else(|| input.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let s = naechste_task_id.to_string();
                        naechste_task_id = naechste_task_id.saturating_add(1);
                        s
                    });
                let titel = input
                    .get("subject")
                    .or_else(|| input.get("title"))
                    .or_else(|| input.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let active_form = input
                    .get("activeForm")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let status = normalisiere_aufgaben_status(
                    input
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending"),
                )
                .to_owned();
                aufgaben.push(AufgabenZustand {
                    id,
                    titel,
                    active_form,
                    status,
                });
            }
            "TaskUpdate" => {
                let ziel_id =
                    input
                        .get("taskId")
                        .or_else(|| input.get("id"))
                        .and_then(|v| match v {
                            Value::String(s) => Some(s.trim().to_owned()),
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        });
                if let Some(ziel) = ziel_id
                    && let Some(eintrag) = aufgaben.iter_mut().find(|a| a.id == ziel)
                {
                    if let Some(status) = input.get("status").and_then(Value::as_str) {
                        if status.trim().eq_ignore_ascii_case("deleted") {
                            aufgaben.retain(|a| a.id != ziel);
                            continue;
                        }
                        eintrag.status = normalisiere_aufgaben_status(status).to_owned();
                    }
                    if let Some(titel) = input
                        .get("subject")
                        .or_else(|| input.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        eintrag.titel = titel.to_owned();
                    }
                    if let Some(af) = input
                        .get("activeForm")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        eintrag.active_form = Some(af.to_owned());
                    }
                }
            }
            "TaskStop" => {
                let ziel_id = input
                    .get("task_id")
                    .or_else(|| input.get("taskId"))
                    .or_else(|| input.get("id"))
                    .and_then(|v| match v {
                        Value::String(s) => Some(s.trim().to_owned()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    });
                if let Some(ziel) = ziel_id
                    && let Some(eintrag) = aufgaben.iter_mut().find(|a| a.id == ziel)
                {
                    eintrag.status = "skipped".to_owned();
                }
            }
            "subagent_info" => {
                let anzahl = input
                    .get("subagents")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
                    .unwrap_or(1);
                subagents_total = subagents_total.saturating_add(anzahl);
                if lauf_aktiv && !call_fertig {
                    subagents_active = subagents_active.saturating_add(anzahl);
                }
            }
            "invoke_subagent" | "Agent" | "Task" | "spawn_agent" | "collab_agent" => {
                let anzahl = input
                    .get("subagents")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
                    .unwrap_or(1);
                subagents_total = subagents_total.saturating_add(anzahl);
                if lauf_aktiv && !call_fertig {
                    subagents_active = subagents_active.saturating_add(anzahl);
                }
                swarm_messages = swarm_messages.saturating_add(1);
            }
            "send_message" | "SendMessage" | "send_input" | "manage_subagents" => {
                swarm_messages = swarm_messages.saturating_add(1);
            }
            "swarm" => {
                let aktion = input.get("action").and_then(Value::as_str).unwrap_or("");
                match aktion {
                    "add" => {
                        let anzahl = swarm_anzahl_aus_add(input);
                        subagents_total = subagents_total.saturating_add(anzahl);
                        let basis = input
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("worker");
                        if anzahl > 1 {
                            for i in 1..=anzahl {
                                swarm_aktive.insert(format!("{basis}-{i}"));
                            }
                        } else {
                            swarm_aktive.insert(basis.to_owned());
                        }
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    "kill" => {
                        if let Some(ziel) = input.get("name").and_then(Value::as_str) {
                            swarm_aktive.remove(ziel.trim());
                        }
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    "model" | "title" => {
                        swarm_messages = swarm_messages.saturating_add(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if lauf_aktiv {
        subagents_active = subagents_active.saturating_add(swarm_aktive.len() as u64);
    }

    let tasks_total = aufgaben.len() as u64;
    let tasks_done = aufgaben.iter().filter(|a| a.status == "done").count() as u64;
    let active_task = aufgaben
        .iter()
        .find(|a| a.status == "in_progress")
        .and_then(|a| {
            let text = a.active_form.as_deref().unwrap_or(a.titel.as_str()).trim();
            if text.is_empty() {
                None
            } else {
                Some(kuerzen_zeichen(text, 96))
            }
        });

    let working_label = if lauf_aktiv {
        active_task
            .clone()
            .or(letzter_laufender_aufruf)
            .or(letzter_aufruf_label)
    } else {
        None
    };

    json!({
        "tasks_done": tasks_done,
        "tasks_total": tasks_total,
        "active_task": active_task,
        "subagents_total": subagents_total,
        "subagents_active": subagents_active,
        "swarm_messages": swarm_messages,
        "working_label": working_label,
    })
}

fn letzter_set(ziel: &mut Option<String>, wert: String) {
    if !wert.is_empty() {
        *ziel = Some(wert);
    }
}

fn pruefe_cwd(wert: &str, home: &Path, daten: &Path) -> Result<PathBuf, String> {
    let pfad = Path::new(wert);
    if !pfad.is_absolute() {
        return Err("cwd muss ein absoluter Pfad sein".to_owned());
    }
    if pfad
        .components()
        .any(|teil| matches!(teil, std::path::Component::ParentDir))
    {
        return Err("cwd darf kein .. enthalten".to_owned());
    }
    let home_kanonisch =
        std::fs::canonicalize(home).map_err(|_| "HOME ist nicht kanonisierbar".to_owned())?;
    let daten_kanonisch = std::fs::canonicalize(daten)
        .map_err(|_| "KALNOR_DATA ist nicht kanonisierbar".to_owned())?;
    let kanonisch = std::fs::canonicalize(pfad)
        .map_err(|_| "cwd ist kein existierendes Verzeichnis".to_owned())?;
    if !kanonisch.is_dir() {
        return Err("cwd ist kein Verzeichnis".to_owned());
    }
    if kanonisch == home_kanonisch {
        return Err("cwd darf nicht $HOME sein".to_owned());
    }
    if !kanonisch.starts_with(&home_kanonisch) {
        return Err("cwd muss unter $HOME liegen".to_owned());
    }
    let relativ = kanonisch
        .strip_prefix(&home_kanonisch)
        .map_err(|_| "cwd liegt nicht unter $HOME".to_owned())?;
    if relativ.components().any(|teil| {
        matches!(teil, std::path::Component::Normal(name) if name.to_string_lossy().starts_with('.'))
    }) {
        return Err("cwd enthaelt einen versteckten Pfadbestandteil".to_owned());
    }
    if kanonisch == daten_kanonisch || kanonisch.starts_with(&daten_kanonisch) {
        return Err("cwd darf nicht KALNOR_DATA sein oder darin liegen".to_owned());
    }
    // Dieselben geschuetzten Pfade, an denen `kalnor run` spaeter abbricht (Huelle,
    // Schreibwurzeln): hier vorab, damit der Dialog den Grund nennt statt nur
    // "Start fehlgeschlagen". Abgelehnt wird nur ein cwd in oder gleich einem geschuetzten
    // Pfad; enthaelt der Ordner einen, blendet die Huelle ihn aus.
    let geschuetzt = crate::konfig::geschuetzte_pfade()
        .map_err(|_| "geschützte Pfade nicht bestimmbar".to_owned())?;
    for (name, pfad) in &geschuetzt {
        let pfad = std::fs::canonicalize(pfad).unwrap_or_else(|_| pfad.clone());
        if kanonisch.starts_with(&pfad) {
            return Err(format!(
                "{CWD_GESCHUETZT_PRAEFIX}: {name} ({})",
                pfad.display()
            ));
        }
    }
    Ok(kanonisch)
}

fn umgebung_gesetzt(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|wert| !wert.is_empty())
}

fn zufalls_hex(anzahl_bytes: usize) -> Result<String, WebFehler> {
    Ok(kalnor_security::crypto::random_hex(anzahl_bytes)?)
}

fn audit_json(zustand: &AppState, wert: Value) {
    // Anfragetext (Namen, Pfade) steht im Audit: DEL, C1 und Bidi maskiert, damit ein `cat`
    // der Datei im Terminal nichts ausloest. Das gelesene JSON bleibt gleich.
    // Geheimnisfilter vor dem Schreiben (Namen und Fehlertexte aus Anfragen).
    let Ok(zeile) = crate::terminal::json_zeile(&kalnor_security::filtern_wert(&wert)) else {
        return;
    };
    let _guard = match zustand.audit_sperre.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    if let Err(fehler) = auth::rotate_audit_if_needed(
        &zustand.audit,
        auth::MAX_AUDIT_BYTES,
        auth::MAX_AUDIT_ARCHIVES,
    ) {
        eprintln!("Warning: could not rotate audit log: {fehler}");
        return;
    }
    let mut datei = match OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&zustand.audit)
    {
        Ok(datei) => datei,
        Err(fehler) => {
            eprintln!("Warnung: Audit-Datei nicht öffnenbar: {fehler}");
            return;
        }
    };
    if writeln!(datei, "{zeile}").is_err() {
        eprintln!("Warnung: Audit-Zeile nicht schreibbar");
    }
    setze_datei_rechte(&zustand.audit);
}

fn audit(zustand: &AppState, aktion: &str, ergebnis: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": aktion,
            "result": ergebnis,
        }),
    );
}

/// Audit-Zeile fuer das Anlegen und Entfernen lokaler Server (`local_add`, `local_remove`):
/// Aktion, Ergebnis (`ok`, `rejected`, `failed`) und Servername, nie Adresse oder Pfade.
/// Der Name stammt aus der Anfrage und ist bei Abweisungen ungeprueft: gekuerzt (JSON maskiert
/// Steuerzeichen). `zusatz` ist ein fester Grund oder Kategoriename, nie ein Fehlertext.
fn audit_lokal(
    zustand: &AppState,
    aktion: &str,
    ergebnis: &str,
    name: &str,
    zusatz: Option<(&str, &str)>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": aktion,
        "result": ergebnis,
        "name": kuerzen_zeichen(name, MAX_AUDIT_NAME),
    });
    if let Some((feld, text)) = zusatz {
        wert[feld] = json!(kuerzen_zeichen(text, MAX_AUDIT_DETAIL));
    }
    audit_json(zustand, wert);
}

/// `failed`-Zeile zu einem fehlgeschlagenen Schreibvorgang auf der Serverliste; ohne
/// `fehler` hat der Hintergrundauftrag abgebrochen. Als `reason` steht nur ein fester
/// Kategoriename, nie der Fehlertext: der enthaelt Pfade und kann Inhalte der (womoeglich
/// fremden oder kaputten) Konfigurationsdatei wiedergeben, etwa eine Adresse mit Zugangsdaten.
fn audit_lokal_fehler(
    zustand: &AppState,
    aktion: &str,
    name: &str,
    fehler: Option<&crate::fehler::Fehler>,
) {
    let kategorie = match fehler {
        None => "aborted",
        Some(crate::fehler::Fehler::Io(_)) => "io",
        Some(crate::fehler::Fehler::Schreiben(s)) => s.kat.name(),
        Some(f) => crate::llama::kategorie(f).name(),
    };
    audit_lokal(zustand, aktion, "failed", name, Some(("reason", kategorie)));
}

fn audit_anmeldung(zustand: &AppState, ergebnis: &str, grund: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "login",
            "result": ergebnis,
            "reason": grund,
            "path": "/login",
        }),
    );
}

fn audit_abgewiesen(zustand: &AppState, status: StatusCode, grund: &str, pfad: &str) {
    let status_code = status.as_u16();
    let pfad = kuerzen_zeichen(pfad, MAX_AUDIT_PFAD);
    if status_code == StatusCode::UNAUTHORIZED.as_u16()
        || status_code == StatusCode::MISDIRECTED_REQUEST.as_u16()
    {
        let (fluss, schreibe) = zustand.abweisungs_drossel.registriere(status_code);
        if let Some(anzahl) = fluss {
            audit_json(
                zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "rejected",
                    "status": status_code,
                    "reason": format!("{anzahl} weitere Abweisungen unterdrueckt"),
                }),
            );
        }
        if !schreibe {
            return;
        }
    }
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "rejected",
            "status": status_code,
            "reason": grund,
            "path": pfad,
        }),
    );
}

fn audit_start(
    zustand: &AppState,
    kontext: &StartKontext,
    lauf_id: Option<&str>,
    ergebnis: &str,
    grund: Option<&str>,
    detail: Option<&str>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "started_at",
        "result": ergebnis,
        "backend": kontext.backend,
        "class": kontext.klasse,
        "cwd": kontext.cwd.to_string_lossy(),
    });
    if let Some(zugriff) = &kontext.zugriff {
        wert["access"] = json!(zugriff);
    }
    if let Some(vorgaenger) = &kontext.vorgaenger {
        wert["predecessor"] = json!(vorgaenger);
    }
    if let Some(lauf_id) = lauf_id {
        wert["run_id"] = json!(lauf_id);
    }
    if let Some(grund) = grund {
        wert["reason"] = json!(grund);
    }
    if let Some(detail) = detail {
        wert["detail"] = json!(detail);
    }
    audit_json(zustand, wert);
}

fn audit_fehler(zustand: &AppState, aktion: &str, detail: &str, pfad: Option<&str>) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": aktion,
        "result": "failed",
        "detail": detail,
    });
    if let Some(pfad) = pfad {
        wert["path"] = json!(pfad);
    }
    audit_json(zustand, wert);
}

/// Der Client eines Laufstarts hat getrennt, bevor er die Lauf-ID bekam. Die Lauf-ID fehlt,
/// wenn das vor der ersten stderr-Zeile des Kindes geschah; die Start-Zeile folgt dann.
fn audit_client_getrennt(zustand: &AppState, kontext: &StartKontext, lauf_id: Option<&str>) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "client_closed",
        "backend": kontext.backend,
        "cwd": kontext.cwd.to_string_lossy(),
    });
    if let Some(lauf_id) = lauf_id {
        wert["run_id"] = json!(lauf_id);
    }
    audit_json(zustand, wert);
}

/// Ein ueber die Arbeitsflaeche gestartetes Kind ist beendet und eingesammelt; sein Platz
/// im Laufzaehler ist frei.
fn audit_kind_eingesammelt(zustand: &AppState, lauf_id: &str) {
    audit_json(
        zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "child_exit",
            "result": "eingesammelt",
            "run_id": lauf_id,
        }),
    );
}

fn audit_abbrechen(
    zustand: &AppState,
    lauf_id: &str,
    ergebnis: &str,
    grund: Option<&str>,
    detail: Option<&str>,
) {
    let mut wert = json!({
        "ts": konfig::jetzt_ts(),
        "action": "cancel",
        "result": ergebnis,
        "run_id": lauf_id,
    });
    if let Some(grund) = grund {
        wert["reason"] = json!(grund);
    }
    if let Some(detail) = detail {
        wert["detail"] = json!(detail);
    }
    audit_json(zustand, wert);
}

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
mod tests {
    use super::*;
    use kalnor_protocol::ereignis::AuftragEingereicht;

    #[test]
    fn anzeigefilter_greift_nur_auf_modelltext_pfaden() {
        for ja in [
            "/api/runs",
            "/api/runs",
            "/api/runs/run_abc/answer",
            "/api/runs/run_abc/export",
            "/api/chains/x/report",
        ] {
            assert!(anzeige_wird_gefiltert(ja), "{ja}");
        }
        for nein in [
            "/api/runs/run_abc",
            "/api/runs/run_abc/live",
            "/api/runs/run_abc/changes/diff",
            "/api/runs/run_abc/results/file",
            "/api/runs/run_abc/answer/blocks/1/0",
            "/api/folders",
        ] {
            assert!(!anzeige_wird_gefiltert(nein), "{nein}");
        }
    }

    #[test]
    fn detail_filter_laesst_failure_mit_code_und_meldung_unveraendert() {
        let failure = json!({
            "class": "rate_limited", "provider": "deepseek", "model": "deepseek-flash",
            "http_status": 429, "code": "rate_limit_exceeded", "retry_after_ms": 120000,
            "resets_at": "unknown",
            "message": "Anbieter deepseek: Ratenlimit erreicht, erneut in 2 Minuten"
        });
        let aus = detail_filtern("failed", json!({"failure": failure.clone(), "events": []}));
        assert_eq!(aus["failure"], failure);
        // Ein Schluessel im Text wuerde dagegen geschwaerzt.
        let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let mut mit = failure;
        mit["message"] = json!(format!("Fehler {k}"));
        let aus = detail_filtern("failed", json!({"failure": mit, "events": []}));
        assert!(
            !aus["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("aB3xQ9zT")
        );
    }

    #[test]
    fn freigabe_behaelt_grosse_ziel_ids_ohne_rundung_nur_bis_zur_entscheidung() {
        let mut detail = json!({"events": [
            {"type": "approval_requested", "payload": {"approval_id": "a1", "input": {"id": 9007199254740993_u64}}}
        ]});
        let offen = detail_filtern("waiting_input", detail.clone());
        assert_eq!(
            offen["open_approval_inputs"]["a1"],
            r#"{"id":9007199254740993}"#
        );
        assert!(
            detail_filtern("failed", detail.clone())
                .get("open_approval_inputs")
                .is_none()
        );
        detail["events"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "approval_decided", "payload": {"approval_id": "a1"}}));
        assert!(
            detail_filtern("waiting_input", detail)
                .get("open_approval_inputs")
                .is_none()
        );
    }

    #[test]
    fn detail_filtert_alles_ausser_freigabeanfragen() {
        let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let detail = json!({
            "last_answer": format!("x {k}"),
            "events": [
                {"type": "assistant_text", "payload": {"text": format!("y {k}")}},
                {"type": "approval_requested", "payload": {"approval_id": "a1", "input": {"command": format!("DB_PASSWORD=testpass123 {k}")}}}
            ]
        });
        let aus = detail_filtern("waiting_input", detail.clone());
        let text = aus["last_answer"].as_str().unwrap();
        assert!(!text.contains("aB3xQ9zT"), "{text}");
        assert!(!aus["events"][0].to_string().contains("aB3xQ9zT"));
        // Die Freigabeanfrage zeigt den echten Befehl.
        assert!(aus["events"][1].to_string().contains("testpass123"));
        assert!(aus["events"][1].to_string().contains("aB3xQ9zT"));
        // Beendeter Lauf oder entschiedene Freigabe: geschwaerzt.
        let beendet = detail_filtern("failed", detail.clone());
        assert!(!beendet["events"][1].to_string().contains("testpass123"));
        let mut entschieden = detail;
        entschieden["events"].as_array_mut().unwrap().push(json!(
            {"type": "approval_decided", "payload": {"approval_id": "a1", "decision": "allow"}}
        ));
        let aus = detail_filtern("waiting_input", entschieden);
        assert!(!aus["events"][1].to_string().contains("testpass123"));
    }

    #[test]
    fn anzeigefilter_erhaelt_reihenfolge_und_antwortet_bei_uebergroesse_mit_413() {
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let k = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let body = format!(r#"{{"z": 1.50, "a": "{k}", "m": 7}}"#);
        let antwort = Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))
            .unwrap();
        let aus = laufzeit.block_on(async {
            let r = anzeige_filtern_antwort(antwort).await;
            axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()
        });
        assert_eq!(
            String::from_utf8(aus.to_vec()).unwrap(),
            r#"{"z": 1.50, "a": "[geschwärzt:anthropic-schluessel]", "m": 7}"#
        );
        let antwort = Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let r = laufzeit.block_on(anzeige_filtern_antwort_mit(antwort, 10));
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn anzeigefilter_schwaerzt_json_und_text_aber_keine_downloads() {
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let schluessel = format!("sk-ant-{}", "aB3xQ9zT".repeat(4));
        let json_antwort = Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"text": format!("x {schluessel}")}).to_string(),
            ))
            .unwrap();
        let text_antwort = Response::builder()
            .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
            .body(Body::from(format!("Antwort {schluessel}")))
            .unwrap();
        let datei_antwort = Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(schluessel.clone()))
            .unwrap();
        for (antwort, gefiltert) in [
            (json_antwort, true),
            (text_antwort, true),
            (datei_antwort, false),
        ] {
            let aus = laufzeit.block_on(async {
                let r = anzeige_filtern_antwort(antwort).await;
                axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()
            });
            let text = String::from_utf8(aus.to_vec()).unwrap();
            assert_eq!(!text.contains("aB3xQ9zT"), gefiltert, "{text}");
        }
    }

    #[test]
    fn sitzungen_obergrenze_entfernt_die_aelteste() {
        let pfad = std::env::temp_dir().join(format!(
            "kalnor-web-sitzungen-obergrenze-{}",
            std::process::id()
        ));
        let sitzungen = Sitzungen::neu(pfad, 9000);
        let erste = "a".to_owned();
        sitzungen.hinzufuegen(erste.clone());
        for index in 0..4 {
            sitzungen.hinzufuegen(format!("sitzung-{index}"));
        }
        assert!(!sitzungen.gueltig(&erste));
        assert!(sitzungen.gueltig("sitzung-1"));
        assert!(sitzungen.gueltig("sitzung-3"));
    }

    #[test]
    fn sitzungen_laufen_ab() {
        let pfad = std::env::temp_dir().join(format!(
            "kalnor-web-sitzungen-ablauf-{}",
            std::process::id()
        ));
        let sitzungen = Sitzungen::neu(pfad, 9000);
        sitzungen.hinzufuegen("aktiv".to_owned());
        if let Ok(mut liste) = sitzungen.innere.lock() {
            liste[0].ablauf = jetzt_secs().saturating_sub(1);
        }
        assert!(!sitzungen.gueltig("aktiv"));
        let Ok(liste) = sitzungen.innere.lock() else {
            panic!("Lock verloren");
        };
        assert!(liste.is_empty());
    }

    #[test]
    fn sitzungen_verlaengern_gleitend() {
        let pfad = std::env::temp_dir().join(format!(
            "kalnor-web-sitzungen-gleitend-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&pfad);
        let sitzungen = Sitzungen::neu(pfad.clone(), 9000);
        sitzungen.hinzufuegen("frisch".to_owned());
        assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (true, None));

        // Unter 7 Tagen Restlaufzeit bei ausreichendem max_ablauf -> auf 14 Tage verlaengert
        let jetzt = jetzt_secs();
        if let Ok(mut liste) = sitzungen.innere.lock() {
            liste[0].ablauf = jetzt.saturating_add(5 * 24 * 60 * 60);
        }
        let (ok, age) = sitzungen.pruefen_und_verlaengern("frisch");
        assert!(ok);
        let age = age.expect("Max-Age bei Verlaengerung");
        assert!((13 * 24 * 60 * 60..=14 * 24 * 60 * 60).contains(&age));

        // Gekappt am max_ablauf: erst verlaengert bis Cap, danach kein erneutes Set-Cookie
        let jetzt = jetzt_secs();
        if let Ok(mut liste) = sitzungen.innere.lock() {
            liste[0].ablauf = jetzt.saturating_add(2 * 24 * 60 * 60);
            liste[0].max_ablauf = jetzt.saturating_add(5 * 24 * 60 * 60);
        }
        let (ok, age) = sitzungen.pruefen_und_verlaengern("frisch");
        assert!(ok);
        let age = age.expect("Max-Age bis Cap");
        assert!(age > 4 * 24 * 60 * 60 && age <= 5 * 24 * 60 * 60);
        assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (true, None));

        // Absolutes Limit erreicht -> Sitzung ungueltig und entfernt
        let jetzt = jetzt_secs();
        if let Ok(mut liste) = sitzungen.innere.lock() {
            liste[0].ablauf = jetzt.saturating_add(10 * 24 * 60 * 60);
            liste[0].max_ablauf = jetzt;
        }
        assert_eq!(sitzungen.pruefen_und_verlaengern("frisch"), (false, None));
        assert!(sitzungen.innere.lock().expect("Lock").is_empty());

        // Rueckwaertskompatibilitaet: Altbestand ohne max_expires_at bleibt bis expires_at gueltig
        let alt_ablauf = jetzt_secs().saturating_add(5 * 24 * 60 * 60);
        std::fs::write(
            &pfad,
            serde_json::json!([{
                "hash": sha256_hex(b"altbestand"),
                "expires_at": alt_ablauf,
                "port": 9000,
            }])
            .to_string(),
        )
        .expect("Altbestand schreiben");
        let alt = Sitzungen::neu(pfad.clone(), 9000);
        assert_eq!(alt.laden().expect("laden"), 1);
        assert_eq!(alt.pruefen_und_verlaengern("altbestand"), (true, None));
        let nach_alt = alt.innere.lock().expect("Lock")[0].ablauf;
        assert_eq!(nach_alt, alt_ablauf);
        let _ = std::fs::remove_file(&pfad);
    }

    #[test]
    fn token_pruefung_grenzwerte_und_fehlerfaelle() {
        let pfad =
            std::env::temp_dir().join(format!("kalnor-web-token-pruefung-{}", std::process::id()));
        let _ = std::fs::remove_file(&pfad);
        let jetzt = 1_700_000_000u64;
        schreibe_token_datei_mit_ablauf(&pfad, "geheim-tok", jetzt + 1).expect("schreiben");
        let daten = std::fs::read(&pfad).expect("lesen");
        assert_eq!(
            pruefe_token_inhalt(&daten, "geheim-tok", jetzt),
            TokenPruefung::Gueltig
        );
        assert_eq!(
            pruefe_token_inhalt(&daten, "falsch", jetzt),
            TokenPruefung::Ungueltig
        );
        assert_eq!(
            pruefe_token_inhalt(&daten, "geheim-tok", jetzt + 1),
            TokenPruefung::Abgelaufen
        );
        assert_eq!(
            pruefe_token_inhalt(&daten, "geheim-tok", jetzt + 2),
            TokenPruefung::Abgelaufen
        );
        assert_eq!(
            pruefe_token_inhalt(b"rohtoken-ohne-json", "rohtoken-ohne-json", jetzt),
            TokenPruefung::Ungueltig
        );
        assert_eq!(
            pruefe_token_inhalt(b"{kaputt", "x", jetzt),
            TokenPruefung::Ungueltig
        );
        assert_eq!(
            pruefe_token_inhalt(b"", "x", jetzt),
            TokenPruefung::Ungueltig
        );
        assert_eq!(
            pruefe_token_inhalt(br#"{"token":"","expires_at":9999999999}"#, "", jetzt),
            TokenPruefung::Ungueltig
        );
        let _ = std::fs::remove_file(&pfad);
    }

    #[test]
    fn browser_befehl_waehlt_app_oder_fallback() {
        let url = "http://kalnor.localhost:8741/login?token=abc";
        let (prog, args) = waehle_browser_befehl(true, url, |b| b == "chromium");
        assert_eq!(prog, "chromium");
        assert_eq!(args, vec![format!("--app={url}")]);

        let (prog_fb, args_fb) = waehle_browser_befehl(true, url, |_| false);
        assert_eq!(args_fb, vec![url.to_owned()]);
        assert!(prog_fb == "xdg-open" || prog_fb == "open");

        let (prog_norm, args_norm) = waehle_browser_befehl(false, url, |b| b == "chromium");
        assert_eq!(args_norm, vec![url.to_owned()]);
        assert!(prog_norm == "xdg-open" || prog_norm == "open");
    }

    #[test]
    fn paket_shell_liegt_im_prefix_oder_im_expliziten_override() {
        let tmp = tempfile::tempdir().expect("temporärer Prefix");
        let exe = tmp.path().join("bin/kalnor");
        let paket = tmp.path().join("share/kalnor/desktop-shell");
        let lokal = tmp.path().join("bin/desktop-shell");
        std::fs::create_dir_all(&lokal).expect("Entwicklungs-Shell");
        std::fs::write(lokal.join("main.js"), "").expect("main.js");
        assert_eq!(finde_desktop_shell_pfad(&exe, true, None), None);
        assert_eq!(
            finde_desktop_shell_pfad(&exe, false, None),
            Some(lokal.clone())
        );
        std::fs::create_dir_all(&paket).expect("Paket-Shell");
        std::fs::write(paket.join("main.js"), "").expect("main.js");
        assert_eq!(finde_desktop_shell_pfad(&exe, true, None), Some(paket));
        assert_eq!(
            finde_desktop_shell_pfad(&exe, true, Some(lokal.clone())),
            Some(lokal)
        );
    }

    #[test]
    fn waehle_neuestes_electron_bevorzugt_hoechste_version() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for name in ["electron39", "electron44", "electron41"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).expect("mkdir");
            let bin = dir.join("electron");
            std::fs::write(&bin, b"#!/bin/sh\n").expect("write");
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let dirs = vec![
            tmp.path().join("electron39"),
            tmp.path().join("electron44"),
            tmp.path().join("electron41"),
        ];
        let gewaehlt = waehle_neuestes_electron(&dirs).expect("electron44");
        assert_eq!(gewaehlt, tmp.path().join("electron44").join("electron"));
    }

    #[test]
    fn abweisungs_drossel_erlaubt_hoechstens_sechzig_zeilen() {
        let drossel = AbweisungsDrossel::default();
        for _ in 0..MAX_ABWEISUNGEN_PRO_FENSTER {
            assert_eq!(drossel.registriere(401), (None, true));
        }
        assert_eq!(drossel.registriere(401), (None, false));
        assert_eq!(drossel.registriere(401), (None, false));
        assert_eq!(drossel.registriere(421), (None, true));
    }

    #[test]
    fn abweisungs_drossel_flusst_sammelzeile_je_fenster() {
        let drossel = AbweisungsDrossel::default();
        for _ in 0..MAX_ABWEISUNGEN_PRO_FENSTER {
            drossel.registriere(401);
        }
        for _ in 0..5 {
            drossel.registriere(401);
        }
        if let Ok(mut karte) = drossel.innere.lock() {
            let fenster = karte.get_mut(&401).expect("Fenster");
            fenster.start = Instant::now() - Duration::from_secs(61);
        }
        let (fluss, schreibe) = drossel.registriere(401);
        assert_eq!(fluss, Some(5));
        assert!(schreibe, "erste Zeile des neuen Fensters schreiben");
    }

    #[test]
    fn enthaelt_nul_erkennt_nullzeichen() {
        assert!(!enthaelt_nul("normal"));
        assert!(enthaelt_nul("mit\0null"));
    }

    #[test]
    fn kuerzen_zeichen_kuerzt_auf_laenge() {
        assert_eq!(kuerzen_zeichen("abc", 3), "abc");
        assert_eq!(kuerzen_zeichen("abcdef", 4), "a...");
    }

    #[test]
    fn fehler_json_nennt_klasse_und_deutsche_meldung() {
        use kalnor_protocol::ereignis::{LaufBeendet, LaufEndStatus};
        use kalnor_protocol::{FehlerKlasse, LaufFehler};
        let mut ursache = LaufFehler::neu(FehlerKlasse::RateLimited, "deepseek");
        ursache.http_status = Wert::Bekannt(429);
        ursache.retry_after_ms = Wert::Bekannt(120_000);
        let mut ereignis = aufgabe("x");
        ereignis.payload = Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Error,
            exit_code: Some(1),
            signal: None,
            detail: Wert::Bekannt("http:429".to_owned()),
            reported_cost_micro_usd: None,
            failure: Some(ursache),
        });
        let wert = fehler_json(&[aufgabe("a"), ereignis]);
        assert_eq!(wert["class"], "rate_limited");
        assert_eq!(wert["retry_after_ms"], 120_000);
        assert!(
            wert["message"]
                .as_str()
                .is_some_and(|m| m.contains("Request rate limit reached") && m.contains("2 min")),
            "{wert}"
        );
        assert_eq!(fehler_json(&[aufgabe("a")]), Value::Null);
    }

    #[test]
    fn dauer_endet_mit_run_finished_trotz_spaeterer_ereignisse() {
        use kalnor_protocol::ereignis::{AenderungenVerworfen, LaufBeendet, LaufEndStatus};
        let mit_ts = |ts: &str, payload: Payload| {
            let mut ereignis = aufgabe("x");
            ereignis.ts = ts.to_owned();
            ereignis.payload = payload;
            ereignis
        };
        let ereignisse = vec![
            mit_ts(
                "2026-11-12T10:00:00.000Z",
                aufgabe("erster Auftrag").payload,
            ),
            mit_ts(
                "2026-11-12T10:00:30.000Z",
                Payload::RunFinished(LaufBeendet {
                    status: LaufEndStatus::Completed,
                    exit_code: Some(0),
                    signal: None,
                    detail: Wert::Unbekannt,
                    reported_cost_micro_usd: None,
                    failure: None,
                }),
            ),
            mit_ts(
                "2026-11-12T10:07:00.000Z",
                Payload::ChangesDiscarded(AenderungenVerworfen {
                    session_id: "sess_00000000000000000000000000000000".to_owned(),
                    files: 1,
                    entries: None,
                }),
            ),
        ];
        assert_eq!(dauer_ms(&ereignisse, "succeeded"), Some(30_000));
    }

    fn aufgabe(prompt: &str) -> Ereignis {
        Ereignis {
            schema_version: 0,
            run_id: "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            seq: 0,
            ts: "2026-11-08T10:00:00.000Z".to_owned(),
            actor_id: "runner".to_owned(),
            payload: Payload::TaskSubmitted(AuftragEingereicht {
                prompt: prompt.to_owned(),
                parent_run_id: None,
                access: None,
            }),
            prev_hash: "0".repeat(64),
        }
    }

    #[test]
    fn auftrags_titel_nimmt_erste_nicht_leere_zeile() {
        assert_eq!(
            auftrags_titel(&[aufgabe("\n  \nErste Zeile\nZweite")]),
            Some("Erste Zeile".to_owned())
        );
    }

    #[test]
    fn auftrags_titel_ist_null_ohne_task_submitted() {
        assert_eq!(auftrags_titel(&[]), None);
    }

    #[test]
    fn auftrags_titel_ignoriert_anhaenge_und_notizen_bei_leerem_prompt() {
        let prompt = concat!(
            "   \n\n",
            "--- KALNOR-NOTIZEN {\"notes\":[],\"withheld_notes\":[{\"id\":\"priv/geheim.md\",",
            "\"title\":\"Geheim\",\"visibility\":\"private\"}]} ---\n",
            "--- ENDE KALNOR-NOTIZEN ---",
        );
        assert_eq!(auftrags_titel(&[aufgabe(prompt)]), None);
    }

    #[test]
    fn auftrags_titel_kuerzt_auf_120_zeichen() {
        let prompt = format!("{}\nzweite", "a".repeat(130));
        let titel = auftrags_titel(&[aufgabe(&prompt)]).expect("Titel");
        assert_eq!(titel.chars().count(), 120);
        assert!(titel.ends_with("..."));
        assert_eq!(titel, format!("{}...", "a".repeat(117)));
    }

    #[test]
    fn auftrag_ist_der_volle_prompt_woertlich() {
        let prompt = "Zeile eins\nZeile \"zwei\" \u{00e4}\u{00f6}\u{00fc}";
        assert_eq!(auftrag(&[aufgabe(prompt)]), Some(prompt));
    }

    #[test]
    fn zugriff_fuer_audit_nennt_schreiben_und_ausfuehren() {
        assert_eq!(zugriff_fuer_audit("read"), None);
        assert_eq!(zugriff_fuer_audit("write"), Some("write".to_owned()));
        assert_eq!(zugriff_fuer_audit("exec"), Some("exec".to_owned()));
    }

    #[test]
    fn sitzungs_sperre_entfernt_die_lock_datei_beim_drop() {
        let pfad =
            std::env::temp_dir().join(format!("kalnor-web-sitzungs-sperre-{}", std::process::id()));
        let _ = std::fs::remove_file(&pfad);
        std::fs::write(&pfad, b"x").unwrap();
        assert!(pfad.exists());
        {
            let _guard = SitzungsSperre::neu(pfad.clone());
            assert!(pfad.exists());
        }
        assert!(!pfad.exists());
    }

    pub(super) fn test_app_state(daten: &Path) -> AppState {
        AppState {
            token_pfad: daten.join("web/token"),
            anmeldungs_sperre: Arc::new(Mutex::new(())),
            login_throttle: Arc::new(Mutex::new(auth::LoginThrottle::default())),
            audit_sperre: Arc::new(Mutex::new(())),
            sitzungen: Sitzungen::neu(daten.join("web/sessions.json"), 9000),
            kinder: LaufendeKinder::neu(),
            abweisungs_drossel: AbweisungsDrossel::default(),
            port: 9000,
            vorschau_port: 9001,
            vorschauen: vorschau::Vorschauen::neu(),
            aenderungen_cache: AenderungenCache::default(),
            lauf_cache: LaufCache::default(),
            daten: daten.to_path_buf(),
            audit: daten.join("web/audit.jsonl"),
            preise: kalnor_ledger::preise::laden(include_str!("../../../../config/prices.v3.json"))
                .expect("Preise"),
            kontingente: Arc::new(crate::kontingente::Kontingente::neu(daten.to_path_buf())),
            extern_import: crate::extern_verbrauch::GeteilterStatus::default(),
            terminals: shell::Terminals::default(),
            warteschlange: KettenWarteschlange::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn test_lauf_erzeugen(
        ledger: &SqliteLedger,
        run_id: &RunId,
        backend: &str,
        model: Option<&str>,
        session: Option<&str>,
        cwd: &Path,
        prompt: &str,
        answer: Option<&str>,
        parent_run_id: Option<&str>,
    ) {
        use kalnor_protocol::ereignis::{AssistentText, LaufBeendet, LaufEndStatus, LaufGestartet};
        ledger.anlegen(run_id).expect("anlegen");
        let mut h = 0_u64;
        let mut haenge = |payload: Payload| {
            h += 1;
            ledger
                .anhaengen(
                    run_id,
                    &kalnor_protocol::NeuesEreignis {
                        schema_version: 0,
                        ts: format!("2026-11-23T10:00:{h:02}.000Z"),
                        actor_id: "test".to_owned(),
                        payload,
                    },
                )
                .expect("anhaengen");
        };
        haenge(Payload::TaskSubmitted(AuftragEingereicht {
            prompt: prompt.to_owned(),
            parent_run_id: parent_run_id.map(str::to_owned),
            access: Some(ZugriffArt::Lesen),
        }));
        haenge(Payload::RunStarted(LaufGestartet {
            backend: backend.to_owned(),
            model: model
                .map(|m| Wert::Bekannt(m.to_owned()))
                .unwrap_or(Wert::Unbekannt),
            session_id: session
                .map(|s| Wert::Bekannt(s.to_owned()))
                .unwrap_or(Wert::Unbekannt),
            cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
            workcopy_id: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            reasoning: None,
            effort: None,
            server: None,
            server_kind: None,
        }));
        if let Some(a) = answer {
            haenge(Payload::AssistantText(AssistentText {
                text: a.to_owned(),
                partial: None,
            }));
        }
        haenge(Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Completed,
            exit_code: Some(0),
            signal: None,
            detail: Wert::Unbekannt,
            reported_cost_micro_usd: None,
            failure: None,
        }));
        let lease = ledger
            .lease_uebernehmen(run_id, "owner", 60_000)
            .expect("lease");
        let r1 = ledger
            .uebergang(run_id, "starting", 0, lease.epoche, "owner")
            .expect("starting");
        let r2 = ledger
            .uebergang(run_id, "running", r1, lease.epoche, "owner")
            .expect("running");
        ledger
            .uebergang(run_id, "succeeded", r2, lease.epoche, "owner")
            .expect("succeeded");
    }

    #[test]
    fn warteschlange_bearbeiten_und_verschieben_erhaelt_auftraege() {
        let dir = tempfile::tempdir().expect("Testverzeichnis");
        let zustand = test_app_state(dir.path());
        let chain = "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("Laufzeit");
        laufzeit.block_on(async {
            let eintrag = |id| {
                let formular: FolgeFormular = serde_json::from_value(json!({
                    "prompt": format!("Auftrag {id}"),
                    "backend": "codex",
                    "model": "gpt-6.1-sol",
                    "attachments": ["bild.png"],
                    "notes": ["wissen.md"]
                }))
                .expect("Formular");
                WarteschlangenEintrag {
                    id,
                    revision: 0,
                    ansicht: WarteschlangenEintragAnsicht {
                        id,
                        target_run_id: chain.clone(),
                        prompt_preview: formular.prompt.clone(),
                        backend: "codex".to_owned(),
                        model: formular.modell.clone(),
                        effort: None,
                        access: "read".to_owned(),
                        notes_count: 1,
                        attachments_count: 1,
                    },
                    formular,
                    naechste_vorgabe: FolgeVorgabe {
                        backend: Backend::Codex,
                        modell: Some("gpt-6.1-sol".to_owned()),
                        effort: None,
                        reasoning: None,
                        service_tier: None,
                        cwd: dir.path().to_path_buf(),
                        allgemein: false,
                        werkzeuge: werkzeuge::WerkzeugWahl::default(),
                        recherche_aktiv: false,
                        hat_sitzung: false,
                        sitzung_beschaedigt: false,
                        session_id: None,
                        letzter_lauf_id: chain.clone(),
                        worktree: false,
                        local_only: false,
                    },
                }
            };
            zustand.warteschlange.innere.lock().await.insert(
                chain.clone(),
                KettenQueueZustand {
                    eintraege: (1..=3).map(eintrag).collect(),
                    hinweis: None,
                },
            );
            for (id, anchor_id, after, erwartete_ids) in [
                (3, 1, false, vec![3, 1, 2]),
                (3, 2, true, vec![1, 2, 3]),
                (1, 2, true, vec![2, 1, 3]),
                (1, 3, false, vec![2, 1, 3]),
            ] {
                let antwort = warteschlange_eintrag_verschieben(
                    State(zustand.clone()),
                    AxumPfad((chain.clone(), id)),
                    Ok(Json(WarteschlangenVerschiebung { anchor_id, after })),
                )
                .await;
                assert_eq!(antwort.status(), StatusCode::OK);
                let karte = zustand.warteschlange.innere.lock().await;
                assert_eq!(
                    karte[&chain]
                        .eintraege
                        .iter()
                        .map(|e| e.id)
                        .collect::<Vec<_>>(),
                    erwartete_ids
                );
            }
            let antwort = warteschlange_eintrag_verschieben(
                State(zustand.clone()),
                AxumPfad((chain.clone(), 1)),
                Ok(Json(WarteschlangenVerschiebung {
                    anchor_id: 99,
                    after: false,
                })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::CONFLICT);
            let antwort = warteschlange_eintrag_bearbeiten(
                State(zustand.clone()),
                AxumPfad((chain.clone(), 1)),
                Ok(Json(WarteschlangenBearbeitung {
                    prompt: "Änderung\nmit Details".to_owned(),
                    revision: 0,
                })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::OK);
            // Ein zweites Fenster darf eine inzwischen gespeicherte Bearbeitung nicht überschreiben.
            let antwort = warteschlange_eintrag_bearbeiten(
                State(zustand.clone()),
                AxumPfad((chain.clone(), 1)),
                Ok(Json(WarteschlangenBearbeitung {
                    prompt: "veraltet".to_owned(),
                    revision: 0,
                })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::CONFLICT);
            // Leere Prompts bleiben mit vorhandenen Anhängen zulässig.
            for prompt in ["-ungueltig", "a\0b"] {
                let antwort = warteschlange_eintrag_bearbeiten(
                    State(zustand.clone()),
                    AxumPfad((chain.clone(), 1)),
                    Ok(Json(WarteschlangenBearbeitung {
                        prompt: prompt.to_owned(),
                        revision: 1,
                    })),
                )
                .await;
                assert_eq!(antwort.status(), StatusCode::BAD_REQUEST);
            }
            let antwort =
                warteschlange_eintrag_lesen(State(zustand.clone()), AxumPfad((chain.clone(), 1)))
                    .await;
            assert_eq!(antwort.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(antwort.into_body(), 100_000)
                .await
                .expect("Antwort");
            let wert: Value = serde_json::from_slice(&bytes).expect("JSON");
            assert_eq!(wert["prompt"], "Änderung\nmit Details");
            assert_eq!(wert["revision"], 1);
            let mut karte = zustand.warteschlange.innere.lock().await;
            let q = karte.get_mut(&chain).expect("Queue");
            assert_eq!(
                q.eintraege.iter().map(|e| e.id).collect::<Vec<_>>(),
                [2, 1, 3]
            );
            let gespeichert = &q.eintraege[1];
            assert_eq!(gespeichert.formular.attachments, ["bild.png"]);
            assert_eq!(gespeichert.formular.notes, ["wissen.md"]);
            assert_eq!(gespeichert.formular.modell.as_deref(), Some("gpt-6.1-sol"));
            assert_eq!(gespeichert.ansicht.prompt_preview, "Änderung mit Details");
            q.eintraege.remove(1);
            drop(karte);
            let antwort = warteschlange_eintrag_bearbeiten(
                State(zustand.clone()),
                AxumPfad((chain.clone(), 1)),
                Ok(Json(WarteschlangenBearbeitung {
                    prompt: "zu spät".to_owned(),
                    revision: 1,
                })),
            )
            .await;
            assert_eq!(antwort.status(), StatusCode::NOT_FOUND);
        });
    }

    #[test]
    fn folge_formular_parsen_und_deny_unknown_fields() {
        let ok: FolgeFormular = serde_json::from_value(json!({
            "prompt": "weiter",
            "backend": "codex",
            "model": "gpt-5",
            "effort": "high",
            "enqueue": true
        }))
        .expect("gueltiges FolgeFormular");
        assert_eq!(ok.backend.as_deref(), Some("codex"));
        assert_eq!(ok.modell.as_deref(), Some("gpt-5"));
        assert_eq!(ok.effort.as_deref(), Some("high"));
        assert!(ok.enqueue);
        assert!(!ok.interrupt);

        let interrupt_form: FolgeFormular = serde_json::from_value(json!({
            "prompt": "sofort",
            "interrupt": true
        }))
        .expect("interrupt FolgeFormular");
        assert!(interrupt_form.interrupt);
        assert!(!interrupt_form.enqueue);

        let minimal: FolgeFormular =
            serde_json::from_value(json!({"prompt": "nur text"})).expect("minimal");
        assert!(!minimal.enqueue);
        assert!(!minimal.interrupt);
        assert!(minimal.backend.is_none());
        assert!(minimal.modell.is_none());

        let unbekannt: Result<FolgeFormular, _> =
            serde_json::from_value(json!({"prompt": "x", "unbekanntes_feld": 1}));
        assert!(unbekannt.is_err(), "deny_unknown_fields muss greifen");
    }

    #[test]
    fn folge_plan_behaelt_resume_bei_modell_und_effort_wechsel_auf_cli_backends() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for (backend, alt_modell, neu_modell, effort) in [
            ("claude", "claude-haiku-5-5", "claude-sonnet-5-5", "high"),
            (
                "agy",
                "gemini-pro-orchestrator-neon",
                "gemini-4-neon-high",
                "medium",
            ),
        ] {
            let rid = RunId::neu().unwrap();
            let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
            test_lauf_erzeugen(
                &ledger,
                &rid,
                backend,
                Some(alt_modell),
                Some("sess_11111111111111111111111111111111"),
                &cwd,
                "Erste Frage",
                Some("Erste Antwort"),
                None,
            );
            drop(ledger);
            let formular: FolgeFormular = serde_json::from_value(json!({
                "prompt": "Nachfrage",
                "model": neu_modell,
                "effort": effort
            }))
            .unwrap();
            let plan = laufzeit
                .block_on(folge_plan_mit_home(
                    &zustand,
                    &rid,
                    rid.as_str(),
                    &formular,
                    "/api/runs/test/follow-up",
                    Some(&home),
                ))
                .expect("Plan");
            assert_eq!(plan.backend.name(), backend);
            assert_eq!(plan.modell.as_deref(), Some(neu_modell));
            assert_eq!(plan.effort.as_deref(), Some(effort));
            assert_eq!(
                plan.resume.as_deref(),
                Some("sess_11111111111111111111111111111111")
            );
            assert_eq!(plan.folgt_auf.as_deref(), Some(rid.as_str()));
            assert!(!plan.prompt_stdin);
        }

        // Codex mit effort + resume (ohne Modellliste in Temp-HOME bleibt model None oder geerbt).
        let rid = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &rid,
            "codex",
            Some("gpt-5"),
            Some("sess_22222222222222222222222222222222"),
            &cwd,
            "Codex Frage",
            Some("Codex Antwort"),
            None,
        );
        drop(ledger);
        let formular: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Codex weiter",
            "effort": "xhigh"
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &rid,
                rid.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Codex Plan");
        assert_eq!(plan.backend, Backend::Codex);
        assert_eq!(plan.effort.as_deref(), Some("xhigh"));
        assert_eq!(
            plan.resume.as_deref(),
            Some("sess_22222222222222222222222222222222")
        );
    }

    #[test]
    fn folge_plan_loest_agy_basismodell_mit_effort_auf_und_lehnt_falsche_stufe_ab() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let rid = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &rid,
            "agy",
            Some("gemini-pro-orchestrator-neon"),
            Some("sess_33333333333333333333333333333333"),
            &cwd,
            "Agy Frage",
            Some("Agy Antwort"),
            None,
        );
        drop(ledger);

        let ok_form: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Weiter",
            "model": "gemini-4-neon",
            "effort": "high"
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &rid,
                rid.as_str(),
                &ok_form,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("agy Basismodell Plan");
        assert_eq!(plan.backend, Backend::Agy);
        assert_eq!(plan.modell.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(plan.effort.as_deref(), Some("high"));

        let bad_form: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Weiter",
            "model": "gemini-4-neon",
            "effort": "max"
        }))
        .unwrap();
        let err = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &rid,
                rid.as_str(),
                &bad_form,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .err()
            .expect("max muss fuer gemini-4-neon abgelehnt werden");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn folge_plan_backend_und_provider_modellwechsel_nutzen_bereinigte_kontext_bruecke() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(daten.join("sessions")).unwrap();
        let session = "sess_33333333333333333333333333333333";
        std::fs::write(daten.join("sessions").join(format!("{session}.json")), "{}").unwrap();

        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Vorlauf mit Anhang, work-Notiz und withheld_notes.
        let body = "[Notiz work/geheim.md]\nSTRENG_GEHEIM_WORK\n";
        let body_hash = kalnor_protocol::kanonisch::sha256_hex(body.as_bytes());
        let vorlauf_prompt = format!(
            "Analysiere das Log\n\n--- KALNOR-ANHAENGE [\"geheim.txt\"] ---\n[Anhang 1: geheim.txt]\nALTE_ANHANG_DATEN\n[Ende Anhang 1]\n--- ENDE KALNOR-ANHAENGE ---\n\n--- KALNOR-NOTIZEN {{\"notes\":[{{\"id\":\"work/geheim.md\",\"title\":\"Work\",\"visibility\":\"arbeit\"}}],\"withheld_notes\":[{{\"id\":\"private/vault.md\",\"title\":\"GEHEIMER_VAULT_TITEL\",\"visibility\":\"privat\"}}],\"body_sha256\":\"{body_hash}\"}} ---\n{body}--- ENDE KALNOR-NOTIZEN ---"
        );

        let r1 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_claude_1"),
            &cwd,
            &vorlauf_prompt,
            Some("Hier ist meine erste Analyse."),
            None,
        );
        drop(ledger);

        // 1. Backend-Wechsel claude -> codex, agy, deepseek
        let codex_erwartet = laufzeit.block_on(async {
            let m = modelle::modelle_fuer(Backend::Codex, &zustand.preise).await;
            modelle::standard_oder_erstes(&m)
        });
        for (ziel, erwartet_modell) in [
            ("codex", codex_erwartet.as_deref()),
            ("agy", Some("gemini-pro-orchestrator-neon")),
            ("deepseek", Some("deepseek-flash")),
        ] {
            let formular: FolgeFormular = serde_json::from_value(json!({
                "prompt": "Fuehre das weiter",
                "backend": ziel
            }))
            .unwrap();
            let plan = laufzeit
                .block_on(folge_plan_mit_home(
                    &zustand,
                    &r1,
                    r1.as_str(),
                    &formular,
                    "/api/runs/test/follow-up",
                    Some(&home),
                ))
                .expect("Backend-Wechsel");
            assert!(plan.resume.is_none(), "{ziel} darf kein --resume haben");
            assert_eq!(plan.folgt_auf.as_deref(), Some(r1.as_str()));
            assert!(plan.prompt_stdin, "{ziel} braucht prompt_stdin");
            assert_eq!(plan.backend.name(), ziel);
            assert_eq!(plan.modell.as_deref(), erwartet_modell);
            assert!(plan.prompt.contains("Analysiere das Log"));
            assert_eq!(
                plan.prompt.contains("Hier ist meine erste Analyse."),
                ziel != "deepseek"
            );
            assert!(plan.prompt.contains("Fuehre das weiter"));
            assert!(!plan.prompt.contains("STRENG_GEHEIM_WORK"));
            assert!(!plan.prompt.contains("GEHEIMER_VAULT_TITEL"));
            assert!(!plan.prompt.contains("private/vault.md"));
            assert!(!plan.prompt.contains("ALTE_ANHANG_DATEN"));
            assert!(!plan.prompt.contains("KALNOR-NOTIZEN"));
            assert!(!plan.prompt.contains("KALNOR-ANHAENGE"));
        }

        // Auch die naechste Antwort derselben Sitzung kann die Notiz zitieren,
        // obwohl der zugehoerige Auftrag selbst keinen Notizblock mehr hat.
        let fortsetzung = RunId::neu().unwrap();
        let r2 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &fortsetzung,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_claude_1"),
            &cwd,
            "Bitte genauer",
            Some("ZITAT_DER_NOTIZ"),
            Some(r1.as_str()),
        );
        // 2. Provider-Lauf: gleiches Modell -> --resume; anderes Modell -> Bruecke ohne --resume
        test_lauf_erzeugen(
            &ledger,
            &r2,
            "deepseek",
            Some("deepseek-flash"),
            Some(session),
            &cwd,
            "DeepSeek Start",
            Some("DeepSeek Antwort"),
            Some(fortsetzung.as_str()),
        );
        drop(ledger);

        let gleich: FolgeFormular =
            serde_json::from_value(json!({"prompt": "gleiches Modell"})).unwrap();
        let plan_gleich = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r2,
                r2.as_str(),
                &gleich,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Provider gleiches Modell");
        assert_eq!(plan_gleich.resume.as_deref(), Some(session));
        assert!(!plan_gleich.prompt_stdin);

        let modell_wechsel: FolgeFormular = serde_json::from_value(json!({
            "prompt": "staerkeres Modell",
            "model": "deepseek-v4-pro"
        }))
        .unwrap();
        let plan_wechsel = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r2,
                r2.as_str(),
                &modell_wechsel,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Provider Modellwechsel");
        assert!(plan_wechsel.resume.is_none());
        assert_eq!(plan_wechsel.folgt_auf.as_deref(), Some(r2.as_str()));
        assert_eq!(plan_wechsel.modell.as_deref(), Some("deepseek-v4-pro"));
        assert!(plan_wechsel.prompt_stdin);
        assert!(plan_wechsel.prompt.contains("Analysiere das Log"));
        assert!(plan_wechsel.prompt.contains("Bitte genauer"));
        assert!(!plan_wechsel.prompt.contains("ZITAT_DER_NOTIZ"));
        assert!(plan_wechsel.prompt.contains("DeepSeek Antwort"));
        assert!(!plan_wechsel.prompt.contains("STRENG_GEHEIM_WORK"));
    }

    #[test]
    fn folge_plan_wechselt_bei_beschaedigter_sitzung_auf_kontext_bruecke() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let r1 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        ledger.anlegen(&r1).unwrap();
        for payload in [
            Payload::TaskSubmitted(kalnor_protocol::ereignis::AuftragEingereicht {
                prompt: "Analysiere den Fehler".to_owned(),
                parent_run_id: None,
                access: None,
            }),
            Payload::RunStarted(kalnor_protocol::ereignis::LaufGestartet {
                backend: "agy".to_owned(),
                session_id: kalnor_protocol::Wert::Bekannt("conv-kaputt".to_owned()),
                model: kalnor_protocol::Wert::Bekannt("claude-opus-5-5-high".to_owned()),
                cwd: kalnor_protocol::Wert::Bekannt(cwd.display().to_string()),
                server: None,
                server_kind: None,
                mcp: None,
                mcp_write: None,
                allow_risk: None,
                skills: None,
                workcopy_id: None,
                effort: Some("high".to_owned()),
                reasoning: None,
            }),
            Payload::RunFinished(kalnor_protocol::ereignis::LaufBeendet {
                status: kalnor_protocol::ereignis::LaufEndStatus::Error,
                exit_code: Some(3),
                signal: None,
                detail: kalnor_protocol::Wert::Bekannt(
                    "exit code 3: context window exceeded".to_owned(),
                ),
                reported_cost_micro_usd: None,
                failure: Some(kalnor_protocol::LaufFehler::neu(
                    kalnor_protocol::FehlerKlasse::ContextLength,
                    "agy",
                )),
            }),
        ] {
            let e = kalnor_protocol::NeuesEreignis {
                schema_version: 0,
                ts: "2026-12-22T10:20:00Z".to_owned(),
                actor_id: "test".to_owned(),
                payload,
            };
            ledger.anhaengen(&r1, &e).unwrap();
        }
        let lease = ledger.lease_uebernehmen(&r1, "owner", 60_000).unwrap();
        let rev1 = ledger
            .uebergang(&r1, "starting", 0, lease.epoche, "owner")
            .unwrap();
        let rev2 = ledger
            .uebergang(&r1, "running", rev1, lease.epoche, "owner")
            .unwrap();
        ledger
            .uebergang(&r1, "failed", rev2, lease.epoche, "owner")
            .unwrap();
        drop(ledger);

        let formular: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Versuch es sauber weiter"
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r1,
                r1.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Folgeplan trotz beschaedigter Sitzung");
        assert!(
            plan.resume.is_none(),
            "bei beschaedigter Sitzung darf kein --resume auf die kaputte Session laufen"
        );
        assert!(
            plan.prompt_stdin,
            "Kontextbruecke muss per stdin uebergeben werden"
        );
        assert!(plan.prompt.contains("Analysiere den Fehler"));
    }

    #[test]
    fn folge_plan_mit_compact_startet_frische_sitzung_mit_kontext_bruecke() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let r1 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_claude_gesund"),
            &cwd,
            "Baue das Modul",
            Some("Modul fertig gebaut."),
            None,
        );
        drop(ledger);

        let formular: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Fasse den Stand zusammen",
            "compact": true
        }))
        .unwrap();
        let plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r1,
                r1.as_str(),
                &formular,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Compact-Folgeplan");
        assert!(
            plan.resume.is_none(),
            "bei compact=true darf kein --resume auf die alte Session laufen"
        );
        assert_eq!(plan.folgt_auf.as_deref(), Some(r1.as_str()));
        assert!(
            plan.prompt_stdin,
            "Kontextbruecke muss per stdin uebergeben werden"
        );
        assert!(plan.prompt.contains("Baue das Modul"));
        assert!(plan.prompt.contains("Modul fertig gebaut."));
        assert!(plan.prompt.contains("[Komprimierung]"));
        assert!(plan.prompt.contains("Fasse den Stand zusammen"));
    }

    #[test]
    fn baue_gespraechskontext_startet_ab_letztem_compact_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();

        let r1 = RunId::neu().unwrap();
        let r2 = RunId::neu().unwrap();
        let r3 = RunId::neu().unwrap();
        let r4 = RunId::neu().unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s1"),
            &cwd,
            "ALTER_AUFTRAG_EINS",
            Some("ALTE_ANTWORT_EINS"),
            None,
        );
        let compact1_prompt = format!(
            "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit claude]{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\nSession komprimieren"
        );
        test_lauf_erzeugen(
            &ledger,
            &r2,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s2"),
            &cwd,
            &compact1_prompt,
            Some("ERSTE_KOMPAKTE_ZUSAMMENFASSUNG"),
            Some(r1.as_str()),
        );
        let compact2_prompt = format!(
            "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit claude]{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\nSession komprimieren"
        );
        test_lauf_erzeugen(
            &ledger,
            &r3,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s3"),
            &cwd,
            &compact2_prompt,
            Some("ZWEITE_AKTUELLE_ZUSAMMENFASSUNG"),
            Some(r2.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &r4,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s3"),
            &cwd,
            "NEUER_AUFTRAG_NACH_COMPACT",
            Some("NEUE_ANTWORT_NACH_COMPACT"),
            Some(r3.as_str()),
        );

        let kette = vec![
            r1.as_str().to_owned(),
            r2.as_str().to_owned(),
            r3.as_str().to_owned(),
            r4.as_str().to_owned(),
        ];
        let kontext =
            baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
        assert!(!kontext.contains("ALTER_AUFTRAG_EINS"));
        assert!(!kontext.contains("ALTE_ANTWORT_EINS"));
        assert!(!kontext.contains("ERSTE_KOMPAKTE_ZUSAMMENFASSUNG"));
        assert!(kontext.contains("ZWEITE_AKTUELLE_ZUSAMMENFASSUNG"));
        assert!(kontext.contains("NEUER_AUFTRAG_NACH_COMPACT"));
        assert!(kontext.contains("NEUE_ANTWORT_NACH_COMPACT"));
        assert!(!ist_compact_auftrag(
            "Normaler Text mit [Komprimierung] darin"
        ));
        // Ein normaler Backend-Wechsel-Prompt, dessen frueherer Verlauf den String
        // `\n\n[Komprimierung] ` enthaelt, darf NICHT faelschlich als Compact gelten.
        let gefaelschte_bruecke = format!(
            "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit codex]\n\nNutzer: Test\n\n[Komprimierung] bitte erklaeren\nAssistent: OK\n\n{KONTEXT_ANFRAGE_MARKE}\nNormale Frage"
        );
        assert!(!ist_compact_auftrag(&gefaelschte_bruecke));
        assert!(ist_compact_auftrag(&compact2_prompt));
    }

    #[test]
    fn folge_plan_mit_skip_context_sendet_ohne_verlauf() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let r1 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "local",
            Some("ollama/qwen"),
            Some("sess_11111111111111111111111111111111"),
            &cwd,
            "GEHEIMER_LOKALER_ENTWURF",
            Some("VERTRAULICHE_LOKALE_ANTWORT"),
            None,
        );
        drop(ledger);

        let ohne_verlauf: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Frische Online-Frage",
            "backend": "claude",
            "skip_context": true
        }))
        .unwrap();
        let plan_ohne = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r1,
                r1.as_str(),
                &ohne_verlauf,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Folgeplan mit skip_context");
        assert!(plan_ohne.resume.is_none());
        assert_eq!(plan_ohne.folgt_auf.as_deref(), Some(r1.as_str()));
        assert_eq!(plan_ohne.prompt, "Frische Online-Frage");
        assert!(!plan_ohne.prompt.contains("GEHEIMER_LOKALER_ENTWURF"));
        assert!(!plan_ohne.prompt.contains("VERTRAULICHE_LOKALE_ANTWORT"));
        assert!(!plan_ohne.prompt.contains(KONTEXT_KOPF_PRAEFIX));

        let mit_verlauf: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Online-Frage mit Kontext",
            "backend": "claude",
            "skip_context": false
        }))
        .unwrap();
        let plan_mit = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r1,
                r1.as_str(),
                &mit_verlauf,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Folgeplan ohne skip_context");
        assert!(plan_mit.prompt.contains("GEHEIMER_LOKALER_ENTWURF"));
        assert!(plan_mit.prompt.contains("VERTRAULICHE_LOKALE_ANTWORT"));

        // Auch bei einem spaeteren Backend-Wechsel (z. B. claude -> codex) nach einem
        // `skip_context`-Start darf der zurueckgehaltene lokale Verlauf nicht abfliessen.
        let r2_ohne = RunId::neu().unwrap();
        let r2_mit = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r2_ohne,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_22222222222222222222222222222222"),
            &cwd,
            &plan_ohne.prompt,
            Some("ONLINE_ANTWORT_OHNE_VERLAUF"),
            Some(r1.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &r2_mit,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_33333333333333333333333333333333"),
            &cwd,
            &plan_mit.prompt,
            Some("ONLINE_ANTWORT_MIT_VERLAUF"),
            Some(r1.as_str()),
        );

        let kontext_nach_skip = baue_gespraechskontext(
            &ledger,
            &[r1.as_str().to_owned(), r2_ohne.as_str().to_owned()],
            Backend::Codex,
            Some("gpt-5"),
        )
        .unwrap();
        assert!(!kontext_nach_skip.contains("GEHEIMER_LOKALER_ENTWURF"));
        assert!(!kontext_nach_skip.contains("VERTRAULICHE_LOKALE_ANTWORT"));
        assert!(kontext_nach_skip.contains("Frische Online-Frage"));
        assert!(kontext_nach_skip.contains("ONLINE_ANTWORT_OHNE_VERLAUF"));

        let kontext_nach_mit = baue_gespraechskontext(
            &ledger,
            &[r1.as_str().to_owned(), r2_mit.as_str().to_owned()],
            Backend::Codex,
            Some("gpt-5"),
        )
        .unwrap();
        assert!(kontext_nach_mit.contains("GEHEIMER_LOKALER_ENTWURF"));
        assert!(kontext_nach_mit.contains("ONLINE_ANTWORT_MIT_VERLAUF"));
    }

    #[test]
    fn local_only_sperrt_folge_und_fork_auf_online_backends() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::create_dir_all(daten.join("sessions")).unwrap();
        std::fs::write(
            daten.join("sessions/sess_22222222222222222222222222222222.json"),
            "{}",
        )
        .unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let r1 = RunId::neu().unwrap();
        let r2 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "local",
            Some("ollama/qwen"),
            Some("sess_11111111111111111111111111111111"),
            &cwd,
            "VERTRAULICHER_START",
            Some("LOKALE_ANTWORT_1"),
            None,
        );
        test_lauf_erzeugen(
            &ledger,
            &r2,
            "local",
            Some("ollama/qwen"),
            Some("sess_22222222222222222222222222222222"),
            &cwd,
            "LOKALE_FOLGE",
            Some("LOKALE_ANTWORT_2"),
            Some(r1.as_str()),
        );
        verwaltung::local_only_setzen(&daten, r1.as_str()).expect("local_only setzen");
        assert!(verwaltung::ist_local_only(&ledger, &daten, &r1).unwrap());
        assert!(verwaltung::ist_local_only(&ledger, &daten, &r2).unwrap());
        drop(ledger);

        // Detail- und Listen-JSON melden `local_only: true`.
        let detail = laeufe_api::detail_json(&zustand, &r2, r2.as_str(), None).unwrap();
        assert_eq!(detail["local_only"], json!(true));
        let liste = laeufe_api::laeufe_json(&zustand).unwrap();
        let zeile = liste
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["run_id"] == r2.as_str())
            .unwrap();
        assert_eq!(zeile["local_only"], json!(true));

        // Subscription- und External-Backends (auch mit skip_context) werden mit 409 abgelehnt.
        for (backend, skip_context) in [
            ("claude", false),
            ("claude", true),
            ("codex", false),
            ("deepseek", false),
            ("deepseek", true),
        ] {
            let form: FolgeFormular = serde_json::from_value(json!({
                "prompt": "Versuch online",
                "backend": backend,
                "skip_context": skip_context
            }))
            .unwrap();
            let err = laufzeit
                .block_on(folge_plan_mit_home(
                    &zustand,
                    &r2,
                    r2.as_str(),
                    &form,
                    "/api/runs/test/follow-up",
                    Some(&home),
                ))
                .err()
                .expect("Online-Backend muss abgelehnt werden");
            assert_eq!(err.status(), StatusCode::CONFLICT, "backend={backend}");
            let body = laufzeit
                .block_on(axum::body::to_bytes(err.into_body(), 4096))
                .unwrap();
            let val: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(val["code"], json!("local_only_locked"));
        }

        // Auch ein Fork auf ein Online-Backend wird hart abgelehnt.
        let vorgabe_r2 = FolgeVorgabe {
            backend: Backend::Lokal,
            modell: Some("ollama/qwen".to_owned()),
            effort: None,
            reasoning: None,
            service_tier: None,
            cwd: cwd.clone(),
            allgemein: false,
            werkzeuge: werkzeuge::WerkzeugWahl::default(),
            recherche_aktiv: false,
            hat_sitzung: true,
            sitzung_beschaedigt: false,
            session_id: Some("sess_22222222222222222222222222222222".to_owned()),
            letzter_lauf_id: r2.as_str().to_owned(),
            worktree: false,
            local_only: false,
        };
        let fork_online: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Fork online",
            "backend": "claude"
        }))
        .unwrap();
        let err_fork = laufzeit
            .block_on(folge_plan_aus_vorgabe_mit_modus(
                &zustand,
                &vorgabe_r2,
                true,
                &fork_online,
                "/api/runs/test/fork",
                true,
                FolgeModus::Fork {
                    eltern: Some(r1.as_str().to_owned()),
                    vorfahren: vec![r1.as_str().to_owned()],
                },
            ))
            .err()
            .expect("Fork auf Online-Backend muss abgelehnt werden");
        assert_eq!(err_fork.status(), StatusCode::CONFLICT);

        // Lokales Backend bleibt erlaubt.
        let lokal_form: FolgeFormular = serde_json::from_value(json!({
            "prompt": "Weiter lokal",
            "backend": "local"
        }))
        .unwrap();
        let ok_plan = laufzeit
            .block_on(folge_plan_mit_home(
                &zustand,
                &r2,
                r2.as_str(),
                &lokal_form,
                "/api/runs/test/follow-up",
                Some(&home),
            ))
            .expect("Lokal muss erlaubt bleiben");
        assert_eq!(ok_plan.backend, Backend::Lokal);
    }

    #[test]
    fn local_only_meta_sperrt_rein_lokal_und_verhindert_entsperren_oder_mischgespraech() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let r_lokal = RunId::neu().unwrap();
        let r_mix_1 = RunId::neu().unwrap();
        let r_mix_2 = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &r_lokal,
            "local",
            Some("ollama/qwen"),
            Some("s1"),
            &cwd,
            "Nur lokal",
            Some("OK"),
            None,
        );
        test_lauf_erzeugen(
            &ledger,
            &r_mix_1,
            "local",
            Some("ollama/qwen"),
            Some("s2"),
            &cwd,
            "Erst lokal",
            Some("OK"),
            None,
        );
        test_lauf_erzeugen(
            &ledger,
            &r_mix_2,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s3"),
            &cwd,
            "Dann online",
            Some("OK"),
            Some(r_mix_1.as_str()),
        );
        drop(ledger);

        // Rein lokales Gespraech laesst sich sperren.
        let resp_lock = laufzeit.block_on(verwaltung::meta(
            State(zustand.clone()),
            AxumPfad(r_lokal.as_str().to_owned()),
            Ok(Json(json!({ "local_only": true }))),
        ));
        assert_eq!(resp_lock.status(), StatusCode::OK);

        // Entsperren wird hart abgelehnt (409).
        let resp_unlock = laufzeit.block_on(verwaltung::meta(
            State(zustand.clone()),
            AxumPfad(r_lokal.as_str().to_owned()),
            Ok(Json(json!({ "local_only": false }))),
        ));
        assert_eq!(resp_unlock.status(), StatusCode::CONFLICT);

        // Gemischtes Gespraech (mit Online-Anteil) laesst sich nicht mehr sperren (409).
        let resp_mix = laufzeit.block_on(verwaltung::meta(
            State(zustand.clone()),
            AxumPfad(r_mix_1.as_str().to_owned()),
            Ok(Json(json!({ "local_only": true }))),
        ));
        assert_eq!(resp_mix.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn baue_gespraechskontext_kuerzt_aelteste_zuege_unter_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
        let r1 = RunId::neu().unwrap();
        let r2 = RunId::neu().unwrap();
        let r3 = RunId::neu().unwrap();
        let lang = "X".repeat(15_000);
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s1"),
            &cwd,
            "ERSTER_URALT_PROMPT",
            Some(&lang),
            None,
        );
        test_lauf_erzeugen(
            &ledger,
            &r2,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s1"),
            &cwd,
            "ZWEITER_PROMPT",
            Some(&lang),
            Some(r1.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &r3,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s1"),
            &cwd,
            "NEUESTER_PROMPT",
            Some("NEUESTE_ANTWORT"),
            Some(r2.as_str()),
        );
        let kette = vec![
            r1.as_str().to_owned(),
            r2.as_str().to_owned(),
            r3.as_str().to_owned(),
        ];
        let kontext =
            baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
        assert!(kontext.chars().count() <= MAX_KONTEXT_ZEICHEN);
        assert!(kontext.contains("NEUESTER_PROMPT"));
        assert!(kontext.contains("NEUESTE_ANTWORT"));
        assert!(!kontext.contains("ERSTER_URALT_PROMPT"));
        assert!(kontext.contains("ältere Züge gekürzt"));
    }

    #[test]
    fn folge_plan_ablehnt_ungueltige_backend_modell_effort_und_reasoning_felder() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = home.join("projekt");
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_app_state(&daten);
        let laufzeit = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let rid = RunId::neu().unwrap();
        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        test_lauf_erzeugen(
            &ledger,
            &rid,
            "claude",
            Some("claude-haiku-5-5"),
            Some("sess_44444444444444444444444444444444"),
            &cwd,
            "Start",
            Some("Antwort"),
            None,
        );
        drop(ledger);

        for fall in [
            json!({"prompt": "x", "backend": ""}),
            json!({"prompt": "x", "backend": "unbekannt"}),
            json!({"prompt": "x", "model": ""}),
            json!({"prompt": "x", "model": "gibt-es-nicht"}),
            json!({"prompt": "x", "effort": "ultra"}),
            json!({"prompt": "x", "backend": "codex", "effort": "max"}),
            json!({"prompt": "x", "backend": "deepseek", "effort": "low"}),
            json!({"prompt": "x", "reasoning": "low"}),
        ] {
            let formular: FolgeFormular = serde_json::from_value(fall.clone()).unwrap();
            let err = laufzeit
                .block_on(folge_plan_mit_home(
                    &zustand,
                    &rid,
                    rid.as_str(),
                    &formular,
                    "/api/runs/test/follow-up",
                    Some(&home),
                ))
                .err()
                .unwrap_or_else(|| panic!("400 erwartet fuer {fall}"));
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{fall}");
        }
    }

    #[test]
    fn baue_gespraechskontext_filtert_geheimnisse_aus_nutzer_und_assistent() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
        let r1 = RunId::neu().unwrap();
        let sk_geheim = ["sk", "-", "secret1234567890abcdef"].concat();
        let bearer_geheim = "tok_0123456789abcdefghijABCDEFGHIJ";
        let env_geheim = "ds_secret_value_12345678";
        let nutzer_text = format!(
            "Nutze {sk_geheim} und Authorization: Bearer {bearer_geheim} sowie DEEPSEEK_API_KEY={env_geheim}"
        );
        let assistent_text = format!(
            "Ergebnis mit {sk_geheim} und Bearer {bearer_geheim} sowie DEEPSEEK_API_KEY={env_geheim}"
        );
        test_lauf_erzeugen(
            &ledger,
            &r1,
            "claude",
            Some("claude-haiku-5-5"),
            Some("s1"),
            &cwd,
            &nutzer_text,
            Some(&assistent_text),
            None,
        );
        let kette = vec![r1.as_str().to_owned()];
        let kontext =
            baue_gespraechskontext(&ledger, &kette, Backend::Codex, Some("gpt-5")).unwrap();
        assert!(!kontext.contains(&sk_geheim), "{kontext}");
        assert!(!kontext.contains(bearer_geheim), "{kontext}");
        assert!(!kontext.contains(env_geheim), "{kontext}");
        assert!(kontext.contains("[geschwärzt:"), "{kontext}");
    }

    #[test]
    fn sofort_senden_ergaenzt_die_eigentliche_eingabe() {
        let vorher = format!(
            "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt]\n\nAlte Antwort\n\n{KONTEXT_ANFRAGE_MARKE}\nOriginalauftrag\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\nAlter Anhang\n--- ENDE KALNOR-ANHAENGE ---"
        );
        assert_eq!(
            auftrag_ergaenzen(&vorher, "Zusatz"),
            "Originalauftrag\n\nErgänzung:\nZusatz"
        );
        assert_eq!(auftrag_ergaenzen(&vorher, ""), "Originalauftrag");
        assert_eq!(auftrag_ergaenzen("", "Zusatz"), "Zusatz");
    }

    #[test]
    fn sofort_senden_behaelt_bisherige_ergaenzungen() {
        let erster_ersatz = auftrag_ergaenzen("Originalauftrag", "Erste Ergänzung");
        assert_eq!(
            auftrag_ergaenzen(&erster_ersatz, "Zweite Ergänzung"),
            "Originalauftrag\n\nErgänzung:\nErste Ergänzung\n\nErgänzung:\nZweite Ergänzung"
        );
    }

    #[test]
    fn bereinige_benutzer_prompt_trennt_an_letzter_anfrage_marke() {
        let prompt = format!(
            "{KONTEXT_KOPF_PRAEFIX}neuer Abschnitt mit deepseek]\n\nNutzer: Erste Frage\nAssistent: Text mit\n{KONTEXT_ANFRAGE_MARKE}\nim Verlauf\n\n{KONTEXT_ANFRAGE_MARKE}\nEigentliche neue Frage"
        );
        assert_eq!(verlaufsauftrag(&prompt).eingabe, "Eigentliche neue Frage");
    }

    #[test]
    fn bereinige_benutzer_prompt_entfernt_projekt_kontext_block() {
        let mit_kontext = verwaltung::projekt_kontext_anhaengen(
            "Bitte baue Feature X".to_owned(),
            "Nutze immer cargo fmt",
        );
        assert_eq!(
            verlaufsauftrag(&mit_kontext).eingabe,
            "Bitte baue Feature X"
        );
    }

    #[test]
    fn wiederholen_export_und_kontext_nutzen_nur_die_eingabe() {
        let dir = tempfile::tempdir().unwrap();
        let zustand = test_app_state(dir.path());
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).unwrap();
        for kombination in 0..8 {
            let id = RunId::neu().unwrap();
            let eingabe = "  Meine Frage\nmit Umbruch  ";
            let mut roh = eingabe.to_owned();
            let mit_anhang = kombination & 1 != 0;
            let mit_projekt = kombination & 2 != 0;
            let mit_notiz = kombination & 4 != 0;
            if mit_anhang {
                roh.push_str("\n\n--- KALNOR-ANHAENGE [\"alt.txt\"] ---\nALTER_ANHANG\n--- ENDE KALNOR-ANHAENGE ---");
            }
            if mit_projekt {
                roh = verwaltung::projekt_kontext_anhaengen(
                    roh,
                    "ALTES_PROJEKT\n\n--- KALNOR-PROJEKT-KONTEXT ---\nWeiter",
                );
            }
            if mit_notiz {
                roh.push_str("\n\n--- KALNOR-NOTIZEN {\"notes\":[{\"id\":\"work/notiz.md\",\"title\":\"Titel\",\"visibility\":\"firma\"}]} ---\nALTE_NOTIZ\n--- ENDE KALNOR-NOTIZEN ---");
            }
            test_lauf_erzeugen(
                &ledger,
                &id,
                "claude",
                None,
                None,
                dir.path(),
                &roh,
                None,
                None,
            );
            let detail = detail_json(&zustand, &id, id.as_str(), None).unwrap();
            assert_eq!(detail["task"], eingabe, "Kombination {kombination}");
            assert_eq!(
                detail["attachments"].as_array().unwrap().len(),
                usize::from(mit_anhang)
            );
            assert_eq!(detail.get("notes").is_some(), mit_notiz);
            let kette = vec![id.to_string()];
            let kontext = baue_gespraechskontext(&ledger, &kette, Backend::Codex, None).unwrap();
            let export = crate::ergebnisse::konversation_markdown(&ledger, &kette).unwrap();
            for text in [kontext, export] {
                assert!(text.contains(eingabe.trim()), "{text}");
                for alt in ["ALTER_ANHANG", "ALTES_PROJEKT", "ALTE_NOTIZ", "KALNOR-"] {
                    assert!(!text.contains(alt), "{text}");
                }
            }
        }
    }

    #[test]
    fn kette_und_zweige_loest_branches_und_gewaehlten_zweig_auf() {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ledger = SqliteLedger::oeffnen(dir.path().join("ledger.sqlite")).expect("ledger");

        let r1 = RunId::parse("run_00000000000000000000000000000010").expect("r1");
        let r2a = RunId::parse("run_00000000000000000000000000000011").expect("r2a");
        let r3a = RunId::parse("run_00000000000000000000000000000012").expect("r3a");
        let r2b = RunId::parse("run_00000000000000000000000000000013").expect("r2b");
        let fremd = RunId::parse("run_00000000000000000000000000000099").expect("fremd");

        test_lauf_erzeugen(
            &ledger, &r1, "claude", None, None, &cwd, "Wurzel", None, None,
        );
        test_lauf_erzeugen(
            &ledger,
            &r2a,
            "claude",
            None,
            None,
            &cwd,
            "Erster Zweig mit sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz1234567890",
            None,
            Some(r1.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &r3a,
            "claude",
            None,
            None,
            &cwd,
            "Weiter auf erstem Zweig",
            None,
            Some(r2a.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &r2b,
            "claude",
            None,
            None,
            &cwd,
            "Zweiter Zweig",
            None,
            Some(r1.as_str()),
        );
        test_lauf_erzeugen(
            &ledger,
            &fremd,
            "claude",
            None,
            None,
            &cwd,
            "Anderes Gespraech",
            None,
            None,
        );

        // Ohne ?branch: abwaertskompatibel juengster Zweig [r1, r2b]
        let (kette_standard, branches) = kette_und_zweige(&ledger, &r1, None).expect("standard");
        assert_eq!(kette_standard, vec![r1.as_str(), r2b.as_str()]);
        assert_eq!(branches.len(), 2);
        assert_eq!(branches[0].parent_run_id, r1.as_str());
        assert_eq!(branches[0].run_id, r2a.as_str());
        assert_eq!(branches[0].index, 1);
        assert_eq!(branches[0].total, 2);
        assert!(
            !branches[0].title_preview.contains("sk-ant-api03-"),
            "Geheimnis im title_preview muss gefiltert sein"
        );
        assert_eq!(branches[1].run_id, r2b.as_str());
        assert_eq!(branches[1].index, 2);
        assert_eq!(branches[1].total, 2);

        // Mit ?branch=r2a: folgt dem aelteren Zweig bis r3a
        let (kette_a, branches_a) = kette_und_zweige(&ledger, &r1, Some(&r2a)).expect("zweig a");
        assert_eq!(kette_a, vec![r1.as_str(), r2a.as_str(), r3a.as_str()]);
        assert_eq!(branches_a, branches);

        // Fremder Zweig wird mit Ungueltig abgelehnt
        assert!(matches!(
            kette_und_zweige(&ledger, &r1, Some(&fremd)),
            Err(DetailFehler::Ungueltig(_))
        ));
    }

    #[test]
    fn inbox_route_wird_geheimnisgefiltert() {
        assert!(anzeige_wird_gefiltert("/api/inbox"));
    }

    #[cfg(unix)]
    #[test]
    fn bereinige_geloeschten_exe_pfad_nutzt_neues_binary_bei_deleted_suffix() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let binary = tmp.path().join("kalnor");
        std::fs::write(&binary, b"bin").expect("write");

        let geloescht = tmp.path().join("kalnor (deleted)");
        assert_eq!(bereinige_geloeschten_exe_pfad(geloescht), binary);

        let fehlt_geloescht = tmp.path().join("fehlt (deleted)");
        assert_eq!(
            bereinige_geloeschten_exe_pfad(fehlt_geloescht.clone()),
            fehlt_geloescht
        );

        assert_eq!(bereinige_geloeschten_exe_pfad(binary.clone()), binary);
    }

    #[test]
    fn lauf_cache_invalidiert_bei_neuem_event_und_session_loeschung() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let daten = tmp.path().join("daten");
        let projekt = tmp.path().join("projekt");
        std::fs::create_dir_all(daten.join("sessions")).expect("sessions");
        std::fs::create_dir_all(&projekt).expect("projekt");

        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("ledger");
        let rid = RunId::parse("run_90000000000000000000000000000001").expect("rid");
        let sess = "01950000-0000-7000-8000-000000000001";
        test_lauf_erzeugen(
            &ledger,
            &rid,
            "deepseek",
            None,
            Some(sess),
            &projekt,
            "Cache Test",
            Some("erste antwort"),
            None,
        );
        let session_datei = daten.join("sessions").join(format!("{sess}.json"));
        std::fs::write(&session_datei, "{}").expect("session file");

        let zustand = test_app_state(&daten);

        // 1. Kaltstart fuellt LaufCache
        let liste1 = laeufe_json(&zustand).expect("laeufe 1");
        let arr1 = liste1.as_array().expect("array");
        assert_eq!(arr1.len(), 1);
        assert_eq!(arr1[0]["last_answer"], "erste antwort");
        assert_eq!(arr1[0]["resumable"], true);
        assert_eq!(arr1[0]["pending_changes"], 0);

        // 2. Zweiter Aufruf bedient sich aus warmem Cache und erkennt Session-Loeschung sofort
        std::fs::remove_file(&session_datei).expect("remove session");
        let liste2 = laeufe_json(&zustand).expect("laeufe 2");
        let arr2 = liste2.as_array().expect("array 2");
        assert_eq!(arr2[0]["resumable"], false);
        assert_eq!(arr2[0]["last_answer"], "erste antwort");

        // 3. Neues Event im Ledger erhoeht max_seq -> Cache erkennt Aenderung sofort
        ledger
            .anhaengen(
                &rid,
                &kalnor_protocol::NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-10-01T10:05:00.000Z".to_owned(),
                    actor_id: "claude".to_owned(),
                    payload: Payload::AssistantText(kalnor_protocol::ereignis::AssistentText {
                        text: "zweite antwort".to_owned(),
                        partial: None,
                    }),
                },
            )
            .expect("anhaengen");
        let liste3 = laeufe_json(&zustand).expect("laeufe 3");
        let arr3 = liste3.as_array().expect("array 3");
        assert_eq!(arr3[0]["last_answer"], "zweite antwort");
        assert_eq!(arr3[0]["last_event_at"], "2026-10-01T10:05:00.000Z");

        // 4. Inbox nutzt denselben Cache konsistent
        let ib = inbox::sammeln(&zustand, time::OffsetDateTime::now_utc()).expect("inbox");
        assert_eq!(ib.count, 0);
    }

    #[test]
    fn port_datei_loescht_nur_eigenen_port() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pfad = dir.path().join("port");
        std::fs::write(&pfad, "8741").expect("write");

        // Fremder Guard (18741) darf die Port-Datei von 8741 nicht loeschen.
        drop(PortDatei::neu(pfad.clone(), 18741));
        assert_eq!(std::fs::read_to_string(&pfad).expect("read"), "8741");

        // Eigener Guard (8741) entfernt sie.
        drop(PortDatei::neu(pfad.clone(), 8741));
        assert!(!pfad.exists());
    }
}
