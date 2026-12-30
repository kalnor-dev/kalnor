//! Parallel `/btw` side-chat, independent `/rubber-duck` second-model review,
//! and compact conversation summaries for Drag & Drop reference context.
//!
//! Side-chat and rubber-duck runs execute via the normal isolated `kalnor run`
//! pipeline (`--access none`, fresh session, no `--parent-run-id`) so they never
//! block or pollute the main conversation chain. Their run IDs are indexed under
//! `KALNOR_DATA/web/btw/` so the main sidebar hides them while their status and
//! answers stay queryable via `/api/runs/{id}/btw` and `/api/runs/{id}/rubber-duck`.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
use kalnor_protocol::RunId;

use super::{
    AppState, StartPlan, aenderungen, allgemein, audit_abgewiesen, audit_lokal,
    baue_gespraechskontext, externer_backend_name, fehler_json, json_fehler, json_fehler_code,
    kette_und_zweige, kuerzen_zeichen, lauf_meta, lauf_start, ledger_lesen, letzter_assistent_text,
    modelle, starte_lauf_kind_intern, verwaltung, werkzeuge,
};
use crate::backend::Backend;

static BTW_STORE_LOCK: Mutex<()> = Mutex::new(());
const MAX_RUBBER_DUCK_DIFF_CHARS: usize = 6_000;

