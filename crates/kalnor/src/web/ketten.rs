//! Routen der Auftragsketten (R21c): Start als Kindprozess `kalnor chain run`,
//! Status, Liste, Abbruch, Vorbelegung und Ausschnitt der Pruefausgabe.
//!
//! Die Validierung entspricht `kalnor chain run` (gleiche Funktionen); der Server
//! prueft vor dem Start, damit Fehler als englische JSON-Meldung ankommen. Auth,
//! Host- und CSRF-Pruefung liegen in der Middleware `schutz`.

#![allow(clippy::type_complexity)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, FailedToBufferBody, JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPfad, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protocol::RunId;

use super::{
    AppState, KinderPlatz, MAX_AUDIT_PFAD, MELDUNG_AKTION_FEHLGESCHLAGEN, MELDUNG_ANFRAGE_ZU_GROSS,
    MELDUNG_SERVERFEHLER, MELDUNG_START_FEHLGESCHLAGEN, MELDUNG_ZU_VIELE_KINDER, StartKontext,
    audit_abbrechen, audit_abgewiesen, audit_fehler, audit_kind_eingesammelt, audit_start,
    beende_kind, enthaelt_nul, json_fehler, kuerzen_zeichen, ledger_lesen, pruefe_cwd,
    setze_sicherheits_header, start_programm,
};
use crate::kette::anzeige::{ist_kette, ketten_ids, status_json, zeile_json};
use crate::kette::auswertung;
use crate::kette::befehl::{ProceedFehler, proceed_kern};
use crate::kette::dateien::{KETTEN_ORDNER, OwnerLeben, abbruch_angefordert};
use crate::kette::pruefung;
use crate::kette::reservierung::{ReservierungFehler, pruefen_frei};
use crate::kette::rollen::{Belegung, Rolle, Ueberschreibung, pins_pruefen};
use crate::kette::router_kontext::{self, ErklaerFehler, Vorgaben};
use crate::kette::supervisor::{
    MAX_STEPS_STANDARD, Route, TIMEOUT_STANDARD, budget_equiv_parsen, budget_parsen,
};

/// Frist fuer die Lauf-ID-Zeile der Kette (Reservierung, Pruefdefinition und
/// Basis-Hash des Arbeitsordners liegen davor). Im Modus auto kommt der Vorlauf des
/// Routers hinzu, siehe [`start_frist`].
const KETTEN_START_FRIST: Duration = Duration::from_secs(30);

/// Frist fuer die Lauf-ID-Zeile. Im Modus auto fragt das Kind vor der Zeile einmal die
/// Kontingente ab (`Kontingente::laden(false)`, Anbieter nacheinander); die Frist waechst
/// um deren Obergrenze, damit ein Start, der ueber die CLI gelingt, auch im Web gelingt.
fn start_frist(auto: bool) -> Duration {
    if auto {
        KETTEN_START_FRIST + crate::kontingente::LADEN_OBERGRENZE
    } else {
        KETTEN_START_FRIST
    }
}
/// `kalnor chain cancel` wartet selbst bis zu 120 s auf das Ende der Kette.
const ABBRUCH_FRIST: Duration = Duration::from_secs(130);
/// Groesse des Ausschnitts einer Pruefausgabe (Obergrenze beim Lesen).
const MAX_PRUEFAUSGABE: u64 = 1024 * 1024 + 1;
/// Hoechstzahl der Pruefbefehle in einer Anfrage.
const MAX_PRUEFBEFEHLE: usize = 16;
const EFFORT_STUFEN: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Die Routen dieses Moduls.
pub(super) fn routen() -> Router<AppState> {
    Router::new()
        .route("/api/chains", get(liste).post(starten))
        .route("/api/chains/defaults", get(standard))
        // Statische Route vor `{id}`: `report` wird nie als Lauf-ID gelesen.
        .route("/api/chains/report", get(bericht_gesamt))
        .route("/api/chains/route", get(route_erklaerung))
        .route("/api/chains/{id}", get(status))
        .route("/api/chains/{id}/report", get(bericht_kette))
        .route("/api/chains/{id}/cancel", post(abbrechen))
        .route("/api/chains/{id}/proceed", post(fortsetzen))
        .route(
            "/api/chains/{id}/checks/{runde}/{index}/output",
            get(pruef_ausgabe),
        )
}

fn lauf_id(zustand: &AppState, id: &str, pfad: &str) -> Result<RunId, super::ApiError> {
    RunId::parse(id).map_err(|_| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid run ID", pfad);
        json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id").into()
    })
}

fn serverfehler(zustand: &AppState, aktion: &str, detail: &str, pfad: &str) -> Response {
    audit_fehler(zustand, aktion, detail, Some(pfad));
    json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
}

/// Ist `run` eine Kette im Ledger? (`Ok(None)`: unbekannt oder keine Kette.)
fn kette_vorhanden(ledger: &SqliteLedger, run: &RunId) -> bool {
    ledger.ereignisse(run).is_ok_and(|e| ist_kette(&e))
}

// ---------- GET /api/chains/defaults ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StandardQuery {
    cwd: Option<String>,
}

/// Vorbelegung des Formulars: Rollen je Klasse aus `chains.v1.json` und, wenn ein
/// Ordner angegeben ist, die Pruefbefehle aus dessen `.kalnor/checks.json`
/// (nur Anzeige).
async fn standard(
    State(zustand): State<AppState>,
    Query(abfrage): Query<StandardQuery>,
) -> Response {
    const PFAD: &str = "/api/chains/defaults";
    let klassen = match Belegung::mit_override() {
        Ok(belegung) => belegung.als_json(),
        Err(text) => {
            audit_fehler(&zustand, "chain_defaults", &text, Some(PFAD));
            return json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Chain role assignments are unreadable: {text}"),
            );
        }
    };
    let mut antwort = json!({
        "classes": klassen,
        "max_steps": MAX_STEPS_STANDARD,
        "timeout": TIMEOUT_STANDARD,
        "checks": null,
    });
    if let Some(wert) = abfrage.cwd.as_deref().filter(|w| !w.is_empty()) {
        if enthaelt_nul(wert) {
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd");
        }
        let Some(home) = std::env::var_os("HOME")
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
        else {
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd");
        };
        let Ok(cwd) = pruefe_cwd(wert, &home, &zustand.daten) else {
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd");
        };
        antwort["checks"] = tokio::task::spawn_blocking(move || pruefbefehle_json(&cwd))
            .await
            .unwrap_or_else(|f| json!({"source": null, "error": f.to_string(), "commands": []}));
    }
    Json(antwort).into_response()
}

fn pruefbefehle_json(cwd: &Path) -> Value {
    match pruefung::aus_datei(cwd) {
        Ok(Some(definition)) => json!({
            "source": ".kalnor/checks.json",
            "error": null,
            "commands": definition.pruefungen.iter()
                .map(|p| json!({"label": p.label, "argv": p.argv}))
                .collect::<Vec<_>>(),
        }),
        Ok(None) => json!({"source": null, "error": null, "commands": []}),
        Err(text) => json!({"source": ".kalnor/checks.json", "error": text, "commands": []}),
    }
}

// ---------- GET /api/chains, GET /api/chains/{id} ----------

async fn liste(State(zustand): State<AppState>) -> Response {
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || liste_json(&arbeit))
        .await
        .unwrap_or_else(|f| Err(f.to_string()))
    {
        Ok(wert) => Json(wert).into_response(),
        Err(detail) => serverfehler(&zustand, "chains", &detail, "/api/chains"),
    }
}

