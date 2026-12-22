#![cfg(target_os = "linux")]

//! Tests der Kettenanzeige und des Kettenberichts (`chain status`, `chain report`)
//! mit einem Fixture-Ledger: die Probekette vom 2026-11-13 (3 Rollen, 7 Requests)
//! und weitere Faelle werden aus Ereignissen nachgebaut, ohne Prozesse.

mod gemeinsam;

use kalnor::kette::anzeige::status_json;
use kalnor_ledger::preise::PreisTabelle;
use kalnor_ledger::{EventStore, SqliteLedger};
use kalnor_protokoll::ereignis::{
    AuftragEingereicht, KetteBereit, KetteGestartet, KetteSchrittBeendet, KetteSchrittGestartet,
    KettenAusgang, KettenRolle, KettenRollen, KettenSchritt, KettenUrteil, LaufBeendet,
    LaufEndStatus, LaufGestartet, Nutzung, PruefErgebnis, WerkzeugAufruf, ZugriffArt,
};
use kalnor_protokoll::{
    AenderungenAngewandt, AenderungenVerworfen, NeuesEreignis, Payload, RunId, Wert,
};
use serde_json::{Value, json};

const WC: &str = "wc_b00410ba000000000000000000000000";

fn rid(c: char) -> String {
    format!("run_{}", c.to_string().repeat(32))
}

/// Zeitstempel `12:33:00.000` plus `ms`.
fn ts(ms: u64) -> String {
    let gesamt = 33 * 60_000 + ms;
    format!(
        "2026-11-13T12:{:02}:{:02}.{:03}Z",
        gesamt / 60_000,
        (gesamt / 1000) % 60,
        gesamt % 1000
    )
}

struct Fix {
    _tmp: tempfile::TempDir,
    ledger: SqliteLedger,
}

/// Ein physischer Request eines Schrittlaufs.
#[derive(Clone, Copy)]
struct Req {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
    ms: u64,
}

/// Ein Schrittlauf mit allem, was der Bericht liest.
struct Lauf<'a> {
    id: String,
    parent: &'a str,
    access: ZugriffArt,
    backend: &'a str,
    model: &'a str,
    effort: Option<&'a str>,
    t0: u64,
    start_ms: u64,
    dauer_ms: u64,
    reqs: Vec<Req>,
    tool_calls: u32,
    gemeldet: Option<u64>,
}

/// Ein Eintrag der Schrittfolge einer Kette.
struct Schritt {
    step: KettenSchritt,
    attempt: u64,
    run: Option<String>,
    outcome: KettenAusgang,
    von: u64,
    bis: u64,
}

struct Kette<'a> {
    id: String,
    t0: u64,
    ende: u64,
    klasse: &'a str,
    prompt: &'a str,
    schritte: Vec<Schritt>,
    urteil: Option<(KettenUrteil, u64, Vec<&'a str>)>,
    status: LaufEndStatus,
}

fn rolle(b: &str, m: &str, e: &str) -> KettenRolle {
    KettenRolle {
        backend: b.to_owned(),
        model: Some(m.to_owned()),
        effort: Some(e.to_owned()),
    }
}

impl Fix {
    fn neu() -> Self {
        let tmp = tempfile::tempdir().expect("tmp");
        let ledger = SqliteLedger::oeffnen(tmp.path().join("ledger.sqlite")).expect("ledger");
        Fix { _tmp: tmp, ledger }
    }

    fn ev(&self, run: &str, ms: u64, payload: Payload) {
        self.ev_ts(run, &ts(ms), payload);
    }

    fn ev_ts(&self, run: &str, zeit: &str, payload: Payload) {
        let id = RunId::parse(run).expect("run id");
        self.ledger
            .anhaengen(
                &id,
                &NeuesEreignis {
                    schema_version: 0,
                    ts: zeit.to_owned(),
                    actor_id: "test".to_owned(),
                    payload,
                },
            )
            .expect("anhaengen");
    }

    fn gestartet(backend: &str, model: Option<&str>, effort: Option<&str>) -> LaufGestartet {
        LaufGestartet {
            server: None,
            server_kind: None,
            mcp: None,
            mcp_write: None,
            allow_risk: None,
            skills: None,
            reasoning: None,
            backend: backend.to_owned(),
            session_id: Wert::Unbekannt,
            model: model.map_or(Wert::Unbekannt, |m| Wert::Bekannt(m.to_owned())),
            cwd: Wert::Bekannt("/home/test/kette-probe".to_owned()),
            workcopy_id: Some(WC.to_owned()),
            effort: effort.map(str::to_owned),
        }
    }

