//! HTTP handlers and planning logic for starting, continuing, and forking runs.

use super::*;

pub(super) async fn start_lauf(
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
pub(super) async fn folge(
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
pub(super) async fn fork_lauf(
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
pub(super) async fn folge_chain_id(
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
pub(super) async fn folge_kettenstand(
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
pub(super) async fn folge_vorbereiten(
    zustand: &AppState,
    run_id: &RunId,
    id: &str,
    formular: &FolgeFormular,
    pfad: &str,
) -> Result<StartPlan, Response> {
    folge_vorbereiten_mit_option(zustand, run_id, id, formular, pfad, None).await
}

#[allow(clippy::result_large_err)]
pub(super) async fn folge_vorbereiten_mit_option(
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

pub(super) async fn warte_auf_laufende_terminal(
    daten: &Path,
    run_id: &RunId,
    max_warten: Duration,
) -> bool {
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

pub(super) fn auftrag_ergaenzen(vorher: &str, ergaenzung: &str) -> String {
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

pub(super) async fn folge_unterbrechen_und_starten(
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
pub(super) async fn folge_anhaenge_notizen_werkzeuge(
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
pub(super) fn vorgabe_aus_lauf_oder_fallback(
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
pub(super) async fn folge_plan_mit_home(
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
pub(super) async fn folge_plan_mit_home_und_option(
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
pub(super) async fn folge_plan_aus_vorgabe(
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
pub(super) async fn folge_plan_aus_vorgabe_mit_modus(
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
                    "Invalid input: backend",
                ));
            }
            match Backend::parsen(Some(wert)) {
                Ok(backend) => backend,
                Err(_) => {
                    audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "backend unbekannt", pfad);
                    return Err(json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Invalid input: backend",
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
        return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: model"));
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
                        return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: model"));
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
                return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: model"));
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
                    return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: model"));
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
            "Invalid input: access - a general conversation without a project stays at no access. Start a new run with a working directory for file access.",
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
            "Invalid input: access",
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
            "Invalid input: timeout_s",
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
                    "Invalid input: effort",
                ));
            }
        };
        if let Some(stufe) = zusammen {
            if crate::effort::pruefen_modell(ziel_backend, ziel_modell.as_deref(), &stufe).is_err()
            {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "effort ungültig", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: effort",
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
                    format!("Invalid input: {feld}"),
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
                "Invalid input: reasoning",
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
                    "Invalid input: effort",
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
                        "Browser research can only be enabled when starting a conversation, not in an existing one (the history may contain attachments or private content). Start a new conversation.",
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
