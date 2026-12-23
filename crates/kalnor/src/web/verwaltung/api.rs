//! HTTP route handlers for conversation and project management.

use super::*;

pub(super) fn jetzt() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

pub(super) fn antwort(ergebnis: Ergebnis<Value>) -> Response {
    match ergebnis {
        Ok(wert) => Json(wert).into_response(),
        Err(Fehl(status, text)) => json_fehler(status, text),
    }
}

pub(super) async fn blockieren<T: Send + 'static>(
    f: impl FnOnce() -> Ergebnis<T> + Send + 'static,
) -> Ergebnis<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|_| Err(Fehl::intern("Verwaltung fehlgeschlagen")))
}

pub(super) fn koerper_objekt(
    k: Result<Json<Value>, JsonRejection>,
) -> Ergebnis<Map<String, Value>> {
    match k {
        Ok(Json(Value::Object(m))) => Ok(m),
        _ => Err(Fehl::eingabe("Invalid input")),
    }
}

pub(super) fn projekt_json(p: &Projekt) -> Value {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let anzeige = match (&p.folder, &home) {
        (Some(f), Some(h)) => Some(crate::web::verzeichnisse::pfad_anzeige(Path::new(f), h)),
        (Some(f), None) => Some(f.clone()),
        _ => None,
    };
    let instructions = p.instructions.as_deref().map(kalnor_security::filtern);
    json!({
        "id": p.id,
        "name": p.name,
        "icon": p.icon,
        "folder": p.folder,
        "folder_display": anzeige,
        "instructions": instructions,
        "default_backend": p.default_backend,
        "default_model": p.default_model,
        "default_access": p.default_access,
        "default_mcp": p.default_mcp,
        "pinned_notes": p.pinned_notes,
    })
}

pub(super) fn uebersicht(ort: &Ort) -> Ergebnis<Value> {
    let t = jetzt();
    let g = {
        let _s = SPERRE.lock().unwrap_or_else(|e| e.into_inner());
        gespraeche_laden(&ort.daten, t)?
    };
    let p = projekte_laden(&ort.projekte)?;
    Ok(json!({
        "projects": p.projects.iter().map(projekt_json).collect::<Vec<_>>(),
        "conversations": g.conversations,
        "settings": g.settings,
        "baseline": g.baseline,
        "now": zeit_text(t),
        "symbols": SYMBOLE,
    }))
}

/// `GET /api/verwaltung`: Projekte, Metadaten, Fristen. Fuehrt hoechstens stuendlich den
/// Durchgang fuer Auto-Archiv und Papierkorb aus.
pub(in crate::web) async fn lesen(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    let z2 = zustand.clone();
    antwort(
        blockieren(move || {
            let t = jetzt();
            let letzter = LETZTER_SWEEP.load(Ordering::Acquire);
            let mut geloescht = 0;
            if t.unix_timestamp() - letzter >= SWEEP_ABSTAND_S {
                LETZTER_SWEEP.store(t.unix_timestamp(), Ordering::Release);
                if let Ok(Some(ledger)) = crate::web::ledger_lesen(&daten) {
                    let laeufe = laeufe_lesen(&ledger)?;
                    geloescht = durchgang(&daten, &laeufe, t)?.geloescht.len();
                }
            }
            let mut wert = uebersicht(&Ort::neu(&daten))?;
            if geloescht > 0 {
                wert["purged_now"] = json!(geloescht);
            }
            Ok(wert)
        })
        .await
        .inspect_err(|f| {
            audit_lokal(&z2, "verwaltung_read", "failed", "-", Some(("reason", f.1)));
        }),
    )
}

/// `POST /api/conversations/{id}/meta` `{title?, pinned?, unread?, project?, read?}`.
pub(in crate::web) async fn meta(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    aktion(zustand, id, "meta", Some(k), |g, p, id, body, t| {
        meta_setzen(g, p, id, body.unwrap_or(&Map::new()), t)
    })
    .await
}

pub(in crate::web) async fn archiv(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    aktion(z, id, "archive", None, |g, _, id, _, t| {
        archivieren(g, id, t)
    })
    .await
}