const MAX_QUESTION_CHARS: usize = 8_000;
const MAX_SUMMARY_CHARS: usize = 4_000;
const MAX_BTW_ENTRIES: usize = 50;
/// Envelope markers for Drag & Drop referenced conversations (stripped in `verlaufsauftrag`).
pub(super) const REF_KONTEXT_START: &str = "[Referenced conversations]";
pub(super) const REF_KONTEXT_ENDE: &str = "[/Referenced conversations]";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SideChatEintrag {
    id: String,
    kind: String,
    run_id: String,
    question: String,
    backend: String,
    model: Option<String>,
    created_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SideChatDatei {
    entries: Vec<SideChatEintrag>,
}

fn btw_dir(daten: &Path) -> PathBuf {
    daten.join("web").join("btw")
}

fn ensure_btw_dir(daten: &Path) -> Result<PathBuf, String> {
    let dir = btw_dir(daten);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    Ok(dir)
}

fn chain_file(daten: &Path, chain_root: &str) -> PathBuf {
    btw_dir(daten).join(format!("{chain_root}.json"))
}

fn index_file(daten: &Path) -> PathBuf {
    btw_dir(daten).join("_index.json")
}

fn lade_chain_datei(daten: &Path, chain_root: &str) -> SideChatDatei {
    let Ok(raw) = fs::read_to_string(chain_file(daten, chain_root)) else {
        return SideChatDatei::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn speichere_chain_datei(
    daten: &Path,
    chain_root: &str,
    datei: &SideChatDatei,
) -> Result<(), String> {
    ensure_btw_dir(daten)?;
    let bytes = serde_json::to_vec_pretty(datei).map_err(|e| e.to_string())?;
    kalnor_security::fs_atomic::atomic_write(&chain_file(daten, chain_root), &bytes)
        .map_err(|e| e.to_string())
}

fn index_hinzufuegen(daten: &Path, run_id: &str) -> Result<(), String> {
    ensure_btw_dir(daten)?;
    let mut ids = alle_btw_ids(daten);
    ids.insert(run_id.to_owned());
    let mut sorted: Vec<String> = ids.into_iter().collect();
    sorted.sort();
    let bytes = serde_json::to_vec(&sorted).map_err(|e| e.to_string())?;
    kalnor_security::fs_atomic::atomic_write(&index_file(daten), &bytes).map_err(|e| e.to_string())
}

fn eintrag_speichern(daten: &Path, root: &str, entry: SideChatEintrag) -> Result<(), String> {
    let _guard = BTW_STORE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    index_hinzufuegen(daten, &entry.run_id)?;
    let mut datei = lade_chain_datei(daten, root);
    datei.entries.push(entry);
    if datei.entries.len() > MAX_BTW_ENTRIES {
        let drop_n = datei.entries.len() - MAX_BTW_ENTRIES;
        datei.entries.drain(..drop_n);
    }
    speichere_chain_datei(daten, root, &datei)
}

fn sammle_arbeitskopie_diff(
    zustand: &AppState,
    ledger: &SqliteLedger,
    kette: &[String],
) -> Option<String> {
    let mut session_und_cwd: Option<(String, PathBuf)> = None;
    for cid in kette.iter().rev() {
        let Ok(rid) = RunId::parse(cid) else {
            continue;
        };
        let Ok(evs) = ledger.ereignisse(&rid) else {
            continue;
        };
        let Some(gestartet) = lauf_start(&evs) else {
            continue;
        };
        let Some(session) = gestartet
            .arbeitskopie_schluessel()
            .filter(|s| kalnor_workcopy::arbeitskopie_id_gueltig(s))
        else {
            continue;
        };
        let Some(cwd_raw) = gestartet.cwd.bekannt() else {
            continue;
        };
        let Ok(cwd) = aenderungen::gepruefte_cwd(cwd_raw, zustand) else {
            continue;
        };
        if aenderungen::arbeitskopie_existiert_meta(&zustand.daten, session) {
            session_und_cwd = Some((session.to_owned(), cwd));
            break;
        }
    }
    let (session, cwd) = session_und_cwd?;
    let ak = kalnor_workcopy::Arbeitskopie::oeffnen(&zustand.daten, &session, &cwd).ok()?;
    let aend = ak.aenderungen().ok()?;
    let mut out = String::new();
    for eintrag in aend
        .eintraege
        .iter()
        .filter(|e| !e.ignoriert && e.gesperrt_grund.is_none())
        .take(8)
    {
        if out.chars().count() >= MAX_RUBBER_DUCK_DIFF_CHARS {
            break;
        }
        let Ok(diff) = ak.datei_diff(Path::new(&eintrag.pfad)) else {
            continue;
        };
        if diff.binaer || diff.zu_gross || diff.hunks.is_empty() {
            out.push_str(&format!("--- {}\n(non-text or empty diff)\n", diff.pfad));
            continue;
        }
        out.push_str(&format!("--- {}\n", diff.pfad));
        for hunk in diff.hunks.iter().take(4) {
            out.push_str(&format!("@@ -{}, +{} @@\n", hunk.alt_start, hunk.neu_start));
            for zeile in hunk.zeilen.iter().take(40) {
                let prefix = match zeile.art {
                    kalnor_workcopy::ZeilenArt::Kontext => ' ',
                    kalnor_workcopy::ZeilenArt::Entfernt => '-',
                    kalnor_workcopy::ZeilenArt::Hinzugefuegt => '+',
                };
                out.push(prefix);
                out.push_str(&zeile.text);
                out.push('\n');
            }
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        // Filter secrets BEFORE truncating so a secret spanning the truncation boundary
        // cannot be sliced into an unrecognized partial prefix.
        let gefiltert = kalnor_security::filtern(trimmed);
        Some(kuerzen_zeichen(&gefiltert, MAX_RUBBER_DUCK_DIFF_CHARS))
    }
}

/// Returns the set of all side-chat and rubber-duck run IDs so the main sidebar hides them.
#[must_use]
pub(super) fn alle_btw_ids(daten: &Path) -> HashSet<String> {
    let Ok(raw) = fs::read_to_string(index_file(daten)) else {
        return HashSet::new();
    };
    serde_json::from_str::<Vec<String>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn chain_root_fuer(ledger: &SqliteLedger, run_id: &RunId) -> Result<(String, Vec<String>), String> {
    let (kette, _) =
        kette_und_zweige(ledger, run_id, None).map_err(|_| "Unknown conversation".to_owned())?;
    let root = kette
        .first()
        .cloned()
        .unwrap_or_else(|| run_id.as_str().to_owned());
    Ok((root, kette))
}

fn anreichern_mit_ledger(
    ledger: Option<&SqliteLedger>,
    eintraege: &[SideChatEintrag],
    kind_filter: &str,
) -> Vec<Value> {
    eintraege
        .iter()
        .filter(|e| e.kind == kind_filter)
        .map(|e| {
            let (state, answer, failure) = ledger
                .and_then(|l| {
                    let rid = RunId::parse(&e.run_id).ok()?;
                    let z = l.zustand(&rid).ok()?;
                    let evs = l.ereignisse_gefiltert(&rid).ok().unwrap_or_default();
                    let ans = letzter_assistent_text(&evs).map(|t| kalnor_security::filtern(&t));
                    let fail = fehler_json(&evs);
                    Some((z.zustand, ans, fail))
                })
                .unwrap_or_else(|| ("running".to_owned(), None, Value::Null));
            json!({
                "id": e.id,
                "kind": e.kind,
                "run_id": e.run_id,
                "question": e.question,
                "backend": e.backend,
                "model": e.model,
                "created_at": e.created_at,
                "state": state,
                "answer": answer,
                "failure": failure,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BtwFormular {
    question: String,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RubberDuckFormular {
    #[serde(default)]
    focus: String,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

/// Selects a second, independent backend/model different from the primary conversation backend.
#[must_use]
pub(super) fn waehle_unabhaengigen_reviewer(
    primaer_backend: Backend,
    primaer_modell: Option<&str>,
    local_only: bool,
    verfuegbar: &[Value],
) -> Option<(Backend, Option<String>)> {
    let modell_ids = |entry: &Value| -> Vec<String> {
        entry
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let ist_bereit = |entry: &Value| entry.get("available").and_then(Value::as_bool) == Some(true);
    fn backend_id(entry: &Value) -> Option<&str> {
        entry.get("id").and_then(Value::as_str)
    }

    if local_only {
        let lokal = verfuegbar
            .iter()
            .find(|b| backend_id(b) == Some("local") && ist_bereit(b))?;
        let modelle = modell_ids(lokal);
        let anderes = modelle
            .iter()
            .find(|m| Some(m.as_str()) != primaer_modell)
            .or_else(|| modelle.first())
            .cloned();
        return Some((Backend::Lokal, anderes));
    }
    // Prefer a different ready backend first (genuine model diversity).
    for b in verfuegbar {
        if !ist_bereit(b) {
            continue;
        }
        let Some(id) = backend_id(b) else {
            continue;
        };
        let Ok(parsed) = Backend::parsen(Some(id)) else {
            continue;
        };
        if parsed != primaer_backend {
            let mdl = modell_ids(b).into_iter().next();
            return Some((parsed, mdl));
        }
    }
    // Fallback: a different model on the same ready backend.
    for b in verfuegbar {
        if !ist_bereit(b) {
            continue;
        }
        let Some(id) = backend_id(b) else {
            continue;
        };
        let Ok(parsed) = Backend::parsen(Some(id)) else {
            continue;
        };
        if parsed == primaer_backend {
            let modelle = modell_ids(b);
            let anderes = modelle
                .iter()
                .find(|m| Some(m.as_str()) != primaer_modell)
                .or_else(|| modelle.first())
                .cloned();
            return Some((parsed, anderes));
        }
    }
    None
}

/// `GET /api/runs/{id}/btw`: returns all parallel `/btw` side-chat entries for a conversation.
pub(super) async fn btw_lesen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/btw");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let daten = zustand.daten.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, &'static str)> {
        let Some(ledger) = ledger_lesen(&daten)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?
        else {
            return Err((StatusCode::NOT_FOUND, "Unknown run"));
        };
        let (root, _) = chain_root_fuer(&ledger, &run_id)
            .map_err(|_| (StatusCode::NOT_FOUND, "Unknown run"))?;
        let datei = lade_chain_datei(&daten, &root);
        let items = anreichern_mit_ledger(Some(&ledger), &datei.entries, "btw");
        Ok(json!({ "conversation_id": root, "entries": items }))
    })
    .await;
    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `DELETE /api/runs/{id}/btw`: clears `/btw` side-chat history for a conversation.
pub(super) async fn btw_leeren(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/btw");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let daten = zustand.daten.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), (StatusCode, &'static str)> {
        let Some(ledger) = ledger_lesen(&daten)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?
        else {
            return Err((StatusCode::NOT_FOUND, "Unknown run"));
        };
        let (root, _) = chain_root_fuer(&ledger, &run_id)
            .map_err(|_| (StatusCode::NOT_FOUND, "Unknown run"))?;
        let _guard = BTW_STORE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut datei = lade_chain_datei(&daten, &root);
        datei.entries.retain(|e| e.kind != "btw");
        speichere_chain_datei(&daten, &root, &datei).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not clear side chat",
            )
        })
    })
    .await;
    match res {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

struct SideChatPrep {
    root: String,
    backend: Backend,
    model: Option<String>,
    prompt: String,
    cwd: PathBuf,
    local_only: bool,
}

fn prepare_btw_run(
    daten: &Path,
    run_id: &RunId,
    req_backend: Option<&str>,
    req_model: Option<&str>,
    question: &str,
) -> Result<SideChatPrep, (StatusCode, String)> {
    let Some(ledger) = ledger_lesen(daten).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
    else {
        return Err((StatusCode::NOT_FOUND, "Unknown run".to_owned()));
    };
    let (root, kette) = chain_root_fuer(&ledger, run_id).map_err(|e| (StatusCode::NOT_FOUND, e))?;
    let local_only = verwaltung::ist_local_only(&ledger, daten, run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_owned()))?;
    let evs = ledger
        .ereignisse(run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (meta_backend, meta_model, _meta_cwd) = lauf_meta(&evs);
    let default_backend =
        Backend::parsen(Some(externer_backend_name(&meta_backend))).unwrap_or(Backend::Claude);
    let backend = match req_backend.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => Backend::parsen(Some(b))
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid input: backend".to_owned()))?,
        None => default_backend,
    };
    if local_only && backend != Backend::Lokal {
        return Err((
            StatusCode::CONFLICT,
            "Conversation is locked to local-only; side chat must also use a local backend"
                .to_owned(),
        ));
    }
    let model = req_model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (backend == default_backend)
                .then(|| meta_model.bekannt().cloned())
                .flatten()
        });
    let snapshot =
        baue_gespraechskontext(&ledger, &kette, backend, model.as_deref()).unwrap_or_default();
    let bounded = kuerzen_zeichen(&snapshot, 8_000);
    let prompt = format!(
        "[Side question (/btw) — answer briefly and directly without modifying files. \
         This side chat is isolated from the main conversation.]\n\n\
         {bounded}\n\n[Side question]\n{question}"
    );
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| (StatusCode::INTERNAL_SERVER_ERROR, "HOME not set".to_owned()))?;
    let cwd = allgemein::wurzel(&home, daten)
        .and_then(|w| allgemein::gespraech_anlegen(&w, &home, daten))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(SideChatPrep {
        root,
        backend,
        model,
        prompt,
        cwd,
        local_only,
    })
}

fn side_chat_plan(
    backend: Backend,
    cwd: PathBuf,
    model: Option<String>,
    prompt: String,
    timeout_s: u64,
    local_only: bool,
) -> StartPlan {
    StartPlan {
        backend,
        klasse: modelle::klasse_name(backend),
        cwd,
        modell: model,
        zugriff: "none".to_owned(),
        timeout_s: Some(timeout_s),
        resume: None,
        folgt_auf: None,
        unterhaltung_fortsetzen: false,
        prompt,
        zugriff_im_audit: Some("none".to_owned()),
        reasoning: None,
        effort: None,
        agent: None,
        service_tier: None,
        fallback_model: None,
        max_budget_usd: None,
        werkzeuge: werkzeuge::WerkzeugWahl::default(),
        prompt_stdin: true,
        anhaenge: Vec::new(),
        bild_kennungen: Vec::new(),
        worktree: false,
        worktree_branch: None,
        local_only,
        lese_ordner: Vec::new(),
        egress_proxy: false,
    }
}

fn side_chat_prep_error(err: Result<(StatusCode, String), tokio::task::JoinError>) -> Response {
    match err {
        Ok((StatusCode::CONFLICT, msg)) => json_fehler_code(
            StatusCode::CONFLICT,
            json!({ "code": "local_only_locked", "error": msg }),
        ),
        Ok((status, msg)) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `POST /api/runs/{id}/btw`: asks a quick parallel side question without blocking or polluting the main run.
pub(super) async fn btw_fragen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<BtwFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/btw");
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
    };
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let question = form.question.trim().to_owned();
    if question.is_empty()
        || question.chars().count() > MAX_QUESTION_CHARS
        || question.contains('\0')
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: question");
    }
    let daten = zustand.daten.clone();
    let req_backend = form.backend.clone();
    let req_model = form.model.clone();
    let q_clone = question.clone();
    let prep = tokio::task::spawn_blocking(move || {
        prepare_btw_run(
            &daten,
            &run_id,
            req_backend.as_deref(),
            req_model.as_deref(),
            &q_clone,
        )
    })
    .await;
    let SideChatPrep {
        root,
        backend,
        model,
        prompt,
        cwd,
        local_only,
    } = match prep {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return side_chat_prep_error(Ok(e)),
        Err(e) => return side_chat_prep_error(Err(e)),
    };
    let plan = side_chat_plan(backend, cwd, model.clone(), prompt, 120, local_only);
    let spawned_id = match starte_lauf_kind_intern(&zustand, plan, &pfad).await {
        Ok(rid) => rid,
        Err(resp) => return resp.into_response(),
    };
    let entry_id = format!("btw_{spawned_id}");
    let created_at = crate::konfig::jetzt_ts();
    let entry = SideChatEintrag {
        id: entry_id.clone(),
        kind: "btw".to_owned(),
        run_id: spawned_id.clone(),
        question: question.clone(),
        backend: backend.name().to_owned(),
        model: model.clone(),
        created_at: created_at.clone(),
    };
    let daten_save = zustand.daten.clone();
    let root_save = root.clone();
    let saved =
        tokio::task::spawn_blocking(move || eintrag_speichern(&daten_save, &root_save, entry))
            .await;
    if !matches!(saved, Ok(Ok(()))) {
        return json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save side-chat entry",
        );
    }
    audit_lokal(
        &zustand,
        "btw_ask",
        "ok",
        &root,
        Some(("run_id", &spawned_id)),
    );
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "id": entry_id,
            "conversation_id": root,
            "run_id": spawned_id,
            "question": question,
            "backend": backend.name(),
            "model": model,
            "created_at": created_at,
            "state": "running",
        })),
    )
        .into_response()
}

