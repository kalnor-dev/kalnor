//! Context & Cache Doctor (`GET /api/runs/{id}/context-doctor`):
//! computes prompt cache hit rates (from ledger usage events) and estimated
//! token share breakdown for rules, skills, MCP schemas, and conversation turns.
//!
//! All ratios are integer permille (`0..=1000`) — no floating-point numbers.

use std::fs;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPfad, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use kalnor_ledger::EventStore;
use kalnor_protocol::{Ereignis, Payload, RunId};

use super::{
    AppState, audit_abgewiesen, json_fehler, kette_und_zweige, lauf_start, ledger_lesen,
    letzter_assistent_text,
};

const MAX_RULE_SCAN_BYTES: u64 = 128 * 1024;
const ESTIMATED_TOKENS_PER_MCP_SERVER: u64 = 650;

#[derive(Default, Debug, Clone, Copy)]
struct CacheZaehler {
    input_uncached: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    requests: u64,
}

impl CacheZaehler {
    fn total_prompt(&self) -> u64 {
        self.input_uncached
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    fn hit_permille(&self) -> Option<u64> {
        self.cache_read
            .saturating_mul(1000)
            .checked_div(self.total_prompt())
    }

    fn status(&self) -> &'static str {
        match self.hit_permille() {
            None => "unknown",
            Some(p) if p >= 600 => "good",
            Some(p) if p >= 250 => "fair",
            Some(_) => "low",
        }
    }
}

fn sammle_cache_aus_ereignissen(ereignisse: &[Ereignis]) -> (CacheZaehler, Vec<Value>) {
    let mut summe = CacheZaehler::default();
    let mut verlauf = Vec::new();
    for ev in ereignisse {
        let Payload::Usage(u) = &ev.payload else {
            continue;
        };
        let inp = u.input_tokens.bekannt().copied().unwrap_or(0);
        let cr = u.cache_read_tokens.bekannt().copied().unwrap_or(0);
        let cw = u.cache_write_tokens.bekannt().copied().unwrap_or(0);
        let out = u.output_tokens.bekannt().copied().unwrap_or(0);
        summe.input_uncached = summe.input_uncached.saturating_add(inp);
        summe.cache_read = summe.cache_read.saturating_add(cr);
        summe.cache_write = summe.cache_write.saturating_add(cw);
        summe.output = summe.output.saturating_add(out);
        summe.requests = summe.requests.saturating_add(1);

        let req_total = inp.saturating_add(cr).saturating_add(cw);
        let hit_pm = cr.saturating_mul(1000).checked_div(req_total);
        verlauf.push(json!({
            "seq": ev.seq,
            "input": inp,
            "cache_read": cr,
            "cache_write": cw,
            "hit_permille": hit_pm,
        }));
    }
    if verlauf.len() > 12 {
        let start = verlauf.len() - 12;
        verlauf = verlauf.split_off(start);
    }
    (summe, verlauf)
}

fn datei_tokens(pfad: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(pfad) else {
        return 0;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return 0;
    }
    meta.len().min(MAX_RULE_SCAN_BYTES) / 4
}

fn schaetze_regeln_tokens(cwd: Option<&Path>, konfig_dir: Option<&Path>) -> (u64, Vec<Value>) {
    let mut total = 0_u64;
    let mut sources = Vec::new();
    if let Some(dir) = cwd {
        for name in ["AGENTS.md", "CLAUDE.md"] {
            let p = dir.join(name);
            let tok = datei_tokens(&p);
            if tok > 0 {
                total = total.saturating_add(tok);
                sources.push(json!({"name": name, "tokens": tok}));
            }
        }
    }
    if let Some(kdir) = konfig_dir {
        let rules_dir = kdir.join("rules");
        if let Ok(entries) = fs::read_dir(&rules_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "md") {
                    let tok = datei_tokens(&p);
                    if tok > 0 {
                        total = total.saturating_add(tok);
                        let label = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        sources.push(json!({"name": format!("rules/{label}"), "tokens": tok}));
                    }
                }
            }
        }
    }
    // Global development standards prompt overhead (if configured).
    if let Some(dir) = cwd
        && let Ok(std_cfg) = crate::standards::laden_fuer_projekt(dir)
    {
        let prompt_text = crate::standards::als_guide_text_fuer_projekt(&std_cfg.standards, dir);
        let tok = (prompt_text.len() as u64) / 4;
        if tok > 0 {
            total = total.saturating_add(tok);
            sources.push(json!({"name": "standards", "tokens": tok}));
        }
    }
    (total, sources)
}

