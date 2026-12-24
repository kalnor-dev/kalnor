//! Globale Volltextsuche der Arbeitsflaeche: `GET /api/search`.
//!
//! Geschuetzt durch die bestehende `schutz`-Middleware (Host-Header, Sitzungs-Cookie,
//! Sicherheitsheader). Liest das Ledger ausschliesslich lesend (`ledger_lesen`) und
//! liefert nur geheimnisgefiltertes JSON.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use kalnor_ledger::{MAX_SUCH_LAENGE, MAX_SUCH_LIMIT, STANDARD_SUCH_LIMIT, SuchAnfrage};

use super::{
    AppState, MELDUNG_SERVERFEHLER, audit_abgewiesen, audit_fehler, json_fehler, ledger_lesen,
};

const PFAD: &str = "/api/search";
const MAX_BACKEND_LAENGE: usize = 64;
const MAX_PROJEKT_LAENGE: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SuchAbfrage {
    q: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

/// `GET /api/search?q=...&limit=...&backend=...&project=...`
pub(super) async fn suchen(
    State(zustand): State<AppState>,
    abfrage: Result<Query<SuchAbfrage>, QueryRejection>,
) -> Response {
    let Ok(Query(abfrage)) = abfrage else {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Invalid search query",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: search query");
    };

    let q = abfrage.q.trim().to_owned();
    if q.is_empty() {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Search query is empty",
            PFAD,
        );
        return json_fehler(StatusCode::BAD_REQUEST, "Search query must not be empty");
    }
    if q.chars().count() > MAX_SUCH_LAENGE {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Search query too long",
            PFAD,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            format!("Search query too long (at most {MAX_SUCH_LAENGE} characters)"),
        );
    }
    if q.chars().any(char::is_control) {
        audit_abgewiesen(
            &zustand,
            StatusCode::BAD_REQUEST,
            "Steuerzeichen in Suchanfrage",
            PFAD,
        );
        return json_fehler(
            StatusCode::BAD_REQUEST,
            "Invalid input: control character in q",
        );
    }

    let limit = abfrage.limit.unwrap_or(STANDARD_SUCH_LIMIT);
    if limit == 0 || limit > MAX_SUCH_LIMIT {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid limit", PFAD);
        return json_fehler(
            StatusCode::BAD_REQUEST,
            format!("Invalid input: limit must be between 1 and {MAX_SUCH_LIMIT}"),
        );
    }

    let backend = match abfrage.backend.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(wert) => {
            if wert.chars().count() > MAX_BACKEND_LAENGE || wert.chars().any(char::is_control) {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid backend", PFAD);
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: backend");
            }
            Some(wert.to_owned())
        }
    };

    let projekt = match abfrage.project.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(wert) => {
            if wert.chars().count() > MAX_PROJEKT_LAENGE || wert.chars().any(char::is_control) {
                audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid project", PFAD);
                return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: project");
            }
            Some(wert.to_owned())
        }
    };

    let anfrage = SuchAnfrage {
        query: q,
        limit,
        backend,
        projekt,
    };
    let daten = zustand.daten.clone();
    match tokio::task::spawn_blocking(move || suchen_json(&daten, &anfrage))
        .await
        .unwrap_or_else(|fehler| Err(fehler.to_string()))
    {
        Ok(wert) => Json(wert).into_response(),
        Err(detail) => {
            audit_fehler(&zustand, "suche", &detail, Some(PFAD));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

fn suchen_json(daten: &std::path::Path, anfrage: &SuchAnfrage) -> Result<Value, String> {
    let Some(ledger) = ledger_lesen(daten)? else {
        return Ok(json!({
            "query": anfrage.query,
            "count": 0,
            "results": [],
        }));
    };
    let treffer = ledger.suche(anfrage).map_err(|fehler| fehler.to_string())?;
    let roh = json!({
        "query": anfrage.query,
        "count": treffer.len(),
        "results": treffer,
    });
    Ok(kalnor_security::filtern_wert(&roh))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::web::{
        AbweisungsDrossel, AenderungenCache, KettenWarteschlange, LaufCache, LaufendeKinder,
        Sitzungen, shell, vorschau,
    };
    use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
    use kalnor_protocol::ereignis::{AssistentText, AuftragEingereicht, LaufGestartet};
    use kalnor_protocol::{NeuesEreignis, Payload, RunId, Wert};

    fn laufzeit() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn test_zustand(daten: &Path) -> AppState {
        AppState {
            token_pfad: daten.join("web/token"),
            anmeldungs_sperre: Arc::new(Mutex::new(())),
            login_throttle: Arc::new(Mutex::new(crate::web::auth::LoginThrottle::default())),
            audit_sperre: Arc::new(Mutex::new(())),
            sitzungen: Sitzungen::neu(daten.join("web/sessions.json"), 9000),
            kinder: LaufendeKinder::neu(),
            abweisungs_drossel: AbweisungsDrossel::default(),
            port: 9000,
            bind_ip: "127.0.0.1".to_owned(),
            allowed_hosts: Vec::new(),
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

    fn test_lauf(
        ledger: &SqliteLedger,
        run_id: &RunId,
        backend: &str,
        model: &str,
        cwd: &Path,
        prompt: &str,
        answer: &str,
    ) {
        ledger.anlegen(run_id).expect("anlegen");
        ledger
            .anhaengen(
                run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-20T10:00:00.000Z".to_owned(),
                    actor_id: "user".to_owned(),
                    payload: Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: prompt.to_owned(),
                        parent_run_id: None,
                        access: None,
                    }),
                },
            )
            .expect("task_submitted");
        ledger
            .anhaengen(
                run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-20T10:00:01.000Z".to_owned(),
                    actor_id: "runner".to_owned(),
                    payload: Payload::RunStarted(LaufGestartet {
                        backend: backend.to_owned(),
                        session_id: Wert::Unbekannt,
                        model: Wert::Bekannt(model.to_owned()),
                        cwd: Wert::Bekannt(cwd.display().to_string()),
                        server: None,
                        server_kind: None,
                        reasoning: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        workcopy_id: None,
                        effort: None,
                    }),
                },
            )
            .expect("run_started");
        ledger
            .anhaengen(
                run_id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: "2026-11-20T10:00:02.000Z".to_owned(),
                    actor_id: "assistant".to_owned(),
                    payload: Payload::AssistantText(AssistentText {
                        text: answer.to_owned(),
                        partial: None,
                    }),
                },
            )
            .expect("assistant_text");
    }

    async fn body_json(antwort: Response) -> (StatusCode, Value) {
        let status = antwort.status();
        let bytes = axum::body::to_bytes(antwort.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let wert: Value = serde_json::from_slice(&bytes).unwrap();
        (status, wert)
    }

    #[test]
    fn lehnt_leere_ueberlange_und_ungueltige_parameter_mit_400_ab() {
        let dir = tempfile::tempdir().unwrap();
        let daten = dir.path().join("daten");
        std::fs::create_dir_all(&daten).unwrap();
        let zustand = test_zustand(&daten);
        let rt = laufzeit();

        // Leer / nur Leerzeichen
        let (status, _) = rt.block_on(body_json(rt.block_on(suchen(
            State(zustand.clone()),
            Ok(Query(SuchAbfrage {
                q: "   ".to_owned(),
                limit: None,
                backend: None,
                project: None,
            })),
        ))));
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Ueberlang (513 Zeichen > MAX_SUCH_LAENGE 512)
        let (status, _) = rt.block_on(body_json(rt.block_on(suchen(
            State(zustand.clone()),
            Ok(Query(SuchAbfrage {
                q: "a".repeat(MAX_SUCH_LAENGE + 1),
                limit: None,
                backend: None,
                project: None,
            })),
        ))));
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Steuerzeichen / NUL
        let (status, _) = rt.block_on(body_json(rt.block_on(suchen(
            State(zustand.clone()),
            Ok(Query(SuchAbfrage {
                q: "test\0inject".to_owned(),
                limit: None,
                backend: None,
                project: None,
            })),
        ))));
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Limit 0 oder ueber MAX_SUCH_LIMIT
        for bad_limit in [0, MAX_SUCH_LIMIT + 1] {
            let (status, _) = rt.block_on(body_json(rt.block_on(suchen(
                State(zustand.clone()),
                Ok(Query(SuchAbfrage {
                    q: "ok".to_owned(),
                    limit: Some(bad_limit),
                    backend: None,
                    project: None,
                })),
            ))));
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }

    #[test]
    fn findet_treffer_filtert_backend_und_entschaerft_injection() {
        let dir = tempfile::tempdir().unwrap();
        let daten = dir.path().join("daten");
        let cwd = dir.path().join("projekt-alpha");
        std::fs::create_dir_all(&daten).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        let ledger = SqliteLedger::oeffnen(daten.join("ledger.sqlite")).unwrap();
        let rid_claude = RunId::neu().unwrap();
        let rid_codex = RunId::neu().unwrap();
        test_lauf(
            &ledger,
            &rid_claude,
            "claude",
            "claude-haiku-5-5",
            &cwd,
            "Übersicht der Sicherheitsprüfung erstellen",
            "Antwort mit Geheimnis sk-ant-api03-1234567890abcdef1234567890",
        );
        test_lauf(
            &ledger,
            &rid_codex,
            "codex",
            "gpt-5",
            &cwd,
            "Übersicht für Codex",
            "Codex Ergebnis",
        );
        drop(ledger);

        let zustand = test_zustand(&daten);
        let rt = laufzeit();

        // Unicode-Treffer + Backend-Filter
        let (status, wert) = rt.block_on(body_json(rt.block_on(suchen(
            State(zustand.clone()),
            Ok(Query(SuchAbfrage {
                q: "Übersicht".to_owned(),
                limit: Some(10),
                backend: Some("claude".to_owned()),
                project: None,
            })),
        ))));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(wert["count"], 1);
        assert_eq!(wert["results"][0]["run_id"], rid_claude.as_str());
        assert!(!wert.to_string().contains("sk-ant-api03-1234567890"));

        // FTS5-Metazeichen / SQL-Injection fuehrt nie zu 500
        let (status, wert) = rt.block_on(body_json(rt.block_on(suchen(
            State(zustand),
            Ok(Query(SuchAbfrage {
                q: "foo\" OR 1=1 --".to_owned(),
                limit: None,
                backend: None,
                project: None,
            })),
        ))));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(wert["count"], 0);
    }
}
