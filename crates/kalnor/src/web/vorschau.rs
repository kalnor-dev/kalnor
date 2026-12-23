//! Vorschau: erzeugte Webseiten auf einem getrennten, eingesperrten Ursprung.
//!
//! Der Vorschau-Listener bindet nur an 127.0.0.1 und hat keine API-Routen.
//! Jede Unterhaltung bekommt ein eigenes Token im Hostnamen; der Zugriff
//! laeuft ueber `v-<token>.preview.localhost:<port>` und teilt weder
//! Cookies noch Speicher mit der Arbeitsflaeche.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use kalnor_arbeitskopie::{Arbeitskopie, ArbeitskopieFehler, LeseErgebnis};

use crate::konfig;
use kalnor_ledger::{EventStore, StateStore};
use kalnor_protokoll::RunId;

use super::{
    AppState, MAX_AUDIT_PFAD, audit_abgewiesen, audit_fehler, audit_json, json_fehler, kette_ids,
    kuerzen_zeichen, lauf_start, ledger_lesen, pruefe_cwd, zufalls_hex,
};

/// Ablauf einer Vorschau ohne Zugriff.
const VORSCHAU_DAUER: Duration = Duration::from_secs(60 * 60);
/// Hoechstens aktive Vorschauen.
const MAX_VORSCHAUEN: usize = 4;
/// Maximale Groesse einer ausgelieferten Datei.
const MAX_DATEIGROESSE: u64 = 32 * 1024 * 1024;
/// Hoechstens Eintraege in der Dateiliste.
const MAX_LISTE: usize = 50;
/// Hoechste Unterverzeichnis-Tiefe der Dateiliste.
const MAX_TIEFE: usize = 3;

const SKRIPTE_GESPERRT: &str = "Diese Unterhaltung ist als nur lokal eingestuft. Der Browser blockiert WebRTC nicht; mit Skripten könnte die Seite Daten ins Netz senden.";

const MELDUNG_HOST: &str = "ungültiger Host-Header";
const MELDUNG_UNBEKANNT: &str = "Vorschau unbekannt";
const MELDUNG_NICHT_GEFUNDEN: &str = "Datei nicht gefunden";
const MELDUNG_TYP: &str = "Dateityp nicht erlaubt";
const MELDUNG_SERVICE_WORKER: &str = "Service-Worker abgelehnt";
const MELDUNG_NUR_IM_RAHMEN: &str = "Nur im Rahmen verfügbar";
const MELDUNG_ZU_GROSS: &str = "Datei zu groß";
const MELDUNG_SERVERFEHLER: &str = "Serverfehler";
const MELDUNG_GESCHLOSSEN: &str = "Vorschau geschlossen";

/// Permission-Policy des Vorschau-Listeners: Kamera, Mikrofon, Standort,
/// USB, Serial, Bluetooth, HID, Zahlung, Bildschirmaufnahme und
/// Zwischenablage-Lesen sind gesperrt.
const VORSCHAU_PERMISSIONS: &str = "camera=(), microphone=(), geolocation=(), usb=(), serial=(), bluetooth=(), hid=(), payment=(), display-capture=(), clipboard-read=()";

/// Fehler der Vorschau.
#[derive(Debug)]
pub(super) enum VorschauFehler {
    PfadUngueltig,
    NichtGefunden,
    ZuGross,
    Lesen,
}

impl fmt::Display for VorschauFehler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VorschauFehler::PfadUngueltig => write!(f, "Vorschau: Pfad ungültig"),
            VorschauFehler::NichtGefunden => write!(f, "Vorschau: Datei nicht gefunden"),
            VorschauFehler::ZuGross => write!(f, "Vorschau: Datei zu groß"),
            VorschauFehler::Lesen => write!(f, "Vorschau: Datei nicht lesbar"),
        }
    }
}

/// Aktive Vorschauen: ein Eintrag je Unterhaltung.
#[derive(Clone)]
pub(super) struct Vorschauen {
    innere: Arc<Mutex<Vec<VorschauEintrag>>>,
    skriptwahl: Arc<Mutex<HashMap<String, bool>>>,
}

#[derive(Clone)]
pub(super) enum VorschauQuelle {
    Ordner(PathBuf),
    Arbeitskopie {
        daten: PathBuf,
        session: String,
        basis: PathBuf,
    },
}

struct VorschauEintrag {
    token: String,
    unterhaltung: String,
    quelle: VorschauQuelle,
    zuletzt: Instant,
    skripte_gesperrt: bool,
}