/// `GET /api/runs/{id}/rubber-duck`: returns independent second-model reviews for a conversation.
pub(super) async fn rubber_duck_lesen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/rubber-duck");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let daten = zustand.daten.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, &'static str)> {
        let Some(ledger) = ledger_lesen(&daten)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?
        else {
            return Err((StatusCode::NOT_FOUND, "Unknown run"));
        };
        let (root, _) = chain_root_fuer(&ledger, &run_id)
            .map_err(|_| (StatusCode::NOT_FOUND, "Unknown run"))?;
        let datei = lade_chain_datei(&daten, &root);
        let items = anreichern_mit_ledger(Some(&ledger), &datei.entries, "rubber_duck");
        Ok(json!({ "conversation_id": root, "reviews": items }))
    })
    .await;
    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

fn prepare_rubber_duck_run(
    zustand: &AppState,
    run_id: &RunId,
    req_backend: Option<&str>,
    req_model: Option<&str>,
    focus: &str,
    verfuegbare: &[Value],
) -> Result<SideChatPrep, (StatusCode, String)> {
    let daten = &zustand.daten;
    let Some(ledger) = ledger_lesen(daten).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
    else {
        return Err((StatusCode::NOT_FOUND, "Unknown run".to_owned()));
    };
    let (root, kette) = chain_root_fuer(&ledger, run_id).map_err(|e| (StatusCode::NOT_FOUND, e))?;
    let local_only = verwaltung::ist_local_only(&ledger, daten, run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_owned()))?;
    let evs = ledger
        .ereignisse(run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let (meta_backend, meta_model, _meta_cwd) = lauf_meta(&evs);
    let primaer_backend =
        Backend::parsen(Some(externer_backend_name(&meta_backend))).unwrap_or(Backend::Claude);
    let primaer_modell = meta_model.bekannt().map(String::as_str);
    let (backend, model) = match req_backend.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => {
            let parsed = Backend::parsen(Some(b))
                .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid input: backend".to_owned()))?;
            if local_only && parsed != Backend::Lokal {
                return Err((
                    StatusCode::CONFLICT,
                    "Conversation is locked to local-only; reviewer must be local".to_owned(),
                ));
            }
            let m = req_model
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned);
            (parsed, m)
        }
        None => {
            waehle_unabhaengigen_reviewer(primaer_backend, primaer_modell, local_only, verfuegbare)
                .unwrap_or(if local_only {
                    (Backend::Lokal, None)
                } else {
                    (primaer_backend, None)
                })
        }
    };
    let snapshot =
        baue_gespraechskontext(&ledger, &kette, backend, model.as_deref()).unwrap_or_default();
    let bounded = kuerzen_zeichen(&snapshot, 12_000);
    let diff_block = sammle_arbeitskopie_diff(zustand, &ledger, &kette)
        .map(|d| format!("\n\n[Working Copy Diff Under Review]\n```diff\n{d}\n```"))
        .unwrap_or_default();
    let focus_block = if focus.is_empty() {
        String::new()
    } else {
        format!("\nFocus area requested by user: {focus}\n")
    };
    let prompt = format!(
        "[Rubber-Duck Independent Review]\n\
         You are an independent second reviewer evaluating another model's plan/work.\n\
         Your job is to find blind spots, fragile assumptions, edge cases, security/data-loss risks, \
         and missing tests. Be concise, direct, and concrete. Do not rubber-stamp.{focus_block}\n\
         Output structure:\n\
         1. Critical blind spots & risks (ordered by severity)\n\
         2. Edge cases & failure paths to test\n\
         3. Concrete recommendations\n\n\
         [Conversation & Plan Under Review]\n{bounded}{diff_block}"
    );
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| (StatusCode::INTERNAL_SERVER_ERROR, "HOME not set".to_owned()))?;
    let cwd = allgemein::wurzel(&home, daten)
        .and_then(|w| allgemein::gespraech_anlegen(&w, &home, daten))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(SideChatPrep {
        root,
        backend,
        model,
        prompt,
        cwd,
        local_only,
    })
}

