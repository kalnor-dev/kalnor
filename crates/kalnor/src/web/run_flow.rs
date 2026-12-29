//! HTTP handlers and planning logic for starting, continuing, and forking runs.

use super::*;
use crate::web::prompt_context::baue_leseordner_block;

#[allow(clippy::result_large_err)]
fn nul_pruefen(
    zustand: &AppState,
    pfad: &str,
    felder: &[(&str, Option<&str>)],
) -> Result<(), Response> {
    for (name, wert) in felder {
        if wert.is_some_and(enthaelt_nul) {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                &format!("{name} contains NUL"),
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                format!("Invalid input: {name}"),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
async fn start_lauf_cwd_aufloesen(
    zustand: &AppState,
    pfad: &str,
    formular: &StartFormular,
    projekt_kontext: &mut Option<verwaltung::Projekt>,
    home: &Path,
) -> Result<(PathBuf, Option<PathBuf>), Response> {
    let cwd_roh = formular
        .cwd
        .clone()
        .or_else(|| projekt_kontext.as_ref().and_then(|p| p.folder.clone()));
    // Ohne cwd: Gespraech ohne Projekt (Standard-Zugriff `none`, bei expliziter Wahl auch
    // `read`/`write`/`exec` im isolierten Gespraechsordner unter `~/Kalnor/Allgemein/`).
    match cwd_roh.as_deref() {
        None => match allgemein::wurzel(home, &zustand.daten) {
            Ok(wurzel) => Ok((PathBuf::new(), Some(wurzel))),
            Err(grund) => {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &grund, pfad);
                let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                    MELDUNG_ALLGEMEIN_GESCHUETZT
                } else {
                    MELDUNG_ALLGEMEIN_UNGUELTIG
                };
                Err(json_fehler(StatusCode::BAD_REQUEST, meldung))
            }
        },
        Some(wert) => match pruefe_cwd(wert, home, &zustand.daten) {
            Ok(cwd) => {
                if projekt_kontext.is_none() {
                    let daten = zustand.daten.clone();
                    let cwd_suche = cwd.clone();
                    if let Ok(gefunden) = tokio::task::spawn_blocking(move || {
                        verwaltung::projekt_finden_nach_ordner(&daten, &cwd_suche)
                    })
                    .await
                    {
                        *projekt_kontext = gefunden;
                    }
                }
                Ok((cwd, None))
            }
            Err(grund) => {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &grund, pfad);
                let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                    MELDUNG_CWD_GESCHUETZT
                } else {
                    "Invalid input: cwd"
                };
                Err(json_fehler(StatusCode::BAD_REQUEST, meldung))
            }
        },
    }
}

#[allow(clippy::result_large_err)]
async fn start_lauf_projekt_laden(
    zustand: &AppState,
    pfad: &str,
    project_id: Option<&str>,
) -> Result<Option<verwaltung::Projekt>, Response> {
    let Some(pid) = project_id else {
        return Ok(None);
    };
    if !verwaltung::projekt_id_gueltig(pid) {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid project_id", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: project_id",
        ));
    }
    let daten = zustand.daten.clone();
    let pid_suche = pid.to_owned();
    let gefunden =
        tokio::task::spawn_blocking(move || verwaltung::projekt_finden_nach_id(&daten, &pid_suche))
            .await;
    match gefunden {
        Ok(Ok(Some(p))) => Ok(Some(p)),
        Ok(Ok(None)) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Unknown project", pfad);
            Err(json_fehler(StatusCode::BAD_REQUEST, "Unknown project"))
        }
        _ => {
            audit_fehler(zustand, "start_lauf", "Could not read projects", Some(pfad));
            Err(json_fehler(
                StatusCode::INTERNAL_SERVER_ERROR,
                MELDUNG_SERVERFEHLER,
            ))
        }
    }
}

struct StartOptionen {
    effort: Option<String>,
    reasoning: Option<String>,
    agent: Option<String>,
    service_tier: Option<String>,
    fallback_model: Option<String>,
    max_budget_usd: Option<String>,
}

#[allow(clippy::result_large_err)]
fn start_lauf_effort_aufloesen(
    zustand: &AppState,
    pfad: &str,
    formular: &mut StartFormular,
    backend: Backend,
    verfuegbare_modelle: &[modelle::Modell],
    modell_zum_pruefen: Option<&str>,
) -> Result<Option<String>, Response> {
    // Effort: `reasoning` ist bei local ein Alias; Abbildung und Fehler wie `kalnor run`.
    let effort = match backend {
        Backend::Lokal => {
            match crate::effort::zusammenfuehren(
                formular.effort.as_deref(),
                formular.reasoning.as_deref(),
            ) {
                Ok(wert) => wert,
                Err(_) => {
                    audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid effort", pfad);
                    return Err(json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Invalid input: effort",
                    ));
                }
            }
        }
        _ => {
            if formular.reasoning.is_some() {
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid reasoning", pfad);
                return Err(json_fehler(
                    StatusCode::BAD_REQUEST,
                    "Invalid input: reasoning",
                ));
            }
            formular.effort.clone()
        }
    };
    if let Some(stufe) = &effort
        && crate::effort::pruefen_modell(backend, formular.modell.as_deref(), stufe).is_err()
    {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid effort", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: effort",
        ));
    }
    if let Some(stufe) = &effort
        && let Some(modell) = modell_zum_pruefen
        && let Some(eintrag) = verfuegbare_modelle.iter().find(|e| e.enthaelt(modell))
        && !eintrag.effort_erlaubt(stufe)
    {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid effort", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: effort",
        ));
    }
    if backend == Backend::Agy {
        formular.modell = modelle::agy_modell_aufloesen(
            verfuegbare_modelle,
            formular.modell.as_deref(),
            effort.as_deref(),
        );
    }
    Ok(effort)
}

fn start_lauf_lokal_reasoning(
    backend: Backend,
    effort: Option<&str>,
    reasoning: Option<&str>,
) -> Option<String> {
    if backend != Backend::Lokal {
        return None;
    }
    effort
        .map(str::to_owned)
        .or_else(|| (reasoning == Some("off")).then(|| "off".to_owned()))
}

#[allow(clippy::result_large_err)]
fn pruefe_egress_proxy(
    zustand: &AppState,
    pfad: &str,
    backend: Backend,
    angefragt: Option<bool>,
    geerbt: bool,
) -> Result<bool, Response> {
    let ist_cli = matches!(backend, Backend::Claude | Backend::Codex | Backend::Agy);
    match angefragt {
        Some(true) if !ist_cli => {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "egress_proxy is only supported for CLI backends",
                pfad,
            );
            Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "egress_proxy is only supported for CLI backends (claude, codex, agy)",
            ))
        }
        Some(wert) => Ok(wert && ist_cli),
        None => Ok(geerbt && ist_cli),
    }
}