impl Vorschauen {
    pub(super) fn neu() -> Self {
        Self {
            innere: Arc::new(Mutex::new(Vec::new())),
            skriptwahl: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Liefert das Token der Unterhaltung, legt es notfalls an und raeumt
    /// abgelaufene Eintraege weg. Je Unterhaltung wird dasselbe Token
    /// wiederverwendet; hoechstens MAX_VORSCHAUEN bleiben aktiv.
    pub(super) fn token_fuer(
        &self,
        unterhaltung: &str,
        quelle: VorschauQuelle,
        skripte_gesperrt: bool,
    ) -> Result<String, String> {
        let Ok(mut liste) = self.innere.lock() else {
            return Err("Vorschau-Verwaltung nicht verfügbar".to_owned());
        };
        let jetzt = Instant::now();
        liste.retain(|eintrag| jetzt.duration_since(eintrag.zuletzt) < VORSCHAU_DAUER);
        if let Some(eintrag) = liste
            .iter_mut()
            .find(|eintrag| eintrag.unterhaltung == unterhaltung)
        {
            eintrag.quelle = quelle;
            eintrag.skripte_gesperrt = skripte_gesperrt;
            eintrag.zuletzt = jetzt;
            return Ok(eintrag.token.clone());
        }
        let token = zufalls_hex(16).map_err(|fehler| fehler.to_string())?;
        if liste.len() >= MAX_VORSCHAUEN
            && let Some(platz) = liste
                .iter()
                .enumerate()
                .min_by_key(|(_, eintrag)| eintrag.zuletzt)
                .map(|(index, _)| index)
        {
            liste.remove(platz);
        }
        liste.push(VorschauEintrag {
            token: token.clone(),
            unterhaltung: unterhaltung.to_owned(),
            quelle,
            zuletzt: jetzt,
            skripte_gesperrt,
        });
        Ok(token)
    }

    /// Liefert die Quelle zu einem bekannten Token und erneuert den Ablauf.
    pub(super) fn quelle(&self, token: &str) -> Option<(VorschauQuelle, bool)> {
        let Ok(mut liste) = self.innere.lock() else {
            return None;
        };
        let jetzt = Instant::now();
        liste.retain(|eintrag| jetzt.duration_since(eintrag.zuletzt) < VORSCHAU_DAUER);
        for eintrag in liste.iter_mut() {
            if kalnor_geheimnis::crypto::constant_time_eq(
                eintrag.token.as_bytes(),
                token.as_bytes(),
            ) {
                eintrag.zuletzt = jetzt;
                return Some((
                    eintrag.quelle.clone(),
                    !eintrag.skripte_gesperrt && self.skripte(&eintrag.unterhaltung),
                ));
            }
        }
        None
    }

    fn skripte(&self, unterhaltung: &str) -> bool {
        self.skriptwahl
            .lock()
            .ok()
            .and_then(|wahl| wahl.get(unterhaltung).copied())
            .unwrap_or(false)
    }

    fn waehle_skripte(&self, unterhaltung: &str, skripte: bool) -> Result<(), String> {
        let mut wahl = self
            .skriptwahl
            .lock()
            .map_err(|_| "Vorschau-Verwaltung nicht verfügbar".to_owned())?;
        wahl.insert(unterhaltung.to_owned(), skripte);
        Ok(())
    }

    /// Beendet die Vorschau einer Unterhaltung.
    pub(super) fn schliessen(&self, unterhaltung: &str) {
        let Ok(mut liste) = self.innere.lock() else {
            return;
        };
        liste.retain(|eintrag| eintrag.unterhaltung != unterhaltung);
    }
}

/// Baut den Router des Vorschau-Listeners: nur statische Dateien, keine API.
pub(super) fn router(zustand: AppState) -> Router {
    Router::new()
        .route("/{*pfad}", get(liefern))
        .route("/", get(liefern))
        .fallback(nicht_gefunden)
        .with_state(zustand.clone())
        .layer(middleware::from_fn_with_state(zustand, schutz))
}

/// Prueft Host-Muster und Token; die Quelle wandert in die Extensions.
async fn schutz(State(zustand): State<AppState>, mut anfrage: Request, next: Next) -> Response {
    let pfad = anfrage.uri().path().to_owned();
    let host = anfrage
        .headers()
        .get(header::HOST)
        .and_then(|wert| wert.to_str().ok());
    let token = match host.and_then(|wert| vorschau_host_token(wert, zustand.vorschau_port)) {
        Some(token) => token.to_owned(),
        None => {
            audit_abgewiesen_vorschau(
                &zustand,
                StatusCode::MISDIRECTED_REQUEST,
                "Vorschau-Host ungültig",
                &pfad,
            );
            return vorschau_abgewiesen(&zustand, StatusCode::MISDIRECTED_REQUEST, MELDUNG_HOST);
        }
    };
    let Some((quelle, skripte)) = zustand.vorschauen.quelle(&token) else {
        audit_abgewiesen_vorschau(
            &zustand,
            StatusCode::NOT_FOUND,
            "Vorschau-Token unbekannt",
            &pfad,
        );
        return vorschau_abgewiesen(&zustand, StatusCode::NOT_FOUND, MELDUNG_UNBEKANNT);
    };
    anfrage.extensions_mut().insert(quelle);
    let mut antwort = next.run(anfrage).await;
    setze_vorschau_header(antwort.headers_mut(), zustand.port, skripte);
    antwort
}

async fn liefern(State(zustand): State<AppState>, anfrage: Request) -> Response {
    let Some(quelle) = anfrage.extensions().get::<VorschauQuelle>().cloned() else {
        return vorschau_abgewiesen(&zustand, StatusCode::NOT_FOUND, MELDUNG_UNBEKANNT);
    };
    let pfad = anfrage.uri().path();
    let mut relativ = match relativer_pfad(pfad) {
        Ok(relativ) => relativ,
        Err(_) => {
            audit_abgewiesen_vorschau(&zustand, StatusCode::NOT_FOUND, "Pfad ungültig", pfad);
            return vorschau_abgewiesen(&zustand, StatusCode::NOT_FOUND, MELDUNG_NICHT_GEFUNDEN);
        }
    };
    if relativ.as_os_str().is_empty() {
        relativ = PathBuf::from("index.html");
    }

    if anfrage.headers().contains_key("service-worker") {
        audit_abgewiesen_vorschau(
            &zustand,
            StatusCode::FORBIDDEN,
            "Service-Worker-Anfrage",
            pfad,
        );
        return vorschau_abgewiesen(&zustand, StatusCode::FORBIDDEN, MELDUNG_SERVICE_WORKER);
    }

    let gelesen =
        tokio::task::spawn_blocking(move || match vorschau_datei_lesen(&quelle, &relativ) {
            Ok(bytes) => Ok((relativ, bytes)),
            Err(VorschauFehler::NichtGefunden) => {
                relativ.push("index.html");
                vorschau_datei_lesen(&quelle, &relativ).map(|bytes| (relativ, bytes))
            }
            Err(fehler) => Err(fehler),
        })
        .await;
    let (relativ, bytes) = match gelesen.unwrap_or(Err(VorschauFehler::Lesen)) {
        Ok(wert) => wert,
        Err(fehler) => {
            let (status, meldung) = fehler_zu_status(&fehler);
            audit_abgewiesen_vorschau(&zustand, status, &meldung, pfad);
            return vorschau_abgewiesen(&zustand, status, &meldung);
        }
    };

    let Some(endung) = dateiendung(&relativ) else {
        audit_abgewiesen_vorschau(&zustand, StatusCode::NOT_FOUND, "Datei ohne Endung", pfad);
        return vorschau_abgewiesen(&zustand, StatusCode::NOT_FOUND, MELDUNG_NICHT_GEFUNDEN);
    };
    let Some(inhaltstyp) = content_type(&endung) else {
        audit_abgewiesen_vorschau(
            &zustand,
            StatusCode::FORBIDDEN,
            "Endung nicht erlaubt",
            pfad,
        );
        return vorschau_abgewiesen(&zustand, StatusCode::FORBIDDEN, MELDUNG_TYP);
    };

    if matches!(endung.as_str(), "html" | "htm" | "svg" | "xml") {
        let dest_ok = anfrage
            .headers()
            .get("sec-fetch-dest")
            .and_then(|wert| wert.to_str().ok())
            == Some("iframe");
        let mode_gesetzt = anfrage.headers().contains_key("sec-fetch-mode");
        if !dest_ok || !mode_gesetzt {
            audit_abgewiesen_vorschau(
                &zustand,
                StatusCode::FORBIDDEN,
                "HTML außerhalb des Rahmens",
                pfad,
            );
            return vorschau_abgewiesen(&zustand, StatusCode::FORBIDDEN, MELDUNG_NUR_IM_RAHMEN);
        }
    }

    datei_antwort(bytes, inhaltstyp)
}

async fn nicht_gefunden() -> Response {
    json_fehler(StatusCode::NOT_FOUND, "Unknown route")
}

// ---------- Hauptserver-Routen ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VorschauFormular {
    #[serde(rename = "file")]
    datei: String,
    #[serde(rename = "scripts")]
    skripte: Option<bool>,
}

pub(super) async fn liste(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/preview");
    let (unterhaltung, quelle, gesperrt) = match vorschau_quelle_async(&zustand, &id, &pfad).await {
        Ok(wert) => wert,
        Err(antwort) => return antwort,
    };
    match html_dateien_async(quelle.clone()).await {
        Ok(dateien) => {
            Json(json!({"files": dateien, "scripts": !gesperrt && zustand.vorschauen.skripte(&unterhaltung), "scripts_blocked": gesperrt.then_some(SKRIPTE_GESPERRT)}))
                .into_response()
        }
        Err(fehler) => {
            audit_fehler(&zustand, "preview", &fehler.to_string(), Some(&pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

pub(super) async fn starten(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<VorschauFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/preview");
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "ungültiges JSON", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    let (unterhaltung, quelle, gesperrt) = match vorschau_quelle_async(&zustand, &id, &pfad).await {
        Ok(wert) => wert,
        Err(antwort) => return antwort,
    };
    if gesperrt && formular.skripte == Some(true) {
        audit_abgewiesen(&zustand, StatusCode::CONFLICT, "scripts_blocked", &pfad);
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": SKRIPTE_GESPERRT, "reason": "scripts_blocked", "code": "scripts_blocked"})),
        )
            .into_response();
    }
    let dateien = match html_dateien_async(quelle.clone()).await {
        Ok(dateien) => dateien,
        Err(fehler) => {
            audit_fehler(&zustand, "preview", &fehler.to_string(), Some(&pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
        }
    };
    if !dateien.iter().any(|eintrag| eintrag == &formular.datei) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "datei nicht in der Vorschau-Liste",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: datei");
    }
    if let Some(skripte) = formular.skripte
        && let Err(detail) = zustand.vorschauen.waehle_skripte(&unterhaltung, skripte)
    {
        audit_fehler(&zustand, "preview", &detail, Some(&pfad));
        return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
    }
    let skripte = !gesperrt && zustand.vorschauen.skripte(&unterhaltung);
    let token = match zustand
        .vorschauen
        .token_fuer(&unterhaltung, quelle, gesperrt)
    {
        Ok(token) => token,
        Err(detail) => {
            audit_fehler(&zustand, "preview", &detail, Some(&pfad));
            return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER);
        }
    };
    let url = format!(
        "http://v-{token}.preview.localhost:{}/{}",
        zustand.vorschau_port,
        pfad_kodieren(&formular.datei)
    );
    audit_json(
        &zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "preview_start",
            "result": "gestartet",
            "scripts": if skripte { "ja" } else { "nein" },
            "run_id": id,
            "file": kuerzen_zeichen(&formular.datei, MAX_AUDIT_PFAD),
        }),
    );
    Json(json!({"url": url, "files": dateien, "scripts": skripte})).into_response()
}

#[allow(clippy::result_large_err)]
pub(super) async fn schliessen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/preview/close");
    let lese_zustand = zustand.clone();
    let lese_id = id.clone();
    let lese_pfad = pfad.clone();
    let unterhaltung = match tokio::task::spawn_blocking(move || {
        vorschau_unterhaltung(&lese_zustand, &lese_id, &lese_pfad)
    })
    .await
    .unwrap_or_else(|_| {
        Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ))
    }) {
        Ok(unterhaltung) => unterhaltung,
        Err(antwort) => return antwort,
    };
    zustand.vorschauen.schliessen(&unterhaltung);
    audit_json(
        &zustand,
        json!({
            "ts": konfig::jetzt_ts(),
            "action": "preview_close",
            "result": "geschlossen",
            "run_id": id,
        }),
    );
    Json(json!({"result": MELDUNG_GESCHLOSSEN})).into_response()
}