    fn schrittlauf(&self, l: &Lauf) {
        let id = l.id.as_str();
        self.ev(
            id,
            l.t0,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "schritt".to_owned(),
                parent_run_id: Some(l.parent.to_owned()),
                access: Some(l.access),
            }),
        );
        self.ev(
            id,
            l.t0 + l.start_ms,
            Payload::RunStarted(Self::gestartet(l.backend, Some(l.model), l.effort)),
        );
        let provider = if l.backend == "codex" {
            "openai"
        } else {
            "anthropic"
        };
        for i in 0..l.tool_calls {
            self.ev(
                id,
                l.t0 + l.start_ms + 10 + u64::from(i),
                Payload::ToolCall(WerkzeugAufruf {
                    call_id: format!("c{i}"),
                    name: "Read".to_owned(),
                    input: json!({}),
                }),
            );
        }
        for (i, r) in l.reqs.iter().enumerate() {
            let preq = if l.backend == "codex" {
                Wert::Bekannt(format!("codex:sess:27808:{}", r.output))
            } else {
                Wert::Bekannt(format!("msg_{}_{i}", &l.id[4..8]))
            };
            self.ev(
                id,
                l.t0 + l.start_ms + 100 + i as u64,
                Payload::Usage(Nutzung {
                    input_tokens: Wert::Bekannt(r.input),
                    output_tokens: Wert::Bekannt(r.output),
                    cache_read_tokens: Wert::Bekannt(r.cache_read),
                    cache_write_tokens: Wert::Bekannt(r.cache_write),
                    reasoning_tokens: Wert::Bekannt(r.reasoning),
                    cost_micro_usd: Wert::Unbekannt,
                    models: vec![l.model.to_owned()],
                    provider: provider.to_owned(),
                    provider_request_id: preq,
                    raw: json!({}),
                    duration_ms: Some(Wert::Bekannt(r.ms)),
                }),
            );
        }
        self.ev(
            id,
            l.t0 + l.dauer_ms,
            Payload::RunFinished(LaufBeendet {
                status: LaufEndStatus::Completed,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: l.gemeldet.map(Wert::Bekannt),
                failure: None,
            }),
        );
    }

    fn kette(&self, k: &Kette) {
        let id = k.id.as_str();
        self.ev(
            id,
            k.t0,
            Payload::RunStarted(Self::gestartet("chain", None, None)),
        );
        self.ev(
            id,
            k.t0 + 1,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: k.prompt.to_owned(),
                parent_run_id: None,
                access: Some(ZugriffArt::Schreiben),
            }),
        );
        self.ev(
            id,
            k.t0 + 2,
            Payload::ChainStarted(KetteGestartet {
                workcopy_id: WC.to_owned(),
                check_set_sha256: "c".repeat(64),
                base_tree_sha256: "b".repeat(64),
                roles: KettenRollen {
                    plan: rolle("claude", "opus-5-5", "high"),
                    implement: rolle("claude", "sonnet-5-5", "medium"),
                    review: rolle("codex", "gpt-6.1-sol", "high"),
                },
                class: k.klasse.to_owned(),
                budget_micro_usd: None,
                max_repairs: 1,
                router: None,
            }),
        );
        for s in &k.schritte {
            let rid = s.run.clone();
            self.ev(
                id,
                s.von,
                Payload::ChainStepStarted(KetteSchrittGestartet {
                    step: s.step,
                    attempt: s.attempt,
                    step_run_id: rid.clone(),
                    grant_sha256: rid.as_ref().map(|_| "9".repeat(64)),
                    role_spec: None,
                }),
            );
            if s.step == KettenSchritt::Plan && s.outcome == KettenAusgang::Ok {
                self.ev(
                    id,
                    s.bis - 1,
                    Payload::ChainPlanAccepted(kalnor_protokoll::ereignis::KettePlanAngenommen {
                        plan_sha256: "7".repeat(64),
                        plan: json!({"titel": "Mini-Paket", "tickets": [
                            {"id": "T1", "titel": "Kern", "prioritaet": 1, "abhaengig_von": [],
                             "kriterien": ["a", "b", "c", "d", "e"],
                             "execution": {"write_paths": ["src/"]}},
                            {"id": "T2", "titel": "Tests", "prioritaet": 2, "abhaengig_von": ["T1"],
                             "kriterien": ["a", "b", "c", "d", "e", "f", "g"],
                             "execution": {"write_paths": ["tests/"]}}]}),
                    }),
                );
            }
            if s.step == KettenSchritt::Check {
                self.ev(
                    id,
                    s.bis - 1,
                    Payload::CheckResult(PruefErgebnis {
                        label: "test".to_owned(),
                        argv_sha256: "a".repeat(64),
                        exit_code: Some(i64::from(s.outcome != KettenAusgang::Ok)),
                        signal: None,
                        timed_out: false,
                        output_sha256: "5".repeat(64),
                        truncated: false,
                        duration_ms: s.bis - s.von,
                        candidate_sha256: "d".repeat(64),
                    }),
                );
            }
            self.ev(
                id,
                s.bis,
                Payload::ChainStepFinished(KetteSchrittBeendet {
                    step: s.step,
                    attempt: s.attempt,
                    step_run_id: rid.clone(),
                    grant_sha256: rid.as_ref().map(|_| "9".repeat(64)),
                    outcome: s.outcome,
                    candidate_sha256: None,
                    ignored_removed: None,
                    role_spec: None,
                    failure_class: None,
                }),
            );
        }
        if let Some((verdict, repairs, pfade)) = &k.urteil {
            self.ev(
                id,
                k.ende - 1,
                Payload::ChainReady(KetteBereit {
                    verdict: *verdict,
                    candidate_sha256: "d".repeat(64),
                    changed_paths: pfade.iter().map(|p| (*p).to_owned()).collect(),
                    repairs: *repairs,
                    note: None,
                }),
            );
        }
        self.ev(
            id,
            k.ende,
            Payload::RunFinished(LaufBeendet {
                status: k.status,
                exit_code: Some(0),
                signal: None,
                detail: Wert::Unbekannt,
                reported_cost_micro_usd: None,
                failure: None,
            }),
        );
    }

    fn uebernommen(&self, run: &str, ms: u64, session: &str) {
        self.ev(
            run,
            ms,
            Payload::ChangesApplied(AenderungenAngewandt {
                session_id: session.to_owned(),
                files_new: 2,
                files_changed: 0,
                files_deleted: 0,
                bytes: 10,
                conflicts_overridden: 0,
                entries: None,
                partial: None,
            }),
        );
    }

    fn verworfen(&self, run: &str, ms: u64, session: &str) {
        self.ev(
            run,
            ms,
            Payload::ChangesDiscarded(AenderungenVerworfen {
                session_id: session.to_owned(),
                files: 2,
                entries: None,
            }),
        );
    }

    /// Die Probekette vom 2026-11-13: plan (Opus, 3 Requests), implement (Sonnet,
    /// 3 Requests), check (Host), review (Codex, ein Turn). `id` ist die Ketten-ID,
    /// die Schrittlaeufe heissen `<id-Zeichen>` + `p`, `i`, `r` (siehe Rueckgabe).
    fn probekette(&self, c: char) -> (String, String, String, String) {
        let id = |n: u32| format!("run_{c}{n:031x}");
        let (kette, plan, impl_, review) = (id(0), id(1), id(2), id(3));
        let req = |input, cache_read, cache_write, output, reasoning, ms| Req {
            input,
            cache_read,
            cache_write,
            output,
            reasoning,
            ms,
        };
        self.schrittlauf(&Lauf {
            id: plan.clone(),
            parent: &kette,
            access: ZugriffArt::Lesen,
            backend: "claude",
            model: "claude-opus-5-5",
            effort: Some("high"),
            t0: 3_000,
            start_ms: 700,
            dauer_ms: 18_000,
            reqs: vec![
                req(2, 4_800, 3_000, 100, 66, 2_000),
                req(2, 4_856, 0, 180, 0, 3_000),
                req(2, 4_856, 0, 1_622, 0, 12_800),
            ],
            tool_calls: 2,
            gemeldet: Some(64_966),
        });
        self.schrittlauf(&Lauf {
            id: impl_.clone(),
            parent: &kette,
            access: ZugriffArt::Schreiben,
            backend: "claude",
            model: "claude-sonnet-5-5",
            effort: Some("medium"),
            t0: 21_200,
            start_ms: 700,
            dauer_ms: 10_100,
            reqs: vec![
                req(2, 6_000, 5_247, 300, 0, 3_000),
                req(2, 6_500, 0, 400, 0, 3_000),
                req(2, 7_053, 0, 623, 0, 3_500),
            ],
            tool_calls: 4,
            gemeldet: Some(36_185),
        });
        self.schrittlauf(&Lauf {
            id: review.clone(),
            parent: &kette,
            access: ZugriffArt::Lesen,
            backend: "codex",
            model: "gpt-6.1-sol",
            effort: Some("high"),
            t0: 31_600,
            start_ms: 800,
            dauer_ms: 22_000,
            reqs: vec![req(8_608, 19_200, 0, 790, 38, 21_000)],
            tool_calls: 3,
            gemeldet: None,
        });
        self.kette(&Kette {
            id: kette.clone(),
            t0: 2_900,
            ende: 53_600,
            klasse: "subscription",
            prompt: "Schreibe ein Mini-Paket",
            schritte: vec![
                Schritt {
                    step: KettenSchritt::Plan,
                    attempt: 1,
                    run: Some(plan.clone()),
                    outcome: KettenAusgang::Ok,
                    von: 2_900,
                    bis: 21_100,
                },
                Schritt {
                    step: KettenSchritt::Implement,
                    attempt: 1,
                    run: Some(impl_.clone()),
                    outcome: KettenAusgang::Ok,
                    von: 21_100,
                    bis: 31_400,
                },
                Schritt {
                    step: KettenSchritt::Check,
                    attempt: 1,
                    run: None,
                    outcome: KettenAusgang::Ok,
                    von: 31_400,
                    bis: 31_470,
                },
                Schritt {
                    step: KettenSchritt::Review,
                    attempt: 1,
                    run: Some(review.clone()),
                    outcome: KettenAusgang::Ok,
                    von: 31_500,
                    bis: 53_600,
                },
            ],
            urteil: Some((KettenUrteil::Pass, 0, vec!["a.txt", "b.txt"])),
            status: LaufEndStatus::Completed,
        });
        (kette, plan, impl_, review)
    }
}

