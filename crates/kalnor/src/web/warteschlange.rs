//! Warteschlange einer Unterhaltung: Eintraege lesen, bearbeiten, verschieben,
//! entfernen, leeren und sofort starten (`/api/chains/{chain_id}/queue/...`).

#[allow(unused_imports)]
use super::*;

pub(super) async fn warteschlange_eintrag_lesen(
    State(zustand): State<AppState>,
    AxumPfad((chain_id, entry_id)): AxumPfad<(String, u64)>,
) -> Response {
    if RunId::parse(&chain_id).is_err() {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    }
    let karte = zustand.warteschlange.innere.lock().await;
    let eintrag = karte
        .get(&chain_id)
        .and_then(|q| q.eintraege.iter().find(|e| e.id == entry_id));
    let Some(eintrag) = eintrag else {
        return json_fehler(
            StatusCode::NOT_FOUND,
            "Der Auftrag wurde bereits gestartet oder entfernt.",
        );
    };
    let prompt = kalnor_geheimnis::filtern(&eintrag.formular.prompt);
    Json(json!({
        "id": entry_id,
        "prompt": prompt,
        "revision": eintrag.revision,
        "attachments_count": eintrag.formular.attachments.len(),
        "redacted": prompt != eintrag.formular.prompt,
    }))
    .into_response()
}

pub(super) fn auftrag_inhalt_gueltig(prompt: &str, anhaenge: &[String]) -> bool {
    (!prompt.trim().is_empty() || !anhaenge.is_empty()) && prompt.chars().count() <= 20_000
}

pub(super) async fn warteschlange_eintrag_bearbeiten(
    State(zustand): State<AppState>,
    AxumPfad((chain_id, entry_id)): AxumPfad<(String, u64)>,
    formular: Result<Json<WarteschlangenBearbeitung>, JsonRejection>,
) -> Response {
    if RunId::parse(&chain_id).is_err() {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    }
    let Json(formular) = match formular {
        Ok(formular) => formular,
        Err(_) => return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig"),
    };
    if formular.prompt.trim_start().starts_with('-') || enthaelt_nul(&formular.prompt) {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: prompt");
    }
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    let mut karte = zustand.warteschlange.innere.lock().await;
    let Some(q) = karte.get_mut(&chain_id) else {
        return json_fehler(
            StatusCode::NOT_FOUND,
            "Der Auftrag wurde bereits gestartet oder entfernt.",
        );
    };
    let Some(eintrag) = q.eintraege.iter_mut().find(|e| e.id == entry_id) else {
        return json_fehler(
            StatusCode::NOT_FOUND,
            "Der Auftrag wurde bereits gestartet oder entfernt.",
        );
    };
    if eintrag.revision != formular.revision {
        return json_fehler(
            StatusCode::CONFLICT,
            "Der Auftrag wurde inzwischen bearbeitet. Bitte die Bearbeitung erneut öffnen.",
        );
    }
    if !auftrag_inhalt_gueltig(&formular.prompt, &eintrag.formular.attachments) {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: prompt");
    }
    eintrag.ansicht.prompt_preview = kalnor_geheimnis::filtern(&kuerzen_zeichen(
        &formular
            .prompt
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        160,
    ));
    eintrag.formular.prompt = formular.prompt;
    eintrag.revision = eintrag.revision.saturating_add(1);
    Json(json!({ "chain_id": chain_id, "queued": q.ansichten() })).into_response()
}

pub(super) async fn warteschlange_eintrag_verschieben(
    State(zustand): State<AppState>,
    AxumPfad((chain_id, entry_id)): AxumPfad<(String, u64)>,
    formular: Result<Json<WarteschlangenVerschiebung>, JsonRejection>,
) -> Response {
    if RunId::parse(&chain_id).is_err() {
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    }
    let Json(formular) = match formular {
        Ok(formular) => formular,
        Err(_) => return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig"),
    };
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    let mut karte = zustand.warteschlange.innere.lock().await;
    let Some(q) = karte.get_mut(&chain_id) else {
        return json_fehler(
            StatusCode::NOT_FOUND,
            "Der Auftrag wurde bereits gestartet oder entfernt.",
        );
    };
    let Some(pos) = q.eintraege.iter().position(|e| e.id == entry_id) else {
        return json_fehler(
            StatusCode::NOT_FOUND,
            "Der Auftrag wurde bereits gestartet oder entfernt.",
        );
    };
    let Some(ziel) = q.eintraege.iter().position(|e| e.id == formular.anchor_id) else {
        return json_fehler(
            StatusCode::CONFLICT,
            "Die Warteschlange hat sich inzwischen geändert. Bitte erneut verschieben.",
        );
    };
    if pos != ziel {
        let ziel = ziel + usize::from(formular.after) - usize::from(pos < ziel);
        if let Some(eintrag) = q.eintraege.remove(pos) {
            q.eintraege.insert(ziel, eintrag);
        }
    }
    Json(json!({ "chain_id": chain_id, "queued": q.ansichten() })).into_response()
}