pub(in crate::web) async fn wiederherstellen_route(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    aktion(z, id, "restore", None, |g, _, id, _, t| {
        wiederherstellen(g, id, t)
    })
    .await
}

pub(in crate::web) async fn papierkorb(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    aktion(z, id, "trash", None, |g, _, id, _, t| {
        in_papierkorb(g, id, t)
    })
    .await
}

pub(super) type Aenderung = fn(
    &mut Gespraeche,
    &Projekte,
    &str,
    Option<&Map<String, Value>>,
    OffsetDateTime,
) -> Ergebnis<()>;

/// Gemeinsamer Ablauf: ID pruefen, Gespraech im Ledger finden, laufende ablehnen (ausser
/// reine Metadaten), aendern, Zustand des Gespraechs zurueckgeben.
pub(super) async fn aktion(
    zustand: AppState,
    id: String,
    name: &'static str,
    body: Option<Result<Json<Value>, JsonRejection>>,
    f: Aenderung,
) -> Response {
    let daten = zustand.daten.clone();
    let objekt = match body.map(koerper_objekt).transpose() {
        Ok(o) => o,
        Err(fehler) => return antwort(Err(fehler)),
    };
    let wirkung = antwort_aktion(daten, id.clone(), name, objekt, f).await;
    let ergebnis = if wirkung.is_ok() { "ok" } else { "failed" };
    audit_lokal(
        &zustand,
        "conversation_meta",
        ergebnis,
        &id,
        Some(("op", name)),
    );
    antwort(wirkung)
}

pub(super) async fn antwort_aktion(
    daten: PathBuf,
    id: String,
    name: &'static str,
    objekt: Option<Map<String, Value>>,
    f: Aenderung,
) -> Ergebnis<Value> {
    blockieren(move || {
        id_pruefen(&id)?;
        let ledger = ledger_oeffnen(&daten)?;
        let laeufe = laeufe_lesen(&ledger)?;
        let t = jetzt();
        let projekte = projekte_laden(&Ort::neu(&daten).projekte)?;
        gespraeche_aendern(&daten, t, |g| {
            let eintraege = eintraege_bauen(&laeufe, &g.conversations)?;
            let Some(e) = eintrag_finden(&eintraege, &id) else {
                return Err(Fehl::nicht_gefunden("Conversation not found"));
            };
            let aendert_ort = matches!(name, "archive" | "trash");
            if aendert_ort && eintrag_laeuft(&laeufe, e) {
                return Err(Fehl::konflikt(
                    "Running conversations cannot be archived or deleted",
                ));
            }
            if name == "meta"
                && objekt
                    .as_ref()
                    .and_then(|o| o.get("local_only"))
                    .and_then(Value::as_bool)
                    == Some(true)
                && !e.laeufe.iter().all(|&i| laeufe[i].ist_lokal)
            {
                return Err(Fehl::konflikt(
                    "This conversation already contains online runs and can no longer be locked as strict local.",
                ));
            }
            f(g, &projekte, &id, objekt.as_ref(), t)?;
            if name == "trash" {
                let m = g.conversations.entry(id.clone()).or_default();
                m.members = Some(e.laeufe.iter().map(|&i| laeufe[i].id.clone()).collect());
                // Bei widersprüchlichen Altzweigen den neuen Papierkorbeintrag nie veröffentlichen.
                eintraege_bauen(&laeufe, &g.conversations)?;
            }
            Ok(json!({"ok": true, "meta": g.conversations.get(&id)}))
        })
    })
    .await
}

