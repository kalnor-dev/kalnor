//! Verwaltete llama.cpp-Server in der Arbeitsflaeche (R22L): anlegen, Start/Stopp,
//! Messen und Empfehlung. Dieselben Funktionen wie `kalnor local ...`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, audit, audit_abgewiesen, json_fehler};
use crate::fehler::Fehler;
use crate::llama::befehl as llama_befehl;
use crate::llama::konfig::{erlaubte_optionen, konfig_ohne_pfade, modell_anzeigename};
use crate::llama::lauf::{self, StartErgebnis};
use crate::llama::messen::{self, Auftrag};
use crate::llama::{Kategorie, Verwaltet};
use crate::lokal::{self, Server};

/// Antwort mit fester Kategorie: nur `category` und der feste Kurztext, nie Freitext aus
/// `llama/`. Die volle Diagnose steht im Audit-Log (`detail`) bzw. in der CLI.
fn kategorie_antwort(status: StatusCode, kategorie: Kategorie) -> Response {
    let mut antwort = (
        status,
        Json(json!({"error": kategorie.meldung(), "category": kategorie.name(), "code": kategorie.name()})),
    )
        .into_response();
    super::setze_sicherheits_header(antwort.headers_mut());
    antwort
}

/// Antwort fuer einen Fehler ohne Audit-Eintrag (409 bei Bedienfehlern, sonst 500).
pub(super) fn fehler_ohne_freitext(fehler: &Fehler) -> Response {
    if let Fehler::Schreiben(f) = fehler {
        return super::schreiben::schreib_antwort(f);
    }
    let status = match fehler {
        Fehler::Bedienung(_) | Fehler::Llama(..) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    kategorie_antwort(status, crate::llama::kategorie(fehler))
}

/// Antwort fuer einen Fehler (409 bei Bedienfehlern, sonst 500) ohne Freitext.
fn fehler_antwort(zustand: &AppState, aktion: &str, fehler: &Fehler) -> Response {
    super::audit_json(
        zustand,
        json!({"ts": crate::konfig::jetzt_ts(), "action": aktion, "result": "failed",
               "detail": fehler.to_string().chars().take(4000).collect::<String>()}),
    );
    fehler_ohne_freitext(fehler)
}

/// Ersetzt die Freitexte eines Messergebnisses durch feste Hinweise und Modellpfade durch
/// Dateinamen (`model`, `settings`); Details zeigt die CLI.
fn ergebnisse_ohne_freitext(wert: &mut Value) {
    let Some(liste) = wert.get_mut("results").and_then(Value::as_array_mut) else {
        return;
    };
    for e in liste {
        let Some(karte) = e.as_object_mut() else {
            continue;
        };
        if karte.get("bereinigung").is_some_and(|b| !b.is_null()) {
            karte.insert("bereinigung".to_owned(), json!(HINWEIS_BEREINIGUNG));
        }
        if karte.get("hinweis").is_some_and(|h| !h.is_null()) {
            karte.insert("hinweis".to_owned(), json!(HINWEIS_MESSUNG));
        }
        if let Some(settings) = karte.get_mut("settings") {
            konfig_ohne_pfade(settings);
        }
        // Ein Pfad als `model` (Eingabe des Aufrufers oder aus der Konfiguration) zeigt nur den Namen,
        // auch mit fremdem Server-Praefix (`NAME:/pfad/x.gguf`).
        if let Some(Value::String(modell)) = karte.get_mut("model")
            && let Some(name) = modell_pfad(modell).map(|p| modell_anzeigename(p).to_owned())
        {
            *modell = name;
        }
    }
}

/// Der Pfadteil einer Modellangabe, falls sie einen absoluten Pfad enthaelt (mit oder ohne
/// `NAME:`-Praefix); Ollama-Namen (`hf.co/user/modell:Q4`) enthalten weder fuehrenden `/` noch `:/`.
fn modell_pfad(modell: &str) -> Option<&str> {
    if modell.starts_with('/') {
        return Some(modell);
    }
    modell.find(":/").map(|i| &modell[i + 1..])
}

const HINWEIS_MESSUNG: &str = "Measurement incomplete; details: kalnor local bench (CLI)";
const HINWEIS_BEREINIGUNG: &str = "Cleanup incomplete; details: kalnor local bench (CLI)";

fn berechne_fit_assessment(konfig: &Verwaltet) -> Option<Value> {
    let bild = crate::einstellungen::hardware::erkennen_gespeichert(konfig.gpu, false);
    let hw = bild.fuer_rechnung(konfig.gpu);
    let modell_pfad = crate::llama::ollama::modell_datei_geprueft(&konfig.model)
        .ok()?
        .pfad;
    let modell = crate::llama::gguf::datei_lesen(&modell_pfad).ok()?;
    let entwurf = konfig.draft_model.as_deref().and_then(|d| {
        let p = crate::llama::ollama::modell_datei_geprueft(d).ok()?.pfad;
        crate::llama::gguf::datei_lesen(&p).ok()
    });
    let eingabe = crate::einstellungen::passung::Eingabe {
        ziel_ctx: konfig.ctx,
        cache_k: konfig.cache_type_k.as_deref(),
        cache_v: konfig.cache_type_v.as_deref(),
        flash_attn: konfig.flash_attn,
        entwurf: entwurf.as_ref(),
        extra_args: &konfig.extra_args,
    };
    let r = crate::einstellungen::passung::rechnen(&hw, &modell, &eingabe).ok()?;
    Some(json!({
        "fit": r.fit,
        "traffic_light": r.traffic_light,
        "is_moe": r.is_moe,
        "cpu_moe": r.cpu_moe,
        "gpu_layers": r.gpu_layers,
        "vram_mib": r.vram_mib,
        "ram_mib": r.ram_mib,
        "budget_mib": r.budget_mib,
    }))
}

/// `GET /api/local/managed`: verwaltete Server mit Konfiguration und Zustand,
/// installierte Ollama-Modelle und erlaubte Zusatzoptionen. Die Konfiguration zeigt statt
/// `model`/`draft_model` nur `model_name`/`draft_model_name` (Dateiname bzw. `ollama:NAME:TAG`).
pub(super) async fn liste(State(zustand): State<AppState>) -> Response {
    let ergebnis = tokio::task::spawn_blocking(|| -> Result<Value, Fehler> {
        let mut server = Vec::new();
        for s in lokal::gespeichert()?.unwrap_or_default() {
            let Some(konfig) = &s.managed else { continue };
            let status = lauf::status(&s)?;
            let mut config = json!(konfig);
            konfig_ohne_pfade(&mut config);
            let fit_assessment = berechne_fit_assessment(konfig);
            let mut eintrag = json!({
                "name": s.name, "base_url": s.base_url, "config": config,
                "state": status.state, "pid": status.pid,
                "logs_hint": format!("Logs: kalnor local status {}", s.name),
            });
            if let Some(fit) = fit_assessment {
                eintrag["fit_assessment"] = fit;
            }
            server.push(eintrag);
        }
        Ok(json!({
            "servers": server,
            "ollama_models": messen::ollama_modelle(),
            "allowed_options": erlaubte_optionen(),
        }))
    })
    .await;
    match ergebnis {
        Ok(Ok(wert)) => Json(wert).into_response(),
        Ok(Err(f)) => fehler_antwort(&zustand, "local_list", &f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Query cancelled"),
    }
}

/// Formular von `POST /api/local/managed`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Anlegen {
    name: String,
    #[serde(default)]
    base_url: Option<String>,
    managed: Verwaltet,
    /// Einen vorhandenen Server gleichen Namens ersetzen (E12); sonst Antwort 409.
    #[serde(default)]
    replace: bool,
}

/// `POST /api/local/managed`: verwalteten Server anlegen. Ein vorhandener Name ergibt 409,
/// ersetzt wird nur mit `replace: true` (E12).
pub(super) async fn anlegen(
    State(zustand): State<AppState>,
    koerper: Result<Json<Anlegen>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/local/managed";
    let Ok(Json(formular)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid form", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let name = formular.name.clone();
    let probe = Server {
        name: name.clone(),
        kind: "llamacpp".to_owned(),
        base_url: formular
            .base_url
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:8091/v1".to_owned()),
        managed: Some(formular.managed.clone()),
    };
    if probe.pruefen().is_err() {
        super::audit_lokal(
            &zustand,
            "local_add",
            "rejected",
            &name,
            Some(("reason", "Invalid server")),
        );
        return kategorie_antwort(StatusCode::BAD_REQUEST, Kategorie::KonfigUngueltig);
    }
    let ersetzen = formular.replace;
    let ergebnis = tokio::task::spawn_blocking(move || {
        llama_befehl::verwalteten_anlegen(
            &formular.name,
            formular.base_url,
            formular.managed,
            ersetzen,
        )
    })
    .await;
    match ergebnis {
        Ok(Err(crate::lokal::HinzuFehler::Existiert(_))) => {
            super::audit_lokal(
                &zustand,
                "local_add",
                "rejected",
                &name,
                Some(("reason", "Server existiert bereits")),
            );
            json_fehler(
                StatusCode::CONFLICT,
                "A server with this name already exists; check Replace existing to overwrite it",
            )
        }
        Ok(Err(crate::lokal::HinzuFehler::Anderer(f))) => {
            super::audit_lokal_fehler(&zustand, "local_add", &name, Some(&f));
            fehler_ohne_freitext(&f)
        }
        Ok(Ok((server, _))) => {
            super::modelle::lokal_modelle_cache_leeren();
            super::audit_lokal(&zustand, "local_add", "ok", &name, None);
            Json(json!({"ok": true, "name": name, "base_url": server.base_url})).into_response()
        }
        Err(_) => {
            super::audit_lokal_fehler(&zustand, "local_add", &name, None);
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Could not save server")
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartFormular {
    #[serde(default)]
    replace: bool,
}

/// `POST /api/local/servers/{name}/start`: startet einen verwalteten Server.
pub(super) async fn starten(
    State(zustand): State<AppState>,
    AxumPfad(name): AxumPfad<String>,
    koerper: Result<Json<StartFormular>, JsonRejection>,
) -> Response {
    let Ok(Json(formular)) = koerper else {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<StartErgebnis, Fehler> {
        let (server, _) = lauf::verwalteten_laden(&name)?;
        lauf::start(&server, formular.replace, lauf::START_FRIST)
    })
    .await;
    match ergebnis {
        Ok(Ok(StartErgebnis::Gestartet { sekunden })) => {
            super::modelle::lokal_modelle_cache_leeren();
            audit(&zustand, "local_start", "ok");
            Json(json!({"ok": true, "started": true, "seconds": sekunden})).into_response()
        }
        Ok(Ok(StartErgebnis::SchonAktiv)) => {
            Json(json!({"ok": true, "started": false})).into_response()
        }
        Ok(Err(f)) => fehler_antwort(&zustand, "local_start", &f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Start cancelled"),
    }
}

/// `POST /api/local/servers/{name}/stop`: haelt einen verwalteten Server an.
pub(super) async fn stoppen(
    State(zustand): State<AppState>,
    AxumPfad(name): AxumPfad<String>,
) -> Response {
    let ergebnis = tokio::task::spawn_blocking(move || -> Result<bool, Fehler> {
        lauf::verwalteten_laden(&name)?;
        lauf::stop(&name)
    })
    .await;
    match ergebnis {
        Ok(Ok(lief)) => {
            super::modelle::lokal_modelle_cache_leeren();
            audit(&zustand, "local_stop", "ok");
            Json(json!({"ok": true, "was_running": lief})).into_response()
        }
        Ok(Err(f)) => fehler_antwort(&zustand, "local_stop", &f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Stop cancelled"),
    }
}

/// Formular von `POST /api/local/bench`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BenchFormular {
    /// Fehlt es, steht genau ein verwalteter Server in `servers`; sein Modell loest der Server
    /// aus der gespeicherten Konfiguration auf (die Liste zeigt nur den Dateinamen).
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    servers: Vec<String>,
    prompt_tokens: Option<u32>,
    gen_tokens: Option<u32>,
    runs: Option<u32>,
}

/// Zustand des (einen) Messauftrags dieses Prozesses.
struct Messauftrag {
    state: &'static str,
    abbruch: Arc<AtomicBool>,
    ergebnis: Option<Value>,
    fehler: Option<Kategorie>,
}

static MESSAUFTRAG: Mutex<Option<Messauftrag>> = Mutex::new(None);

fn auftrag_lesen() -> std::sync::MutexGuard<'static, Option<Messauftrag>> {
    MESSAUFTRAG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `POST /api/local/bench`: startet die Messung als Hintergrundauftrag (hoechstens einer
/// zugleich; Gesamtfrist 15 Minuten). Fortschritt: `GET /api/local/bench`.
pub(super) async fn bench(
    State(zustand): State<AppState>,
    koerper: Result<Json<BenchFormular>, JsonRejection>,
) -> Response {
    let Ok(Json(f)) = koerper else {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let model = match f.model {
        Some(m) => m,
        None => {
            let [name] = f.servers.as_slice() else {
                return json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: model missing (or specify exactly one managed server)",
                );
            };
            let name = name.clone();
            let geladen = tokio::task::spawn_blocking(move || lauf::verwalteten_laden(&name)).await;
            match geladen {
                Ok(Ok((_, konfig))) => konfig.model,
                Ok(Err(fehler)) => return fehler_antwort(&zustand, "local_bench", &fehler),
                Err(_) => {
                    return json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Benchmark cancelled");
                }
            }
        }
    };
    let auftrag = Auftrag {
        servers: f.servers,
        model,
        prompt_tokens: f.prompt_tokens.unwrap_or(1000),
        gen_tokens: f.gen_tokens.unwrap_or(128),
        runs: f.runs.unwrap_or(3),
    };
    let abbruch = Arc::new(AtomicBool::new(false));
    {
        let mut slot = auftrag_lesen();
        if slot.as_ref().is_some_and(|a| a.state == "running") {
            return json_fehler(StatusCode::CONFLICT, "A benchmark is already running");
        }
        *slot = Some(Messauftrag {
            state: "running",
            abbruch: Arc::clone(&abbruch),
            ergebnis: None,
            fehler: None,
        });
    }
    audit(&zustand, "local_bench", "started");
    let zustand_job = zustand.clone();
    std::thread::spawn(move || {
        let steuerung = messen::Steuerung::neu(Arc::clone(&abbruch), messen::GESAMTFRIST);
        let ergebnis = messen::messen(&auftrag, &steuerung);
        let abgebrochen = abbruch.load(Ordering::Relaxed);
        let mut slot = auftrag_lesen();
        let Some(job) = slot.as_mut() else { return };
        match ergebnis {
            Ok((hw, ergebnisse)) => {
                job.state = "done";
                let mut wert = json!({"hardware": hw, "results": ergebnisse});
                ergebnisse_ohne_freitext(&mut wert);
                job.ergebnis = Some(wert);
                audit(&zustand_job, "local_bench", "ok");
            }
            Err(f) => {
                job.state = if abgebrochen { "cancelled" } else { "failed" };
                job.fehler = Some(crate::llama::kategorie(&f));
                super::audit_json(
                    &zustand_job,
                    json!({"ts": crate::konfig::jetzt_ts(), "action": "local_bench",
                           "result": "failed", "detail": f.to_string()}),
                );
            }
        }
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({"ok": true, "state": "running"})),
    )
        .into_response()
}

/// `GET /api/local/bench`: Zustand (`idle`, `running`, `done`, `failed`, `cancelled`) und Ergebnis.
pub(super) async fn bench_status() -> Response {
    let slot = auftrag_lesen();
    match slot.as_ref() {
        None => Json(json!({"state": "idle"})).into_response(),
        Some(a) => Json(json!({"state": a.state, "result": a.ergebnis,
                        "error": a.fehler.map(Kategorie::meldung),
                        "category": a.fehler.map(Kategorie::name)}))
        .into_response(),
    }
}

/// `POST /api/local/bench/cancel`: bricht die laufende Messung ab (raeumt dabei auf).
pub(super) async fn bench_abbrechen(State(zustand): State<AppState>) -> Response {
    let slot = auftrag_lesen();
    match slot.as_ref().filter(|a| a.state == "running") {
        Some(a) => {
            a.abbruch.store(true, Ordering::Relaxed);
            audit(&zustand, "local_bench", "cancel");
            Json(json!({"ok": true})).into_response()
        }
        None => json_fehler(StatusCode::CONFLICT, "No benchmark is running"),
    }
}

/// Query von `GET /api/local/suggest`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SuggestQuery {
    model: String,
    cache_type: Option<String>,
    gpu: Option<u32>,
    ctx: Option<u32>,
}

/// `GET /api/local/suggest`: Empfehlung fuer gpu_layers, cpu_moe und ctx (schreibt nichts).
pub(super) async fn vorschlag(
    State(zustand): State<AppState>,
    Query(q): Query<SuggestQuery>,
) -> Response {
    let cache = q.cache_type.unwrap_or_else(|| "q8_0".to_owned());
    if !matches!(cache.as_str(), "f16" | "q8_0") {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cache_type");
    }
    if q.ctx.is_some_and(|c| !(256..=4_194_304).contains(&c)) {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: ctx");
    }
    let ergebnis = tokio::task::spawn_blocking(move || {
        llama_befehl::empfehlen(&q.model, &cache, q.gpu.unwrap_or(0), q.ctx)
    })
    .await;
    match ergebnis {
        Ok(Ok(e)) => Json(llama_befehl::empfehlung_json(&e)).into_response(),
        Ok(Err(f)) => fehler_antwort(&zustand, "local_suggest", &f),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Suggestion cancelled"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messergebnis_zeigt_nie_einen_modellpfad() {
        for (eingabe, erwartet) in [
            ("/home/u/Geheim/x.gguf", "x.gguf"),
            ("llama:/home/u/Geheim/x.gguf", "x.gguf"),
            ("a:b:/home/u/Geheim/x.gguf/", "x.gguf"),
            ("qwen3:8b", "qwen3:8b"),
            ("hf.co/user/modell:Q4", "hf.co/user/modell:Q4"),
            ("x.gguf", "x.gguf"),
        ] {
            let mut w = json!({"results": [{"model": eingabe, "settings": null}]});
            ergebnisse_ohne_freitext(&mut w);
            assert_eq!(w["results"][0]["model"], erwartet, "{eingabe:?}");
        }
    }
}