/// `POST /api/runs/{id}/rubber-duck`: launches an independent second-model review of the plan/diff.
pub(super) async fn rubber_duck_starten(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<RubberDuckFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/rubber-duck");
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body");
    };
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let focus = form.focus.trim().to_owned();
    if focus.chars().count() > 2000 || focus.contains('\0') {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: focus");
    }
    let verfuegbare = modelle::backend_liste(&zustand.preise).await;
    let zustand_prep = zustand.clone();
    let req_backend = form.backend.clone();
    let req_model = form.model.clone();
    let focus_clone = focus.clone();
    let prep = tokio::task::spawn_blocking(move || {
        prepare_rubber_duck_run(
            &zustand_prep,
            &run_id,
            req_backend.as_deref(),
            req_model.as_deref(),
            &focus_clone,
            &verfuegbare,
        )
    })
    .await;
    let SideChatPrep {
        root,
        backend,
        model,
        prompt,
        cwd,
        local_only,
    } = match prep {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return side_chat_prep_error(Ok(e)),
        Err(e) => return side_chat_prep_error(Err(e)),
    };
    let plan = side_chat_plan(backend, cwd, model.clone(), prompt, 180, local_only);
    let spawned_id = match starte_lauf_kind_intern(&zustand, plan, &pfad).await {
        Ok(rid) => rid,
        Err(resp) => return resp.into_response(),
    };
    let review_id = format!("rd_{spawned_id}");
    let created_at = crate::konfig::jetzt_ts();
    let label = if focus.is_empty() {
        "Independent plan & diff review".to_owned()
    } else {
        focus
    };
    let entry = SideChatEintrag {
        id: review_id.clone(),
        kind: "rubber_duck".to_owned(),
        run_id: spawned_id.clone(),
        question: label.clone(),
        backend: backend.name().to_owned(),
        model: model.clone(),
        created_at: created_at.clone(),
    };
    let daten_save = zustand.daten.clone();
    let root_save = root.clone();
    let saved =
        tokio::task::spawn_blocking(move || eintrag_speichern(&daten_save, &root_save, entry))
            .await;
    if !matches!(saved, Ok(Ok(()))) {
        return json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save rubber-duck review entry",
        );
    }
    audit_lokal(
        &zustand,
        "rubber_duck",
        "ok",
        &root,
        Some(("run_id", &spawned_id)),
    );
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "id": review_id,
            "conversation_id": root,
            "run_id": spawned_id,
            "focus": label,
            "reviewer_backend": backend.name(),
            "reviewer_model": model,
            "created_at": created_at,
            "state": "running",
        })),
    )
        .into_response()
}