fn liste_json(zustand: &AppState) -> Result<Value, String> {
    let Some(ledger) = ledger_lesen(&zustand.daten)? else {
        return Ok(json!({"chains": []}));
    };
    let zeilen: Vec<Value> = ketten_ids(&ledger, &zustand.daten)
        .iter()
        .take(100)
        .filter_map(|id| zeile_json(&ledger, id, &zustand.preise))
        .collect();
    Ok(json!({"chains": zeilen}))
}

async fn status(State(zustand): State<AppState>, AxumPfad(id): AxumPfad<String>) -> Response {
    let pfad = format!("/api/chains/{id}");
    let run = match lauf_id(&zustand, &id, &pfad) {
        Ok(run) => run,
        Err(antwort) => return antwort.into_response(),
    };
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || status_antwort(&arbeit, &run))
        .await
        .unwrap_or_else(|f| Err(f.to_string()))
    {
        Ok(Some(wert)) => Json(wert).into_response(),
        Ok(None) => json_fehler(StatusCode::NOT_FOUND, "Unknown chain"),
        Err(detail) => serverfehler(&zustand, "chain_status", &detail, &pfad),
    }
}

fn status_antwort(zustand: &AppState, run: &RunId) -> Result<Option<Value>, String> {
    let Some(ledger) = ledger_lesen(&zustand.daten)? else {
        return Ok(None);
    };
    if !kette_vorhanden(&ledger, run) {
        return Ok(None);
    }
    let mut wert = status_json(&ledger, run, &zustand.preise)?;
    crate::kette::anzeige::wartend_pruefen(&mut wert, &zustand.daten);
    wert["cancel_requested"] = json!(abbruch_angefordert(&zustand.daten, run.as_str()));
    // Ausgabe-Ausschnitte der Pruefungen: nur, was als Ergebnisdatei vorliegt.
    let ordner = zustand
        .daten
        .join(KETTEN_ORDNER)
        .join(run.as_str())
        .join("checks");
    if let Some(pruefungen) = wert["checks"].as_array_mut() {
        for p in pruefungen {
            let name = format!(
                "runde{}-{}.out",
                p["round"].as_u64().unwrap_or(0),
                p["index"].as_u64().unwrap_or(0)
            );
            p["output_available"] = json!(
                std::fs::symlink_metadata(ordner.join(name)).is_ok_and(|m| m.file_type().is_file())
            );
        }
    }
    // Der Arbeitsordner bleibt reserviert, obwohl die Kette beendet ist: `kalnor recover`.
    // Solange der Supervisor lebt, ist die Reservierung kein Rest: Er gibt sie nach
    // `run_finished` selbst frei. Erst ein toter Supervisor laesst sie stehen, dann kann nur
    // noch `recover` sie entfernen. Deshalb nach der Lebendpruefung noch einmal lesen: Ein
    // Supervisor, der zwischen Lesen und Pruefen freigibt und endet, hinterlaesst nichts.
    // Haelt der lebende Supervisor sie noch, meldet `folder_release_pending` das: Ob sie als
    // Rest bleibt, steht erst nach seinem Ende fest; die Oberflaeche fragt bis dahin weiter.
    let (reserviert, freigabe_offen) = match wert["cwd"].as_str() {
        Some(cwd) => {
            let eigene = || {
                crate::kette::reservierung::lesen_fuer(&zustand.daten, Path::new(cwd))
                    .ok()
                    .flatten()
                    .filter(|r| r.chain_run_id == run.as_str())
            };
            match eigene() {
                Some(r) if r.owner_lebt() == OwnerLeben::Lebt => (false, true),
                Some(_) => (eigene().is_some(), false),
                None => (false, false),
            }
        }
        None => (false, false),
    };
    wert["folder_reserved"] = json!(reserviert);
    wert["folder_release_pending"] = json!(freigabe_offen);
    if let Some(cwd) = wert["cwd"].as_str()
        && let Some(home) = std::env::var_os("HOME").filter(|w| !w.is_empty())
    {
        wert["cwd_display"] = json!(super::verzeichnisse::pfad_anzeige(
            Path::new(cwd),
            Path::new(&home)
        ));
    }
    Ok(Some(wert))
}

// ---------- GET /api/chains/{id}/report, GET /api/chains/report ----------

/// Hoechstzahl `last` im Web (die CLI kennt keine Grenze; hier schuetzt sie den Server).
const MAX_BERICHT_KETTEN: usize = 100;

/// Pruefte die Abfrageparameter: nur die erlaubten Namen, jeder nicht leer.
fn bericht_parameter(
    abfrage: Result<Query<HashMap<String, String>>, QueryRejection>,
    erlaubt: &[&str],
    pfad: &str,
    zustand: &AppState,
) -> Result<HashMap<String, String>, super::ApiError> {
    let abweisen = |feld: &str| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid parameter", pfad);
        json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"))
    };
    let Ok(Query(parameter)) = abfrage else {
        return Err(abweisen("query").into());
    };
    for (name, wert) in &parameter {
        if !erlaubt.contains(&name.as_str()) || wert.is_empty() {
            // Der Name kommt aus der Anfrage: nur bekannte Namen werden zurueckgegeben.
            let feld = erlaubt
                .iter()
                .find(|e| **e == name)
                .copied()
                .unwrap_or("query");
            return Err(abweisen(feld).into());
        }
    }
    if let Some(by) = parameter.get("by")
        && !["role", "model", "verdict"].contains(&by.as_str())
    {
        return Err(abweisen("by").into());
    }
    Ok(parameter)
}

/// `GET /api/chains/{id}/report[?by=role|model|verdict]`: dasselbe JSON wie
/// `kalnor chain report RUN --json`.
async fn bericht_kette(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    abfrage: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    let pfad = format!("/api/chains/{id}/report");
    let run = match lauf_id(&zustand, &id, &pfad) {
        Ok(run) => run,
        Err(antwort) => return antwort.into_response(),
    };
    let parameter = match bericht_parameter(abfrage, &["by"], &pfad, &zustand) {
        Ok(p) => p,
        Err(antwort) => return antwort.into_response(),
    };
    let by = parameter.get("by").cloned();
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || -> Result<Option<Value>, String> {
        let Some(ledger) = ledger_lesen(&arbeit.daten)? else {
            return Ok(None);
        };
        if !kette_vorhanden(&ledger, &run) {
            return Ok(None);
        }
        let kette = auswertung::kette_json(&ledger, &run, &arbeit.preise)?;
        Ok(Some(auswertung::bericht(vec![kette], by.as_deref())))
    })
    .await
    .unwrap_or_else(|f| Err(f.to_string()))
    {
        Ok(Some(wert)) => Json(wert).into_response(),
        Ok(None) => json_fehler(StatusCode::NOT_FOUND, "Unknown chain"),
        Err(detail) => serverfehler(&zustand, "chain_report", &detail, &pfad),
    }
}