pub(super) async fn warteschlange_eintrag_entfernen(
    State(zustand): State<AppState>,
    AxumPfad((chain_id, entry_id_str)): AxumPfad<(String, String)>,
) -> Response {
    let pfad = format!("/api/chains/{chain_id}/queue/{entry_id_str}");
    if RunId::parse(&chain_id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Ketten-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    }
    let Ok(entry_id) = entry_id_str.parse::<u64>() else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Eintrags-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: entry_id");
    };
    {
        let karte = zustand.warteschlange.innere.lock().await;
        let existiert = karte
            .get(&chain_id)
            .is_some_and(|q| q.eintraege.iter().any(|e| e.id == entry_id));
        if !existiert {
            return json_fehler(StatusCode::NOT_FOUND, "Warteschlangeneintrag unbekannt");
        }
    }
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    let mut karte = zustand.warteschlange.innere.lock().await;
    let Some(q) = karte.get_mut(&chain_id) else {
        return json_fehler(StatusCode::NOT_FOUND, "Warteschlangeneintrag unbekannt");
    };
    let Some(pos) = q.eintraege.iter().position(|e| e.id == entry_id) else {
        return json_fehler(StatusCode::NOT_FOUND, "Warteschlangeneintrag unbekannt");
    };
    q.eintraege.remove(pos);
    Json(json!({
        "chain_id": chain_id,
        "queued": q.ansichten(),
    }))
    .into_response()
}

pub(super) async fn warteschlange_leeren(
    State(zustand): State<AppState>,
    AxumPfad(chain_id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/chains/{chain_id}/queue");
    let Ok(run_id) = RunId::parse(&chain_id) else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Ketten-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    };
    let arbeit = zustand.clone();
    let existiert = tokio::task::spawn_blocking(move || {
        ledger_lesen(&arbeit.daten)
            .ok()
            .flatten()
            .is_some_and(|ledger| ledger.zustand(&run_id).is_ok())
    })
    .await
    .unwrap_or(false);
    if !existiert {
        return json_fehler(StatusCode::NOT_FOUND, "Lauf unbekannt");
    }
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    let mut karte = zustand.warteschlange.innere.lock().await;
    if let Some(q) = karte.get_mut(&chain_id) {
        q.eintraege.clear();
    }
    Json(json!({
        "chain_id": chain_id,
        "queued": Vec::<WarteschlangenEintragAnsicht>::new(),
    }))
    .into_response()
}

pub(super) async fn warteschlange_eintrag_sofort(
    State(zustand): State<AppState>,
    AxumPfad((chain_id, entry_id_str)): AxumPfad<(String, String)>,
) -> Response {
    let pfad = format!("/api/chains/{chain_id}/queue/{entry_id_str}/now");
    if RunId::parse(&chain_id).is_err() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Ketten-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: chain_id");
    }
    let Ok(entry_id) = entry_id_str.parse::<u64>() else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "ungültige Eintrags-ID",
            &pfad,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Eingabe ungültig: entry_id");
    };
    let sperre = zustand.warteschlange.sperre_fuer(&chain_id);
    let _ketten_guard = sperre.lock().await;
    // Erst ein erfolgreicher Start verbraucht den Eintrag. Der Ketten-Guard
    // verhindert zwischenzeitliches Bearbeiten, Loeschen oder Dispatchen.
    let (ziel, mut formular) = {
        let karte = zustand.warteschlange.innere.lock().await;
        let Some(eintrag) = karte
            .get(&chain_id)
            .and_then(|q| q.eintraege.iter().find(|e| e.id == entry_id))
        else {
            return json_fehler(StatusCode::NOT_FOUND, "Warteschlangeneintrag unbekannt");
        };
        let Ok(ziel) = RunId::parse(&eintrag.ansicht.target_run_id) else {
            return folge_konflikt("not_resumable");
        };
        (ziel, eintrag.formular.clone())
    };
    formular.enqueue = false;
    formular.interrupt = true;
    folge_unterbrechen_und_starten(&zustand, &ziel, &chain_id, formular, &pfad, Some(entry_id))
        .await
}
