//! Unified Multi-Run-Inbox (`GET /api/inbox`): sammelt ueber alle aktiven und kuerzlichen
//! Laeufe sowie Auftragsketten strukturierte Handlungsbedarfe fuer die Arbeitsflaeche.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use kalnor_protocol::{Ereignis, Payload};

use super::verwaltung::{self, Meta, Projekte};
use super::{
    AppState, KettenIndex, MELDUNG_SERVERFEHLER, aenderungen, allgemein, audit_fehler, fehler_json,
    json_fehler, lauf_cache_aktualisieren, ledger_lesen,
};

/// Zeitfenster fuer kuerzlich fehlgeschlagene Laeufe (24 Stunden).
const FEHLER_FENSTER_STUNDEN: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InboxArt {
    WaitingInput,
    WaitingPlanApproval,
    PendingApply,
    Failed,
}

impl InboxArt {
    fn dringlichkeit(self) -> u8 {
        match self {
            Self::WaitingInput => 0,
            Self::WaitingPlanApproval => 1,
            Self::PendingApply => 2,
            Self::Failed => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct InboxEintrag {
    pub(super) kind: InboxArt,
    pub(super) run_id: String,
    pub(super) title: String,
    pub(super) project: Option<String>,
    pub(super) updated_at: String,
    pub(super) detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct InboxAntwort {
    pub(super) count: usize,
    pub(super) items: Vec<InboxEintrag>,
}

/// `GET /api/inbox` (auth-geschuetzt ueber `schutz`).
pub(super) async fn lesen(State(zustand): State<AppState>) -> Response {
    let arbeit = zustand.clone();
    let jetzt = OffsetDateTime::now_utc();
    match tokio::task::spawn_blocking(move || sammeln(&arbeit, jetzt))
        .await
        .unwrap_or_else(|fehler| Err(fehler.to_string()))
    {
        Ok(antwort) => Json(antwort).into_response(),
        Err(detail) => {
            audit_fehler(&zustand, "inbox", &detail, Some("/api/inbox"));
            json_fehler(StatusCode::INTERNAL_SERVER_ERROR, MELDUNG_SERVERFEHLER)
        }
    }
}

fn zeit_lesen(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

pub(super) fn offene_freigabe_detail(ereignisse: &[Ereignis]) -> String {
    let entschieden: HashSet<&str> = ereignisse
        .iter()
        .filter_map(|e| match &e.payload {
            Payload::ApprovalDecided(d) => Some(d.approval_id.as_str()),
            _ => None,
        })
        .collect();
    if let Some(anfrage) = ereignisse.iter().rev().find_map(|e| match &e.payload {
        Payload::ApprovalRequested(a) if !entschieden.contains(a.approval_id.as_str()) => Some(a),
        _ => None,
    }) {
        return kalnor_security::filtern(&format!(
            "Approval required: {}/{}",
            anfrage.server, anfrage.tool
        ));
    }
    "Waiting for approval or input".to_owned()
}

pub(super) fn fehler_detail(ereignisse: &[Ereignis]) -> String {
    let wert = fehler_json(ereignisse);
    if let Some(meldung) = wert
        .get("message")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return kalnor_security::filtern(meldung);
    }
    if let Some(code) = wert
        .get("code")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return kalnor_security::filtern(&format!("Run failed ({code})"));
    }
    "Run failed".to_owned()
}

fn projekt_name(meta: Option<&Meta>, cwd: Option<&str>, projekte: &Projekte) -> Option<String> {
    if let Some(manuell) = meta.and_then(|m| m.project.as_deref()) {
        if manuell == "none" {
            return None;
        }
        if let Some(p) = projekte.projects.iter().find(|p| p.id == manuell) {
            return Some(kalnor_security::filtern(&p.name));
        }
    }
    let cwd = cwd?;
    let pfad = Path::new(cwd);
    if allgemein::ist_allgemein(pfad) {
        return None;
    }
    if let Some(p) = verwaltung::projekt_nach_ordner_in(&projekte.projects, pfad) {
        return Some(kalnor_security::filtern(&p.name));
    }
    pfad.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(kalnor_security::filtern)
}

fn lauf_titel_aus_cache(meta: Option<&Meta>, cache_titel: Option<&str>, run_id: &str) -> String {
    if let Some(titel) = meta
        .and_then(|m| m.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return kalnor_security::filtern(titel);
    }
    if let Some(titel) = cache_titel {
        return kalnor_security::filtern(titel);
    }
    run_id.to_owned()
}

fn ist_quittiert(meta: Option<&Meta>, updated_at: &str) -> bool {
    let Some(m) = meta else {
        return false;
    };
    if m.unread {
        return false;
    }
    let (Some(gelesen), Some(ereignis_zeit)) = (
        m.read_at.as_deref().and_then(zeit_lesen),
        zeit_lesen(updated_at),
    ) else {
        return false;
    };
    gelesen >= ereignis_zeit
}

struct InboxKopf {
    run_id: String,
    wurzel: String,
    title: String,
    project: Option<String>,
    updated_at: String,
}

fn pending_eintrag_aktualisieren(
    pending_nach_schluessel: &mut HashMap<String, InboxEintrag>,
    zustand: &AppState,
    index: &KettenIndex,
    eintrag: &super::LaufCacheEintrag,
    kopf: &InboxKopf,
) {
    let kette = index.kette_ids(&kopf.run_id);
    let offen = index
        .arbeitskopie_session(zustand, &kette)
        .map_or(0, |(session, basis)| {
            aenderungen::offene_aenderungen_fuer_session(zustand, &session, &basis, false)
        });
    if offen == 0 {
        return;
    }
    let schluessel = eintrag
        .arbeitskopie_schluessel
        .as_deref()
        .map(|s| format!("wc:{s}"))
        .unwrap_or_else(|| format!("conv:{}", kopf.wurzel));
    let detail = if offen == 1 {
        "1 pending change in the working copy".to_owned()
    } else {
        format!("{offen} pending changes in the working copy")
    };
    let kandidat = InboxEintrag {
        kind: InboxArt::PendingApply,
        run_id: kopf.run_id.clone(),
        title: kopf.title.clone(),
        project: kopf.project.clone(),
        updated_at: kopf.updated_at.clone(),
        detail,
    };
    let ersetzen = match pending_nach_schluessel.get(&schluessel) {
        None => true,
        Some(alt) => vergleiche_zeit_absteigend(&kandidat.updated_at, &alt.updated_at)
            .then_with(|| kandidat.run_id.cmp(&alt.run_id))
            .is_lt(),
    };
    if ersetzen {
        pending_nach_schluessel.insert(schluessel, kandidat);
    }
}

struct InboxKontext<'a> {
    zustand: &'a AppState,
    index: &'a KettenIndex<'a>,
    cache: &'a HashMap<String, std::sync::Arc<super::LaufCacheEintrag>>,
    gespraeche: Option<&'a verwaltung::Gespraeche>,
    projekte: &'a Projekte,
    fehler_grenze: OffsetDateTime,
}

fn inbox_lauf_verarbeiten(
    lauf: &kalnor_ledger::LaufZustand,
    ctx: &InboxKontext<'_>,
    items: &mut Vec<InboxEintrag>,
    pending_nach_schluessel: &mut HashMap<String, InboxEintrag>,
) {
    let run_id_str = lauf.run_id.as_str();
    let Some(eintrag) = ctx.cache.get(run_id_str) else {
        return;
    };
    let wurzel = ctx
        .index
        .vorfahren(run_id_str)
        .into_iter()
        .next()
        .unwrap_or_else(|| run_id_str.to_owned());
    let meta = ctx.gespraeche.and_then(|g| g.conversations.get(&wurzel));
    if meta.is_some_and(|m| m.purged_at.is_some() || m.trashed_at.is_some()) {
        return;
    }
    let archiviert = meta.is_some_and(|m| m.archived_at.is_some());
    let updated_at = eintrag.updated_at.clone();
    let cwd = eintrag
        .cwd
        .bekannt()
        .or_else(|| ctx.cache.get(&wurzel).and_then(|w| w.cwd.bekannt()))
        .map(String::as_str);
    let project = projekt_name(meta, cwd, ctx.projekte);
    let title = lauf_titel_aus_cache(meta, eintrag.title.as_deref(), run_id_str);
    let ist_schrittlauf = ctx.index.ketten_eltern(run_id_str).is_some();

    match lauf.zustand.as_str() {
        "waiting_input" => {
            items.push(InboxEintrag {
                kind: InboxArt::WaitingInput,
                run_id: run_id_str.to_owned(),
                title,
                project,
                updated_at,
                detail: eintrag
                    .offene_freigabe_detail
                    .clone()
                    .unwrap_or_else(|| "Waiting for approval or input".to_owned()),
            });
            return;
        }
        "waiting_plan_approval" => {
            items.push(InboxEintrag {
                kind: InboxArt::WaitingPlanApproval,
                run_id: run_id_str.to_owned(),
                title,
                project,
                updated_at,
                detail: "Plan awaiting approval".to_owned(),
            });
            return;
        }
        _ => {}
    }

    // Pending MCP elicitation mid-tool-call (run remains in `running` state).
    let offene_elcs = crate::elicitation::offene_elicitations(&ctx.zustand.daten, &lauf.run_id);
    if let Some(elc) = offene_elcs.first() {
        let kurz: String = elc.message.chars().take(100).collect();
        items.push(InboxEintrag {
            kind: InboxArt::WaitingInput,
            run_id: run_id_str.to_owned(),
            title,
            project,
            updated_at,
            detail: kalnor_security::filtern(&format!("Connector input ({}): {kurz}", elc.server)),
        });
        return;
    }

    if ist_schrittlauf || archiviert {
        return;
    }

    if crate::befehle::ist_terminal_zustand(&lauf.zustand) {
        let kopf = InboxKopf {
            run_id: run_id_str.to_owned(),
            wurzel,
            title: title.clone(),
            project: project.clone(),
            updated_at: updated_at.clone(),
        };
        pending_eintrag_aktualisieren(
            pending_nach_schluessel,
            ctx.zustand,
            ctx.index,
            eintrag,
            &kopf,
        );
    }

    if lauf.zustand == "failed"
        && !ist_quittiert(meta, &updated_at)
        && zeit_lesen(&updated_at).is_some_and(|ts| ts >= ctx.fehler_grenze)
    {
        items.push(InboxEintrag {
            kind: InboxArt::Failed,
            run_id: run_id_str.to_owned(),
            title,
            project,
            updated_at,
            detail: eintrag
                .fehler_detail
                .clone()
                .unwrap_or_else(|| "Run failed".to_owned()),
        });
    }
}

pub(super) fn sammeln(zustand: &AppState, jetzt: OffsetDateTime) -> Result<InboxAntwort, String> {
    let Some(ledger) = ledger_lesen(&zustand.daten)? else {
        return Ok(InboxAntwort {
            count: 0,
            items: Vec::new(),
        });
    };
    let (projekte, gespraeche) = verwaltung::projekte_und_gespraeche_lesen(&zustand.daten)
        .unwrap_or_else(|_| (Projekte::default(), None));
    let zustaende = ledger
        .alle_zustaende()
        .map_err(|fehler| fehler.to_string())?;
    let cache = lauf_cache_aktualisieren(zustand, &ledger, &zustaende)?;
    let index = KettenIndex::neu(&zustaende, &cache);
    let fehler_grenze = jetzt - Duration::hours(FEHLER_FENSTER_STUNDEN);

    let mut items: Vec<InboxEintrag> = Vec::new();
    // Arbeitskopien koennen von mehreren Folgelauf-Eintraegen derselben Unterhaltung
    // geteilt werden: pro Arbeitskopie (oder Gespraechswurzel) nur den juengsten Lauf zeigen.
    let mut pending_nach_schluessel: HashMap<String, InboxEintrag> = HashMap::new();
    let ctx = InboxKontext {
        zustand,
        index: &index,
        cache: &cache,
        gespraeche: gespraeche.as_ref(),
        projekte: &projekte,
        fehler_grenze,
    };

    let btw_ids = super::btw::alle_btw_ids(&zustand.daten);
    for lauf in &zustaende {
        if btw_ids.contains(lauf.run_id.as_str()) {
            continue;
        }
        inbox_lauf_verarbeiten(lauf, &ctx, &mut items, &mut pending_nach_schluessel);
    }

    items.extend(pending_nach_schluessel.into_values());
    items.sort_by(|a, b| {
        a.kind
            .dringlichkeit()
            .cmp(&b.kind.dringlichkeit())
            .then_with(|| vergleiche_zeit_absteigend(&a.updated_at, &b.updated_at))
            .then_with(|| a.run_id.cmp(&b.run_id))
    });

    Ok(InboxAntwort {
        count: items.len(),
        items,
    })
}

/// Sortiert neuere Zeitstempel zuerst; bei fehlender RFC3339-Zeit lexikalisch absteigend.
fn vergleiche_zeit_absteigend(a: &str, b: &str) -> std::cmp::Ordering {
    match (zeit_lesen(a), zeit_lesen(b)) {
        (Some(ta), Some(tb)) => tb.cmp(&ta),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use kalnor_ledger::{EventStore, SqliteLedger, StateStore};
    use kalnor_protocol::ereignis::{
        AuftragEingereicht, FehlerKlasse, FreigabeAngefragt, LaufBeendet, LaufEndStatus,
        LaufFehler, LaufGestartet,
    };
    use kalnor_protocol::{NeuesEreignis, RunId, Wert};

    use super::super::tests::test_app_state;

    fn t(text: &str) -> OffsetDateTime {
        zeit_lesen(text).expect("Zeit")
    }

    fn ereignis_mit_ts(ts: &str, payload: Payload) -> NeuesEreignis {
        NeuesEreignis {
            schema_version: 0,
            ts: ts.to_owned(),
            actor_id: "test".to_owned(),
            payload,
        }
    }

    fn ledger_anlegen(daten: &Path) -> SqliteLedger {
        SqliteLedger::oeffnen(daten.join("ledger.sqlite")).expect("Ledger")
    }

    fn lauf_setzen(
        ledger: &SqliteLedger,
        id: &str,
        zustand: &str,
        ts: &str,
        prompt: &str,
        cwd: &Path,
        extra: Vec<Payload>,
    ) {
        let rid = RunId::parse(id).expect("RunId");
        ledger.anlegen(&rid).expect("anlegen");
        let lease = ledger
            .lease_uebernehmen(&rid, "test", 60_000)
            .expect("lease");
        let mut rev = 0;
        let schritte: &[&str] = if zustand == "running" {
            &["starting", "running"]
        } else {
            &["starting", "running", zustand]
        };
        for ziel in schritte {
            rev = ledger
                .uebergang(&rid, ziel, rev, lease.epoche, "test")
                .expect("uebergang");
        }
        ledger
            .anhaengen(
                &rid,
                &ereignis_mit_ts(
                    ts,
                    Payload::RunStarted(LaufGestartet {
                        backend: "deepseek".to_owned(),
                        session_id: Wert::Unbekannt,
                        model: Wert::Bekannt("deepseek-chat".to_owned()),
                        cwd: Wert::Bekannt(cwd.to_string_lossy().into_owned()),
                        server: None,
                        server_kind: None,
                        effort: None,
                        reasoning: None,
                        mcp: None,
                        mcp_write: None,
                        allow_risk: None,
                        skills: None,
                        workcopy_id: None,
                    }),
                ),
            )
            .expect("run_started");
        ledger
            .anhaengen(
                &rid,
                &ereignis_mit_ts(
                    ts,
                    Payload::TaskSubmitted(AuftragEingereicht {
                        prompt: prompt.to_owned(),
                        parent_run_id: None,
                        access: None,
                    }),
                ),
            )
            .expect("task_submitted");
        for p in extra {
            ledger
                .anhaengen(&rid, &ereignis_mit_ts(ts, p))
                .expect("extra");
        }
    }

    #[test]
    fn leeres_ledger_liefert_leere_inbox() {
        let dir = tempfile::tempdir().expect("dir");
        let z = test_app_state(dir.path());
        let res = sammeln(&z, t("2026-04-01T12:00:00Z")).expect("sammeln");
        assert_eq!(res.count, 0);
        assert!(res.items.is_empty());
    }

    #[test]
    fn inbox_sortiert_nach_dringlichkeit_und_zeit_und_filtert_24h_sowie_archiv() {
        let dir = tempfile::tempdir().expect("dir");
        let daten = dir.path().join("daten");
        let proj = dir.path().join("mein-projekt");
        std::fs::create_dir_all(&daten).expect("daten");
        std::fs::create_dir_all(&proj).expect("proj");
        let ledger = ledger_anlegen(&daten);

        let r_wait_alt = "run_00000000000000000000000000000001";
        let r_wait_neu = "run_00000000000000000000000000000002";
        let r_plan = "run_00000000000000000000000000000003";
        let r_fail_frisch = "run_00000000000000000000000000000004";
        let r_fail_alt = "run_00000000000000000000000000000005";
        let r_fail_archiv = "run_00000000000000000000000000000006";
        let r_fail_quittiert = "run_00000000000000000000000000000007";
        let r_ok = "run_00000000000000000000000000000008";

        lauf_setzen(
            &ledger,
            r_wait_alt,
            "waiting_input",
            "2026-04-01T10:00:00Z",
            "Wartet alt",
            &proj,
            vec![Payload::ApprovalRequested(FreigabeAngefragt {
                approval_id: "apr_0123456789abcdef".into(),
                call_id: "call_1".into(),
                server: "git".into(),
                tool: "push".into(),
                input: serde_json::json!({}),
            })],
        );
        lauf_setzen(
            &ledger,
            r_wait_neu,
            "waiting_input",
            "2026-04-01T11:30:00Z",
            "Wartet neu",
            &proj,
            vec![],
        );
        lauf_setzen(
            &ledger,
            r_plan,
            "waiting_plan_approval",
            "2026-04-01T11:45:00Z",
            "Kette am Plan-Gate",
            &proj,
            vec![],
        );
        let fehler_payload = Payload::RunFinished(LaufBeendet {
            status: LaufEndStatus::Error,
            exit_code: Some(1),
            signal: None,
            detail: Wert::Bekannt("HTTP 429".into()),
            reported_cost_micro_usd: None,
            failure: Some(LaufFehler::neu(FehlerKlasse::RateLimited, "deepseek")),
        });
        lauf_setzen(
            &ledger,
            r_fail_frisch,
            "failed",
            "2026-03-31T12:01:00Z",
            "Frischer Fehler",
            &proj,
            vec![fehler_payload.clone()],
        );
        lauf_setzen(
            &ledger,
            r_fail_alt,
            "failed",
            "2026-03-31T11:59:00Z",
            "Alter Fehler ueber 24h",
            &proj,
            vec![fehler_payload.clone()],
        );
        lauf_setzen(
            &ledger,
            r_fail_archiv,
            "failed",
            "2026-04-01T11:00:00Z",
            "Archivierter Fehler",
            &proj,
            vec![fehler_payload.clone()],
        );
        lauf_setzen(
            &ledger,
            r_fail_quittiert,
            "failed",
            "2026-04-01T11:00:00Z",
            "Quittierter Fehler",
            &proj,
            vec![fehler_payload],
        );
        lauf_setzen(
            &ledger,
            r_ok,
            "succeeded",
            "2026-04-01T11:50:00Z",
            "Alles gut",
            &proj,
            vec![],
        );

        // gespraeche.v1.json: einen Fehler archivieren, einen quittieren (read_at >= updated_at)
        let gespraeche = serde_json::json!({
            "version": 1,
            "baseline": "2026-01-01T00:00:00Z",
            "settings": {"auto_archive_days": 30, "trash_days": 30},
            "conversations": {
                r_fail_archiv: {"archived_at": "2026-04-01T11:05:00Z"},
                r_fail_quittiert: {"read_at": "2026-04-01T11:05:00Z"}
            }
        });
        std::fs::write(
            daten.join("gespraeche.v1.json"),
            serde_json::to_string_pretty(&gespraeche).expect("json"),
        )
        .expect("schreiben");

        let z = test_app_state(&daten);
        let res = sammeln(&z, t("2026-04-01T12:00:00Z")).expect("sammeln");
        assert_eq!(res.count, 4);
        let ids: Vec<(&str, InboxArt)> = res
            .items
            .iter()
            .map(|i| (i.run_id.as_str(), i.kind))
            .collect();
        assert_eq!(
            ids,
            vec![
                (r_wait_neu, InboxArt::WaitingInput),
                (r_wait_alt, InboxArt::WaitingInput),
                (r_plan, InboxArt::WaitingPlanApproval),
                (r_fail_frisch, InboxArt::Failed),
            ]
        );
        assert_eq!(res.items[1].detail, "Approval required: git/push");
        assert_eq!(res.items[2].detail, "Plan awaiting approval");
        assert_eq!(res.items[0].project.as_deref(), Some("mein-projekt"));
    }
}