/// `GET /api/chains/report[?since=TS][&last=N][&by=role|model|verdict]`: dasselbe JSON
/// wie `kalnor chain report --json` ohne RUN (Standard `last` 20).
async fn bericht_gesamt(
    State(zustand): State<AppState>,
    abfrage: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/chains/report";
    let parameter = match bericht_parameter(abfrage, &["since", "last", "by"], PFAD, &zustand) {
        Ok(p) => p,
        Err(antwort) => return antwort.into_response(),
    };
    let abweisen = |feld: &str| {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid parameter", PFAD);
        json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"))
    };
    let since = match parameter.get("since") {
        Some(t) => match auswertung::since_parsen(t) {
            Some(zeit) => Some(zeit),
            None => return abweisen("since"),
        },
        None => None,
    };
    let last = match parameter.get("last") {
        Some(t) => match t.parse::<usize>() {
            Ok(n) if n <= MAX_BERICHT_KETTEN => n,
            _ => return abweisen("last"),
        },
        None => auswertung::LAST_STANDARD,
    };
    let by = parameter.get("by").cloned();
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let ketten = match ledger_lesen(&arbeit.daten)? {
            Some(ledger) => auswertung::ketten_laden(&ledger, &arbeit.preise, since, last)?,
            None => Vec::new(),
        };
        Ok(auswertung::bericht(ketten, by.as_deref()))
    })
    .await
    .unwrap_or_else(|f| Err(f.to_string()))
    {
        Ok(wert) => Json(wert).into_response(),
        Err(detail) => serverfehler(&zustand, "chain_report", &detail, PFAD),
    }
}

// ---------- GET /api/chains/route ----------

/// Fehler der Route `chain.route`, nach der Antwort getrennt.
enum RouteFehler {
    /// Ungueltige Router-Politik (Override): 500 mit deutscher Meldung.
    Politik(String),
    /// Ordnerlauf gescheitert: 400, wie Exit 2 der CLI.
    Ordner(String),
    /// Ungueltige Vorgabe (Feld, Meldung): 400, wie Exit 2 der CLI.
    Vorgabe(String, String),
    /// Alles andere (Preistabelle, Ledger, Messwerte): 500 ohne Einzelheiten.
    Intern(String),
}

/// Abfrageparameter von `GET /api/chains/route`: wie die Flags von `chain route --explain`.
const ROUTE_PARAMETER: [&str; 13] = [
    "cwd",
    "class",
    "plan",
    "implement",
    "review",
    "plan_effort",
    "implement_effort",
    "review_effort",
    "access",
    "max_tier",
    "allow_escalation",
    "budget_usd",
    "budget_equiv_usd",
];

/// `GET /api/chains/route[?cwd=DIR][&class=subscription|external|local][&plan=ROLE]
/// [&implement=ROLE][&review=ROLE][&plan_effort=LEVEL][&implement_effort=LEVEL]
/// [&review_effort=LEVEL][&access=write|exec][&max_tier=TIER][&allow_escalation=A,B]
/// [&budget_usd=USD][&budget_equiv_usd=USD]`: dasselbe JSON wie `kalnor chain route
/// --explain --json` mit denselben Flags (Probelauf des Routings). Rein lesend (kein
/// Ereignis, keine Aenderung am Ledger, kein Lauf, keine Netzabfrage; die Kontingente
/// kommen aus den juengsten Beobachtungen im Ledger; SQLite darf `-wal` und `-shm`
/// anlegen). Politik und Preise werden je Anfrage frisch gelesen, nicht beim Serverstart.
fn route_vorgaben_parsen(parameter: &HashMap<String, String>) -> Result<Vorgaben, super::ApiError> {
    let rolle = |name: &str| -> Result<Option<Rolle>, super::ApiError> {
        match parameter.get(name) {
            Some(text) => Rolle::parsen(text)
                .map(Some)
                .map_err(|f| ungueltig(name, f).into()),
            None => Ok(None),
        }
    };
    let betrag = |name: &str,
                  parser: fn(&str) -> Result<u64, String>|
     -> Result<Option<u64>, super::ApiError> {
        match parameter.get(name) {
            Some(text) => parser(text).map(Some).map_err(|t| {
                ungueltig(
                    name,
                    t.trim_start_matches("--budget-usd: ")
                        .trim_start_matches("--budget-equiv-usd: "),
                )
                .into()
            }),
            None => Ok(None),
        }
    };
    let effort = |name: &str| -> Result<Option<String>, super::ApiError> {
        match parameter.get(name) {
            Some(t) if !EFFORT_STUFEN.contains(&t.as_str()) => Err(ungueltig(
                name,
                format!("allowed values are {}", EFFORT_STUFEN.join(", ")),
            )
            .into()),
            Some(t) => Ok(Some(t.clone())),
            None => Ok(None),
        }
    };
    Ok(Vorgaben {
        zugriff: parameter.get("access").cloned(),
        rollen: Ueberschreibung {
            plan: rolle("plan")?,
            implement: rolle("implement")?,
            review: rolle("review")?,
        },
        efforts: [
            effort("plan_effort")?,
            effort("implement_effort")?,
            effort("review_effort")?,
        ],
        max_tier: parameter.get("max_tier").cloned(),
        allow_escalation: parameter
            .get("allow_escalation")
            .map(|t| t.split(',').map(str::to_owned).collect())
            .unwrap_or_default(),
        budget_micro_usd: betrag("budget_usd", budget_parsen)?,
        budget_equiv_micro_usd: betrag("budget_equiv_usd", budget_equiv_parsen)?,
    })
}

fn route_fehler_antwort(zustand: &AppState, pfad: &str, fehler: RouteFehler) -> Response {
    match fehler {
        RouteFehler::Politik(text) => {
            audit_fehler(zustand, "chain_route", &text, Some(pfad));
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Chain router policy is unavailable: {text}"),
            )
        }
        RouteFehler::Vorgabe(feld, text) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid parameter", pfad);
            ungueltig(&feld, text)
        }
        RouteFehler::Ordner(text) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Ordnerlauf", pfad);
            json_fehler(
                StatusCode::BAD_REQUEST,
                format!("Invalid input: cwd: {text}"),
            )
        }
        RouteFehler::Intern(detail) => serverfehler(zustand, "chain_route", &detail, pfad),
    }
}

async fn route_erklaerung(
    State(zustand): State<AppState>,
    abfrage: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Response {
    const PFAD: &str = "/api/chains/route";
    let parameter = match bericht_parameter(abfrage, &ROUTE_PARAMETER, PFAD, &zustand) {
        Ok(p) => p,
        Err(antwort) => return antwort.into_response(),
    };
    let abweisen = |feld: &str| {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid parameter", PFAD);
        json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {feld}"))
    };
    if parameter.values().any(|w| enthaelt_nul(w)) {
        return abweisen("query");
    }
    let klasse = parameter
        .get("class")
        .map_or("subscription", String::as_str)
        .to_owned();
    if !["subscription", "external", "local"].contains(&klasse.as_str()) {
        return abweisen("class");
    }
    let cwd = match parameter.get("cwd") {
        Some(wert) => {
            let Some(home) = std::env::var_os("HOME")
                .filter(|w| !w.is_empty())
                .map(PathBuf::from)
            else {
                return abweisen("cwd");
            };
            match pruefe_cwd(wert, &home, &zustand.daten) {
                Ok(cwd) => Some(cwd),
                Err(_) => return abweisen("cwd"),
            }
        }
        None => None,
    };
    // Rollen, Effort, Zugriff, Grenzen und Budgets: Form wie die CLI-Flags, Werte
    // identisch geprueft (`probelauf_pruefen`).
    let vorgaben = match route_vorgaben_parsen(&parameter) {
        Ok(v) => v,
        Err(antwort) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid parameter", PFAD);
            return antwort.into_response();
        }
    };
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || -> Result<Value, RouteFehler> {
        let politik = router_kontext::politik_laden().map_err(RouteFehler::Politik)?;
        let probe = router_kontext::probelauf_pruefen(&politik, &klasse, &vorgaben)
            .map_err(|f| RouteFehler::Vorgabe(f.feld, f.text))?;
        let preise =
            crate::konfig::preise_geladen().map_err(|f| RouteFehler::Intern(f.to_string()))?;
        let ledger = router_kontext::ledger_lesen(&arbeit.daten)
            .map_err(|f| RouteFehler::Intern(f.to_string()))?;
        router_kontext::erklaerung(
            &politik,
            &preise,
            ledger.as_ref(),
            cwd.as_deref(),
            &klasse,
            &probe,
        )
        .map_err(|fehler| match fehler {
            ErklaerFehler::Ordner(text) => RouteFehler::Ordner(text),
            ErklaerFehler::Klasse(text)
            | ErklaerFehler::Messwerte(text)
            | ErklaerFehler::Kontingente(text) => RouteFehler::Intern(text),
        })
    })
    .await
    .unwrap_or_else(|f| Err(RouteFehler::Intern(f.to_string())))
    {
        Ok(wert) => Json(wert).into_response(),
        Err(fehler) => route_fehler_antwort(&zustand, PFAD, fehler),
    }
}