/// `POST /api/conversations/{id}/purge`: nur aus dem Papierkorb, nicht umkehrbar.
pub(in crate::web) async fn endgueltig(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let daten = zustand.daten.clone();
    let id2 = id.clone();
    let ergebnis = blockieren(move || {
        id_pruefen(&id2)?;
        let ledger = ledger_oeffnen(&daten)?;
        let laeufe = laeufe_lesen(&ledger)?;
        let t = jetzt();
        gespraeche_aendern(&daten, t, |g| {
            let eintraege = eintraege_bauen(&laeufe, &g.conversations)?;
            let Some(e) = eintrag_finden(&eintraege, &id2) else {
                return Err(Fehl::nicht_gefunden("Conversation not found"));
            };
            if eintrag_laeuft(&laeufe, e) {
                return Err(Fehl::konflikt("Running conversations cannot be deleted"));
            }
            let m = g.conversations.get(&id2).cloned().unwrap_or_default();
            if m.purged_at.is_some() {
                return Err(Fehl::konflikt(
                    "Conversation is already permanently deleted",
                ));
            }
            if m.trashed_at.is_none() {
                return Err(Fehl::konflikt("Only conversations in the trash"));
            }
            let entfernt = endgueltig_loeschen(&daten, &laeufe, e)?;
            grabstein_setzen(g, &id2, t);
            Ok(json!({"ok": true, "removed": entfernt}))
        })
    })
    .await;
    audit_lokal(
        &zustand,
        "conversation_purge",
        if ergebnis.is_ok() { "ok" } else { "failed" },
        &id,
        None,
    );
    antwort(ergebnis)
}

/// `POST /api/conversations/settings` `{auto_archive_days?, trash_days?}` (0 = aus bei
/// Auto-Archiv; die Papierkorb-Frist ist mindestens 1 Tag).
pub(in crate::web) async fn einstellungen(
    State(zustand): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    let daten = zustand.daten.clone();
    let ergebnis = blockieren(move || {
        let body = koerper_objekt(k)?;
        let zahl = |name: &str, min: u64| -> Ergebnis<Option<u32>> {
            match body.get(name) {
                None => Ok(None),
                Some(w) => match w.as_u64() {
                    Some(n) if (min..=3650).contains(&n) => Ok(Some(n as u32)),
                    _ => Err(Fehl::eingabe("Invalid input")),
                },
            }
        };
        let archiv = zahl("auto_archive_days", 0)?;
        let papier = zahl("trash_days", 1)?;
        if body
            .keys()
            .any(|k| k != "auto_archive_days" && k != "trash_days")
        {
            return Err(Fehl::eingabe("Invalid input"));
        }
        gespraeche_aendern(&daten, jetzt(), |g| {
            if let Some(n) = archiv {
                g.settings.auto_archive_days = n;
            }
            if let Some(n) = papier {
                g.settings.trash_days = n;
            }
            Ok(json!({"ok": true, "settings": g.settings}))
        })
    })
    .await;
    antwort(ergebnis)
}

/// `POST /api/conversations/auto-notice/ack`: der Hinweis auf Auto-Archiv wurde gezeigt.
pub(in crate::web) async fn hinweis_quittieren(State(zustand): State<AppState>) -> Response {
    let daten = zustand.daten.clone();
    antwort(
        blockieren(move || {
            gespraeche_aendern(&daten, jetzt(), |g| {
                for m in g.conversations.values_mut() {
                    m.notice = false;
                }
                Ok(json!({"ok": true}))
            })
        })
        .await,
    )
}

// ---------- Projekte ----------

pub(super) const PROJEKT_FELDER: &[&str] = &[
    "name",
    "icon",
    "folder",
    "instructions",
    "default_backend",
    "default_model",
    "default_access",
    "default_mcp",
    "pinned_notes",
];

pub(super) fn projekt_aus(
    p: &mut Projekt,
    body: &Map<String, Value>,
    daten: &Path,
) -> Ergebnis<()> {
    if let Some(n) = body.get("name") {
        p.name = text_pruefen(n, MAX_NAME, "Invalid name")?;
    }
    if let Some(i) = body.get("icon") {
        p.icon = symbol_pruefen(i)?;
    }
    if let Some(f) = body.get("folder") {
        p.folder = if f.is_null() {
            None
        } else {
            Some(ordner_pruefen(f, daten)?)
        };
    }
    if let Some(w) = body.get("instructions") {
        p.instructions = instructions_pruefen(w)?;
    }
    if let Some(w) = body.get("default_backend") {
        p.default_backend = default_backend_pruefen(w)?;
    }
    if let Some(w) = body.get("default_model") {
        p.default_model = default_model_pruefen(w)?;
    }
    if let Some(w) = body.get("default_access") {
        p.default_access = default_access_pruefen(w)?;
    }
    if let Some(w) = body.get("default_mcp") {
        p.default_mcp = default_mcp_pruefen(w)?;
    }
    if let Some(w) = body.get("pinned_notes") {
        p.pinned_notes = pinned_notes_pruefen(w)?;
    }
    Ok(())
}