#[allow(clippy::result_large_err)]
async fn start_lauf_reasoning_pruefen(
    zustand: &AppState,
    pfad: &str,
    backend: Backend,
    modell: Option<String>,
    reasoning: Option<String>,
) -> Result<(), Response> {
    if let Some(stufe) = reasoning {
        let gueltig = backend == Backend::Lokal
            && tokio::task::spawn_blocking(move || {
                let ziel = lokal::aufloesen(modell.as_deref())?;
                lokal::reasoning_pruefen(&ziel.server, &stufe)
            })
            .await
            .is_ok_and(|ergebnis| ergebnis.is_ok());
        if !gueltig {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid reasoning", pfad);
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: reasoning",
            ));
        }
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
async fn start_lauf_optionen_pruefen(
    zustand: &AppState,
    pfad: &str,
    formular: &mut StartFormular,
    backend: Backend,
    verfuegbare_modelle: &[modelle::Modell],
    modell_zum_pruefen: Option<&str>,
) -> Result<StartOptionen, Response> {
    if let Some(timeout_s) = formular.timeout_s
        && !(1..=86_400).contains(&timeout_s)
    {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "timeout_s must be within 1..86400",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: timeout_s",
        ));
    }
    let effort = start_lauf_effort_aufloesen(
        zustand,
        pfad,
        formular,
        backend,
        verfuegbare_modelle,
        modell_zum_pruefen,
    )?;
    let service_tier = match pruefe_service_tier_eingabe(backend, formular.service_tier.as_deref())
    {
        Ok(wert) => wert,
        Err(meldung) => {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "Invalid service_tier",
                pfad,
            );
            return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
        }
    };
    let fallback_model =
        match pruefe_fallback_model_eingabe(backend, formular.fallback_model.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "Invalid fallback_model",
                    pfad,
                );
                return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
            }
        };
    let max_budget_usd =
        match pruefe_max_budget_eingabe(backend, formular.max_budget_usd.as_deref()) {
            Ok(wert) => wert,
            Err(meldung) => {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "Invalid max_budget_usd",
                    pfad,
                );
                return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
            }
        };
    let reasoning =
        start_lauf_lokal_reasoning(backend, effort.as_deref(), formular.reasoning.as_deref());
    start_lauf_reasoning_pruefen(
        zustand,
        pfad,
        backend,
        formular.modell.clone(),
        reasoning.clone(),
    )
    .await?;
    let agent = match pruefe_agent_eingabe(backend, formular.agent.as_deref()) {
        Ok(agent) => agent,
        Err(meldung) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid agent", pfad);
            return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
        }
    };
    Ok(StartOptionen {
        effort: if backend == Backend::Lokal {
            None
        } else {
            effort
        },
        reasoning,
        agent,
        service_tier,
        fallback_model,
        max_budget_usd,
    })
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
fn start_lauf_recherche_pruefen(
    zustand: &AppState,
    pfad: &str,
    formular: &StartFormular,
    backend: Backend,
    zugriff: &str,
    ist_allgemein: bool,
    werkzeug_wahl: &werkzeuge::WerkzeugWahl,
) -> Result<(), Response> {
    if zugriff != "none" {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "research_browser requires access none",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: research_browser requires access none",
        ));
    }
    if let Err((status, grund, meldung)) = recherche_start_pruefen(
        ist_allgemein,
        backend,
        !werkzeug_wahl.ist_leer(),
        !formular.attachments.is_empty()
            || !formular.notes.is_empty()
            || !formular.withheld_notes.is_empty(),
    ) {
        audit_abgewiesen(zustand, status, grund, pfad);
        return Err(json_fehler(status, meldung));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
async fn start_lauf_werkzeuge_pruefen(
    zustand: &AppState,
    pfad: &str,
    formular: &mut StartFormular,
    backend: Backend,
    zugriff: &str,
    cwd: &Path,
    ist_allgemein: bool,
) -> Result<werkzeuge::WerkzeugWahl, Response> {
    let mut werkzeug_wahl = match werkzeuge::WerkzeugWahl::aus_formular(
        std::mem::take(&mut formular.mcp),
        std::mem::take(&mut formular.mcp_write),
        std::mem::take(&mut formular.allow_risk),
        std::mem::take(&mut formular.skills),
        backend,
    ) {
        Ok(wahl) => wahl,
        Err(feld) => {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "Invalid tool selection",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                format!("Invalid input: {feld}"),
            ));
        }
    };
    if let Err(feld) = werkzeug_wahl.desktop_setzen(formular.desktop_session.take(), backend) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Invalid desktop session",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            format!("Invalid input: {feld}"),
        ));
    }
    if let Err(feld) = werkzeug_wahl.target_setzen(formular.target_session.take(), backend) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Invalid target session",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            format!("Invalid input: {feld}"),
        ));
    }
    if matches!(zugriff, "none" | "read") && !werkzeug_wahl.mcp_schreiben.is_empty() {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "mcp_write is not allowed with read or none access",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: mcp_write requires access write or exec (read is a write ceiling)",
        ));
    }
    if formular.research_browser {
        start_lauf_recherche_pruefen(
            zustand,
            pfad,
            formular,
            backend,
            zugriff,
            ist_allgemein,
            &werkzeug_wahl,
        )?;
        werkzeug_wahl.recherche = true;
    }
    if zugriff == "none" && !werkzeug_wahl.recherche && !werkzeug_wahl.ist_leer() {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Tools are not allowed with access none",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: none means no tools (mcp, skills)",
        ));
    }
    if let Err(meldung) = werkzeug_wahl.pruefen(backend, cwd).await {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Tool selection rejected",
            pfad,
        );
        return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
    }
    Ok(werkzeug_wahl)
}

#[allow(clippy::result_large_err)]
fn start_lauf_formular_vorpruefen(
    zustand: &AppState,
    pfad: &str,
    formular: &StartFormular,
) -> Result<Option<Backend>, Response> {
    nul_pruefen(
        zustand,
        pfad,
        &[
            ("prompt", Some(&formular.prompt)),
            ("cwd", formular.cwd.as_deref()),
            ("modell", formular.modell.as_deref()),
            ("zugriff", formular.zugriff.as_deref()),
            ("agent", formular.agent.as_deref()),
            ("backend", formular.backend.as_deref()),
            ("project_id", formular.project_id.as_deref()),
        ],
    )?;
    if let Some(branch) = formular.worktree_branch.as_deref() {
        if enthaelt_nul(branch) || !crate::git_worktree::branch_name_gueltig(branch) {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "Invalid worktree_branch",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: worktree_branch",
            ));
        }
        if !formular.worktree {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "worktree_branch without worktree",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: worktree_branch",
            ));
        }
    }
    match formular.backend.as_deref() {
        Some(wert) => Backend::parsen(Some(wert)).map(Some).map_err(|_| {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Unknown backend", pfad);
            json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend")
        }),
        None => Ok(None),
    }
}

#[allow(clippy::result_large_err)]
fn start_lauf_modell_und_zugriff(
    zustand: &AppState,
    pfad: &str,
    formular: &mut StartFormular,
    explizites_backend: Option<Backend>,
    projekt_kontext: Option<&verwaltung::Projekt>,
    ist_allgemein: bool,
) -> Result<(Backend, &'static str, String), Response> {
    let backend = match explizites_backend {
        Some(backend) => backend,
        None => {
            let standard = projekt_kontext.and_then(|p| p.default_backend.as_deref());
            match standard.and_then(|b| Backend::parsen(Some(b)).ok()) {
                Some(backend) => backend,
                None => {
                    audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Unknown backend", pfad);
                    return Err(json_fehler(
                        StatusCode::BAD_REQUEST,
                        "Invalid input: backend",
                    ));
                }
            }
        }
    };
    let klasse = modelle::klasse_name(backend);
    if formular.local_only && backend != Backend::Lokal {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "local_only rejected with online backend",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Strict local lock is only available with a local backend.",
        ));
    }
    if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "prompt is missing without attachment or exceeds 20000 characters",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: prompt",
        ));
    }
    if formular.prompt.starts_with('-') {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "prompt starts with '-'",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: prompt",
        ));
    }
    let zugriff = formular
        .zugriff
        .as_deref()
        .or_else(|| projekt_kontext.and_then(|p| p.default_access.as_deref()))
        .unwrap_or(if ist_allgemein { "none" } else { "read" })
        .to_owned();
    if !modelle::zugriff_erlaubt(backend, &zugriff) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Unknown access mode for backend",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: access",
        ));
    }
    if formular.modell.is_none()
        && let Some(projekt) = projekt_kontext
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
        && let Some(projekt) = projekt_kontext
        && !projekt.default_mcp.is_empty()
    {
        formular.mcp = projekt.default_mcp.clone();
    }
    if let Some(modell) = &formular.modell
        && (modell.is_empty() || modell.starts_with('-') || modell.chars().count() > 128)
    {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid model", pfad);
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: modell",
        ));
    }
    Ok((backend, klasse, zugriff))
}

struct StartAnhangKontext<'a> {
    backend: Backend,
    klasse: &'a str,
    zugriff: &'a str,
    verfuegbare_modelle: &'a [modelle::Modell],
    modell_zum_pruefen: Option<&'a str>,
}