// ---------- GET /api/chains/{id}/checks/{runde}/{index}/output ----------

async fn pruef_ausgabe(
    State(zustand): State<AppState>,
    AxumPfad((id, runde, index)): AxumPfad<(String, u64, u64)>,
) -> Response {
    let pfad = format!("/api/chains/{id}/checks/{runde}/{index}/output");
    let run = match lauf_id(&zustand, &id, &pfad) {
        Ok(run) => run,
        Err(antwort) => return antwort.into_response(),
    };
    let arbeit = zustand.clone();
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<Option<Vec<u8>>, String> {
        let Some(ledger) = ledger_lesen(&arbeit.daten)? else {
            return Ok(None);
        };
        if !kette_vorhanden(&ledger, &run) {
            return Ok(None);
        }
        let datei = arbeit
            .daten
            .join(KETTEN_ORDNER)
            .join(run.as_str())
            .join("checks")
            .join(format!("runde{runde}-{index}.out"));
        if !std::fs::symlink_metadata(&datei).is_ok_and(|m| m.file_type().is_file()) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&datei)
            .and_then(|f| {
                std::io::Read::read_to_end(
                    &mut std::io::Read::take(f, MAX_PRUEFAUSGABE),
                    &mut bytes,
                )
            })
            .map_err(|f| f.to_string())?;
        Ok(Some(bytes))
    })
    .await
    .unwrap_or_else(|f| Err(f.to_string()));
    match ergebnis {
        Ok(Some(bytes)) => {
            let mut antwort = (StatusCode::OK, bytes).into_response();
            let kopf = antwort.headers_mut();
            kopf.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            let name = format!("pruefung-runde{runde}-{index}.txt");
            if let Ok(wert) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
                kopf.insert(header::CONTENT_DISPOSITION, wert);
            }
            setze_sicherheits_header(kopf);
            antwort
        }
        Ok(None) => json_fehler(StatusCode::NOT_FOUND, "No output available"),
        Err(detail) => serverfehler(&zustand, "chain_check_output", &detail, &pfad),
    }
}

// ---------- POST /api/chains ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RolleForm {
    backend: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RollenForm {
    plan: Option<RolleForm>,
    implement: Option<RolleForm>,
    review: Option<RolleForm>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KettenFormular {
    cwd: String,
    prompt: String,
    class: Option<String>,
    roles: Option<RollenForm>,
    access: Option<String>,
    checks: Option<Vec<Vec<String>>>,
    max_repairs: Option<u64>,
    budget_usd: Option<Value>,
    max_steps: Option<u64>,
    timeout: Option<u64>,
    /// `auto` (Standard) oder `fixed` (Paritaet zu `--route`).
    route: Option<String>,
    /// Nur Modus auto: Stufenname oder -nummer (Paritaet zu `--max-tier`).
    max_tier: Option<Value>,
    /// Nur Modus auto: `MODELL` oder `BACKEND:MODELL` je Wert (Paritaet zu `--allow-escalation`).
    allow_escalation: Option<Vec<String>>,
    /// Nur Modus auto: Gegenwert-Budget in USD (Paritaet zu `--budget-equiv-usd`).
    budget_equiv_usd: Option<Value>,
    /// Nach erfolgreichem Plan-Schritt zur Freigabe pausieren (Paritaet zu `--pause-after-plan`).
    #[serde(default)]
    pause_after_plan: bool,
}

/// Fertig validierte Anfrage: genau das, was `kalnor chain run` bekommt.
struct KettenPlan {
    cwd: PathBuf,
    klasse: String,
    /// `--plan`, `--implement`, `--review` (`BACKEND[:MODELL]`).
    rollen: [Option<String>; 3],
    /// `--plan-effort`, `--implement-effort`, `--review-effort`.
    efforts: [Option<String>; 3],
    zugriff: String,
    checks: Vec<String>,
    max_repairs: u64,
    budget: Option<String>,
    /// `--budget-equiv-usd` (nur Modus auto).
    budget_equiv: Option<String>,
    /// `--max-tier` (nur Modus auto).
    max_tier: Option<String>,
    /// `--allow-escalation` (nur Modus auto).
    allow_escalation: Vec<String>,
    max_steps: u64,
    timeout: u64,
    /// Modus auto (`--route auto`, Standard) oder fixed (`--route fixed`).
    auto: bool,
    /// Nach erfolgreichem Plan pausieren (`--pause-after-plan`).
    pause_after_plan: bool,
    prompt: String,
}

fn ungueltig(feld: &str, grund: impl std::fmt::Display) -> Response {
    json_fehler(
        StatusCode::BAD_REQUEST,
        format!("Invalid input: {feld}: {grund}"),
    )
}

fn rolle_pruefen(
    name: &str,
    form: Option<&RolleForm>,
) -> Result<(Option<String>, Option<String>, Option<Rolle>), super::ApiError> {
    let Some(form) = form else {
        return Ok((None, None, None));
    };
    for text in [&form.backend, &form.model, &form.effort]
        .into_iter()
        .flatten()
    {
        if enthaelt_nul(text) {
            return Err(ungueltig(&format!("roles.{name}"), "NUL im Text").into());
        }
    }
    let effort = form.effort.clone().filter(|e| !e.is_empty());
    if let Some(stufe) = &effort
        && !EFFORT_STUFEN.contains(&stufe.as_str())
    {
        return Err(ungueltig(
            &format!("roles.{name}.effort"),
            format!("allowed values are {}", EFFORT_STUFEN.join(", ")),
        )
        .into());
    }
    let backend = form.backend.clone().filter(|b| !b.is_empty());
    let modell = form.model.clone().filter(|m| !m.is_empty());
    let (text, rolle) = match (&backend, &modell) {
        (None, None) => (None, None),
        (None, Some(_)) => {
            return Err(ungueltig(&format!("roles.{name}"), "a model requires a backend").into());
        }
        (Some(b), m) => {
            if m.as_deref().is_some_and(|m| m.contains('@')) {
                return Err(ungueltig(
                    &format!("roles.{name}.model"),
                    "model must not contain '@'",
                )
                .into());
            }
            let text = match m {
                Some(m) => format!("{b}:{m}"),
                None => b.clone(),
            };
            let rolle = Rolle::parsen(&text).map_err(|f| ungueltig(&format!("roles.{name}"), f))?;
            (Some(text), Some(rolle))
        }
    };
    Ok((text, effort, rolle))
}

/// Betrag eines Budgetfelds (`budget_usd`, `budget_equiv_usd`) als Text: leer oder `null`
/// heisst nicht gesetzt, eine Zahl wird auf 6 Nachkommastellen gebracht. Die Pruefung des
/// Textes macht der Aufrufer mit `budget_parsen` bzw. `budget_equiv_parsen`.
fn betrag_text(feld: &str, wert: Option<Value>) -> Result<Option<String>, super::ApiError> {
    match wert {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) if t.trim().is_empty() => Ok(None),
        Some(Value::String(t)) => Ok(Some(t.trim().to_owned())),
        Some(Value::Number(n)) => {
            let Some(wert) = n
                .as_f64()
                .filter(|w| w.is_finite() && *w >= 0.0 && *w < 1.0e9)
            else {
                return Err(ungueltig(feld, "invalid amount").into());
            };
            Ok(Some(format!("{wert:.6}")))
        }
        Some(_) => Err(ungueltig(feld, "expected a number or string").into()),
    }
}