pub(super) fn projekt_anlegen(ort: &Ort, body: &Map<String, Value>) -> Ergebnis<Value> {
    if body.keys().any(|k| !PROJEKT_FELDER.contains(&k.as_str())) {
        return Err(Fehl::eingabe("Invalid input"));
    }
    projekte_aendern(&ort.projekte, |ps| {
        if ps.projects.len() >= MAX_PROJEKTE {
            return Err(Fehl::konflikt("Zu viele Projekte"));
        }
        let mut p = Projekt {
            id: projekt_id_neu(ps),
            name: String::new(),
            icon: "folder".to_owned(),
            folder: None,
            instructions: None,
            default_backend: None,
            default_model: None,
            default_access: None,
            default_mcp: Vec::new(),
            pinned_notes: Vec::new(),
        };
        if !body.contains_key("name") {
            return Err(Fehl::eingabe("Invalid name"));
        }
        projekt_aus(&mut p, body, &ort.daten)?;
        let wert = projekt_json(&p);
        ps.projects.push(p);
        Ok(json!({"ok": true, "project": wert}))
    })
}

/// Aendert Projektfelder (`folder: null` usw. entfernen Werte) und/oder die Position (`move`:
/// `up`, `down`, `first`).
pub(super) fn projekt_aendern(ort: &Ort, id: &str, body: &Map<String, Value>) -> Ergebnis<Value> {
    if !projekt_id_gueltig(id) {
        return Err(Fehl::eingabe("Invalid input: id"));
    }
    if body
        .keys()
        .any(|k| !PROJEKT_FELDER.contains(&k.as_str()) && k != "move")
    {
        return Err(Fehl::eingabe("Invalid input"));
    }
    projekte_aendern(&ort.projekte, |ps| {
        let Some(pos) = ps.projects.iter().position(|p| p.id == id) else {
            return Err(Fehl::nicht_gefunden("Projekt nicht gefunden"));
        };
        projekt_aus(&mut ps.projects[pos], body, &ort.daten)?;
        if let Some(r) = body.get("move") {
            let ziel = match r.as_str() {
                Some("up") => pos.saturating_sub(1),
                Some("down") => (pos + 1).min(ps.projects.len() - 1),
                Some("first") => 0,
                _ => return Err(Fehl::eingabe("Invalid input")),
            };
            let p = ps.projects.remove(pos);
            ps.projects.insert(ziel, p);
        }
        let wert = ps.projects.iter().find(|p| p.id == id).map(projekt_json);
        Ok(json!({"ok": true, "project": wert}))
    })
}

/// Loescht den Registry-Eintrag und nimmt manuelle Zuordnungen zurueck (die Gespraeche fallen
/// auf die Ordner-Ableitung zurueck). Die Antwort reicht fuer `restore`.
pub(super) fn projekt_loeschen(ort: &Ort, id: &str) -> Ergebnis<Value> {
    if !projekt_id_gueltig(id) {
        return Err(Fehl::eingabe("Invalid input: id"));
    }
    let t = jetzt();
    let (projekt, index) = projekte_aendern(&ort.projekte, |ps| {
        let Some(pos) = ps.projects.iter().position(|p| p.id == id) else {
            return Err(Fehl::nicht_gefunden("Projekt nicht gefunden"));
        };
        Ok((ps.projects.remove(pos), pos))
    })?;
    let zugeordnet = gespraeche_aendern(&ort.daten, t, |g| {
        let mut ids = Vec::new();
        for (k, m) in g.conversations.iter_mut() {
            if m.project.as_deref() == Some(id) {
                m.project = None;
                ids.push(k.clone());
            }
        }
        Ok(ids)
    })?;
    Ok(json!({"ok": true, "project": projekt, "index": index, "assigned": zugeordnet}))
}