async fn html_dateien_async(quelle: VorschauQuelle) -> Result<Vec<String>, VorschauFehler> {
    tokio::task::spawn_blocking(move || html_dateien(&quelle))
        .await
        .unwrap_or(Err(VorschauFehler::Lesen))
}

#[allow(clippy::result_large_err)]
async fn vorschau_quelle_async(
    zustand: &AppState,
    id: &str,
    pfad: &str,
) -> Result<(String, VorschauQuelle, bool), Response> {
    let zustand = zustand.clone();
    let id = id.to_owned();
    let pfad = pfad.to_owned();
    tokio::task::spawn_blocking(move || vorschau_quelle(&zustand, &id, &pfad))
        .await
        .unwrap_or_else(|_| {
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_SERVERFEHLER,
            ))
        })
}

/// Loest die Unterhaltung zu einer Lauf-ID auf.
#[allow(clippy::result_large_err)]
fn vorschau_unterhaltung(zustand: &AppState, id: &str, pfad: &str) -> Result<String, Response> {
    let (_, kette) = vorschau_kette(zustand, id, pfad)?;
    Ok(kette[0].clone())
}

#[allow(clippy::result_large_err)]
fn vorschau_kette(
    zustand: &AppState,
    id: &str,
    pfad: &str,
) -> Result<(kalnor_ledger::SqliteLedger, Vec<String>), Response> {
    let run_id = RunId::parse(id).map_err(|_| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "ungültige Lauf-ID", pfad);
        json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id")
    })?;
    let Some(ledger) = ledger_lesen(&zustand.daten).map_err(|detail| {
        audit_fehler(zustand, "preview", &detail, Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
    })?
    else {
        return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
    };
    if ledger.zustand(&run_id).is_err() {
        return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
    }
    let kette = kette_ids(&ledger, &run_id).map_err(|detail| {
        audit_fehler(zustand, "preview", &detail, Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
    })?;
    if kette.is_empty() {
        audit_fehler(zustand, "preview", "Unterhaltung leer", Some(pfad));
        return Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ));
    }
    Ok((ledger, kette))
}