fn schaetze_skills_tokens(
    selected_skills: Option<&Value>,
    konfig_dir: Option<&Path>,
) -> (u64, usize) {
    let mode_none = matches!(selected_skills, Some(Value::String(s)) if s == "none")
        || matches!(selected_skills, Some(Value::Array(a)) if a.is_empty());
    if mode_none {
        return (0, 0);
    }
    let filter: Option<Vec<String>> = match selected_skills {
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(Some(pfade)) = crate::katalog::KatalogPfade::laden_wenn_eingerichtet() {
        dirs.extend(pfade.skill_ordner());
    } else if let Some(kdir) = konfig_dir {
        dirs.push(kdir.join("skills"));
    }
    let mut total = 0_u64;
    let mut count = 0_usize;
    let mut seen = std::collections::HashSet::new();
    for root in dirs {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path().join("SKILL.md");
            let name = entry.file_name().to_string_lossy().into_owned();
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(ref allowed) = filter
                && !allowed.iter().any(|a| a == &name)
            {
                continue;
            }
            let tok = datei_tokens(&p);
            if tok > 0 {
                // Only frontmatter/index (~120 tok) or full skill body depending on selection.
                let effective = if filter.is_some() { tok } else { tok.min(180) };
                total = total.saturating_add(effective);
                count += 1;
            }
        }
    }
    (total, count)
}

fn schaetze_mcp_tokens(selected_mcp: Option<&[String]>) -> (u64, usize) {
    let servers = selected_mcp.unwrap_or(&[]);
    let count = servers.len();
    let tokens = (count as u64).saturating_mul(ESTIMATED_TOKENS_PER_MCP_SERVER);
    (tokens, count)
}

fn anteil_permille(part: u64, total: u64) -> u64 {
    part.saturating_mul(1000).checked_div(total).unwrap_or(0)
}