/// `GET /api/runs/{id}/summary`: returns a compact, secret-filtered summary of a conversation
/// for Drag & Drop reference context attachment.
pub(super) async fn gespraech_zusammenfassung(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/summary");
    let Ok(run_id) = RunId::parse(&id) else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
    };
    let daten = zustand.daten.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<Value, (StatusCode, &'static str)> {
        let Some(ledger) = ledger_lesen(&daten)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?
        else {
            return Err((StatusCode::NOT_FOUND, "Unknown run"));
        };
        let (root, kette) = chain_root_fuer(&ledger, &run_id)
            .map_err(|_| (StatusCode::NOT_FOUND, "Unknown run"))?;
        let local_only = verwaltung::ist_local_only(&ledger, &daten, &run_id)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Metadata error"))?;
        let evs = ledger
            .ereignisse_gefiltert(&run_id)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?;
        let (backend_str, model, _) = lauf_meta(&evs);
        let backend =
            Backend::parsen(Some(externer_backend_name(&backend_str))).unwrap_or(Backend::Claude);
        let title = super::auftrags_titel(&evs).unwrap_or_else(|| root.clone());
        let raw_ctx = baue_gespraechskontext(&ledger, &kette, backend, None).unwrap_or_default();
        let summary_text = kalnor_security::filtern(&kuerzen_zeichen(&raw_ctx, MAX_SUMMARY_CHARS));
        let estimated_tokens = summary_text.len() / 4;
        let _ = lauf_start(&evs);
        Ok(json!({
            "run_id": id,
            "conversation_id": root,
            "title": kalnor_security::filtern(&title),
            "backend": backend_str,
            "model": model,
            "turn_count": kette.len(),
            "local_only": local_only,
            "summary_text": summary_text,
            "estimated_tokens": estimated_tokens,
        }))
    })
    .await;
    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// Builds the secret-filtered reference block for `ref_conversations` attached via Drag & Drop.