fn plan_rollen_pruefen(
    rollen_form: Option<RollenForm>,
    klasse: &str,
    zugriff: &str,
    route: Route,
) -> Result<([Option<String>; 3], [Option<String>; 3]), super::ApiError> {
    let rollen_form = rollen_form.unwrap_or_default();
    let (plan_text, plan_effort, plan_rolle) = rolle_pruefen("plan", rollen_form.plan.as_ref())?;
    let (impl_text, impl_effort, impl_rolle) =
        rolle_pruefen("implement", rollen_form.implement.as_ref())?;
    let (rev_text, rev_effort, rev_rolle) = rolle_pruefen("review", rollen_form.review.as_ref())?;
    let ueberschreibung = Ueberschreibung {
        plan: plan_rolle,
        implement: impl_rolle,
        review: rev_rolle,
    };
    let efforts = [plan_effort, impl_effort, rev_effort];
    // Rollen pruefen wie der Supervisor. Modus fixed: aufloesen (Klasse,
    // Unabhaengigkeit), Effort je Backend. Modus auto: nur die festen Rollen (Klasse,
    // codex mit exec) und der Effort einer festen Rolle; den Rest prueft der Router
    // beim Start der Kette.
    let ziele: [Option<Rolle>; 3] = match route {
        Route::Fixed => {
            let r = Belegung::mit_override()
                .and_then(|b| b.aufloesen(klasse, &ueberschreibung, zugriff))
                .map_err(|t| ungueltig("roles", t))?;
            [Some(r.plan), Some(r.implement), Some(r.review)]
        }
        Route::Auto => {
            pins_pruefen(klasse, &ueberschreibung, zugriff).map_err(|t| ungueltig("roles", t))?;
            [
                ueberschreibung.plan.clone(),
                ueberschreibung.implement.clone(),
                ueberschreibung.review.clone(),
            ]
        }
    };
    for (rolle, effort, name) in [
        (&ziele[0], &efforts[0], "plan"),
        (&ziele[1], &efforts[1], "implement"),
        (&ziele[2], &efforts[2], "review"),
    ] {
        if let (Some(stufe), Some(rolle)) = (effort, rolle) {
            crate::effort::pruefen_modell(rolle.backend, rolle.modell.as_deref(), stufe).map_err(
                |f| {
                    ungueltig(
                        &format!("roles.{name}.effort"),
                        f.to_string().trim_start_matches("run: "),
                    )
                },
            )?;
        }
    }
    Ok(([plan_text, impl_text, rev_text], efforts))
}

fn plan_router_grenzen_pruefen(
    route: Route,
    max_tier: Option<&str>,
    allow_escalation: &[String],
    budget_equiv: Option<&str>,
) -> Result<(), super::ApiError> {
    // Die Router-Flags gelten nur im Modus auto; sonst Bedienfehler wie bei der CLI. Im
    // Modus auto prueft derselbe Code wie `chain run` gegen die Politik (Stufenname oder
    // -nummer, Modelle der Leitern).
    match route {
        Route::Fixed => {
            if let Some(f) = router_kontext::nur_mit_auto(
                max_tier.is_some(),
                !allow_escalation.is_empty(),
                budget_equiv.is_some(),
            ) {
                return Err(ungueltig(&f.feld, f.text).into());
            }
        }
        Route::Auto if max_tier.is_some() || !allow_escalation.is_empty() => {
            let politik = router_kontext::politik_laden().map_err(|text| {
                json_fehler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Chain router policy is unavailable: {text}"),
                )
            })?;
            if let Some(text) = max_tier {
                router_kontext::max_tier_parsen(&politik, text)
                    .map_err(|f| ungueltig(&f.feld, f.text))?;
            }
            router_kontext::freigaben_parsen(&politik, allow_escalation)
                .map_err(|f| ungueltig(&f.feld, f.text))?;
        }
        Route::Auto => {}
    }
    Ok(())
}

fn plan_budgets_pruefen(
    budget_usd: Option<Value>,
    budget_equiv_usd: Option<Value>,
    max_tier: Option<Value>,
) -> Result<(Option<String>, Option<String>, Option<String>), super::ApiError> {
    let budget = betrag_text("budget_usd", budget_usd)?;
    if let Some(text) = &budget {
        budget_parsen(text)
            .map_err(|t| ungueltig("budget_usd", t.trim_start_matches("--budget-usd: ")))?;
    }
    let budget_equiv = betrag_text("budget_equiv_usd", budget_equiv_usd)?;
    if let Some(text) = &budget_equiv {
        budget_equiv_parsen(text).map_err(|t| {
            ungueltig(
                "budget_equiv_usd",
                t.trim_start_matches("--budget-equiv-usd: "),
            )
        })?;
    }
    let max_tier = match max_tier {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) if t.is_empty() => None,
        Some(Value::String(t)) if enthaelt_nul(&t) => {
            return Err(ungueltig("max_tier", "NUL im Text").into());
        }
        Some(Value::String(t)) => Some(t),
        Some(Value::Number(n)) if n.is_u64() => Some(n.to_string()),
        Some(_) => return Err(ungueltig("max_tier", "expected tier name or number").into()),
    };
    Ok((budget, budget_equiv, max_tier))
}

fn plan_checks_pruefen(
    cwd: &Path,
    checks_roh: Option<Vec<Vec<String>>>,
) -> Result<Vec<String>, super::ApiError> {
    let checks_roh = checks_roh.unwrap_or_default();
    if checks_roh.len() > MAX_PRUEFBEFEHLE {
        return Err(ungueltig(
            "checks",
            format!("at most {MAX_PRUEFBEFEHLE} check commands"),
        )
        .into());
    }
    let mut checks = Vec::new();
    for argv in &checks_roh {
        pruefung::argv_pruefen(argv).map_err(|t| ungueltig("checks", t))?;
        checks.push(serde_json::to_string(argv).map_err(|f| ungueltig("checks", f))?);
    }
    pruefung::laden(cwd, &checks).map_err(|t| ungueltig("checks", t))?;
    Ok(checks)
}