/// `GET /api/runs/{id}/context-doctor`: prompt cache hit rate & context share breakdown.
pub(super) async fn lesen(
    State(zustand): State<AppState>,
    AxumPfad(id): AxumPfad<String>,
) -> Response {
    let pfad = format!("/api/runs/{id}/context-doctor");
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
        let (kette, _) = kette_und_zweige(&ledger, &run_id, None)
            .map_err(|_| (StatusCode::NOT_FOUND, "Unknown run"))?;
        let run_evs = ledger
            .ereignisse(&run_id)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Ledger error"))?;
        let (run_cache, per_request) = sammle_cache_aus_ereignissen(&run_evs);

        let mut conv_cache = CacheZaehler::default();
        let mut conv_text_bytes = 0_u64;
        for cid in &kette {
            let Ok(crid) = RunId::parse(cid) else {
                continue;
            };
            let Ok(evs) = ledger.ereignisse(&crid) else {
                continue;
            };
            let (c, _) = sammle_cache_aus_ereignissen(&evs);
            conv_cache.input_uncached = conv_cache.input_uncached.saturating_add(c.input_uncached);
            conv_cache.cache_read = conv_cache.cache_read.saturating_add(c.cache_read);
            conv_cache.cache_write = conv_cache.cache_write.saturating_add(c.cache_write);
            conv_cache.output = conv_cache.output.saturating_add(c.output);
            conv_cache.requests = conv_cache.requests.saturating_add(c.requests);
            if let Some(prompt) = super::auftrag(&evs) {
                conv_text_bytes = conv_text_bytes.saturating_add(prompt.len() as u64);
            }
            if let Some(ans) = letzter_assistent_text(&evs) {
                conv_text_bytes = conv_text_bytes.saturating_add(ans.len() as u64);
            }
        }

        let start = lauf_start(&run_evs);
        let cwd = start.and_then(|s| s.cwd.bekannt()).map(PathBuf::from);
        let konfig_dir = crate::konfig::konfig_verzeichnis();
        let (rules_tokens, rule_sources) =
            schaetze_regeln_tokens(cwd.as_deref(), konfig_dir.as_deref());
        let (skills_tokens, skills_count) =
            schaetze_skills_tokens(start.and_then(|s| s.skills.as_ref()), konfig_dir.as_deref());
        let (mcp_tokens, mcp_count) = schaetze_mcp_tokens(start.and_then(|s| s.mcp.as_deref()));
        let conversation_tokens = (conv_text_bytes / 4).max(
            conv_cache.input_uncached.saturating_sub(
                rules_tokens
                    .saturating_add(skills_tokens)
                    .saturating_add(mcp_tokens),
            ),
        );
        let breakdown_total = rules_tokens
            .saturating_add(skills_tokens)
            .saturating_add(mcp_tokens)
            .saturating_add(conversation_tokens);

        let mut hints: Vec<&'static str> = Vec::new();
        if let Some(pm) = conv_cache.hit_permille() {
            if pm < 250 && conv_cache.requests >= 2 {
                hints.push("low_cache_hit");
            } else if pm >= 600 {
                hints.push("healthy_cache");
            }
        }
        if anteil_permille(mcp_tokens, breakdown_total) >= 350 && mcp_count > 0 {
            hints.push("high_mcp_share");
        }
        if anteil_permille(rules_tokens, breakdown_total) >= 350 && rules_tokens > 0 {
            hints.push("high_rules_share");
        }
        if anteil_permille(skills_tokens, breakdown_total) >= 300 && skills_count > 0 {
            hints.push("high_skills_share");
        }

        Ok(json!({
            "run_id": id,
            "run_cache": {
                "input_uncached": run_cache.input_uncached,
                "cache_read": run_cache.cache_read,
                "cache_write": run_cache.cache_write,
                "output": run_cache.output,
                "total_prompt": run_cache.total_prompt(),
                "requests": run_cache.requests,
                "hit_permille": run_cache.hit_permille(),
                "status": run_cache.status(),
            },
            "conversation_cache": {
                "input_uncached": conv_cache.input_uncached,
                "cache_read": conv_cache.cache_read,
                "cache_write": conv_cache.cache_write,
                "output": conv_cache.output,
                "total_prompt": conv_cache.total_prompt(),
                "requests": conv_cache.requests,
                "turns": kette.len(),
                "hit_permille": conv_cache.hit_permille(),
                "status": conv_cache.status(),
            },
            "per_request": per_request,
            "breakdown": {
                "total_estimated_tokens": breakdown_total,
                "rules": {
                    "tokens": rules_tokens,
                    "share_permille": anteil_permille(rules_tokens, breakdown_total),
                    "sources": rule_sources,
                },
                "skills": {
                    "tokens": skills_tokens,
                    "share_permille": anteil_permille(skills_tokens, breakdown_total),
                    "count": skills_count,
                },
                "mcp": {
                    "tokens": mcp_tokens,
                    "share_permille": anteil_permille(mcp_tokens, breakdown_total),
                    "server_count": mcp_count,
                },
                "conversation": {
                    "tokens": conversation_tokens,
                    "share_permille": anteil_permille(conversation_tokens, breakdown_total),
                },
            },
            "hints": hints,
        }))
    })
    .await;
    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kalnor_protocol::Wert;
    use kalnor_protocol::ereignis::Nutzung;

    #[test]
    fn cache_hit_permille_uses_integer_math_and_status_bands() {
        let mut z = CacheZaehler::default();
        assert_eq!(z.hit_permille(), None);
        assert_eq!(z.status(), "unknown");

        z.input_uncached = 200;
        z.cache_read = 800;
        z.cache_write = 0;
        assert_eq!(z.hit_permille(), Some(800));
        assert_eq!(z.status(), "good");

        z.cache_read = 300;
        z.input_uncached = 700;
        assert_eq!(z.hit_permille(), Some(300));
        assert_eq!(z.status(), "fair");

        z.cache_read = 100;
        z.input_uncached = 900;
        assert_eq!(z.hit_permille(), Some(100));
        assert_eq!(z.status(), "low");
    }

    #[test]
    fn sammle_cache_aus_ereignissen_aggregates_usage_events() {
        let run_id = RunId::parse("run_0123456789abcdef0123456789abcdef").unwrap();
        let evs = vec![Ereignis {
            schema_version: 1,
            run_id: run_id.as_str().to_owned(),
            seq: 1,
            ts: "2026-12-24T10:00:00Z".to_owned(),
            actor_id: "runner".to_owned(),
            prev_hash: "0".repeat(64),
            payload: Payload::Usage(Nutzung {
                provider: "claude".to_owned(),
                models: vec!["sonnet".to_owned()],
                provider_request_id: Wert::Unbekannt,
                input_tokens: Wert::Bekannt(250),
                output_tokens: Wert::Bekannt(100),
                cache_read_tokens: Wert::Bekannt(750),
                cache_write_tokens: Wert::Bekannt(0),
                reasoning_tokens: Wert::Unbekannt,
                cost_micro_usd: Wert::Unbekannt,
                duration_ms: Some(Wert::Unbekannt),
                raw: json!({}),
            }),
        }];
        let (sum, trend) = sammle_cache_aus_ereignissen(&evs);
        assert_eq!(sum.hit_permille(), Some(750));
        assert_eq!(sum.requests, 1);
        assert_eq!(trend.len(), 1);
        assert_eq!(trend[0]["hit_permille"], 750);
    }
}