#[allow(clippy::result_large_err)]
fn start_lauf_anhaenge_vorbereiten(
    zustand: &AppState,
    pfad: &str,
    formular: &StartFormular,
    ctx: &StartAnhangKontext<'_>,
) -> Result<anhaenge::Vorbereitet, Response> {
    let vision_ok = if formular.attachments.is_empty() {
        true
    } else if ctx.backend == Backend::Agy && ctx.zugriff == "none" {
        false
    } else {
        modelle::vision_unterstuetzt(ctx.verfuegbare_modelle, ctx.modell_zum_pruefen)
    };
    anhaenge::vorbereiten(
        &zustand.daten,
        &formular.prompt,
        &formular.attachments,
        ctx.backend,
        ctx.klasse,
        formular.attachments_external_ok,
        vision_ok,
    )
    .map_err(|(status, meldung)| {
        audit_abgewiesen(zustand, status, "Attachments rejected", pfad);
        let meldung = if ctx.backend == Backend::Agy && ctx.zugriff == "none" && !vision_ok {
            "Image attachments with agy require at least read access (read, write, or exec)."
                .to_owned()
        } else {
            meldung
        };
        anhaenge::fehlerantwort(status, meldung, ctx.backend)
    })
}

#[allow(clippy::result_large_err)]
fn validiere_lese_ordner(
    zustand: &AppState,
    pfad: &str,
    eingaben: &[LeseOrdnerEingabe],
    zugriff: &str,
    home: &Path,
) -> Result<Vec<crate::huelle::LeseOrdner>, Response> {
    if eingaben.is_empty() {
        return Ok(Vec::new());
    }
    if zugriff == "none" {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "read_dirs require at least read access",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Read-only folders require at least read access.",
        ));
    }
    let mut roh = Vec::with_capacity(eingaben.len());
    for eintrag in eingaben {
        if enthaelt_nul(&eintrag.path) {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "read_dirs contains NUL",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: read_dirs",
            ));
        }
        let geprueft = pruefe_cwd(&eintrag.path, home, &zustand.daten).map_err(|grund| {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &grund, pfad);
            json_fehler(StatusCode::BAD_REQUEST, "Invalid input: read_dirs")
        })?;
        roh.push((geprueft, eintrag.recursive));
    }
    crate::huelle::lese_ordner_validieren(&roh, home, &zustand.daten).map_err(|fehler| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &fehler.to_string(), pfad);
        json_fehler(StatusCode::BAD_REQUEST, "Invalid input: read_dirs")
    })
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
async fn start_lauf_prompt_abschliessen(
    zustand: &AppState,
    pfad: &str,
    mut prompt_basis: String,
    projekt_kontext: Option<&verwaltung::Projekt>,
    notes: Vec<String>,
    withheld_notes: Vec<String>,
    ref_conversations: Vec<String>,
    lese_ordner: &[crate::huelle::LeseOrdner],
    backend: Backend,
    klasse: &'static str,
    auto_knowledge: bool,
) -> Result<(String, bool), Response> {
    let mut hat_refs = false;
    if !lese_ordner.is_empty() {
        prompt_basis.push_str(&baue_leseordner_block(lese_ordner));
        hat_refs = true;
    }
    if !ref_conversations.is_empty() {
        let daten = zustand.daten.clone();
        let res = tokio::task::spawn_blocking(move || {
            btw::baue_referenz_kontext(&daten, &ref_conversations, backend)
        })
        .await;
        match res {
            Ok(Ok(Some(block))) => {
                prompt_basis.push_str(&block);
                hat_refs = true;
            }
            Ok(Ok(None)) => {}
            Ok(Err((status, code, msg))) => {
                audit_abgewiesen(zustand, status, msg, pfad);
                return Err((status, Json(json!({"error": msg, "code": code}))).into_response());
            }
            Err(_) => {
                return Err(json_fehler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    MELDUNG_SERVERFEHLER,
                ));
            }
        }
    }
    let (prompt_mit_projekt, hat_projekt_kontext) = match projekt_kontext
        .and_then(|p| p.instructions.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        Some(instr) => (
            verwaltung::projekt_kontext_anhaengen(prompt_basis, instr),
            true,
        ),
        None => (prompt_basis, false),
    };
    let gesamt_zeichen = prompt_mit_projekt.chars().count();
    let (prompt, hat_notizen) = notizen_fuer_auftrag(
        zustand,
        pfad,
        prompt_mit_projekt,
        notes,
        withheld_notes,
        backend,
        klasse,
        gesamt_zeichen,
        auto_knowledge,
    )
    .await?;
    Ok((prompt, hat_notizen || hat_projekt_kontext || hat_refs))
}

#[allow(clippy::result_large_err)]
async fn start_lauf_modell_liste_pruefen(
    zustand: &AppState,
    pfad: &str,
    backend: Backend,
    modell: Option<&str>,
) -> Result<(Vec<modelle::Modell>, Option<String>), Response> {
    let modell_zum_pruefen = match (modell, backend) {
        (Some(m), Backend::Lokal) => lokal::id_normalisieren(m).ok(),
        (Some(m), _) => Some(m.to_owned()),
        (None, _) => None,
    };
    let verfuegbare_modelle =
        modelle::modelle_fuer_start(backend, &zustand.preise, modell_zum_pruefen.as_deref()).await;
    if let Some(m) = &modell_zum_pruefen
        && !verfuegbare_modelle
            .iter()
            .any(|eintrag| eintrag.enthaelt(m))
    {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Model is not in the backend list",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: modell",
        ));
    }
    Ok((verfuegbare_modelle, modell_zum_pruefen))
}

#[allow(clippy::result_large_err)]
fn finalize_start_cwd(
    zustand: &AppState,
    pfad: &str,
    cwd: PathBuf,
    allgemein_wurzel: Option<PathBuf>,
    home: &Path,
) -> Result<(PathBuf, bool), Response> {
    let ist_allgemein = allgemein_wurzel.is_some();
    let final_cwd = allgemein_wurzel.map_or(Ok(cwd), |wurzel| {
        allgemein::gespraech_anlegen(&wurzel, home, &zustand.daten).map_err(|grund| {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, &grund, pfad);
            let meldung = if grund.starts_with(CWD_GESCHUETZT_PRAEFIX) {
                MELDUNG_ALLGEMEIN_GESCHUETZT
            } else {
                MELDUNG_ALLGEMEIN_UNGUELTIG
            };
            json_fehler(StatusCode::BAD_REQUEST, meldung)
        })
    })?;
    Ok((final_cwd, ist_allgemein))
}

#[allow(clippy::result_large_err)]
async fn start_lauf_plan_bauen(
    zustand: &AppState,
    pfad: &str,
    mut formular: StartFormular,
    explizites_backend: Option<Backend>,
    mut projekt_kontext: Option<verwaltung::Projekt>,
) -> Result<StartPlan, Response> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from)
    else {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "HOME is not set", pfad);
        return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: cwd"));
    };
    let (cwd, allgemein_wurzel) =
        start_lauf_cwd_aufloesen(zustand, pfad, &formular, &mut projekt_kontext, &home).await?;
    let (backend, klasse, zugriff) = start_lauf_modell_und_zugriff(
        zustand,
        pfad,
        &mut formular,
        explizites_backend,
        projekt_kontext.as_ref(),
        allgemein_wurzel.is_some(),
    )?;
    let (verfuegbare_modelle, modell_zum_pruefen) =
        start_lauf_modell_liste_pruefen(zustand, pfad, backend, formular.modell.as_deref()).await?;
    let opt = start_lauf_optionen_pruefen(
        zustand,
        pfad,
        &mut formular,
        backend,
        &verfuegbare_modelle,
        modell_zum_pruefen.as_deref(),
    )
    .await?;
    let werkzeug_wahl = start_lauf_werkzeuge_pruefen(
        zustand,
        pfad,
        &mut formular,
        backend,
        &zugriff,
        &cwd,
        allgemein_wurzel.is_some(),
    )
    .await?;
    let anhang_ctx = StartAnhangKontext {
        backend,
        klasse,
        zugriff: &zugriff,
        verfuegbare_modelle: &verfuegbare_modelle,
        modell_zum_pruefen: modell_zum_pruefen.as_deref(),
    };
    let vorbereitet = start_lauf_anhaenge_vorbereiten(zustand, pfad, &formular, &anhang_ctx)?;
    let lese_ordner = validiere_lese_ordner(zustand, pfad, &formular.read_dirs, &zugriff, &home)?;
    let (prompt, hat_zusatz) = start_lauf_prompt_abschliessen(
        zustand,
        pfad,
        vorbereitet.prompt,
        projekt_kontext.as_ref(),
        formular.notes,
        formular.withheld_notes,
        formular.ref_conversations,
        &lese_ordner,
        backend,
        klasse,
        formular.auto_knowledge && !werkzeug_wahl.recherche,
    )
    .await?;
    let (cwd, ist_allgemein) = finalize_start_cwd(zustand, pfad, cwd, allgemein_wurzel, &home)?;
    let egress_proxy = pruefe_egress_proxy(
        zustand,
        pfad,
        backend,
        formular.egress_proxy.then_some(true),
        false,
    )?;
    Ok(baue_start_plan(
        formular.modell,
        formular.timeout_s,
        formular.worktree && !ist_allgemein,
        formular.worktree_branch,
        formular.local_only,
        backend,
        klasse,
        cwd,
        zugriff,
        opt,
        werkzeug_wahl,
        vorbereitet.kennungen,
        vorbereitet.bilder.into_iter().map(|b| b.id).collect(),
        prompt,
        hat_zusatz,
        lese_ordner,
        egress_proxy,
    ))
}