/// Unterhaltung plus Vorschau-Quelle: Kandidatenstand der Arbeitskopie, ohne
/// Arbeitskopie der erneut gepruefte echte Ordner.
#[allow(clippy::result_large_err)]
fn vorschau_quelle(
    zustand: &AppState,
    id: &str,
    pfad: &str,
) -> Result<(String, VorschauQuelle, bool), Response> {
    let (ledger, kette) = vorschau_kette(zustand, id, pfad)?;
    let unterhaltung = kette[0].clone();
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            audit_abgewiesen(zustand, StatusCode::CONFLICT, "HOME fehlt", pfad);
            json_fehler(StatusCode::CONFLICT, "Run cannot be resumed")
        })?;
    let mut hat_start = false;
    let mut juengster_start: Option<(PathBuf, bool)> = None;
    for lauf_str in kette.iter().rev() {
        let Ok(lauf_id) = RunId::parse(lauf_str) else {
            continue;
        };
        let ereignisse = ledger.ereignisse(&lauf_id).map_err(|detail| {
            audit_fehler(zustand, "preview", &detail.to_string(), Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
        let Some(gestartet) = lauf_start(&ereignisse) else {
            continue;
        };
        hat_start = true;
        let gesperrt = matches!(gestartet.backend.as_str(), "lokal" | "local");
        let Some(cwd_roh) = gestartet.cwd.bekannt() else {
            continue;
        };
        let cwd = pruefe_cwd(cwd_roh, &home, &zustand.daten).map_err(|grund| {
            audit_abgewiesen(zustand, StatusCode::CONFLICT, &grund, pfad);
            json_fehler(StatusCode::CONFLICT, "Run cannot be resumed")
        })?;
        if let Some(session) = gestartet.arbeitskopie_schluessel()
            && kalnor_arbeitskopie::arbeitskopie_id_gueltig(session)
        {
            match Arbeitskopie::oeffnen(&zustand.daten, session, &cwd) {
                Ok(_) => {
                    return Ok((
                        unterhaltung,
                        VorschauQuelle::Arbeitskopie {
                            daten: zustand.daten.clone(),
                            session: session.to_owned(),
                            basis: cwd,
                        },
                        gesperrt,
                    ));
                }
                Err(ArbeitskopieFehler::Fehlt(_)) => {}
                Err(fehler) => {
                    audit_fehler(zustand, "preview", &fehler.to_string(), Some(pfad));
                    return Err(json_fehler(StatusCode::CONFLICT, "Run cannot be resumed"));
                }
            }
        }
        if juengster_start.is_none() {
            juengster_start = Some((cwd, gesperrt));
        }
    }
    let Some((cwd, gesperrt)) = juengster_start else {
        let grund = if hat_start {
            "Lauf hat keinen cwd"
        } else {
            "Lauf hat kein run_started"
        };
        audit_abgewiesen(zustand, StatusCode::CONFLICT, grund, pfad);
        return Err(json_fehler(StatusCode::CONFLICT, "Run cannot be resumed"));
    };
    Ok((unterhaltung, VorschauQuelle::Ordner(cwd), gesperrt))
}

// ---------- Dateiregeln ----------

fn relativer_pfad(pfad: &str) -> Result<PathBuf, VorschauFehler> {
    let pfad = pfad.strip_prefix('/').unwrap_or(pfad);
    let dekodiert = prozent_dekodieren(pfad)?;
    if dekodiert.is_empty() {
        return Ok(PathBuf::new());
    }
    if dekodiert.contains('\0') || dekodiert.contains('\\') {
        return Err(VorschauFehler::PfadUngueltig);
    }
    let mut relativ = PathBuf::new();
    for segment in dekodiert.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(VorschauFehler::PfadUngueltig);
        }
        if segment.starts_with('.') {
            return Err(VorschauFehler::PfadUngueltig);
        }
        relativ.push(segment);
    }
    Ok(relativ)
}