fn preise() -> &'static PreisTabelle {
    PreisTabelle::eingebettet().expect("preise")
}

fn status(f: &Fix, kette: &str) -> Value {
    status_json(&f.ledger, &RunId::parse(kette).unwrap(), preise()).expect("status")
}

#[test]
fn disposition_open_applied_discarded_ueber_workcopy_id() {
    let f = Fix::neu();
    let (kette, _plan, _impl, review) = f.probekette('a');
    assert_eq!(status(&f, &kette)["disposition"], json!("open"));

    // `kalnor apply` schreibt changes_applied am letzten Schrittlauf (Befund 3).
    f.uebernommen(&review, 60_000, WC);
    let s = status(&f, &kette);
    assert_eq!(s["disposition"], json!("applied"));
    let text = kalnor::kette::anzeige::status_text(&s);
    assert!(text.contains("übernommen (pass)"), "{text}");
    assert!(!text.contains("bereit zur Übernahme"), "{text}");
    assert!(!text.contains("Weiter: kalnor changes"), "{text}");

    // Das juengste Ereignis gewinnt: danach verworfen.
    f.verworfen(&review, 61_000, WC);
    let s = status(&f, &kette);
    assert_eq!(s["disposition"], json!("discarded"));
    assert!(kalnor::kette::anzeige::status_text(&s).contains("verworfen (pass)"));

    // Fremde Arbeitskopie zaehlt nicht.
    let g = Fix::neu();
    let (k2, _p, _i, r2) = g.probekette('a');
    g.uebernommen(&r2, 60_000, "wc_ffffffffffffffffffffffffffffffff");
    assert_eq!(status(&g, &k2)["disposition"], json!("open"));
}

#[test]
fn disposition_ist_null_ohne_chain_ready() {
    let f = Fix::neu();
    let k = rid('a');
    f.kette(&Kette {
        id: k.clone(),
        t0: 1_000,
        ende: 5_000,
        klasse: "subscription",
        prompt: "Schreibe ein Mini-Paket",
        schritte: vec![],
        urteil: None,
        status: LaufEndStatus::Killed,
    });
    assert!(status(&f, &k)["disposition"].is_null());
}

// ---- Kettenbericht (chain report) ----

use kalnor::kette::auswertung::{bericht, bericht_text, kette_json};

impl Fix {
    fn bericht(&self, kette: &str) -> Value {
        kette_json(&self.ledger, &RunId::parse(kette).unwrap(), preise()).expect("kette_json")
    }

    fn dir(&self) -> &std::path::Path {
        self._tmp.path()
    }