#[allow(clippy::too_many_arguments)]
fn baue_start_plan(
    modell: Option<String>,
    timeout_s: Option<u64>,
    worktree: bool,
    worktree_branch: Option<String>,
    local_only: bool,
    backend: Backend,
    klasse: &'static str,
    cwd: PathBuf,
    zugriff: String,
    opt: StartOptionen,
    werkzeug_wahl: werkzeuge::WerkzeugWahl,
    anhaenge: Vec<String>,
    bild_kennungen: Vec<String>,
    prompt: String,
    hat_zusatz: bool,
    lese_ordner: Vec<crate::huelle::LeseOrdner>,
    egress_proxy: bool,
) -> StartPlan {
    StartPlan {
        backend,
        klasse,
        cwd,
        modell,
        zugriff_im_audit: if werkzeug_wahl.recherche {
            Some("none+research".to_owned())
        } else {
            zugriff_fuer_audit(&zugriff)
        },
        zugriff,
        timeout_s,
        resume: None,
        folgt_auf: None,
        unterhaltung_fortsetzen: false,
        prompt_stdin: !anhaenge.is_empty() || hat_zusatz,
        anhaenge,
        bild_kennungen,
        prompt,
        reasoning: opt.reasoning,
        effort: opt.effort,
        agent: opt.agent,
        service_tier: opt.service_tier,
        fallback_model: opt.fallback_model,
        max_budget_usd: opt.max_budget_usd,
        werkzeuge: werkzeug_wahl,
        worktree,
        worktree_branch,
        local_only,
        lese_ordner,
        egress_proxy,
    }
}

pub(super) async fn start_lauf(
    State(zustand): State<AppState>,
    koerper: Result<Json<StartFormular>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/runs";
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
    let explizites_backend = match start_lauf_formular_vorpruefen(&zustand, PFAD, &formular) {
        Ok(b) => b,
        Err(antwort) => return antwort,
    };
    let projekt_kontext =
        match start_lauf_projekt_laden(&zustand, PFAD, formular.project_id.as_deref()).await {
            Ok(p) => p,
            Err(antwort) => return antwort,
        };
    let plan = match start_lauf_plan_bauen(
        &zustand,
        PFAD,
        formular,
        explizites_backend,
        projekt_kontext,
    )
    .await
    {
        Ok(plan) => plan,
        Err(antwort) => return antwort,
    };
    starte_lauf_kind(&zustand, plan, PFAD).await
}

fn warteschlangen_eintrag_bauen(
    zustand: &AppState,
    letzter_id: &str,
    plan: &StartPlan,
    naechste_vorgabe: FolgeVorgabe,
    mut formular: FolgeFormular,
) -> (u64, WarteschlangenEintrag) {
    formular.backend = Some(plan.backend.name().to_owned());
    if let Some(ref m) = plan.modell {
        formular.modell = Some(m.clone());
    }
    formular.zugriff = Some(plan.zugriff.clone());
    if plan.backend == Backend::Lokal {
        formular.effort = None;
        formular.reasoning = Some(plan.reasoning.clone().unwrap_or_else(|| "off".to_owned()));
    } else {
        formular.reasoning = None;
        if let Some(ref e) = plan.effort {
            formular.effort = Some(e.clone());
        }
    }
    if !plan.werkzeuge.recherche && formular.research_browser.is_none() {
        formular.research_browser = Some(false);
    }

    let queue_id = zustand.warteschlange.neue_eintrag_id();
    let preview_roh: String = formular
        .prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let prompt_preview = kalnor_security::filtern(&kuerzen_zeichen(&preview_roh, 160));
    let ansicht = WarteschlangenEintragAnsicht {
        id: queue_id,
        target_run_id: letzter_id.to_owned(),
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
        notes_count: formular.notes.len() + formular.withheld_notes.len(),
        attachments_count: formular.attachments.len(),
    };
    let eintrag = WarteschlangenEintrag {
        id: queue_id,
        revision: 0,
        formular,
        ansicht,
        naechste_vorgabe,
    };
    (queue_id, eintrag)
}

async fn folge_einreihen(
    zustand: &AppState,
    chain_id: String,
    letzter_id: String,
    lauf_aktiv: bool,
    vorgabe: FolgeVorgabe,
    formular: FolgeFormular,
    pfad: &str,
) -> Response {
    let (mut plan, naechste_vorgabe) =
        match folge_plan_aus_vorgabe(zustand, &vorgabe, false, &formular, pfad, false).await {
            Ok(ergebnis) => ergebnis,
            Err(antwort) => return antwort,
        };
    if let Err(antwort) = folge_anhaenge_notizen_werkzeuge(
        zustand,
        &mut plan,
        formular.attachments.clone(),
        formular.attachments_external_ok,
        formular.notes.clone(),
        formular.withheld_notes.clone(),
        formular.ref_conversations.clone(),
        formular.read_dirs.clone(),
        formular.auto_knowledge,
        pfad,
    )
    .await
    {
        return antwort;
    }

    let (queue_id, eintrag) =
        warteschlangen_eintrag_bauen(zustand, &letzter_id, &plan, naechste_vorgabe, formular);

    let (queued_items, beobachte_extern) = {
        let mut karte = zustand.warteschlange.innere.lock().await;
        let q = karte.entry(chain_id.clone()).or_default();
        if q.eintraege.len() >= MAX_QUEUE_PRO_KETTE {
            audit_abgewiesen(
                zustand,
                StatusCode::TOO_MANY_REQUESTS,
                "Warteschlange voll",
                pfad,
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

#[allow(clippy::result_large_err)]
fn folge_formular_vorpruefen(
    zustand: &AppState,
    pfad: &str,
    formular: &FolgeFormular,
) -> Result<(), Response> {
    nul_pruefen(
        zustand,
        pfad,
        &[
            ("prompt", Some(&formular.prompt)),
            ("zugriff", formular.zugriff.as_deref()),
            ("backend", formular.backend.as_deref()),
            ("modell", formular.modell.as_deref()),
            ("effort", formular.effort.as_deref()),
            ("agent", formular.agent.as_deref()),
            ("reasoning", formular.reasoning.as_deref()),
        ],
    )?;
    if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "prompt is missing without attachment or exceeds 20000 characters",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: prompt",
        ));
    }
    if formular.prompt.starts_with('-') {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "prompt starts with '-'",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: prompt",
        ));
    }
    if formular.enqueue && formular.interrupt {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "enqueue and interrupt are mutually exclusive",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: enqueue and interrupt are mutually exclusive",
        ));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn json_und_run_id<T>(
    zustand: &AppState,
    id: &str,
    pfad: &str,
    koerper: Result<Json<T>, JsonRejection>,
) -> Result<(T, RunId), Response> {
    let Json(formular) = match koerper {
        Ok(formular) => formular,
        Err(JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
            FailedToBufferBody::LengthLimitError(_),
        ))) => {
            audit_abgewiesen(
                zustand,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds limit",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::PAYLOAD_TOO_LARGE,
                MELDUNG_ANFRAGE_ZU_GROSS,
            ));
        }
        Err(_) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid JSON", pfad);
            return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: body"));
        }
    };
    let run_id = RunId::parse(id).map_err(|_| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "Invalid run ID", pfad);
        json_fehler(StatusCode::BAD_REQUEST, "Invalid input: id")
    })?;
    Ok((formular, run_id))
}