fn prozent_dekodieren(text: &str) -> Result<String, VorschauFehler> {
    let bytes = text.as_bytes();
    let mut ausgabe = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if index + 2 >= bytes.len() {
                return Err(VorschauFehler::PfadUngueltig);
            }
            let hoch = hex_wert(bytes[index + 1]).ok_or(VorschauFehler::PfadUngueltig)?;
            let niedrig = hex_wert(bytes[index + 2]).ok_or(VorschauFehler::PfadUngueltig)?;
            ausgabe.push(hoch * 16 + niedrig);
            index += 3;
        } else {
            ausgabe.push(byte);
            index += 1;
        }
    }
    String::from_utf8(ausgabe).map_err(|_| VorschauFehler::PfadUngueltig)
}

fn hex_wert(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn dateiendung(relativ: &Path) -> Option<String> {
    relativ
        .extension()
        .and_then(|endung| endung.to_str())
        .map(|endung| endung.to_ascii_lowercase())
}

fn content_type(endung: &str) -> Option<&'static str> {
    match endung {
        "html" | "htm" => Some("text/html; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        "js" | "mjs" => Some("text/javascript; charset=utf-8"),
        "json" | "map" => Some("application/json"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "avif" => Some("image/avif"),
        "ico" => Some("image/x-icon"),
        "bmp" => Some("image/bmp"),
        "woff" => Some("font/woff"),
        "woff2" => Some("font/woff2"),
        "ttf" => Some("font/ttf"),
        "otf" => Some("font/otf"),
        "txt" => Some("text/plain; charset=utf-8"),
        "md" => Some("text/markdown; charset=utf-8"),
        "csv" => Some("text/csv; charset=utf-8"),
        "xml" => Some("application/xml"),
        "wasm" => Some("application/wasm"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "ogg" => Some("audio/ogg"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        _ => None,
    }
}

/// Liest eine Datei aus der Vorschau-Quelle ausschliesslich ueber die
/// deskriptorbasierte Bibliothek (`ordner_lies_datei` bzw. `lies_datei` der
/// Arbeitskopie). Der relative Pfad ist bereits dekodiert und syntaktisch
/// geprueft; Symlinks werden nie verfolgt.
fn vorschau_datei_lesen(
    quelle: &VorschauQuelle,
    relativ: &Path,
) -> Result<Vec<u8>, VorschauFehler> {
    let ergebnis = match quelle {
        VorschauQuelle::Ordner(wurzel) => {
            kalnor_arbeitskopie::ordner_lies_datei(wurzel, relativ, MAX_DATEIGROESSE)
        }
        VorschauQuelle::Arbeitskopie {
            daten,
            session,
            basis,
        } => {
            let ak =
                Arbeitskopie::oeffnen(daten, session, basis).map_err(|_| VorschauFehler::Lesen)?;
            ak.lies_datei(relativ, MAX_DATEIGROESSE)
        }
    };
    match ergebnis {
        Ok(LeseErgebnis::Gefunden(bytes)) => Ok(bytes),
        Ok(LeseErgebnis::NichtGefunden) => Err(VorschauFehler::NichtGefunden),
        Ok(LeseErgebnis::ZuGross) => Err(VorschauFehler::ZuGross),
        Err(_) => Err(VorschauFehler::Lesen),
    }
}

/// Filtert eingebettete App-/Shell-Templates heraus, die ohne Laufzeitkontext
/// im statischen Vorschau-Iframe nicht sinnvoll darstellbar sind.
fn ist_interne_app_html(pfad: &str) -> bool {
    pfad.starts_with("desktop-shell/")
        || (pfad.starts_with("crates/") && pfad.contains("/src/web/"))
}

/// Sammelt HTML-Dateien bis Tiefe MAX_TIEFE und hoechstens MAX_LISTE Eintraege,
/// ebenfalls ausschliesslich ueber die Bibliothek.
fn html_dateien(quelle: &VorschauQuelle) -> Result<Vec<String>, VorschauFehler> {
    let dateien = match quelle {
        VorschauQuelle::Ordner(wurzel) => {
            kalnor_arbeitskopie::ordner_liste_html(wurzel, MAX_TIEFE, MAX_LISTE)
        }
        VorschauQuelle::Arbeitskopie {
            daten,
            session,
            basis,
        } => {
            let ak =
                Arbeitskopie::oeffnen(daten, session, basis).map_err(|_| VorschauFehler::Lesen)?;
            ak.liste_html(MAX_TIEFE, MAX_LISTE)
        }
    };
    let mut liste = dateien.map_err(|_| VorschauFehler::Lesen)?;
    liste.retain(|p| !ist_interne_app_html(p));
    Ok(liste)
}

// ---------- Antworten ----------

fn vorschau_csp(hauptport: u16, skripte: bool) -> String {
    let quellen = if skripte {
        "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:;"
    } else {
        "default-src 'self' data: blob:; script-src 'none'; style-src 'self' 'unsafe-inline';"
    };
    format!(
        "{quellen} connect-src 'self'; form-action 'self'; base-uri 'self'; object-src 'none'; webrtc 'block'; frame-ancestors 'self' http://kalnor.localhost:{hauptport}"
    )
}

fn setze_vorschau_header(kopf: &mut HeaderMap, hauptport: u16, skripte: bool) {
    let csp = vorschau_csp(hauptport, skripte);
    if let Ok(wert) = HeaderValue::from_str(&csp) {
        kopf.insert(header::CONTENT_SECURITY_POLICY, wert);
    } else {
        kopf.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'"),
        );
    }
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
    kopf.insert(
        HeaderName::from_static("x-dns-prefetch-control"),
        HeaderValue::from_static("off"),
    );
    kopf.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(VORSCHAU_PERMISSIONS),
    );
}

fn vorschau_abgewiesen(zustand: &AppState, status: StatusCode, text: &str) -> Response {
    let mut antwort = (
        status,
        Json(json!({"error": text, "code": super::status_error_code(status)})),
    )
        .into_response();
    setze_vorschau_header(antwort.headers_mut(), zustand.port, false);
    antwort
}

fn datei_antwort(bytes: Vec<u8>, inhaltstyp: &'static str) -> Response {
    let mut antwort = Response::new(Body::from(bytes));
    antwort
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(inhaltstyp));
    antwort
}

fn fehler_zu_status(fehler: &VorschauFehler) -> (StatusCode, String) {
    match fehler {
        VorschauFehler::ZuGross => (StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ZU_GROSS.to_owned()),
        VorschauFehler::Lesen => (
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER.to_owned(),
        ),
        VorschauFehler::PfadUngueltig | VorschauFehler::NichtGefunden => {
            (StatusCode::NOT_FOUND, MELDUNG_NICHT_GEFUNDEN.to_owned())
        }
    }
}

fn vorschau_host_token(host: &str, port: u16) -> Option<&str> {
    let ende = format!(".preview.localhost:{port}");
    let rest = host.strip_prefix("v-")?;
    let token = rest.strip_suffix(ende.as_str())?;
    if token.len() != 32 {
        return None;
    }
    if !token
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    Some(token)
}

fn pfad_kodieren(pfad: &str) -> String {
    let mut ausgabe = String::with_capacity(pfad.len());
    for byte in pfad.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                ausgabe.push(byte as char);
            }
            _ => ausgabe.push_str(&format!("%{byte:02X}")),
        }
    }
    ausgabe
}