/// Validiert wie `kalnor chain run`; Fehler sind fertige 400-Antworten.
fn plan_pruefen(
    zustand: &AppState,
    formular: KettenFormular,
) -> Result<KettenPlan, super::ApiError> {
    for text in [&formular.cwd, &formular.prompt] {
        if enthaelt_nul(text) {
            return Err(
                json_fehler(StatusCode::BAD_REQUEST, "Invalid input: NUL byte in text").into(),
            );
        }
    }
    for text in [&formular.class, &formular.access, &formular.route]
        .into_iter()
        .flatten()
        .chain(formular.allow_escalation.iter().flatten())
    {
        if enthaelt_nul(text) {
            return Err(
                json_fehler(StatusCode::BAD_REQUEST, "Invalid input: NUL byte in text").into(),
            );
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| ungueltig("cwd", "HOME is not set"))?;
    let cwd = pruefe_cwd(&formular.cwd, &home, &zustand.daten).map_err(|g| ungueltig("cwd", g))?;
    let zeichen = formular.prompt.chars().count();
    if !(1..=20_000).contains(&zeichen) {
        return Err(ungueltig("prompt", "1 to 20000 characters").into());
    }
    if formular.prompt.trim().is_empty() {
        return Err(ungueltig("prompt", "prompt is empty").into());
    }
    if formular.prompt.starts_with('-') {
        return Err(ungueltig("prompt", "must not start with '-'").into());
    }
    let klasse = formular.class.unwrap_or_else(|| "subscription".to_owned());
    if !["local", "subscription", "external"].contains(&klasse.as_str()) {
        return Err(ungueltig(
            "class",
            "allowed values are local, subscription, and external",
        )
        .into());
    }
    let zugriff = formular.access.unwrap_or_else(|| "write".to_owned());
    if !["write", "exec"].contains(&zugriff.as_str()) {
        return Err(ungueltig("access", "allowed values are write and exec").into());
    }
    let route = match formular.route.as_deref() {
        None | Some("auto") => Route::Auto,
        Some("fixed") => Route::Fixed,
        Some(_) => return Err(ungueltig("route", "allowed values are auto and fixed").into()),
    };
    let (rollen, efforts) = plan_rollen_pruefen(formular.roles, &klasse, &zugriff, route)?;
    let checks = plan_checks_pruefen(&cwd, formular.checks)?;
    let max_repairs = formular.max_repairs.unwrap_or(1);
    if max_repairs > 1 {
        return Err(ungueltig("max_repairs", "allowed values are 0 and 1").into());
    }
    let (budget, budget_equiv, max_tier) = plan_budgets_pruefen(
        formular.budget_usd,
        formular.budget_equiv_usd,
        formular.max_tier,
    )?;
    let allow_escalation = formular.allow_escalation.unwrap_or_default();
    plan_router_grenzen_pruefen(
        route,
        max_tier.as_deref(),
        &allow_escalation,
        budget_equiv.as_deref(),
    )?;
    let max_steps = formular.max_steps.unwrap_or(MAX_STEPS_STANDARD);
    if !(1..=50).contains(&max_steps) {
        return Err(ungueltig("max_steps", "1 to 50").into());
    }
    let timeout = formular.timeout.unwrap_or(TIMEOUT_STANDARD);
    if !(1..=86_400).contains(&timeout) {
        return Err(ungueltig("timeout", "1 to 86400 seconds").into());
    }
    Ok(KettenPlan {
        cwd,
        klasse,
        rollen,
        efforts,
        zugriff,
        checks,
        max_repairs,
        budget,
        budget_equiv,
        max_tier,
        allow_escalation,
        max_steps,
        timeout,
        auto: route == Route::Auto,
        pause_after_plan: formular.pause_after_plan,
        prompt: formular.prompt,
    })
}

fn baue_ketten_befehl(programm: &Path, daten: &Path, plan: &KettenPlan) -> tokio::process::Command {
    let mut befehl = tokio::process::Command::new(programm);
    befehl
        .arg("chain")
        .arg("run")
        .arg("--cwd")
        .arg(&plan.cwd)
        .arg("--class")
        .arg(&plan.klasse)
        .arg("--access")
        .arg(&plan.zugriff)
        .arg("--max-repairs")
        .arg(plan.max_repairs.to_string())
        .arg("--max-steps")
        .arg(plan.max_steps.to_string())
        .arg("--timeout")
        .arg(plan.timeout.to_string());
    for (flag, wert) in ["--plan", "--implement", "--review"]
        .iter()
        .zip(&plan.rollen)
    {
        if let Some(wert) = wert {
            befehl.arg(flag).arg(wert);
        }
    }
    for (flag, wert) in ["--plan-effort", "--implement-effort", "--review-effort"]
        .iter()
        .zip(&plan.efforts)
    {
        if let Some(wert) = wert {
            befehl.arg(flag).arg(wert);
        }
    }
    for check in &plan.checks {
        befehl.arg("--check-json").arg(check);
    }
    if let Some(budget) = &plan.budget {
        befehl.arg("--budget-usd").arg(budget);
    }
    // Immer ausdruecklich: der Standard der CLI ist auto, die Anfrage hat entschieden.
    befehl
        .arg("--route")
        .arg(if plan.auto { "auto" } else { "fixed" });
    if let Some(budget) = &plan.budget_equiv {
        befehl.arg("--budget-equiv-usd").arg(budget);
    }
    if let Some(stufe) = &plan.max_tier {
        befehl.arg("--max-tier").arg(stufe);
    }
    if !plan.allow_escalation.is_empty() {
        befehl
            .arg("--allow-escalation")
            .arg(plan.allow_escalation.join(","));
    }
    if plan.pause_after_plan {
        befehl.arg("--pause-after-plan");
    }
    befehl.arg("--").arg(&plan.prompt);
    befehl.env("KALNOR_DATA", daten);
    befehl
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    befehl
}

/// Antwort „Ordner reserviert“ (409).
fn konflikt(grund: &'static str, text: &str, kette: Option<&str>) -> Response {
    let mut wert = json!({"error": text, "reason": grund, "code": grund});
    if let Some(kette) = kette {
        wert["chain_run_id"] = json!(kette);
    }
    let mut antwort = (StatusCode::CONFLICT, Json(wert)).into_response();
    setze_sicherheits_header(antwort.headers_mut());
    antwort
}

const TEXT_RESERVIERT: &str = "A chain is already running (or awaiting cleanup) for this folder. Wait for it to finish or run `kalnor recover`.";
const TEXT_IN_BENUTZUNG: &str =
    "This folder is currently used by a run or apply operation. Start the chain afterwards.";

fn reservierung_antwort(fehler: &ReservierungFehler) -> Option<Response> {
    match fehler {
        ReservierungFehler::Reserviert { reservierung, .. } => Some(konflikt(
            "chain_reserved",
            TEXT_RESERVIERT,
            reservierung.as_ref().map(|r| r.chain_run_id.as_str()),
        )),
        ReservierungFehler::InBenutzung => Some(konflikt("folder_in_use", TEXT_IN_BENUTZUNG, None)),
        _ => None,
    }
}

enum StartErgebnis {
    Id(String),
    Fehler { code: Option<i32>, text: String },
    Zeit,
}

async fn kette_kind_starten(
    zustand: &AppState,
    plan: &KettenPlan,
    kontext: &StartKontext,
    pfad: &str,
) -> Result<
    (
        KinderPlatz,
        tokio::process::Child,
        tokio::process::ChildStderr,
    ),
    super::ApiError,
> {
    let platz = match zustand.kinder.belegen() {
        Ok(platz) => platz,
        Err(()) => {
            audit_abgewiesen(
                zustand,
                StatusCode::TOO_MANY_REQUESTS,
                "Too many running child processes",
                pfad,
            );
            return Err(json_fehler(StatusCode::TOO_MANY_REQUESTS, MELDUNG_ZU_VIELE_KINDER).into());
        }
    };
    let programm = match start_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_start(
                zustand,
                kontext,
                None,
                "failed",
                Some("current_exe"),
                Some(&fehler),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    let mut befehl = baue_ketten_befehl(&programm, &zustand.daten, plan);
    let mut kind = match befehl.spawn() {
        Ok(kind) => kind,
        Err(fehler) => {
            audit_start(
                zustand,
                kontext,
                None,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            return Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            )
            .into());
        }
    };
    let Some(stderr) = kind.stderr.take() else {
        beende_kind(&mut kind, zustand, None).await;
        audit_start(
            zustand,
            kontext,
            None,
            "failed",
            Some("stderr"),
            Some("stderr missing"),
        );
        return Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_START_FEHLGESCHLAGEN,
        )
        .into());
    };
    Ok((platz, kind, stderr))
}