#[allow(clippy::result_large_err)]
async fn folge_vorgabe_aufloesen(
    zustand: &AppState,
    letzter_id: &str,
    letzte_ereignisse: Vec<Ereignis>,
    lauf_zustand: String,
    letzte_queue_vorgabe: Option<FolgeVorgabe>,
    pfad: &str,
) -> Result<FolgeVorgabe, Response> {
    if let Some(v) = letzte_queue_vorgabe {
        return Ok(v);
    }
    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    let fallback = zustand.warteschlange.vorgabe_lesen(letzter_id);
    let daten = zustand.daten.clone();
    let pfad_kopie = pfad.to_owned();
    let zustand_kopie = zustand.clone();
    let lid = letzter_id.to_owned();
    tokio::task::spawn_blocking(move || {
        vorgabe_aus_lauf_oder_fallback(
            &zustand_kopie,
            &daten,
            &lid,
            &letzte_ereignisse,
            &lauf_zustand,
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
    })
}

#[allow(clippy::result_large_err)]
pub(super) async fn folge(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
    koerper: Result<Json<FolgeFormular>, JsonRejection>,
) -> Response {
    let pfad = format!("/api/runs/{id}/follow-up");
    let (formular, run_id) = match json_und_run_id(&zustand, &id, &pfad, koerper) {
        Ok(paar) => paar,
        Err(antwort) => return antwort,
    };
    if let Err(antwort) = folge_formular_vorpruefen(&zustand, &pfad, &formular) {
        return antwort;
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
            "Run has not finished",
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

    let vorgabe = match folge_vorgabe_aufloesen(
        &zustand,
        &letzter_id,
        letzte_ereignisse,
        lauf_zustand,
        letzte_queue_vorgabe,
        &pfad,
    )
    .await
    {
        Ok(v) => v,
        Err(antwort) => return antwort,
    };

    folge_einreihen(
        &zustand, chain_id, letzter_id, lauf_aktiv, vorgabe, formular, &pfad,
    )
    .await
}

#[allow(clippy::result_large_err)]
fn fork_kontext_laden(
    arbeit: &AppState,
    run_id: &RunId,
    id_kopie: &str,
    pfad_kopie: &str,
    from_here: bool,
    home: Option<&Path>,
) -> Result<(FolgeVorgabe, Option<String>, Vec<String>), Response> {
    let Some(ledger) = ledger_lesen(&arbeit.daten).map_err(|detail| {
        audit_fehler(arbeit, "fork", &detail, Some(pfad_kopie));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
    })?
    else {
        return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
    };
    let lauf = ledger
        .zustand(run_id)
        .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Unknown run"))?;
    let ereignisse = ledger.ereignisse(run_id).map_err(|detail| {
        audit_fehler(arbeit, "fork", &detail.to_string(), Some(pfad_kopie));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
    })?;
    let eltern: Option<String> = if from_here {
        Some(id_kopie.to_owned())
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
                arbeit,
                StatusCode::CONFLICT,
                "Previous run has not finished",
                pfad_kopie,
            );
            return Err(folge_konflikt("run_active"));
        }
        vorfahren_ids(&ledger, &basis_id).map_err(|detail| {
            audit_fehler(arbeit, "fork", &detail, Some(pfad_kopie));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?
    } else {
        Vec::new()
    };
    let fallback = arbeit.warteschlange.vorgabe_lesen(id_kopie);
    let vorgabe = vorgabe_aus_lauf_oder_fallback(
        arbeit,
        &arbeit.daten,
        id_kopie,
        &ereignisse,
        &lauf.zustand,
        home,
        fallback,
        pfad_kopie,
    )?;
    Ok((vorgabe, eltern, vorfahren))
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
    let (formular, run_id) = match json_und_run_id(&zustand, &id, &pfad, koerper) {
        Ok(paar) => paar,
        Err(antwort) => return antwort,
    };
    let folge_form = formular.als_folge_formular();
    if let Err(antwort) = folge_formular_vorpruefen(&zustand, &pfad, &folge_form) {
        return antwort;
    }

    let home = std::env::var_os("HOME")
        .filter(|wert| !wert.is_empty())
        .map(PathBuf::from);
    let arbeit = zustand.clone();
    let pfad_kopie = pfad.clone();
    let id_kopie = id.clone();
    let from_here = formular.from_here;
    let (vorgabe, eltern, vorfahren) = match tokio::task::spawn_blocking(move || {
        fork_kontext_laden(
            &arbeit,
            &run_id,
            &id_kopie,
            &pfad_kopie,
            from_here,
            home.as_deref(),
        )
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
        formular.ref_conversations,
        formular.read_dirs,
        formular.auto_knowledge,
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
        formular.ref_conversations.clone(),
        formular.read_dirs.clone(),
        formular.auto_knowledge,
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
        format!("{eingabe}\n\nSupplement:\n{ergaenzung}")
    }
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn lauf_vor_folge_stoppen(
    zustand: &AppState,
    letzter_run_id: &RunId,
    letzter_id: &str,
    letzte_ereignisse: Vec<Ereignis>,
    lauf_zustand: &str,
    formular: &mut FolgeFormular,
    fallback_vorgabe: Option<FolgeVorgabe>,
    home: Option<&Path>,
    pfad: &str,
    ist_queue_eintrag: bool,
) -> Result<(), Response> {
    if !ist_queue_eintrag {
        formular.prompt = auftrag_ergaenzen(
            auftrag(&letzte_ereignisse).unwrap_or_default(),
            &formular.prompt,
        );
        if !auftrag_inhalt_gueltig(&formular.prompt, &formular.attachments) {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "Expanded prompt is too long",
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Prompt and supplement together may contain at most 20,000 characters.",
            ));
        }
    }
    // Eingabe, Modell, Zugriff und Anhaenge erst pruefen, bevor der laufende Job gestoppt wird.
    let daten = zustand.daten.clone();
    let pfad_kopie = pfad.to_owned();
    let zustand_kopie = zustand.clone();
    let lid = letzter_id.to_owned();
    let lz = lauf_zustand.to_owned();
    let home_kopie = home.map(Path::to_path_buf);
    let vorgabe = tokio::task::spawn_blocking(move || {
        vorgabe_aus_lauf_oder_fallback(
            &zustand_kopie,
            &daten,
            &lid,
            &letzte_ereignisse,
            &lz,
            home_kopie.as_deref(),
            fallback_vorgabe,
            &pfad_kopie,
        )
        .map_err(Box::new)
    })
    .await
    .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?
    .map_err(|antwort| *antwort)?;
    let (mut pruef_plan, _) =
        folge_plan_aus_vorgabe(zustand, &vorgabe, false, formular, pfad, true).await?;
    folge_anhaenge_notizen_werkzeuge(
        zustand,
        &mut pruef_plan,
        formular.attachments.clone(),
        formular.attachments_external_ok,
        formular.notes.clone(),
        formular.withheld_notes.clone(),
        formular.ref_conversations.clone(),
        formular.read_dirs.clone(),
        formular.auto_knowledge,
        pfad,
    )
    .await?;
    zustand.warteschlange.als_unterbrochen_merken(letzter_id);
    if let Err(antwort) = lauf_beenden_per_kill(zustand, letzter_run_id, letzter_id).await {
        zustand.warteschlange.unterbrochen_verbrauchen(letzter_id);
        return Err(antwort);
    }
    if !warte_auf_laufende_terminal(&zustand.daten, letzter_run_id, Duration::from_secs(5)).await {
        zustand.warteschlange.unterbrochen_verbrauchen(letzter_id);
        audit_abgewiesen(
            zustand,
            StatusCode::CONFLICT,
            "Run could not be stopped in time",
            pfad,
        );
        return Err(folge_konflikt("run_active"));
    }
    Ok(())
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
    if lauf_aktiv
        && let Err(antwort) = lauf_vor_folge_stoppen(
            zustand,
            &letzter_run_id,
            &letzter_id,
            letzte_ereignisse,
            &lauf_zustand,
            &mut formular,
            fallback_vorgabe.clone(),
            home.as_deref(),
            pfad,
            queue_eintrag.is_some(),
        )
        .await
    {
        return antwort;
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
fn folge_lese_ordner_validieren(
    zustand: &AppState,
    pfad: &str,
    read_dirs: &[LeseOrdnerEingabe],
    zugriff: &str,
) -> Result<Vec<crate::huelle::LeseOrdner>, Response> {
    if read_dirs.is_empty() {
        return Ok(Vec::new());
    }
    let Some(home) = std::env::var_os("HOME")
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
    else {
        return Err(json_fehler(
            StatusCode::INTERNAL_SERVER_ERROR,
            MELDUNG_SERVERFEHLER,
        ));
    };
    validiere_lese_ordner(zustand, pfad, read_dirs, zugriff, &home)
}

#[allow(clippy::result_large_err, clippy::too_many_arguments)]
pub(super) async fn folge_anhaenge_notizen_werkzeuge(
    zustand: &AppState,
    plan: &mut StartPlan,
    anhaenge_ids: Vec<String>,
    extern_ok: bool,
    notizen_ids: Vec<String>,
    zurueck_ids: Vec<String>,
    ref_conversations: Vec<String>,
    read_dirs: Vec<LeseOrdnerEingabe>,
    auto_knowledge: bool,
    pfad: &str,
) -> Result<(), Response> {
    let lese_ordner = folge_lese_ordner_validieren(zustand, pfad, &read_dirs, &plan.zugriff)?;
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
            audit_abgewiesen(zustand, status, "Attachments rejected", pfad);
            let meldung = if plan.backend == Backend::Agy && plan.zugriff == "none" && !vision_ok {
                "Image attachments with agy require at least read access (read, write, or exec)."
                    .to_owned()
            } else {
                meldung
            };
            return Err(anhaenge::fehlerantwort(status, meldung, plan.backend));
        }
    };
    let mut prompt_nach_anhang = vorbereitet.prompt;
    let mut gesamt_zeichen = vorbereitet.zeichen;
    let mut hat_refs = false;
    if !lese_ordner.is_empty() {
        let block = baue_leseordner_block(&lese_ordner);
        gesamt_zeichen = gesamt_zeichen.saturating_add(block.chars().count());
        prompt_nach_anhang.push_str(&block);
        hat_refs = true;
    }
    if !ref_conversations.is_empty() {
        let daten = zustand.daten.clone();
        let backend = plan.backend;
        let res = tokio::task::spawn_blocking(move || {
            btw::baue_referenz_kontext(&daten, &ref_conversations, backend)
        })
        .await;
        match res {
            Ok(Ok(Some(block))) => {
                gesamt_zeichen = gesamt_zeichen.saturating_add(block.chars().count());
                prompt_nach_anhang.push_str(&block);
                hat_refs = true;
            }
            Ok(Ok(None)) => {}
            Ok(Err((status, code, msg))) => {
                audit_abgewiesen(zustand, status, msg, pfad);
                return Err((status, Json(json!({"error": msg, "code": code}))).into_response());
            }
            Err(_) => {
                return Err(json_fehler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    MELDUNG_SERVERFEHLER,
                ));
            }
        }
    }
    let (prompt, hat_notizen) = notizen_fuer_auftrag(
        zustand,
        pfad,
        prompt_nach_anhang,
        notizen_ids,
        zurueck_ids,
        plan.backend,
        plan.klasse,
        gesamt_zeichen,
        auto_knowledge && !plan.werkzeuge.recherche && !ist_compact_auftrag(&plan.prompt),
    )
    .await?;
    plan.prompt_stdin =
        plan.prompt_stdin || !vorbereitet.kennungen.is_empty() || hat_notizen || hat_refs;
    plan.anhaenge = vorbereitet.kennungen;
    plan.bild_kennungen = vorbereitet.bilder.into_iter().map(|b| b.id).collect();
    plan.lese_ordner = lese_ordner;
    plan.prompt = prompt;
    // Die Auswahl des Vorlaufs wird erneut geprueft (Einstufung kann sich geaendert haben).
    if let Err(meldung) = plan.werkzeuge.pruefen(plan.backend, &plan.cwd).await {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "Tool selection rejected",
            pfad,
        );
        return Err(json_fehler(StatusCode::BAD_REQUEST, meldung));
    }
    Ok(())
}