/// Enforces `local_only`: a local-only referenced conversation cannot be attached to an online backend.
pub(super) fn baue_referenz_kontext(
    daten: &Path,
    ref_ids: &[String],
    ziel_backend: Backend,
) -> Result<Option<String>, (StatusCode, &'static str, &'static str)> {
    if ref_ids.is_empty() {
        return Ok(None);
    }
    if ref_ids.len() > 5 {
        return Err((
            StatusCode::BAD_REQUEST,
            "ref_conversations_limit",
            "At most 5 reference conversations can be attached",
        ));
    }
    let Some(ledger) = ledger_lesen(daten).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "ledger_error",
            "Could not read ledger",
        )
    })?
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_ref_conversation",
            "Referenced conversation not found",
        ));
    };
    let mut blocks = Vec::new();
    let mut seen = HashSet::new();
    for raw in ref_ids {
        let Ok(rid) = RunId::parse(raw.trim()) else {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_ref_conversation",
                "Invalid referenced conversation ID",
            ));
        };
        let Ok((root, kette)) = chain_root_fuer(&ledger, &rid) else {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_ref_conversation",
                "Referenced conversation not found",
            ));
        };
        if !seen.insert(root.clone()) {
            continue;
        }
        let ref_local_only = verwaltung::ist_local_only(&ledger, daten, &rid).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "metadata_error",
                "Could not verify privacy lock for referenced conversation",
            )
        })?;
        if ref_local_only && ziel_backend != Backend::Lokal {
            return Err((
                StatusCode::CONFLICT,
                "local_only_locked",
                "A local-only conversation cannot be attached as context for an online backend",
            ));
        }
        let evs = ledger.ereignisse_gefiltert(&rid).unwrap_or_default();
        let title = super::auftrags_titel(&evs).unwrap_or_else(|| root.clone());
        let ctx = baue_gespraechskontext(&ledger, &kette, ziel_backend, None).unwrap_or_default();
        let clean_title = kalnor_security::filtern(&title);
        let clean_ctx = kalnor_security::filtern(&kuerzen_zeichen(&ctx, 2_500));
        blocks.push(format!(
            "### Conversation: {clean_title} ({root})\n{clean_ctx}"
        ));
    }
    if blocks.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "\n\n{REF_KONTEXT_START}\n{}\n{REF_KONTEXT_ENDE}",
        blocks.join("\n\n")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_reviewer_prefers_distinct_backend_and_respects_local_only() {
        let backends = vec![
            json!({
                "id": "claude",
                "available": true,
                "models": [{"id": "claude-sonnet", "name": "Sonnet"}]
            }),
            json!({
                "id": "codex",
                "available": true,
                "models": [{"id": "gpt-5", "name": "GPT-5"}]
            }),
            json!({
                "id": "local",
                "available": true,
                "models": [
                    {"id": "qwen-a", "name": "Qwen A"},
                    {"id": "llama-b", "name": "Llama B"}
                ]
            }),
        ];

        // Online primary claude -> picks codex (distinct backend).
        let pick =
            waehle_unabhaengigen_reviewer(Backend::Claude, Some("claude-sonnet"), false, &backends);
        assert_eq!(pick, Some((Backend::Codex, Some("gpt-5".to_owned()))));

        // Local-only conversation -> stays strictly local, picks distinct local model.
        let pick_local =
            waehle_unabhaengigen_reviewer(Backend::Lokal, Some("qwen-a"), true, &backends);
        assert_eq!(
            pick_local,
            Some((Backend::Lokal, Some("llama-b".to_owned())))
        );
    }
}