async fn starten(
    State(zustand): State<AppState>,
    koerper: Result<Json<KettenFormular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/chains";
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds limit",
                PFAD,
            );
            return json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ANFRAGE_ZU_GROSS);
        }
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", PFAD);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
        }
    };
    let pruef_zustand = zustand.clone();
    let geprueft = tokio::task::spawn_blocking(move || {
        let ergebnis = plan_pruefen(&pruef_zustand, formular);
        ergebnis.and_then(|plan| match pruefen_frei(&pruef_zustand.daten, &plan.cwd) {
            Ok(()) => Ok(plan),
            Err(fehler) => Err(reservierung_antwort(&fehler)
                .unwrap_or_else(|| {
                    json_fehler(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        MELDUNG_START_FEHLGESCHLAGEN,
                    )
                })
                .into()),
        })
    })
    .await;
    let plan = match geprueft {
        Ok(Ok(plan)) => plan,
        Ok(Err(antwort)) => {
            audit_abgewiesen(&zustand, antwort.status(), "Kettenstart abgelehnt", PFAD);
            return antwort.into_response();
        }
        Err(fehler) => return serverfehler(&zustand, "chain_start", &fehler.to_string(), PFAD),
    };
    let kontext = StartKontext {
        backend: "chain".to_owned(),
        klasse: plan.klasse.clone(),
        cwd: plan.cwd.clone(),
        zugriff: Some(plan.zugriff.clone()),
        vorgaenger: None,
    };
    let (platz, kind, stderr) = match kette_kind_starten(&zustand, &plan, &kontext, PFAD).await {
        Ok(paar) => paar,
        Err(antwort) => return antwort.into_response(),
    };
    let (sender, empfaenger) = tokio::sync::oneshot::channel::<StartErgebnis>();
    let frist = start_frist(plan.auto);
    tokio::spawn(betreue_kette(
        zustand.clone(),
        kontext,
        platz,
        kind,
        stderr,
        sender,
        frist,
    ));
    match tokio::time::timeout(frist + Duration::from_secs(25), empfaenger).await {
        Ok(Ok(StartErgebnis::Id(id))) => {
            (StatusCode::ACCEPTED, Json(json!({"run_id": id}))).into_response()
        }
        Ok(Ok(StartErgebnis::Fehler { code, text })) => match code {
            Some(5) => {
                if text.contains("reserviert") {
                    konflikt("chain_reserved", TEXT_RESERVIERT, None)
                } else {
                    konflikt("folder_in_use", TEXT_IN_BENUTZUNG, None)
                }
            }
            Some(2) => json_fehler(StatusCode::BAD_REQUEST, format!("Invalid input: {text}")),
            _ => json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_START_FEHLGESCHLAGEN,
            ),
        },
        Ok(Ok(StartErgebnis::Zeit)) | Ok(Err(_)) | Err(_) => json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_START_FEHLGESCHLAGEN,
        ),
    }
}

/// Erste sinnvolle Zeile einer Fehlerausgabe ohne den Praefix `chain run: `.
fn fehlertext(roh: &str) -> String {
    let zeile = roh
        .lines()
        .map(str::trim)
        .find(|z| !z.is_empty())
        .unwrap_or("");
    kuerzen_zeichen(zeile.trim_start_matches("chain run: "), 300)
}

/// Besitzt das Kind der Kette bis zum Ende und haelt seinen Platz im Laufzaehler.
async fn betreue_kette(
    zustand: AppState,
    kontext: StartKontext,
    platz: KinderPlatz,
    mut kind: tokio::process::Child,
    stderr: tokio::process::ChildStderr,
    sender: tokio::sync::oneshot::Sender<StartErgebnis>,
    frist: Duration,
) {
    let mut leser = BufReader::new(stderr);
    let mut erste = String::new();
    match tokio::time::timeout(frist, leser.read_line(&mut erste)).await {
        Err(_) => {
            audit_start(
                &zustand,
                &kontext,
                None,
                "failed",
                Some("run_id_timeout"),
                Some(&format!("no run ID line within {} s", frist.as_secs())),
            );
            beende_kind(&mut kind, &zustand, None).await;
            let _ = sender.send(StartErgebnis::Zeit);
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
            let _ = sender.send(StartErgebnis::Zeit);
            return;
        }
        Ok(Ok(_)) => {}
    }
    if let Some(id) = erste.trim().strip_prefix("run: ").map(str::trim)
        && RunId::parse(id).is_ok()
    {
        let _ = sender.send(StartErgebnis::Id(id.to_owned()));
        audit_start(&zustand, &kontext, Some(id), "gestartet", None, None);
        let waechter = super::benachrichtigung::starte_wartezustand_waechter(
            zustand.daten.clone(),
            id.to_owned(),
            "waiting_plan_approval",
            super::benachrichtigung::EreignisArt::PlanWartetAufFreigabe,
        );
        let mut senke = tokio::io::sink();
        let _ = tokio::io::copy(&mut leser, &mut senke).await;
        let _ = kind.wait().await;
        if let Some(handle) = waechter {
            handle.abort();
        }
        // Wie bei Laeufen: erst den Platz freigeben, dann protokollieren.
        drop(platz);
        audit_kind_eingesammelt(&zustand, id);
        super::benachrichtigung::melde_laufende(zustand.daten.clone(), id.to_owned(), true).await;
        return;
    }
    // Fehlerpfad: Rest der Ausgabe einsammeln, Exit-Code lesen.
    let mut rest = String::new();
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        (&mut leser).take(4096).read_to_string(&mut rest),
    )
    .await;
    let code = match tokio::time::timeout(Duration::from_secs(10), kind.wait()).await {
        Ok(Ok(status)) => status.code(),
        _ => {
            beende_kind(&mut kind, &zustand, None).await;
            None
        }
    };
    let text = fehlertext(&format!("{erste}{rest}"));
    audit_start(
        &zustand,
        &kontext,
        None,
        "failed",
        Some("kette_beendet"),
        Some(&format!(
            "Exit {}",
            code.map_or_else(|| "?".to_owned(), |c| c.to_string())
        )),
    );
    let _ = sender.send(StartErgebnis::Fehler { code, text });
}

