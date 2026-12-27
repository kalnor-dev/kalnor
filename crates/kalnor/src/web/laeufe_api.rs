//! Laufliste, Laufdetails und Bericht (`/api/runs`, `/api/runs/{id}`, `/api/report`).

#[allow(unused_imports)]
use super::*;

// ---------- API ----------

pub(super) async fn laeufe(State(zustand): State<AppState>) -> Response {
    let arbeit = zustand.clone();
    match tokio::task::spawn_blocking(move || laeufe_json(&arbeit))
        .await
        .unwrap_or_else(|fehler| Err(fehler.to_string()))
    {
        Ok(liste) => Json(liste).into_response(),
        Err(detail) => {
            audit_fehler(&zustand, "laeufe", &detail, None);
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

pub(super) fn laeufe_json(zustand: &AppState) -> Result<Value, String> {
    let Some(ledger) = ledger_lesen(&zustand.daten)? else {
        return Ok(json!([]));
    };
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| fehler.to_string())?;
    let cache = lauf_cache_aktualisieren(zustand, &ledger, &zustaende)?;
    let index = KettenIndex::neu(&zustaende, &cache);
    let wurzeln = verwaltung::listen_wurzeln(&zustand.daten, &index)?;
    let local_only_set = verwaltung::local_only_wurzeln(&zustand.daten).map_err(str::to_owned)?;
    let btw_ids = btw::alle_btw_ids(&zustand.daten);
    let mut eintraege = Vec::with_capacity(zustaende.len());
    for lauf in &zustaende {
        if btw_ids.contains(lauf.run_id.as_str()) {
            continue;
        }
        let Some(eintrag_cache) = cache.get(lauf.run_id.as_str()) else {
            continue;
        };
        let (start, mut eintrag) =
            lauf_eintrag_aus_cache(zustand, &ledger, lauf, eintrag_cache, &index)?;
        let wurzel = wurzeln
            .get(lauf.run_id.as_str())
            .ok_or_else(|| "Conversation row missing from run snapshot".to_owned())?;
        eintrag["conversation_id"] = json!(wurzel);
        eintrag["local_only"] = json!(local_only_set.contains(wurzel));
        eintraege.push((start, eintrag));
    }
    eintraege.sort_by_key(|(start, _)| std::cmp::Reverse(start.clone()));
    Ok(json!(
        eintraege
            .into_iter()
            .map(|(_, eintrag)| eintrag)
            .collect::<Vec<_>>()
    ))
}

pub(super) fn lauf_fortsetzbar_aus_cache(
    daten: &Path,
    start: &LaufCacheEintrag,
    zustand: &str,
) -> bool {
    ist_terminal_zustand(zustand)
        && start.has_run_started
        && start.session_id.as_deref().is_some_and(|session| {
            !session.is_empty()
                && (!Backend::parsen(Some(&start.backend)).is_ok_and(Backend::ist_provider)
                    || (kalnor_workcopy::session_id_gueltig(session)
                        && daten
                            .join("sessions")
                            .join(format!("{session}.json"))
                            .is_file()))
        })
}

pub(super) fn lauf_eintrag_aus_cache(
    zustand: &AppState,
    ledger: &SqliteLedger,
    lauf: &LaufZustand,
    eintrag: &LaufCacheEintrag,
    index: &KettenIndex<'_>,
) -> Result<(Option<String>, Value), String> {
    let run_id_str = lauf.run_id.as_str();
    let kette = index.kette_ids(run_id_str);
    let start_eintrag = index.start_eintrag(run_id_str, &kette).unwrap_or(eintrag);
    let lauf_aktiv = matches!(
        lauf.zustand.as_str(),
        "queued" | "running" | "waiting_input" | "waiting_plan_approval"
    );
    let aenderungen_offen =
        index
            .arbeitskopie_session(zustand, &kette)
            .map_or(0, |(session, basis)| {
                aenderungen::offene_aenderungen_fuer_session(zustand, &session, &basis, lauf_aktiv)
            });
    let ergebnis_dateien = if eintrag.cwd.bekannt().is_some() {
        eintrag.result_files_eigen
    } else if let Wert::Bekannt(cwd) = &start_eintrag.cwd
        && eintrag.hat_beruehrte_kandidaten
    {
        let ereignisse = ledger
            .ereignisse(&lauf.run_id)
            .map_err(|fehler| fehler.to_string())?;
        crate::ergebnisse::beruehrte_dateien(&ereignisse, Path::new(cwd))
    } else {
        0
    };
    let allgemein = matches!(
        &start_eintrag.cwd,
        Wert::Bekannt(cwd) if allgemein::ist_allgemein(Path::new(cwd))
    );
    let cwd_anzeige = match &start_eintrag.cwd {
        Wert::Bekannt(_) if allgemein => json!(allgemein::ANZEIGE),
        Wert::Bekannt(cwd) => std::env::var_os("HOME")
            .filter(|wert| !wert.is_empty())
            .map(PathBuf::from)
            .map(|home| json!(verzeichnisse::pfad_anzeige(Path::new(cwd), &home)))
            .unwrap_or_else(|| json!(cwd)),
        Wert::Unbekannt => Value::Null,
    };
    let datensatz = crate::befehle::bericht_json(&json!({
        "run_id": run_id_str,
        "backend": start_eintrag.backend,
        "model": start_eintrag.model,
        "state": lauf.zustand,
        "started_at": eintrag.started_at,
        "last_event_at": eintrag.last_event_at,
        "duration_ms": eintrag.duration_ms,
        "tokens_total": eintrag.tokens_total,
        "tokens": eintrag.tokens,
        "cost_computed": eintrag.cost_computed,
        "cost_reported": eintrag.cost_reported,
        "last_answer": eintrag.last_answer,
        "cwd_display": cwd_anzeige,
        "general": allgemein,
        "title": eintrag.title,
        "predecessor": index.folge_vorgaenger(run_id_str),
        "chain_id": index.ketten_eltern(run_id_str),
        "resumable": lauf_fortsetzbar_aus_cache(&zustand.daten, start_eintrag, &lauf.zustand),
        "access": eintrag.access,
        "pending_changes": aenderungen_offen,
        "result_files": ergebnis_dateien,
        "activity": eintrag.activity,
    }))
    .map_err(|fehler| fehler.to_string())?;
    Ok((eintrag.started_at.clone(), datensatz))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DetailQuery {
    pub(super) branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(super) struct ZweigEintrag {
    pub(super) parent_run_id: String,
    pub(super) run_id: String,
    pub(super) index: usize,
    pub(super) total: usize,
    pub(super) created_at: String,
    pub(super) title_preview: String,
}

#[derive(Debug)]
pub(super) enum DetailFehler {
    NichtGefunden,
    Ungueltig(&'static str),
    Intern(String),
}

pub(super) async fn lauf_detail(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    abfrage: Result<Query<DetailQuery>, QueryRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}");
    let run_id = match RunId::parse(&id) {
        Ok(run_id) => run_id,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid run ID", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id");
        }
    };
    let Query(query) = match abfrage {
        Ok(query) => query,
        Err(_) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid query", &pfad);
            return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
        }
    };
    let branch_id = match query.branch.as_deref() {
        None => None,
        Some(wert) => {
            if enthaelt_nul(wert) {
                audit_abgewiesen(
                    &zustand,
                    StatusCode::BAD_REQUEST,
                    "branch enthaelt NUL",
                    &pfad,
                );
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: branch");
            }
            match RunId::parse(wert) {
                Ok(bid) => Some(bid),
                Err(_) => {
                    audit_abgewiesen(
                        &zustand,
                        StatusCode::BAD_REQUEST,
                        "Invalid branch ID",
                        &pfad,
                    );
                    return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: branch");
                }
            }
        }
    };
    let arbeit = zustand.clone();
    let detail_id = id.clone();
    match tokio::task::spawn_blocking(move || {
        detail_json(&arbeit, &run_id, &detail_id, branch_id.as_ref())
    })
    .await
    .unwrap_or_else(|fehler| Err(DetailFehler::Intern(fehler.to_string())))
    {
        Ok(wert) => Json(wert).into_response(),
        Err(DetailFehler::NichtGefunden) => json_fehler(StatusCode::NOT_FOUND, "Unknown run"),
        Err(DetailFehler::Ungueltig(meldung)) => {
            audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, meldung, &pfad);
            json_fehler(StatusCode::BAD_REQUEST, meldung)
        }
        Err(DetailFehler::Intern(detail)) => {
            audit_fehler(&zustand, "run_detail", &detail, Some(&pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

fn warteschlange_snapshot(
    zustand: &AppState,
    kette: &[String],
    id: &str,
) -> (Vec<WarteschlangenEintragAnsicht>, Option<String>) {
    let queue_chain_id = kette.first().map(String::as_str).unwrap_or(id);
    let karte = zustand.warteschlange.innere.blocking_lock();
    match karte.get(queue_chain_id) {
        Some(q) if q.ziel().is_none_or(|ziel| kette.iter().any(|k| k == ziel)) => {
            (q.ansichten(), q.hinweis.clone())
        }
        _ => (Vec::new(), None),
    }
}

fn detail_optionale_felder_einfuegen(
    detail: &mut Value,
    queue_notice: Option<String>,
    notizen: &[impl serde::Serialize],
    zurueckgehalten: &[impl serde::Serialize],
    eingabe_bilder: Vec<Value>,
) -> Result<(), DetailFehler> {
    if let Some(obj) = detail.as_object_mut() {
        if let Some(notice) = queue_notice {
            obj.insert("queue_notice".to_owned(), Value::String(notice));
        }
        if !notizen.is_empty() {
            obj.insert(
                "notes".to_owned(),
                serde_json::to_value(notizen).map_err(|e| DetailFehler::Intern(e.to_string()))?,
            );
        }
        if !zurueckgehalten.is_empty() {
            obj.insert(
                "withheld_notes".to_owned(),
                serde_json::to_value(zurueckgehalten)
                    .map_err(|e| DetailFehler::Intern(e.to_string()))?,
            );
        }
        if !eingabe_bilder.is_empty() {
            obj.insert("task_images".to_owned(), Value::Array(eingabe_bilder));
        }
    }
    Ok(())
}

fn detail_verlauf_json(uebergaenge: &[kalnor_ledger::Uebergang]) -> Vec<Value> {
    uebergaenge
        .iter()
        .map(|uebergang| {
            json!({
                "revision": uebergang.revision,
                "from": uebergang.von.clone(),
                "to": uebergang.nach.clone(),
                "owner": uebergang.owner.clone(),
                "ts_ms": uebergang.ts_ms,
            })
        })
        .collect()
}

pub(super) fn detail_json(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    branch: Option<&RunId>,
) -> Result<Value, DetailFehler> {
    let Some(ledger) = ledger_lesen(&zustand.daten).map_err(DetailFehler::Intern)? else {
        return Err(DetailFehler::NichtGefunden);
    };
    let lauf = ledger
        .zustand(run_id)
        .map_err(|_| DetailFehler::NichtGefunden)?;
    let ereignisse = ledger
        .ereignisse(run_id)
        .map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?;
    let uebergaenge = ledger
        .uebergaenge(run_id)
        .map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?;
    let kettenpruefung = match ledger.pruefe_lauf(run_id) {
        Ok(()) => json!({"ok": true, "error": null}),
        Err(fehler) => json!({"ok": false, "error": fehler.to_string()}),
    };
    let (kette, branches) = kette_und_zweige(&ledger, run_id, branch)?;
    let start_ereignisse = kette_start_ereignisse(&ledger, &kette, id, &ereignisse);
    let zugriff = auftrags_zugriff(&ereignisse);
    let cwd_opt = lauf_start(&start_ereignisse)
        .and_then(|gestartet| gestartet.cwd.bekannt())
        .map(PathBuf::from)
        .or_else(|| zustand.warteschlange.vorgabe_lesen(id).map(|v| v.cwd));
    let git_info = cwd_opt
        .as_deref()
        .filter(|p| !allgemein::ist_allgemein(p))
        .map(gitstand::git_stand)
        .unwrap_or_else(|| json!({"repo": false}));
    let worktree_info = worktree::status_json(&zustand.daten, &ledger, run_id);
    let aenderungen_offen = aenderungen::offene_aenderungen_fuer_lauf(zustand, &ledger, run_id);
    let projektion = projiziere(
        &ereignisse,
        Quelle::Live,
        billing_modus(&ereignisse),
        &zustand.preise,
        &BillingEingaben::default(),
    );
    let bericht = projektion.bericht();
    let kollaboration = codex_kollaboration::Projektion::lesen(&ereignisse);
    let ereignisse_json = ereignisse
        .iter()
        .map(|ev| kollaboration.ereignis_json(ev))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?;
    let verlauf = detail_verlauf_json(&uebergaenge);
    let eingabe_bilder: Vec<Value> = crate::bilder::eingabe_liste(&zustand.daten, id)
        .into_iter()
        .map(|(nr, _)| json!({"nr": nr, "url": format!("/api/runs/{id}/input-images/{nr}")}))
        .collect();
    let roh = auftrag(&ereignisse);
    let ist_compact = roh.is_some_and(ist_compact_auftrag);
    let teile = verlaufsauftrag(roh.unwrap_or_default());
    let task = roh.map(|_| teile.eingabe);
    let (queued, queue_notice) = warteschlange_snapshot(zustand, &kette, id);
    let local_only = verwaltung::ist_local_only(&ledger, &zustand.daten, run_id)
        .map_err(|e| DetailFehler::Intern(e.to_owned()))?;
    let open_elicitations = crate::elicitation::offene_elicitations(&zustand.daten, run_id);
    let mut detail = json!({
        "run_id": id,
        "state": lauf.zustand,
        "compact": ist_compact,
        "local_only": local_only,
        "open_elicitations": open_elicitations,
        "started_at": ereignisse.first().map(|ereignis| ereignis.ts.clone()),
        "duration_ms": dauer_ms(&ereignisse, &lauf.zustand),
        "history": verlauf,
        "events": ereignisse_json,
        "report": crate::befehle::bericht_json(&bericht).map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?,
        "reported_run_cost": crate::befehle::bericht_json(&gemeldete_laufkosten(&ereignisse)).map_err(|fehler| DetailFehler::Intern(fehler.to_string()))?,
        "task": task,
        "attachments": teile.anhaenge,
        "read_dirs": teile.lese_ordner,
        "last_answer": letzter_assistent_text(&ereignisse),
        "tokens": token_kennzahlen(&ereignisse, &bericht.tokens).map_err(DetailFehler::Intern)?,
        "predecessor": folge_vorgaenger(&ledger, &ereignisse),
        "chain_id": ketten_eltern(&ledger, &ereignisse),
        "resumable": lauf_fortsetzbar(&zustand.daten, &start_ereignisse, &lauf.zustand),
        "chain_check": kettenpruefung,
        "conversation": kette,
        "branches": branches,
        "access": zugriff,
        "pending_changes": aenderungen_offen,
        "git": git_info,
        "worktree": worktree_info,
        "failure": fehler_json(&ereignisse),
        "queued": queued,
    });
    detail_optionale_felder_einfuegen(
        &mut detail,
        queue_notice,
        &teile.notizen.notizen,
        &teile.notizen.zurueckgehalten,
        eingabe_bilder,
    )?;
    Ok(detail_filtern(&lauf.zustand, detail))
}

/// Anzeigefilter fuer die Lauf-Details: alles wird geschwaerzt, nur OFFENE
/// `approval_requested`-Ereignisse nicht (ohne passendes `approval_decided`,
/// Lauf im Zustand `waiting_input`). Eine Freigabe darf man nur erteilen, wenn
/// man den Befehl vollstaendig sieht; entschiedene und beendete bleiben
/// geschwaerzt.
pub(super) fn detail_filtern(zustand: &str, mut detail: Value) -> Value {
    let ereignisse = detail
        .as_object_mut()
        .and_then(|o| o.remove("events"))
        .and_then(|e| match e {
            Value::Array(liste) => Some(liste),
            _ => None,
        })
        .unwrap_or_default();
    let id_von = |e: &Value| {
        e.pointer("/payload/approval_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let typ_von = |e: &Value| e.get("type").and_then(Value::as_str).map(str::to_owned);
    let entschieden: std::collections::HashSet<String> = ereignisse
        .iter()
        .filter(|e| typ_von(e).as_deref() == Some("approval_decided"))
        .filter_map(id_von)
        .collect();
    let mut aus = kalnor_security::filtern_wert(&detail);
    // JSON.parse rundet Ganzzahlen oberhalb 2^53. Nur bei offenen
    // Freigaben zusaetzlich die exakte Schreibweise fuer den Dialog liefern.
    let mut eingaben = serde_json::Map::new();
    let ereignisse: Vec<Value> = ereignisse
        .into_iter()
        .map(|e| {
            let offen = zustand == "waiting_input"
                && typ_von(&e).as_deref() == Some("approval_requested")
                && id_von(&e).is_some_and(|id| !entschieden.contains(&id));
            if offen
                && let Some(id) = id_von(&e)
                && let Some(input) = e.pointer("/payload/input")
            {
                eingaben.insert(id, Value::String(input.to_string()));
            }
            if offen {
                e
            } else {
                kalnor_security::filtern_wert(&e)
            }
        })
        .collect();
    if let Some(o) = aus.as_object_mut() {
        if !eingaben.is_empty() {
            o.insert("open_approval_inputs".to_owned(), Value::Object(eingaben));
        }
        o.insert("events".to_owned(), Value::Array(ereignisse));
    }
    aus
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BerichtQuery {
    pub(super) group: Option<String>,
    pub(super) period: Option<String>,
    pub(super) origin: Option<String>,
}

pub(super) async fn bericht(
    State(zustand): State<AppState>,
    Query(query): Query<BerichtQuery>,
) -> Response {
    if query
        .group
        .as_deref()
        .is_some_and(|group| !matches!(group, "model" | "backend" | "system" | "month"))
    {
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: group");
    }
    let zeitraum = match crate::bericht::zeitraum(query.period.as_deref()) {
        Ok(zeitraum) => zeitraum,
        Err(_) => return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: period"),
    };
    let herkunft = match crate::bericht::herkunft(query.origin.as_deref()) {
        Ok(herkunft) => herkunft,
        Err(_) => return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: origin"),
    };
    if query.group.is_some() || query.period.is_some() || query.origin.is_some() {
        let ergebnis = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            let ledger = ledger_lesen(&zustand.daten)?;
            if ledger.is_some() || herkunft != crate::bericht::Herkunft::Kalnor {
                let extern_konfig = crate::bericht::ExternKonfig::fuer_hintergrund(
                    &zustand.daten,
                    zustand.extern_import.clone(),
                );
                let bericht = crate::bericht::laden(
                    ledger.as_ref(),
                    &zustand.preise,
                    zeitraum,
                    None,
                    time::OffsetDateTime::now_utc(),
                    herkunft,
                    Some(&extern_konfig),
                )?;
                crate::befehle::bericht_json(&bericht).map_err(|fehler| fehler.to_string())
            } else {
                let leer = kalnor_ledger::bericht::ModellBericht {
                    backend: "all".to_owned(),
                    model: "all".to_owned(),
                    origin: "all".to_owned(),
                    source: "all".to_owned(),
                    machine: None,
                    anzahl_sitzungen: 0,
                    anzahl_laeufe: 0,
                    anzahl_requests: 0,
                    tokens: TokenSummen::default(),
                    kosten: Default::default(),
                    dauer_ms: FeldSumme::default(),
                    tokens_pro_sekunde: Wert::Unbekannt,
                    run_ids: Vec::new(),
                    rate_duration_ms: 0,
                    rate_output_tokens: 0,
                };
                crate::befehle::bericht_json(
                    &json!({"total": leer, "by_backend": {}, "by_model": [], "by_month": [], "coverage": []}),
                )
                .map_err(|fehler| fehler.to_string())
            }
        })
        .await;
        return match ergebnis {
            Ok(Ok(wert)) => Json(wert).into_response(),
            _ => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER),
        };
    }
    match bericht_json(&zustand) {
        Ok(wert) => Json(wert).into_response(),
        Err(detail) => {
            audit_fehler(&zustand, "report", &detail, None);
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

pub(super) fn bericht_json(zustand: &AppState) -> Result<Value, String> {
    let mut projektionen = Vec::new();
    let mut gemeldet_gesamt = Vec::new();
    let mut nach_backend: BTreeMap<String, Vec<Projektion>> = BTreeMap::new();
    let mut gemeldet_nach_backend: BTreeMap<String, Vec<FeldSumme>> = BTreeMap::new();

    if let Some(ledger) = ledger_lesen(&zustand.daten)? {
        for run_id in ledger.lauf_ids().map_err(|fehler| fehler.to_string())? {
            let ereignisse = ledger
                .ereignisse(&run_id)
                .map_err(|fehler| fehler.to_string())?;
            if ereignisse.is_empty() {
                continue;
            }
            let backend = lauf_meta(&ereignisse).0;
            let projektion = projiziere(
                &ereignisse,
                Quelle::Live,
                billing_modus(&ereignisse),
                &zustand.preise,
                &BillingEingaben::default(),
            );
            nach_backend
                .entry(backend.clone())
                .or_default()
                .push(projektion.clone());
            gemeldet_nach_backend
                .entry(backend)
                .or_default()
                .push(gemeldete_laufkosten(&ereignisse));
            projektionen.push(projektion);
            gemeldet_gesamt.push(gemeldete_laufkosten(&ereignisse));
        }
    }

    let gesamt = zeitraum_json(
        &bericht_zeitraum(&projektionen),
        &feld_summe(&gemeldet_gesamt),
    )?;
    let je_backend: BTreeMap<String, Value> = nach_backend
        .iter()
        .map(|(backend, laeufe)| {
            let gemeldet = gemeldet_nach_backend
                .get(backend)
                .map(|teile| feld_summe(teile))
                .unwrap_or_default();
            Ok((
                backend.clone(),
                zeitraum_json(&bericht_zeitraum(laeufe), &gemeldet)?,
            ))
        })
        .collect::<Result<_, String>>()?;
    Ok(json!({"total": gesamt, "by_backend": je_backend}))
}