/// Rueckgaengig fuer `projekt_loeschen`: gleiche ID, Position und Zuordnungen.
pub(super) fn projekt_wiederherstellen(ort: &Ort, body: &Map<String, Value>) -> Ergebnis<Value> {
    let projekt: Projekt = body
        .get("project")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or(Fehl::eingabe("Invalid input"))?;
    if !projekt_id_gueltig(&projekt.id) || !SYMBOLE.contains(&projekt.icon.as_str()) {
        return Err(Fehl::eingabe("Invalid input"));
    }
    text_pruefen(&json!(projekt.name), MAX_NAME, "Invalid name")?;
    let folder = projekt
        .folder
        .as_ref()
        .map(|f| ordner_pruefen(&json!(f), &ort.daten))
        .transpose()?;
    let instructions = projekt
        .instructions
        .as_ref()
        .map(|v| instructions_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_backend = projekt
        .default_backend
        .as_ref()
        .map(|v| default_backend_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_model = projekt
        .default_model
        .as_ref()
        .map(|v| default_model_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_access = projekt
        .default_access
        .as_ref()
        .map(|v| default_access_pruefen(&json!(v)))
        .transpose()?
        .flatten();
    let default_mcp = default_mcp_pruefen(&json!(projekt.default_mcp))?;
    let pinned_notes = pinned_notes_pruefen(&json!(projekt.pinned_notes))?;
    let index = body.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let zugeordnet: Vec<String> = body
        .get("assigned")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let id = projekt.id.clone();
    projekte_aendern(&ort.projekte, |ps| {
        if ps.projects.iter().any(|p| p.id == projekt.id) {
            return Err(Fehl::konflikt("Projekt existiert schon"));
        }
        let pos = index.min(ps.projects.len());
        ps.projects.insert(
            pos,
            Projekt {
                folder,
                instructions,
                default_backend,
                default_model,
                default_access,
                default_mcp,
                pinned_notes,
                ..projekt
            },
        );
        Ok(())
    })?;
    gespraeche_aendern(&ort.daten, jetzt(), |g| {
        for k in zugeordnet.iter().filter(|k| RunId::parse(k).is_ok()) {
            let m = g.conversations.entry(k.clone()).or_default();
            if m.project.is_none() {
                m.project = Some(id.clone());
            }
        }
        Ok(())
    })?;
    Ok(json!({"ok": true}))
}

pub(super) async fn projekt_route(
    zustand: AppState,
    aktion: &'static str,
    id: String,
    k: Option<Result<Json<Value>, JsonRejection>>,
    f: fn(&Ort, &str, &Map<String, Value>) -> Ergebnis<Value>,
) -> Response {
    let ort = Ort::neu(&zustand.daten);
    let objekt = match k.map(koerper_objekt).transpose() {
        Ok(o) => o.unwrap_or_default(),
        Err(fehler) => return antwort(Err(fehler)),
    };
    let ergebnis = blockieren(move || f(&ort, &id, &objekt)).await;
    audit_lokal(
        &zustand,
        aktion,
        if ergebnis.is_ok() { "ok" } else { "failed" },
        "-",
        None,
    );
    antwort(ergebnis)
}

pub(in crate::web) async fn projekt_neu(
    State(z): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_create", String::new(), Some(k), |d, _, b| {
        projekt_anlegen(d, b)
    })
    .await
}

pub(in crate::web) async fn projekt_bearbeiten(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_update", id, Some(k), projekt_aendern).await
}

pub(in crate::web) async fn projekt_weg(
    State(z): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    projekt_route(z, "project_delete", id, None, |d, i, _| {
        projekt_loeschen(d, i)
    })
    .await
}

pub(in crate::web) async fn projekt_zurueck(
    State(z): State<AppState>,
    k: Result<Json<Value>, JsonRejection>,
) -> Response {
    projekt_route(z, "project_restore", String::new(), Some(k), |d, _, b| {
        projekt_wiederherstellen(d, b)
    })
    .await
}