// ---------- POST /api/chains/{id}/cancel ----------

async fn abbrechen(State(zustand): State<AppState>, AxumPfad(id): AxumPfad<String>) -> Response {
    let pfad = format!("/api/chains/{id}/cancel");
    let run = match lauf_id(&zustand, &id, &pfad) {
        Ok(run) => run,
        Err(antwort) => return antwort.into_response(),
    };
    let arbeit = zustand.clone();
    let pruef_run = run.clone();
    let vorhanden = tokio::task::spawn_blocking(move || {
        ledger_lesen(&arbeit.daten).map(|l| l.is_some_and(|l| kette_vorhanden(&l, &pruef_run)))
    })
    .await
    .unwrap_or_else(|f| Err(f.to_string()));
    match vorhanden {
        Ok(true) => {}
        Ok(false) => return json_fehler(StatusCode::NOT_FOUND, "Unknown chain"),
        Err(detail) => return serverfehler(&zustand, "chain_cancel", &detail, &pfad),
    }
    let programm = match super::aktuelles_programm() {
        Ok(programm) => programm,
        Err(fehler) => {
            audit_abbrechen(&zustand, &id, "failed", Some("current_exe"), Some(&fehler));
            return json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            );
        }
    };
    let ausgang = tokio::time::timeout(
        ABBRUCH_FRIST,
        tokio::process::Command::new(programm)
            .arg("chain")
            .arg("cancel")
            .arg(run.as_str())
            .env("KALNOR_DATA", &zustand.daten)
            .stdin(Stdio::null())
            .output(),
    )
    .await;
    match ausgang {
        Ok(Ok(ausgabe)) if ausgabe.status.success() => {
            audit_abbrechen(&zustand, &id, "abgebrochen", None, None);
            Json(json!({"run_id": id})).into_response()
        }
        Ok(Ok(ausgabe)) => {
            let roh = String::from_utf8_lossy(&ausgabe.stderr).into_owned();
            let meldung = kuerzen_zeichen(&fehlertext(&roh), MAX_AUDIT_PFAD);
            audit_abbrechen(&zustand, &id, "failed", None, Some(&meldung));
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not cleanly cancel chain. {meldung}"),
            )
        }
        Ok(Err(fehler)) => {
            audit_abbrechen(
                &zustand,
                &id,
                "failed",
                Some("spawn"),
                Some(&fehler.to_string()),
            );
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
        }
        Err(_) => {
            audit_abbrechen(
                &zustand,
                &id,
                "failed",
                Some("zeitueberschreitung"),
                Some("chain cancel timed out"),
            );
            json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_AKTION_FEHLGESCHLAGEN,
            )
        }
    }
}

// ---------- POST /api/chains/{id}/proceed ----------

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProceedFormular {
    #[serde(default)]
    note: Option<String>,
}

fn parse_proceed_form(
    zustand: &AppState,
    pfad: &str,
    koerper: Result<Bytes, BytesRejection>,
) -> Result<ProceedFormular, super::ApiError> {
    let bytes = match koerper {
        Ok(bytes) => bytes,
        Err(BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_))) => {
            audit_abgewiesen(
                zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds limit",
                pfad,
            );
            return Err(
                json_fehler(StatusCode::PAYLOAD_TOO_LARGE, MELDUNG_ANFRAGE_ZU_GROSS).into(),
            );
        }
        Err(_) => {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "Invalid request body",
                pfad,
            );
            return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body").into());
        }
    };
    let formular: ProceedFormular = if bytes.is_empty() {
        ProceedFormular::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(f) => f,
            Err(_) => {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid JSON", pfad);
                return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body").into());
            }
        }
    };
    if formular.note.as_deref().is_some_and(enthaelt_nul) {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "NUL byte in note", pfad);
        return Err(ungueltig("note", "NUL byte in text").into());
    }
    Ok(formular)
}

async fn fortsetzen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Bytes, BytesRejection>,
) -> Response {
    let pfad = format!("/api/chains/{id}/proceed");
    let run = match lauf_id(&zustand, &id, &pfad) {
        Ok(run) => run,
        Err(antwort) => return antwort.into_response(),
    };
    let formular = match parse_proceed_form(&zustand, &pfad, koerper) {
        Ok(formular) => formular,
        Err(antwort) => return antwort.into_response(),
    };
    let arbeit = zustand.clone();
    let pruef_run = run.clone();
    let note = formular.note;
    let ergebnis = tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(ProceedFehler::Intern)? else {
            return Err(ProceedFehler::Unbekannt);
        };
        proceed_kern(&arbeit.daten, &ledger, &pruef_run, note.as_deref())
    })
    .await
    .unwrap_or_else(|f| Err(ProceedFehler::Intern(f.to_string())));

    match ergebnis {
        Ok(ok) => {
            super::audit_json(
                &zustand,
                json!({
                    "ts": crate::konfig::jetzt_ts(),
                    "action": "chain_proceed",
                    "run_id": id,
                    "result": "succeeded",
                    "has_note": ok.note.is_some(),
                }),
            );
            Json(json!({
                "run_id": ok.run_id,
                "state": ok.state,
                "note": ok.note,
                "decided_at": ok.decided_at,
            }))
            .into_response()
        }
        Err(ProceedFehler::Unbekannt) => json_fehler(StatusCode::NOT_FOUND, "Unknown chain"),
        Err(ProceedFehler::Ungueltig(text)) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid note", &pfad);
            ungueltig("note", text)
        }
        Err(fehler @ ProceedFehler::FalscherZustand(_)) => {
            audit_abgewiesen(
                &zustand,
                StatusCode::CONFLICT,
                "Chain is not waiting for plan approval",
                &pfad,
            );
            konflikt("invalid_state", &fehler.to_string(), Some(&id))
        }
        Err(fehler @ ProceedFehler::Abgebrochen) => {
            audit_abgewiesen(&zustand, StatusCode::CONFLICT, "Cancel requested", &pfad);
            konflikt("cancelled", &fehler.to_string(), Some(&id))
        }
        Err(fehler @ ProceedFehler::SupervisorTot) => {
            audit_abgewiesen(&zustand, StatusCode::CONFLICT, "Supervisor gone", &pfad);
            konflikt("supervisor_gone", &fehler.to_string(), Some(&id))
        }
        Err(fehler @ ProceedFehler::BereitsFreigegeben) => {
            audit_abgewiesen(&zustand, StatusCode::CONFLICT, "Already proceeded", &pfad);
            konflikt("already_proceeded", &fehler.to_string(), Some(&id))
        }
        Err(ProceedFehler::Intern(detail)) => {
            serverfehler(&zustand, "chain_proceed", &detail, &pfad)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KETTEN_START_FRIST, start_frist};
    use std::time::Duration;

    #[test]
    fn startfrist_deckt_im_modus_auto_den_kontingent_vorlauf() {
        // Modus fixed: unveraendert 30 s.
        assert_eq!(start_frist(false), KETTEN_START_FRIST);
        // Modus auto: deepseek, kimi und codex app-server nacheinander mit je 10 s
        // ausgereizt (30 s) passen samt Reserve vor die 30 s des uebrigen Vorlaufs.
        let vorlauf = start_frist(true) - KETTEN_START_FRIST;
        assert_eq!(vorlauf, crate::kontingente::LADEN_OBERGRENZE);
        assert!(vorlauf >= Duration::from_secs(30), "{vorlauf:?}");
    }
}