struct RunStartKontext<'a> {
    daten: &'a Path,
    letzter_id: &'a str,
    lauf_zustand: &'a str,
    home: Option<&'a Path>,
    pfad: &'a str,
}

#[allow(clippy::result_large_err)]
fn vorgabe_aus_run_started(
    zustand: &AppState,
    ctx: &RunStartKontext<'_>,
    ereignisse: &[Ereignis],
    start_ereignisse: &[Ereignis],
    gestartet: &kalnor_protocol::ereignis::LaufGestartet,
) -> Result<FolgeVorgabe, Response> {
    let backend = match Backend::parsen(Some(externer_backend_name(&gestartet.backend))) {
        Ok(backend) => backend,
        Err(_) => {
            audit_abgewiesen(
                zustand,
                StatusCode::CONFLICT,
                "Unknown run backend",
                ctx.pfad,
            );
            return Err(folge_konflikt("not_resumable"));
        }
    };
    let Some(cwd) = gestartet.cwd.bekannt() else {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, "Run has no cwd", ctx.pfad);
        return Err(folge_konflikt("not_resumable"));
    };
    let home = ctx.home.ok_or_else(|| {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, "HOME is not set", ctx.pfad);
        folge_konflikt("not_resumable")
    })?;
    let cwd = pruefe_cwd(cwd, home, ctx.daten).map_err(|grund| {
        audit_abgewiesen(zustand, StatusCode::CONFLICT, &grund, ctx.pfad);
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
    let hat_sitzung = if ist_terminal_zustand(ctx.lauf_zustand) {
        lauf_fortsetzbar(ctx.daten, start_ereignisse, ctx.lauf_zustand)
    } else {
        true
    };
    let hat_worktree = RunId::parse(ctx.letzter_id)
        .ok()
        .and_then(|rid| {
            ledger_lesen(ctx.daten)
                .ok()
                .flatten()
                .and_then(|l| crate::befehle::worktree_fuer_run_in_ledger(ctx.daten, &l, &rid))
        })
        .is_some();
    let sitzung_beschaedigt = ereignisse
        .iter()
        .rev()
        .find_map(|e| match &e.payload {
            Payload::RunFinished(b) => Some(b),
            _ => None,
        })
        .is_some_and(|b| {
            let ohne_antwort = !ereignisse
                .iter()
                .any(|ev| matches!(ev.payload, Payload::AssistantText(_)));
            (b.status == kalnor_protocol::ereignis::LaufEndStatus::Error
                && (b
                    .failure
                    .as_ref()
                    .is_some_and(|f| f.class == kalnor_protocol::FehlerKlasse::ContextLength)
                    || (ohne_antwort && b.exit_code.is_some_and(|code| code != 0))))
                || (b.status == kalnor_protocol::ereignis::LaufEndStatus::Orphaned && ohne_antwort)
        });
    Ok(FolgeVorgabe {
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
        letzter_lauf_id: ctx.letzter_id.to_owned(),
        worktree: hat_worktree,
        local_only: false,
        egress_proxy: false,
    })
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
        let ctx = RunStartKontext {
            daten,
            letzter_id,
            lauf_zustand,
            home,
            pfad,
        };
        return vorgabe_aus_run_started(zustand, &ctx, ereignisse, &start_ereignisse, gestartet);
    }
    if let Some(fb) = fallback {
        return Ok(fb);
    }
    audit_abgewiesen(
        zustand,
        StatusCode::CONFLICT,
        "Run has no run_started event",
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
            return Err(json_fehler(StatusCode::NOT_FOUND, "Unknown run"));
        };
        // Der Aufrufer hat das Blatt schon unter der Kettensperre festgelegt.
        // Ein zwischenzeitlicher Fork darf dieses Ziel nicht verschieben.
        let letzter = run_id;
        let letzter_id = letzter.as_str().to_owned();
        let lauf = ledger
            .zustand(&letzter)
            .map_err(|_| json_fehler(StatusCode::NOT_FOUND, "Unknown run"))?;
        if !ist_terminal_zustand(&lauf.zustand) {
            audit_abgewiesen(
                &arbeit,
                StatusCode::CONFLICT,
                "Run has not finished",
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
async fn folge_modell_aufloesen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_backend: Backend,
    backend_wechsel: bool,
    pfad: &str,
) -> Result<(Option<String>, Option<Vec<modelle::Modell>>), Response> {
    if let Some(modell) = &formular.modell
        && (modell.is_empty() || modell.starts_with('-') || modell.chars().count() > 128)
    {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid model", pfad);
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
                        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid model", pfad);
                        return Err(json_fehler(StatusCode::BAD_REQUEST, "Invalid input: model"));
                    }
                }
            } else {
                modell.to_owned()
            };
            let verfuegbare_modelle =
                modelle::modelle_fuer_start(ziel_backend, &zustand.preise, Some(&normalisiert))
                    .await;
            if !verfuegbare_modelle
                .iter()
                .any(|eintrag| eintrag.enthaelt(&normalisiert))
            {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "model is not in the backend list",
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
                        "local model could not be resolved",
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
    Ok((ziel_modell, agy_modelle_cache))
}

#[allow(clippy::result_large_err)]
async fn folge_lokal_reasoning_aufloesen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_modell: Option<&str>,
    backend_wechsel: bool,
    pfad: &str,
) -> Result<Option<String>, Response> {
    let zusammen = match crate::effort::zusammenfuehren(
        formular.effort.as_deref(),
        formular.reasoning.as_deref(),
    ) {
        Ok(wert) => wert,
        Err(_) => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid effort", pfad);
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: effort",
            ));
        }
    };
    if let Some(stufe) = zusammen {
        if crate::effort::pruefen_modell(Backend::Lokal, ziel_modell, &stufe).is_err() {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid effort", pfad);
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: effort",
            ));
        }
        let pruef_modell = ziel_modell.map(str::to_owned);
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
                &format!("invalid {feld}"),
                pfad,
            );
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                format!("Invalid input: {feld}"),
            ));
        }
        Ok(Some(stufe))
    } else if formular.reasoning.as_deref() == Some("off") {
        let pruef_modell = ziel_modell.map(str::to_owned);
        let lokal_ok = tokio::task::spawn_blocking(move || {
            let ziel = lokal::aufloesen(pruef_modell.as_deref())?;
            lokal::reasoning_pruefen(&ziel.server, "off")
        })
        .await
        .is_ok_and(|res| res.is_ok());
        if !lokal_ok {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid reasoning", pfad);
            return Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: reasoning",
            ));
        }
        Ok(Some("off".to_owned()))
    } else if !backend_wechsel {
        let geerbt = match vorgabe.reasoning.clone() {
            Some(stufe) => {
                let pruef_modell = ziel_modell.map(str::to_owned);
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
        Ok(geerbt)
    } else {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn folge_effort_aufloesen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_backend: Backend,
    backend_wechsel: bool,
    ziel_modell: Option<String>,
    mut agy_modelle_cache: Option<Vec<modelle::Modell>>,
    pfad: &str,
) -> Result<(Option<String>, Option<String>, Option<String>), Response> {
    let (effort, reasoning) = if ziel_backend == Backend::Lokal {
        let r = folge_lokal_reasoning_aufloesen(
            zustand,
            vorgabe,
            formular,
            ziel_modell.as_deref(),
            backend_wechsel,
            pfad,
        )
        .await?;
        (None, r)
    } else {
        if formular.reasoning.is_some() {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid reasoning", pfad);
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
                audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid effort", pfad);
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
    Ok((ziel_modell, effort, reasoning))
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn folge_kontext_prompt_bauen(
    zustand: &AppState,
    letzter_id: &str,
    ziel_backend: Backend,
    ziel_modell: Option<&str>,
    prompt_text: &str,
    compact: bool,
    pfad: &str,
) -> Result<String, Response> {
    let daten = zustand.daten.clone();
    let letzter_id = letzter_id.to_owned();
    let modell_fuer_kontext = ziel_modell.map(str::to_owned);
    let kontext = tokio::task::spawn_blocking(move || {
        let run_id = RunId::parse(&letzter_id).map_err(|e| e.to_string())?;
        let ledger = ledger_lesen(&daten)?.ok_or_else(|| "Ledger missing".to_owned())?;
        let kette = vorfahren_ids(&ledger, &run_id)?;
        baue_gespraechskontext(
            &ledger,
            &kette,
            ziel_backend,
            modell_fuer_kontext.as_deref(),
        )
    })
    .await
    .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?
    .map_err(|detail| {
        audit_fehler(zustand, "folge", &detail, Some(pfad));
        json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
    })?;
    Ok(if compact {
        format!("{kontext}{COMPACT_PROMPT_ANWEISUNG}\n\n{KONTEXT_ANFRAGE_MARKE}\n{prompt_text}")
    } else {
        format!("{kontext}\n\n{KONTEXT_ANFRAGE_MARKE}\n{prompt_text}")
    })
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn folge_modus_aufloesen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_backend: Backend,
    backend_wechsel: bool,
    ziel_modell: Option<&str>,
    mit_kontext: bool,
    fallback_bruecke: bool,
    modus: FolgeModus,
    pfad: &str,
) -> Result<(Option<String>, Option<String>, String, bool), Response> {
    match modus {
        FolgeModus::Fork { eltern, vorfahren } => {
            // Verzweigung: nie die Sitzung des bestehenden Zweigs mutieren.
            let (prompt, stdin) = if mit_kontext && eltern.is_some() && !vorfahren.is_empty() {
                let daten = zustand.daten.clone();
                let modell_fuer_kontext = ziel_modell.map(str::to_owned);
                let kontext = tokio::task::spawn_blocking(move || {
                    let ledger =
                        ledger_lesen(&daten)?.ok_or_else(|| "Ledger missing".to_owned())?;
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
            Ok((None, eltern, prompt, stdin))
        }
        FolgeModus::Folge => {
            let selber_cli_pfad =
                !ziel_backend.ist_provider() && ziel_backend != Backend::Lokal && !backend_wechsel;
            let selber_provider_modell = (ziel_backend.ist_provider()
                || ziel_backend == Backend::Lokal)
                && !backend_wechsel
                && ziel_modell == vorgabe.modell.as_deref();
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
                    audit_abgewiesen(zustand, StatusCode::CONFLICT, "Run cannot be resumed", pfad);
                    return Err(folge_konflikt("not_resumable"));
                }
                let session = if mit_kontext {
                    let Some(session) = vorgabe.session_id.as_deref().filter(|s| !s.is_empty())
                    else {
                        audit_abgewiesen(zustand, StatusCode::CONFLICT, "Run has no session", pfad);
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
                    folge_kontext_prompt_bauen(
                        zustand,
                        &vorgabe.letzter_lauf_id,
                        ziel_backend,
                        ziel_modell,
                        &formular.prompt,
                        formular.compact,
                        pfad,
                    )
                    .await?
                } else {
                    formular.prompt.clone()
                };
                (None, prompt, true)
            };
            Ok((
                resume,
                Some(vorgabe.letzter_lauf_id.clone()),
                prompt,
                prompt_stdin,
            ))
        }
    }
}

#[allow(clippy::result_large_err)]
fn folge_werkzeuge_pruefen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_backend: Backend,
    zugriff: &str,
    pfad: &str,
) -> Result<werkzeuge::WerkzeugWahl, Response> {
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
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "mcp_write with read",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "The previous run used writing MCP tools; they require write or exec access (read is a write ceiling)",
        ));
    }
    Ok(werkzeuge)
}

fn kette_hat_private_notizen(ledger: &SqliteLedger, run_id: &RunId) -> Result<bool, &'static str> {
    let ids = kette_ids(ledger, run_id).map_err(|_| "Chain not readable")?;
    for id in ids {
        let Ok(rid) = RunId::parse(&id) else {
            continue;
        };
        let ereignisse = ledger
            .ereignisse(&rid)
            .map_err(|_| "Chain events not readable")?;
        for ev in ereignisse {
            if let Payload::TaskSubmitted(task) = ev.payload {
                let vn = wissen::notiz_anhaenge::verlaufsnotizen(&task.prompt);
                if vn.intern
                    || vn
                        .notizen
                        .iter()
                        .any(|n| n.visibility == "privat" || n.visibility == "private")
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

#[allow(clippy::result_large_err)]
async fn folge_local_only_pruefen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    ziel_backend: Backend,
    pfad: &str,
) -> Result<bool, Response> {
    // Serverseitiges „Strikt lokal“-Schloss pruefen (live aus gespraeche.v1.json + Vorgabe
    // + private Wissensnotizen im bisherigen Gespraech, fail-closed bei unlesbarer Datei).
    let daten_lock = zustand.daten.clone();
    let lauf_id_lock = vorgabe.letzter_lauf_id.clone();
    let vorgabe_lock = vorgabe.local_only;
    let check_private = vorgabe.backend == Backend::Lokal && ziel_backend != Backend::Lokal;
    let (gespraech_local_only, hat_private_notizen) =
        tokio::task::spawn_blocking(move || -> Result<(bool, bool), &'static str> {
            let Ok(run_id) = RunId::parse(&lauf_id_lock) else {
                return Ok((vorgabe_lock, false));
            };
            let Some(ledger) = ledger_lesen(&daten_lock).map_err(|_| "Ledger not readable")? else {
                return Ok((vorgabe_lock, false));
            };
            let locked = if vorgabe_lock {
                true
            } else {
                verwaltung::ist_local_only(&ledger, &daten_lock, &run_id)?
            };
            let privat = if check_private {
                kette_hat_private_notizen(&ledger, &run_id)?
            } else {
                false
            };
            Ok((locked, privat))
        })
        .await
        .map_err(|_| json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER))?
        .map_err(|grund| {
            audit_fehler(zustand, "local_only_check", grund, Some(pfad));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        })?;
    if (gespraech_local_only || hat_private_notizen) && ziel_backend != Backend::Lokal {
        let grund = if hat_private_notizen && !gespraech_local_only {
            "private notes attached: online escalation rejected"
        } else {
            "local_only locked: online backend rejected"
        };
        audit_abgewiesen(zustand, StatusCode::CONFLICT, grund, pfad);
        let meldung = if hat_private_notizen && !gespraech_local_only {
            "This conversation contains private knowledge notes. Escalation to an online backend is blocked."
        } else {
            "This conversation is locked to Local only. Switching to an online backend is not allowed."
        };
        return Err(folge_konflikt_mit_text("local_only_locked", meldung));
    }
    Ok(gespraech_local_only)
}

struct FolgeZusatzoptionen {
    agent: Option<String>,
    service_tier: Option<String>,
    fallback_model: Option<String>,
    max_budget_usd: Option<String>,
}

#[allow(clippy::result_large_err)]
fn folge_zusatzoptionen_pruefen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    ziel_backend: Backend,
    backend_wechsel: bool,
    pfad: &str,
) -> Result<FolgeZusatzoptionen, Response> {
    let agent = pruefe_agent_eingabe(ziel_backend, formular.agent.as_deref()).map_err(|m| {
        audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "invalid agent", pfad);
        json_fehler(StatusCode::BAD_REQUEST, m)
    })?;
    let service_tier = match formular.service_tier.as_deref() {
        Some(roh) => pruefe_service_tier_eingabe(ziel_backend, Some(roh)).map_err(|m| {
            audit_abgewiesen(
                zustand,
                StatusCode::BAD_REQUEST,
                "invalid service_tier",
                pfad,
            );
            json_fehler(StatusCode::BAD_REQUEST, m)
        })?,
        None if !backend_wechsel => vorgabe
            .service_tier
            .clone()
            .filter(|tier| service_tier_erlaubt(ziel_backend, tier)),
        None => None,
    };
    let fallback_model =
        pruefe_fallback_model_eingabe(ziel_backend, formular.fallback_model.as_deref()).map_err(
            |m| {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "invalid fallback_model",
                    pfad,
                );
                json_fehler(StatusCode::BAD_REQUEST, m)
            },
        )?;
    let max_budget_usd =
        pruefe_max_budget_eingabe(ziel_backend, formular.max_budget_usd.as_deref()).map_err(
            |m| {
                audit_abgewiesen(
                    zustand,
                    StatusCode::BAD_REQUEST,
                    "invalid max_budget_usd",
                    pfad,
                );
                json_fehler(StatusCode::BAD_REQUEST, m)
            },
        )?;
    Ok(FolgeZusatzoptionen {
        agent,
        service_tier,
        fallback_model,
        max_budget_usd,
    })
}