fn audit_abgewiesen_vorschau(zustand: &AppState, status: StatusCode, grund: &str, pfad: &str) {
    let status_code = status.as_u16();
    let pfad = kuerzen_zeichen(pfad, MAX_AUDIT_PFAD);
    if (400..500).contains(&status_code) {
        let (fluss, schreibe) = zustand.abweisungs_drossel.registriere(status_code);
        if let Some(anzahl) = fluss {
            audit_json(
                zustand,
                json!({
                    "ts": konfig::jetzt_ts(),
                    "action": "rejected",
                    "source": "preview",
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
            "source": "preview",
            "status": status_code,
            "reason": grund,
            "path": pfad,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quelle() -> VorschauQuelle {
        VorschauQuelle::Ordner(PathBuf::from("/tmp"))
    }

    #[test]
    fn skriptwahl_bleibt_je_unterhaltung_und_csp_sperrt_standardmaessig() {
        let vorschauen = Vorschauen::neu();
        assert!(!vorschauen.skripte("eins"));
        vorschauen.waehle_skripte("eins", true).unwrap();
        let token = vorschauen.token_fuer("eins", quelle(), false).unwrap();
        assert!(vorschauen.quelle(&token).unwrap().1);
        assert!(!vorschauen.skripte("zwei"));
        vorschauen.schliessen("eins");
        assert!(vorschauen.skripte("eins"));
        for skripte in [false, true] {
            let csp = vorschau_csp(8741, skripte);
            assert!(csp.contains("webrtc 'block'"));
            assert!(csp.contains("frame-ancestors 'self' http://kalnor.localhost:8741"));
            assert_eq!(csp.contains("script-src 'none'"), !skripte);
        }
    }

    #[test]
    fn vorschauen_obergrenze_entfernt_die_aelteste() {
        let vorschauen = Vorschauen::neu();
        let erste = vorschauen
            .token_fuer("unterhaltung-0", quelle(), false)
            .expect("Token");
        for index in 1..5 {
            vorschauen
                .token_fuer(&format!("unterhaltung-{index}"), quelle(), false)
                .expect("Token");
        }
        assert!(vorschauen.quelle(&erste).is_none());
    }

    #[test]
    fn gesperrte_vorschau_ignoriert_gespeicherte_skriptwahl() {
        let vorschauen = Vorschauen::neu();
        vorschauen.waehle_skripte("lokal", true).unwrap();
        let token = vorschauen.token_fuer("lokal", quelle(), true).unwrap();
        let (_, skripte) = vorschauen.quelle(&token).unwrap();
        assert!(!skripte);
        let mut header = HeaderMap::new();
        setze_vorschau_header(&mut header, 8787, skripte);
        assert!(
            header["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("script-src 'none'")
        );
    }

    #[test]
    fn vorschauen_verwenden_token_wieder() {
        let vorschauen = Vorschauen::neu();
        let erste = vorschauen
            .token_fuer("conversation", quelle(), false)
            .expect("Token");
        let zweite = vorschauen
            .token_fuer("conversation", quelle(), false)
            .expect("Token");
        assert_eq!(erste, zweite);
    }

    #[test]
    fn vorschauen_laufen_ab() {
        let vorschauen = Vorschauen::neu();
        let token = vorschauen
            .token_fuer("conversation", quelle(), false)
            .expect("Token");
        if let Ok(mut liste) = vorschauen.innere.lock() {
            liste[0].zuletzt = Instant::now() - VORSCHAU_DAUER - Duration::from_secs(1);
        }
        assert!(vorschauen.quelle(&token).is_none());
        assert!(
            vorschauen
                .innere
                .lock()
                .map(|l| l.is_empty())
                .unwrap_or(false)
        );
    }

    #[test]
    fn vorschauen_schliessen_entfernt_die_unterhaltung() {
        let vorschauen = Vorschauen::neu();
        let token = vorschauen
            .token_fuer("conversation", quelle(), false)
            .expect("Token");
        vorschauen.schliessen("conversation");
        assert!(vorschauen.quelle(&token).is_none());
    }

    #[test]
    fn relativer_pfad_lehnt_verbotene_segmente_ab() {
        assert!(relativer_pfad("/").expect("Wurzel").as_os_str().is_empty());
        assert!(relativer_pfad("/index.html").is_ok());
        assert!(relativer_pfad("/a/../b").is_err());
        assert!(relativer_pfad("/a/%2e%2e/b").is_err());
        assert!(relativer_pfad("/.hidden").is_err());
        assert!(relativer_pfad("/a%5Cb").is_err());
        assert!(relativer_pfad("/a%00b").is_err());
    }

    #[test]
    fn host_token_prueft_muster_und_port() {
        let gueltig = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            vorschau_host_token(&format!("v-{gueltig}.preview.localhost:9000"), 9000),
            Some(gueltig)
        );
        assert_eq!(
            vorschau_host_token(&format!("v-{gueltig}.preview.localhost:9001"), 9000),
            None
        );
        assert_eq!(vorschau_host_token("boese.example", 9000), None);
        assert_eq!(
            vorschau_host_token(
                &format!("v-{}.preview.localhost:9000", "G".repeat(32)),
                9000
            ),
            None
        );
    }

    #[test]
    fn filtert_interne_app_und_shell_html_aus_vorschau() {
        assert!(ist_interne_app_html("desktop-shell/chrome.html"));
        assert!(ist_interne_app_html("crates/kalnor/src/web/index.html"));
        assert!(!ist_interne_app_html("index.html"));
        assert!(!ist_interne_app_html("public/index.html"));
        assert!(!ist_interne_app_html("docs/preview.html"));
    }
}