    /// Reparaturkette: Pruefung rot, ein Reparaturschritt, dann gruen und pass.
    fn reparaturkette(&self, c: char) -> String {
        let id = |n: u32| format!("run_{c}{n:031x}");
        let req = |input, cache_read, cache_write, output| Req {
            input,
            cache_read,
            cache_write,
            output,
            reasoning: 0,
            ms: 1_000,
        };
        let lauf = |n: u32, t0, zugriff, req: Req| {
            self.schrittlauf(&Lauf {
                id: id(n),
                parent: &id(0),
                access: zugriff,
                backend: "claude",
                model: "claude-sonnet-5-5",
                effort: Some("medium"),
                t0,
                start_ms: 500,
                dauer_ms: 4_000,
                reqs: vec![req],
                tool_calls: 1,
                gemeldet: None,
            });
        };
        lauf(1, 2_000, ZugriffArt::Lesen, req(100, 0, 1_000, 500));
        lauf(2, 8_000, ZugriffArt::Schreiben, req(100, 0, 1_000, 900));
        lauf(3, 20_000, ZugriffArt::Schreiben, req(100, 5_000, 0, 300));
        lauf(4, 26_000, ZugriffArt::Lesen, req(100, 5_000, 0, 200));
        let schritt = |step, attempt, run: Option<u32>, outcome, von, bis| Schritt {
            step,
            attempt,
            run: run.map(id),
            outcome,
            von,
            bis,
        };
        self.kette(&Kette {
            id: id(0),
            t0: 1_000,
            ende: 32_000,
            klasse: "subscription",
            prompt: "Repariere \u{1b}[31mrot\u{1b}[0m\nund zeige mehr",
            schritte: vec![
                schritt(
                    KettenSchritt::Plan,
                    1,
                    Some(1),
                    KettenAusgang::Ok,
                    1_000,
                    6_500,
                ),
                schritt(
                    KettenSchritt::Implement,
                    1,
                    Some(2),
                    KettenAusgang::Ok,
                    7_000,
                    13_000,
                ),
                schritt(
                    KettenSchritt::Check,
                    1,
                    None,
                    KettenAusgang::CheckFailed,
                    13_000,
                    14_000,
                ),
                schritt(
                    KettenSchritt::Repair,
                    1,
                    Some(3),
                    KettenAusgang::Ok,
                    19_500,
                    25_000,
                ),
                schritt(
                    KettenSchritt::Check,
                    2,
                    None,
                    KettenAusgang::Ok,
                    25_000,
                    25_500,
                ),
                schritt(
                    KettenSchritt::Review,
                    1,
                    Some(4),
                    KettenAusgang::Ok,
                    25_600,
                    31_000,
                ),
            ],
            urteil: Some((KettenUrteil::Pass, 1, vec!["x.txt"])),
            status: LaufEndStatus::Completed,
        });
        id(0)
    }
}

fn schritt_von<'a>(k: &'a Value, step: &str) -> &'a Value {
    k["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == step)
        .unwrap_or_else(|| panic!("Schritt {step}"))
}

#[test]
fn probekette_drei_rollen_sieben_requests_und_summen() {
    let f = Fix::neu();
    let (kette, ..) = f.probekette('a');
    let k = f.bericht(&kette);

    assert_eq!(k["verdict"], json!("pass"));
    assert_eq!(k["disposition"], json!("open"));
    assert_eq!(k["wall_ms"], json!(50_700));
    assert_eq!(k["host_ms"], json!(70));
    assert_eq!(k["repairs"], json!(0));
    assert_eq!(k["tickets"], json!(2));
    assert_eq!(k["criteria"], json!(12));
    assert_eq!(k["changed_paths"], json!(2));
    assert_eq!(k["steps"].as_array().unwrap().len(), 4);

    let plan = schritt_von(&k, "plan");
    let impl_ = schritt_von(&k, "implement");
    let check = schritt_von(&k, "check");
    let review = schritt_von(&k, "review");

    // 3 + 3 + 1 Requests
    let n: u64 = [plan, impl_, review]
        .iter()
        .map(|s| s["requests"].as_u64().unwrap())
        .sum();
    assert_eq!(n, 7);
    assert_eq!(plan["requests"], json!(3));
    assert_eq!(plan["requests_kind"], json!("request"));
    assert_eq!(plan["duration_ms"], json!(18_200));
    assert_eq!(plan["startup_ms"], json!(700));
    assert_eq!(plan["tool_calls"], json!(2));
    assert_eq!(
        plan["tokens"],
        json!({"input_new": 6, "cache_read": 14_512, "cache_write": 3_000,
               "output": 1_902, "reasoning": 66})
    );
    assert_eq!(plan["cache_hit_pct"], json!(82.8));
    assert_eq!(impl_["tokens"]["cache_read"], json!(19_553));
    assert_eq!(impl_["tokens"]["output"], json!(1_323));

    // Codex-Turn ist als Turn gekennzeichnet; Review hat keine gemeldeten Kosten.
    assert_eq!(review["requests"], json!(1));
    assert_eq!(review["requests_kind"], json!("turn"));
    assert_eq!(review["tokens"]["input_new"], json!(8_608));
    assert_eq!(review["cost_reported_micro_usd"], Value::Null);
    assert_eq!(review["cost_basis"], json!("computed"));
    assert_eq!(review["cost_micro_usd"], json!(27_036));

    // Kosten: computed bevorzugt, reported als Gegenprobe.
    assert_eq!(plan["cost_basis"], json!("computed"));
    assert_eq!(plan["cost_reported_micro_usd"], json!(64_966));
    let opus = plan["cost_micro_usd"].as_u64().unwrap();
    let sonnet = impl_["cost_micro_usd"].as_u64().unwrap();
    assert!(opus.abs_diff(64_966) <= 2, "Opus {opus}");
    assert!(sonnet.abs_diff(36_185) <= 2, "Sonnet {sonnet}");
    let gesamt = k["cost"]["micro_usd"].as_u64().unwrap();
    assert_eq!(gesamt, opus + sonnet + 27_036);
    assert!((128_000..=128_400).contains(&gesamt), "{gesamt}");
    assert_eq!(k["cost"]["basis"], json!("computed"));
    assert_eq!(k["cost"]["subscription_steps"], json!(3));
    // Gegenprobe nur ueber Schritte mit Meldung (Opus, Sonnet), nicht Codex.
    assert_eq!(k["cost"]["reported_micro_usd"], json!(64_966 + 36_185));
    assert_eq!(k["cost"]["cross_check"]["steps"], json!(2));
    assert_eq!(
        k["cost"]["cross_check"]["computed_micro_usd"],
        json!(opus + sonnet)
    );

    // Host-Schritt: keine Modellkosten, nie 0.
    assert_eq!(check["cost_basis"], json!("none"));
    assert!(check["cost_micro_usd"].is_null());
    assert!(check["requests"].is_null());
    assert!(check["tokens"].is_null());
}