#[allow(clippy::result_large_err)]
fn folge_zugriff_pruefen<'a>(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &'a FolgeFormular,
    ziel_backend: Backend,
    pfad: &str,
) -> Result<&'a str, Response> {
    // Gespraeche ohne Projekt haben Standard `none`, erlauben aber explizite Wahl (`read`/`write`/`exec`).
    let zugriff =
        formular
            .zugriff
            .as_deref()
            .unwrap_or(if vorgabe.allgemein { "none" } else { "read" });
    if !modelle::zugriff_erlaubt(ziel_backend, zugriff) {
        audit_abgewiesen(
            zustand,
            StatusCode::BAD_REQUEST,
            "unknown access level for backend",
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
            "timeout_s outside 1..86400",
            pfad,
        );
        return Err(json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: timeout_s",
        ));
    }
    Ok(zugriff)
}

#[allow(clippy::result_large_err)]
fn folge_ziel_backend_aufloesen(
    zustand: &AppState,
    vorgabe: &FolgeVorgabe,
    formular: &FolgeFormular,
    pfad: &str,
) -> Result<Backend, Response> {
    match formular.backend.as_deref() {
        Some("") => {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "backend leer", pfad);
            Err(json_fehler(
                StatusCode::BAD_REQUEST,
                "Invalid input: backend",
            ))
        }
        Some(wert) => Backend::parsen(Some(wert)).map_err(|_| {
            audit_abgewiesen(zustand, StatusCode::BAD_REQUEST, "unknown backend", pfad);
            json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend")
        }),
        None => Ok(vorgabe.backend),
    }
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
    let ziel_backend = folge_ziel_backend_aufloesen(zustand, vorgabe, formular, pfad)?;
    let backend_wechsel = ziel_backend != vorgabe.backend;
    let gespraech_local_only =
        folge_local_only_pruefen(zustand, vorgabe, ziel_backend, pfad).await?;
    let (ziel_modell, agy_modelle_cache) = folge_modell_aufloesen(
        zustand,
        vorgabe,
        formular,
        ziel_backend,
        backend_wechsel,
        pfad,
    )
    .await?;
    let zugriff = folge_zugriff_pruefen(zustand, vorgabe, formular, ziel_backend, pfad)?;
    let (ziel_modell, effort, reasoning) = folge_effort_aufloesen(
        zustand,
        vorgabe,
        formular,
        ziel_backend,
        backend_wechsel,
        ziel_modell,
        agy_modelle_cache,
        pfad,
    )
    .await?;
    let opt = folge_zusatzoptionen_pruefen(
        zustand,
        vorgabe,
        formular,
        ziel_backend,
        backend_wechsel,
        pfad,
    )?;
    let egress_proxy = pruefe_egress_proxy(
        zustand,
        pfad,
        ziel_backend,
        formular.egress_proxy,
        !backend_wechsel && vorgabe.egress_proxy,
    )?;
    let werkzeuge =
        folge_werkzeuge_pruefen(zustand, vorgabe, formular, ziel_backend, zugriff, pfad)?;
    let unterhaltung_fortsetzen = matches!(&modus, FolgeModus::Folge);
    let (resume, folgt_auf, prompt, prompt_stdin) = folge_modus_aufloesen(
        zustand,
        vorgabe,
        formular,
        ziel_backend,
        backend_wechsel,
        ziel_modell.as_deref(),
        mit_kontext,
        fallback_bruecke,
        modus,
        pfad,
    )
    .await?;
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
        agent: opt.agent,
        service_tier: opt.service_tier,
        fallback_model: opt.fallback_model,
        max_budget_usd: opt.max_budget_usd,
        werkzeuge,
        prompt_stdin,
        anhaenge: Vec::new(),
        bild_kennungen: Vec::new(),
        worktree: formular.worktree.unwrap_or(vorgabe.worktree) && !vorgabe.allgemein,
        worktree_branch: None,
        local_only: neue_wurzel_local_only,
        lese_ordner: Vec::new(),
        egress_proxy,
    };
    let mut naechste = FolgeVorgabe::aus_plan(&vorgabe.letzter_lauf_id, &plan);
    naechste.local_only = gespraech_local_only;
    Ok((plan, naechste))
}