#[test]
fn text_der_probekette_zeigt_abo_gegenwert_turn_und_zeiten() {
    let f = Fix::neu();
    let (kette, ..) = f.probekette('a');
    let b = bericht(vec![f.bericht(&kette)], None);
    let text = bericht_text(&b);
    assert!(text.contains("Abo (API-Gegenwert 0,13 $)"), "{text}");
    assert!(text.contains("1 Turn"), "{text}");
    assert!(text.contains("Dauer: 50,7 s"), "{text}");
    assert!(text.contains("Geänderte Pfade: 2"), "{text}");
    assert!(text.contains("Basis: berechnet"), "{text}");
    assert!(text.contains("pass, offen"), "{text}");
    assert!(text.contains("claude:claude-opus-5-5@high"), "{text}");
    assert!(text.contains("Host"), "{text}");
    // keine Punkt-Dezimalzahlen, kein Nullbetrag fuer fehlende Werte
    assert!(!text.contains("0.13"), "{text}");
    println!("{text}");
}

#[test]
fn reparaturkette_zaehlt_repairs_und_schritte() {
    let f = Fix::neu();
    let k = f.reparaturkette('b');
    let b = f.bericht(&k);
    assert_eq!(b["repairs"], json!(1));
    assert_eq!(b["verdict"], json!("pass"));
    assert_eq!(b["steps"].as_array().unwrap().len(), 6);
    assert_eq!(schritt_von(&b, "repair")["attempt"], json!(1));
    assert_eq!(b["host_ms"], json!(1_500)); // zwei Pruefungen
    // Rolle repair und implement sind getrennte Gruppen; Auftrag gekuerzt.
    let ber = bericht(vec![b.clone()], Some("role"));
    let keys: Vec<&str> = ber["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["check", "implement", "plan", "repair", "review"]);
    let rolle = |k: &str| {
        ber["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["key"] == k)
            .unwrap()
            .clone()
    };
    assert_eq!(rolle("repair")["repair_rate"], json!(1.0));
    // Host-Schritte haben weder Kosten noch unbekannte Kosten.
    assert_eq!(rolle("check")["cost_micro_usd"]["n"], json!(0));
    assert_eq!(rolle("check")["cost_micro_usd"]["unknown"], json!(0));
    assert_eq!(rolle("check")["cost_micro_usd"]["sum"], Value::Null);
    // 2 von 2 geprueften Schritten: check #1 war check_failed, also ok_rate 0.5.
    assert_eq!(rolle("check")["ok_rate"], json!(0.5));
    assert_eq!(ber["totals"]["repairs"], json!(1));

    // Steuerzeichen im Auftrag erreichen das Terminal nicht.
    let einzeln = bericht_text(&bericht(vec![b], None));
    assert!(!einzeln.contains('\u{1b}'), "{einzeln:?}");
    assert!(einzeln.contains("Repariere"), "{einzeln}");
    assert!(einzeln.contains("Reparaturen: 1"), "{einzeln}");
    assert!(bericht_text(&ber).contains("Auswertung nach role:"));
}

#[test]
fn abgebrochene_kette_hat_null_statt_nullwerten() {
    let f = Fix::neu();
    let id = |n: u32| format!("run_c{n:031x}");
    // Planer lief, der Lauf endete ohne Schrittende und ohne chain_ready.
    f.schrittlauf(&Lauf {
        id: id(1),
        parent: &id(0),
        access: ZugriffArt::Lesen,
        backend: "claude",
        model: "claude-opus-5-5",
        effort: None,
        t0: 2_000,
        start_ms: 500,
        dauer_ms: 3_000,
        reqs: vec![],
        tool_calls: 0,
        gemeldet: None,
    });
    let ke = RunId::parse(&id(0)).unwrap();
    f.ev(
        &id(0),
        1_000,
        Payload::RunStarted(Fix::gestartet("chain", None, None)),
    );
    f.ev(
        &id(0),
        1_100,
        Payload::ChainStarted(KetteGestartet {
            workcopy_id: WC.to_owned(),
            check_set_sha256: "c".repeat(64),
            base_tree_sha256: "b".repeat(64),
            roles: KettenRollen {
                plan: rolle("claude", "opus-5-5", "high"),
                implement: rolle("claude", "sonnet-5-5", "medium"),
                review: rolle("codex", "gpt-6.1-sol", "high"),
            },
            class: "subscription".to_owned(),
            budget_micro_usd: None,
            max_repairs: 1,
            router: None,
        }),
    );
    f.ev(
        &id(0),
        2_000,
        Payload::ChainStepStarted(KetteSchrittGestartet {
            step: KettenSchritt::Plan,
            attempt: 1,
            step_run_id: Some(id(1)),
            grant_sha256: Some("9".repeat(64)),
            role_spec: None,
        }),
    );
    let k = kette_json(&f.ledger, &ke, preise()).unwrap();
    assert!(k["verdict"].is_null());
    assert!(k["disposition"].is_null());
    assert!(k["wall_ms"].is_null());
    assert!(k["finished"].is_null());
    assert!(k["repairs"].is_null());
    assert!(k["criteria"].is_null());
    assert!(k["tickets"].is_null());
    let plan = schritt_von(&k, "plan");
    assert!(plan["duration_ms"].is_null());
    assert_eq!(plan["outcome"], json!("orphaned"));
    // Lauf ohne Usage: Kosten sind unbekannt, nicht 0.
    assert_eq!(plan["requests"], json!(0));
    assert!(plan["cost_micro_usd"].is_null());
    assert_eq!(plan["cost_basis"], json!("unknown"));
    assert!(plan["tokens"].is_null());
    assert!(k["cost"]["micro_usd"].is_null());
    assert_eq!(k["cost"]["basis"], json!("unknown"));
    let text = bericht_text(&bericht(vec![k], None));
    assert!(text.contains("orphaned"), "{text}");
    assert!(text.contains("teilweise unbekannt"), "{text}");
}

#[test]
fn bericht_zeigt_disposition_applied_und_discarded() {
    let f = Fix::neu();
    let (kette, _, impl_, review) = f.probekette('a');
    f.uebernommen(&impl_, 60_000, WC);
    assert_eq!(f.bericht(&kette)["disposition"], json!("applied"));
    f.verworfen(&review, 61_000, WC);
    let k = f.bericht(&kette);
    assert_eq!(k["disposition"], json!("discarded"));
    assert!(bericht_text(&bericht(vec![k], None)).contains("pass, verworfen"));
}

#[test]
fn aggregate_je_modell_und_urteil_ueber_mehrere_ketten() {
    let f = Fix::neu();
    let (k1, ..) = f.probekette('a');
    let (k2, ..) = f.probekette('e');
    let k3 = f.reparaturkette('b');
    let ketten = vec![f.bericht(&k1), f.bericht(&k2), f.bericht(&k3)];
    let b = bericht(ketten, Some("model"));
    assert_eq!(b["totals"]["n_chains"], json!(3));
    assert_eq!(b["totals"]["repairs"], json!(1));
    assert_eq!(b["totals"]["criteria"], json!(36));
    let g = b["groups"].as_array().unwrap();
    let codex = g
        .iter()
        .find(|x| x["key"] == "codex:gpt-6.1-sol@high")
        .unwrap();
    assert_eq!(codex["n_chains"], json!(2));
    assert_eq!(codex["n_steps"], json!(2));
    assert_eq!(codex["cost_micro_usd"]["sum"], json!(2 * 27_036));
    assert_eq!(codex["cost_micro_usd"]["median"], json!(27_036));
    assert_eq!(codex["cost_micro_usd"]["p80"], json!(27_036));
    assert_eq!(codex["repair_rate"], json!(0.0));
    // 54.072 uA ueber 24 Kriterien zweier Ketten
    assert_eq!(codex["cost_per_criterion_micro_usd"], json!(54_072 / 24));
    // kein Host-Schritt in der Modellgruppierung
    assert!(g.iter().all(|x| x["key"] != "?"));

    let v = bericht(
        vec![f.bericht(&k1), f.bericht(&k2), f.bericht(&k3)],
        Some("verdict"),
    );
    let pass = &v["groups"][0];
    assert_eq!(pass["key"], json!("pass"));
    assert_eq!(pass["n_chains"], json!(3));
    assert_eq!(pass["repair_rate"], json!(0.333));
}

// ---- CLI ----

fn kalnor_cli(f: &Fix) -> std::process::Command {
    let mut c = gemeinsam::kalnor_befehl();
    c.env("KALNOR_DATA", f.dir())
        .env("KALNOR_CONFIG", f.dir().join("konfig"));
    c
}

#[test]
fn cli_chain_report_exitcodes_json_und_filter() {
    let f = Fix::neu();
    let (kette, ..) = f.probekette('a');
    let (_k2, ..) = f.probekette('e');

    let aus = kalnor_cli(&f)
        .args(["chain", "report", &kette, "--json"])
        .output()
        .unwrap();
    assert!(
        aus.status.success(),
        "{}",
        String::from_utf8_lossy(&aus.stderr)
    );
    let w: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(w["chains"].as_array().unwrap().len(), 1);
    assert_eq!(w["chains"][0]["run_id"], json!(kette));

    // ohne RUN: beide Ketten, --last 1 nur die neuere
    let aus = kalnor_cli(&f)
        .args(["chain", "report", "--json", "--by", "role"])
        .output()
        .unwrap();
    let w: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(w["chains"].as_array().unwrap().len(), 2);
    assert_eq!(w["by"], json!("role"));
    let aus = kalnor_cli(&f)
        .args(["chain", "report", "--json", "--last", "1"])
        .output()
        .unwrap();
    let w: Value = serde_json::from_slice(&aus.stdout).unwrap();
    assert_eq!(w["chains"].as_array().unwrap().len(), 1);

    // --since in der Zukunft: leer, Exit 0
    let aus = kalnor_cli(&f)
        .args(["chain", "report", "--since", "2027-01-01"])
        .output()
        .unwrap();
    assert_eq!(aus.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&aus.stdout).contains("Keine Ketten."));

    // Fehler: unbekannte Kette, ungueltiges --since, ungueltiges --by: Exit 2
    for args in [
        vec!["chain", "report", "run_dddddddddddddddddddddddddddddddd"],
        vec!["chain", "report", "--since", "gestern"],
        vec!["chain", "report", "--by", "farbe"],
    ] {
        let aus = kalnor_cli(&f).args(&args).output().unwrap();
        assert_eq!(aus.status.code(), Some(2), "{args:?}");
    }
}

// ---- Nachbesserungen (Codex-Befunde) ----

#[test]
fn modellname_mit_zeilenumbruch_faelscht_keine_zeile() {
    let f = Fix::neu();
    let id = |n: u32| format!("run_d{n:031x}");
    f.schrittlauf(&Lauf {
        id: id(1),
        parent: &id(0),
        access: ZugriffArt::Lesen,
        backend: "claude",
        model: "m\nFAKE-ZEILE Kosten 0,00 $\u{1b}[2J",
        effort: Some("high"),
        t0: 2_000,
        start_ms: 500,
        dauer_ms: 3_000,
        reqs: vec![],
        tool_calls: 0,
        gemeldet: None,
    });
    f.kette(&Kette {
        id: id(0),
        t0: 1_000,
        ende: 6_000,
        klasse: "subscription",
        prompt: "auftrag\nFAKE3",
        schritte: vec![Schritt {
            step: KettenSchritt::Plan,
            attempt: 1,
            run: Some(id(1)),
            outcome: KettenAusgang::Ok,
            von: 2_000,
            bis: 5_000,
        }],
        urteil: None,
        status: LaufEndStatus::Completed,
    });
    let k = f.bericht(&id(0));
    for nach in [None, Some("model")] {
        let text = bericht_text(&bericht(vec![k.clone()], nach));
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(
            text.lines().all(|l| !l.starts_with("FAKE")),
            "gefälschte Zeile: {text}"
        );
    }
}

#[test]
fn disposition_vergleicht_zeitpunkte_statt_text() {
    let f = Fix::neu();
    let (kette, _, _, review) = f.probekette('a');
    // Lexikografisch ist "...:00Z" > "...:00.5Z", zeitlich aber spaeter.
    f.ev_ts(
        &review,
        "2026-11-13T12:35:00Z",
        Payload::ChangesApplied(AenderungenAngewandt {
            session_id: WC.to_owned(),
            files_new: 1,
            files_changed: 0,
            files_deleted: 0,
            bytes: 1,
            conflicts_overridden: 0,
            entries: None,
            partial: None,
        }),
    );
    f.ev_ts(
        &review,
        "2026-11-13T12:35:00.5Z",
        Payload::ChangesDiscarded(AenderungenVerworfen {
            session_id: WC.to_owned(),
            files: 1,
            entries: None,
        }),
    );
    assert_eq!(status(&f, &kette)["disposition"], json!("discarded"));
}

#[test]
fn disposition_bleibt_open_bei_partial_apply_bis_vollstaendig() {
    let f = Fix::neu();
    let (kette, _, _, review) = f.probekette('a');
    assert_eq!(status(&f, &kette)["disposition"], json!("open"));

    // Teiluebernahme (partial: Some(true)) laesst disposition auf "open".
    f.ev_ts(
        &review,
        "2026-11-13T12:35:00Z",
        Payload::ChangesApplied(AenderungenAngewandt {
            session_id: WC.to_owned(),
            files_new: 1,
            files_changed: 0,
            files_deleted: 0,
            bytes: 5,
            conflicts_overridden: 0,
            entries: None,
            partial: Some(true),
        }),
    );
    assert_eq!(status(&f, &kette)["disposition"], json!("open"));

    // Abschluss-Uebernahme (partial: None) setzt disposition auf "applied".
    f.ev_ts(
        &review,
        "2026-11-13T12:36:00Z",
        Payload::ChangesApplied(AenderungenAngewandt {
            session_id: WC.to_owned(),
            files_new: 0,
            files_changed: 1,
            files_deleted: 0,
            bytes: 7,
            conflicts_overridden: 0,
            entries: None,
            partial: None,
        }),
    );
    assert_eq!(status(&f, &kette)["disposition"], json!("applied"));
}

#[test]
fn ereignis_cache_laedt_jeden_lauf_einmal_und_ketten_starts_sind_billig() {
    let f = Fix::neu();
    let (k1, plan, ..) = f.probekette('a');
    let _ = f.probekette('e');
    let starts = f.ledger.ketten_starts().unwrap();
    assert_eq!(starts.len(), 2, "nur Ketten, keine Schrittlaeufe");
    let cache = kalnor::kette::anzeige::LaufCache::neu(&f.ledger);
    let a = cache.lauf(&RunId::parse(&plan).unwrap()).unwrap();
    let b = cache.lauf(&RunId::parse(&plan).unwrap()).unwrap();
    assert!(std::rc::Rc::ptr_eq(&a, &b));
    let k =
        kalnor::kette::auswertung::kette_json_mit(&cache, &RunId::parse(&k1).unwrap(), preise())
            .unwrap();
    assert_eq!(k["steps"].as_array().unwrap().len(), 4);
}

#[test]
fn gegenprobe_nur_bei_beiden_bekannten_werten() {
    let f = Fix::neu();
    let id = |n: u32| format!("run_e{n:031x}");
    // Modell ohne Preiseintrag: computed unbekannt, nur gemeldet.
    f.schrittlauf(&Lauf {
        id: id(1),
        parent: &id(0),
        access: ZugriffArt::Lesen,
        backend: "claude",
        model: "claude-ohne-preis-1",
        effort: None,
        t0: 2_000,
        start_ms: 500,
        dauer_ms: 3_000,
        reqs: vec![Req {
            input: 10,
            cache_read: 0,
            cache_write: 0,
            output: 10,
            reasoning: 0,
            ms: 100,
        }],
        tool_calls: 0,
        gemeldet: Some(5_000),
    });
    f.kette(&Kette {
        id: id(0),
        t0: 1_000,
        ende: 6_000,
        klasse: "subscription",
        prompt: "x",
        schritte: vec![Schritt {
            step: KettenSchritt::Plan,
            attempt: 1,
            run: Some(id(1)),
            outcome: KettenAusgang::Ok,
            von: 2_000,
            bis: 5_000,
        }],
        urteil: None,
        status: LaufEndStatus::Completed,
    });
    let k = f.bericht(&id(0));
    let plan = schritt_von(&k, "plan");
    assert_eq!(plan["cost_basis"], json!("reported"));
    assert!(plan["cost_computed_micro_usd"].is_null());
    assert!(k["cost"]["cross_check"].is_null());
    assert!(k["cost"]["computed_micro_usd"].is_null(), "nie still 0");
    assert_eq!(k["cost"]["reported_micro_usd"], json!(5_000));
    assert_eq!(k["cost"]["basis"], json!("reported"));
}

#[test]
fn summen_mit_unbekannten_ketten_sind_null_mit_teilsumme() {
    let f = Fix::neu();
    let (k1, ..) = f.probekette('a');
    // zweite Kette: unvollstaendig (kein Ende, keine Dauer)
    let id = |n: u32| format!("run_f{n:031x}");
    f.ev(
        &id(0),
        1_000,
        Payload::RunStarted(Fix::gestartet("chain", None, None)),
    );
    let ketten = vec![f.bericht(&k1), f.bericht(&id(0))];
    let s = kalnor::kette::auswertung::summe(&ketten);
    assert!(s["wall_ms"].is_null());
    assert_eq!(s["wall_ms_known"], json!(50_700));
    assert_eq!(s["wall_ms_unknown_chains"], json!(1));
    assert!(s["repairs"].is_null());
    assert_eq!(s["repairs_known"], json!(0));
    let text = bericht_text(&bericht(ketten, None));
    assert!(
        text.contains("Dauer ≥ 50,7 s (1 Ketten unbekannt)"),
        "{text}"
    );
}

#[test]
fn cli_last_nach_startzeit_und_since_wird_geparst() {
    let f = Fix::neu();
    let (neu, ..) = f.probekette('a'); // startet 12:33:02.9, Run-ID kleiner
    let alt = f.reparaturkette('b'); // startet 12:33:01, Run-ID groesser
    let lauf = |args: &[&str]| {
        let aus = kalnor_cli(&f).args(args).output().unwrap();
        (
            aus.status.code(),
            serde_json::from_slice::<Value>(&aus.stdout).ok(),
        )
    };
    let (code, w) = lauf(&["chain", "report", "--json", "--last", "1"]);
    assert_eq!(code, Some(0));
    assert_eq!(w.unwrap()["chains"][0]["run_id"], json!(neu));
    let (_, w) = lauf(&["chain", "report", "--json"]);
    let ids: Vec<String> = w.unwrap()["chains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["run_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, [neu.clone(), alt]);
    // --since: Zeitpunkt statt Text; RFC3339 und Datum gueltig
    let (code, w) = lauf(&[
        "chain",
        "report",
        "--json",
        "--since",
        "2026-11-13T12:33:02Z",
    ]);
    assert_eq!(code, Some(0));
    assert_eq!(w.unwrap()["chains"].as_array().unwrap().len(), 1);
    let (code, _) = lauf(&["chain", "report", "--json", "--since", "2026-11-13"]);
    assert_eq!(code, Some(0));
    for schlecht in [
        "2026-99-99",
        "2026-11-13junk",
        "2026-11-13T99:00:00Z",
        "2026-02-30",
    ] {
        let (code, _) = lauf(&["chain", "report", "--since", schlecht]);
        assert_eq!(code, Some(2), "{schlecht}");
    }
}

#[test]
fn startzeit_ist_run_started_fuer_auswahl_sortierung_since_und_ausgabe() {
    let f = Fix::neu();
    // A: eingereicht 12:00:00, gestartet 12:00:05; B: eingereicht 12:00:01, gestartet 12:00:02.
    // B-Run-ID ist die kleinere, A die groessere (Gleichstand darf nicht ueber IDs entscheiden).
    let wc = |id: &str, eingereicht: &str, gestartet: &str| {
        f.ev_ts(
            id,
            eingereicht,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: "x".to_owned(),
                parent_run_id: None,
                access: Some(ZugriffArt::Schreiben),
            }),
        );
        f.ev_ts(
            id,
            gestartet,
            Payload::RunStarted(Fix::gestartet("chain", None, None)),
        );
    };
    let a = format!("run_9{:031x}", 1);
    let b = format!("run_1{:031x}", 1);
    wc(&a, "2026-11-13T12:00:00Z", "2026-11-13T12:00:05Z");
    wc(&b, "2026-11-13T12:00:01Z", "2026-11-13T12:00:02Z");
    let lauf = |args: &[&str]| {
        let aus = kalnor_cli(&f).args(args).output().unwrap();
        assert!(aus.status.success());
        serde_json::from_slice::<Value>(&aus.stdout).unwrap()
    };
    let w = lauf(&["chain", "report", "--json", "--last", "1"]);
    assert_eq!(w["chains"][0]["run_id"], json!(a), "A startete zuletzt");
    assert_eq!(w["chains"][0]["started"], json!("2026-11-13T12:00:05Z"));
    // --since 12:00:03: nur A (B startete 12:00:02, wurde aber 12:00:01 eingereicht).
    let w = lauf(&[
        "chain",
        "report",
        "--json",
        "--since",
        "2026-11-13T12:00:03Z",
    ]);
    let ids: Vec<&str> = w["chains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [a.as_str()]);
    // --since 12:00:00,5: A (12:00:05) und B (12:00:02) liegen beide danach.
    let w = lauf(&[
        "chain",
        "report",
        "--json",
        "--since",
        "2026-11-13T12:00:00.5Z",
    ]);
    assert_eq!(w["chains"].as_array().unwrap().len(), 2);
}

#[test]
fn chain_status_started_ist_run_started_wie_im_bericht() {
    let f = Fix::neu();
    let id = format!("run_1{:031x}", 7);
    f.ev_ts(
        &id,
        "2026-11-13T12:00:00Z",
        Payload::TaskSubmitted(AuftragEingereicht {
            prompt: "x".to_owned(),
            parent_run_id: None,
            access: Some(ZugriffArt::Schreiben),
        }),
    );
    f.ev_ts(
        &id,
        "2026-11-13T12:00:05Z",
        Payload::RunStarted(Fix::gestartet("chain", None, None)),
    );
    let lauf = |args: &[&str]| {
        let aus = kalnor_cli(&f).args(args).output().unwrap();
        assert!(aus.status.success());
        serde_json::from_slice::<Value>(&aus.stdout).unwrap()
    };
    let status = lauf(&["chain", "status", &id, "--json"]);
    let bericht = lauf(&["chain", "report", &id, "--json"]);
    assert_eq!(status["started"], json!("2026-11-13T12:00:05Z"));
    assert_eq!(status["started"], bericht["chains"][0]["started"]);
}
