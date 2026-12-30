//! Event envelope and typed payloads of the event log.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::wert::Wert;

/// Event envelope: a single entry in the hash chain. The type lives only in
/// the payload variant; a mismatched pair is unrepresentable.
#[derive(Debug, Clone, PartialEq)]
pub struct Ereignis {
    /// Schema version of the event envelope.
    pub schema_version: u64,
    /// Run ID of the associated event chain.
    pub run_id: String,
    /// Zero-based sequential event number.
    pub seq: u64,
    /// Timestamp of the event (RFC 3339 UTC).
    pub ts: String,
    /// Actor that produced the event.
    pub actor_id: String,
    /// Typed event content; determines the `type` field value.
    pub payload: Payload,
    /// SHA-256 hash of the canonical predecessor event (or genesis hash).
    pub prev_hash: String,
}

impl Ereignis {
    /// Event type derived from the payload.
    #[must_use]
    pub fn typ(&self) -> EreignisTyp {
        self.payload.typ()
    }
}

impl Serialize for Ereignis {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        struct Umschlag<'a> {
            schema_version: u64,
            run_id: &'a str,
            seq: u64,
            ts: &'a str,
            #[serde(rename = "type")]
            typ: EreignisTyp,
            actor_id: &'a str,
            payload: &'a Payload,
            prev_hash: &'a str,
        }
        Umschlag {
            schema_version: self.schema_version,
            run_id: &self.run_id,
            seq: self.seq,
            ts: &self.ts,
            typ: self.typ(),
            actor_id: &self.actor_id,
            payload: &self.payload,
            prev_hash: &self.prev_hash,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Ereignis {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RohEreignis {
            schema_version: u64,
            run_id: String,
            seq: u64,
            ts: String,
            #[serde(rename = "type")]
            typ: EreignisTyp,
            actor_id: String,
            payload: Value,
            prev_hash: String,
        }

        let roh = RohEreignis::deserialize(deserializer)?;
        let payload = payload_fuer_typ(roh.typ, roh.payload).map_err(serde::de::Error::custom)?;
        Ok(Ereignis {
            schema_version: roh.schema_version,
            run_id: roh.run_id,
            seq: roh.seq,
            ts: roh.ts,
            actor_id: roh.actor_id,
            payload,
            prev_hash: roh.prev_hash,
        })
    }
}

fn payload_fuer_typ(typ: EreignisTyp, payload: Value) -> Result<Payload, serde_json::Error> {
    let ergebnis = match typ {
        EreignisTyp::RunStarted => Payload::RunStarted(serde_json::from_value(payload)?),
        EreignisTyp::AssistantText => Payload::AssistantText(serde_json::from_value(payload)?),
        EreignisTyp::ToolCall => Payload::ToolCall(serde_json::from_value(payload)?),
        EreignisTyp::ToolResult => Payload::ToolResult(serde_json::from_value(payload)?),
        EreignisTyp::Usage => Payload::Usage(serde_json::from_value(payload)?),
        EreignisTyp::RateLimit => Payload::RateLimit(serde_json::from_value(payload)?),
        EreignisTyp::QuotaObserved => Payload::QuotaObserved(serde_json::from_value(payload)?),
        EreignisTyp::RunFinished => Payload::RunFinished(serde_json::from_value(payload)?),
        EreignisTyp::Unknown => Payload::Unknown(serde_json::from_value(payload)?),
        EreignisTyp::RoutingDecision => Payload::RoutingDecision(serde_json::from_value(payload)?),
        EreignisTyp::TaskSubmitted => Payload::TaskSubmitted(serde_json::from_value(payload)?),
        EreignisTyp::RunResolved => Payload::RunResolved(serde_json::from_value(payload)?),
        EreignisTyp::ChangesApplied => Payload::ChangesApplied(serde_json::from_value(payload)?),
        EreignisTyp::ChangesDiscarded => {
            Payload::ChangesDiscarded(serde_json::from_value(payload)?)
        }
        EreignisTyp::ApprovalRequested => {
            Payload::ApprovalRequested(serde_json::from_value(payload)?)
        }
        EreignisTyp::ApprovalDecided => Payload::ApprovalDecided(serde_json::from_value(payload)?),
        EreignisTyp::ChainStarted => Payload::ChainStarted(serde_json::from_value(payload)?),
        EreignisTyp::ChainStepStarted => {
            Payload::ChainStepStarted(serde_json::from_value(payload)?)
        }
        EreignisTyp::ChainStepFinished => {
            Payload::ChainStepFinished(serde_json::from_value(payload)?)
        }
        EreignisTyp::ChainPlanAccepted => {
            Payload::ChainPlanAccepted(serde_json::from_value(payload)?)
        }
        EreignisTyp::ChainPlanRejected => {
            Payload::ChainPlanRejected(serde_json::from_value(payload)?)
        }
        EreignisTyp::CheckResult => Payload::CheckResult(serde_json::from_value(payload)?),
        EreignisTyp::ReviewRecorded => Payload::ReviewRecorded(serde_json::from_value(payload)?),
        EreignisTyp::ChainReady => Payload::ChainReady(serde_json::from_value(payload)?),
        EreignisTyp::ChainWait => Payload::ChainWait(serde_json::from_value(payload)?),
        EreignisTyp::ChainStepReset => Payload::ChainStepReset(serde_json::from_value(payload)?),
    };
    Ok(ergebnis)
}

/// New event without the fields assigned by storage.
///
/// `run_id`, `seq`, and `prev_hash` are set exclusively by the store.
#[derive(Debug, Clone, PartialEq)]
pub struct NeuesEreignis {
    /// Schema version of the event envelope.
    pub schema_version: u64,
    /// Timestamp of the event (RFC 3339 UTC).
    pub ts: String,
    /// Actor that produced the event.
    pub actor_id: String,
    /// Typed event content.
    pub payload: Payload,
}

impl NeuesEreignis {
    /// Event type derived from the payload.
    #[must_use]
    pub fn typ(&self) -> EreignisTyp {
        self.payload.typ()
    }
}

impl Serialize for NeuesEreignis {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        struct Umschlag<'a> {
            schema_version: u64,
            ts: &'a str,
            #[serde(rename = "type")]
            typ: EreignisTyp,
            actor_id: &'a str,
            payload: &'a Payload,
        }
        Umschlag {
            schema_version: self.schema_version,
            ts: &self.ts,
            typ: self.typ(),
            actor_id: &self.actor_id,
            payload: &self.payload,
        }
        .serialize(serializer)
    }
}

/// Event types defined by the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EreignisTyp {
    /// `run_started`: start of a run.
    RunStarted,
    /// `assistant_text`: text output from the model.
    AssistantText,
    /// `tool_call`: invocation of a tool.
    ToolCall,
    /// `tool_result`: result of a tool invocation.
    ToolResult,
    /// `usage`: token counters and cost.
    Usage,
    /// `rate_limit`: observed rate limit.
    RateLimit,
    /// `quota_observed`: queried quota status.
    QuotaObserved,
    /// `run_finished`: end of the run process.
    RunFinished,
    /// `unknown`: unrecognized raw line from a backend.
    Unknown,
    /// `routing_decision`: selection of a backend/model.
    RoutingDecision,
    /// `task_submitted`: submitted task prompt.
    TaskSubmitted,
    /// `run_resolved`: lifecycle decision for a run.
    RunResolved,
    /// `changes_applied`: changes applied from the working copy.
    ChangesApplied,
    /// `changes_discarded`: discarded working-copy changes.
    ChangesDiscarded,
    /// `approval_requested`: requested human approval.
    ApprovalRequested,
    /// `approval_decided`: recorded approval decision.
    ApprovalDecided,
    /// `chain_started`: start of a task chain.
    ChainStarted,
    /// `chain_step_started`: start of a chain step.
    ChainStepStarted,
    /// `chain_step_finished`: end of a chain step.
    ChainStepFinished,
    /// `chain_plan_accepted`: accepted chain plan.
    ChainPlanAccepted,
    /// `chain_plan_rejected`: rejected chain plan.
    ChainPlanRejected,
    /// `check_result`: result of a check command.
    CheckResult,
    /// `review_recorded`: recorded chain review.
    ReviewRecorded,
    /// `chain_ready`: final verdict of a chain.
    ChainReady,
    /// `chain_wait`: wait period after a provider failure.
    ChainWait,
    /// `chain_step_reset`: working-copy reset before a retry.
    ChainStepReset,
}

/// Typed payload; the variant matches the event type.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Payload {
    /// Payload for `run_started`.
    RunStarted(LaufGestartet),
    /// Payload for `assistant_text`.
    AssistantText(AssistentText),
    /// Payload for `tool_call`.
    ToolCall(WerkzeugAufruf),
    /// Payload for `tool_result`.
    ToolResult(WerkzeugErgebnis),
    /// Payload for `usage`.
    Usage(Nutzung),
    /// Payload for `rate_limit`.
    RateLimit(Ratenlimit),
    /// Payload for `quota_observed`.
    QuotaObserved(QuotaBeobachtet),
    /// Payload for `run_finished`.
    RunFinished(LaufBeendet),
    /// Payload for `unknown`.
    Unknown(Unbekannt),
    /// Payload for `routing_decision`.
    RoutingDecision(RoutingEntscheidung),
    /// Payload for `task_submitted`.
    TaskSubmitted(AuftragEingereicht),
    /// Payload for `run_resolved`.
    RunResolved(LaufAufgeloest),
    /// Payload for `changes_applied`.
    ChangesApplied(AenderungenAngewandt),
    /// Payload for `changes_discarded`.
    ChangesDiscarded(AenderungenVerworfen),
    /// Payload for `approval_requested`.
    ApprovalRequested(FreigabeAngefragt),
    /// Payload for `approval_decided`.
    ApprovalDecided(FreigabeEntschieden),
    /// Payload for `chain_started`.
    ChainStarted(KetteGestartet),
    /// Payload for `chain_step_started`.
    ChainStepStarted(KetteSchrittGestartet),
    /// Payload for `chain_step_finished`.
    ChainStepFinished(KetteSchrittBeendet),
    /// Payload for `chain_plan_accepted`.
    ChainPlanAccepted(KettePlanAngenommen),
    /// Payload for `chain_plan_rejected`.
    ChainPlanRejected(KettePlanAbgelehnt),
    /// Payload for `check_result`.
    CheckResult(PruefErgebnis),
    /// Payload for `review_recorded`.
    ReviewRecorded(ReviewAufgezeichnet),
    /// Payload for `chain_ready`.
    ChainReady(KetteBereit),
    /// Payload for `chain_wait`.
    ChainWait(KetteWartet),
    /// Payload for `chain_step_reset`.
    ChainStepReset(KetteSchrittZurueckgesetzt),
}

impl Payload {
    /// Event type of this variant.
    #[must_use]
    pub fn typ(&self) -> EreignisTyp {
        match self {
            Payload::RunStarted(_) => EreignisTyp::RunStarted,
            Payload::AssistantText(_) => EreignisTyp::AssistantText,
            Payload::ToolCall(_) => EreignisTyp::ToolCall,
            Payload::ToolResult(_) => EreignisTyp::ToolResult,
            Payload::Usage(_) => EreignisTyp::Usage,
            Payload::RateLimit(_) => EreignisTyp::RateLimit,
            Payload::QuotaObserved(_) => EreignisTyp::QuotaObserved,
            Payload::RunFinished(_) => EreignisTyp::RunFinished,
            Payload::Unknown(_) => EreignisTyp::Unknown,
            Payload::RoutingDecision(_) => EreignisTyp::RoutingDecision,
            Payload::TaskSubmitted(_) => EreignisTyp::TaskSubmitted,
            Payload::RunResolved(_) => EreignisTyp::RunResolved,
            Payload::ChangesApplied(_) => EreignisTyp::ChangesApplied,
            Payload::ChangesDiscarded(_) => EreignisTyp::ChangesDiscarded,
            Payload::ApprovalRequested(_) => EreignisTyp::ApprovalRequested,
            Payload::ApprovalDecided(_) => EreignisTyp::ApprovalDecided,
            Payload::ChainStarted(_) => EreignisTyp::ChainStarted,
            Payload::ChainStepStarted(_) => EreignisTyp::ChainStepStarted,
            Payload::ChainStepFinished(_) => EreignisTyp::ChainStepFinished,
            Payload::ChainPlanAccepted(_) => EreignisTyp::ChainPlanAccepted,
            Payload::ChainPlanRejected(_) => EreignisTyp::ChainPlanRejected,
            Payload::CheckResult(_) => EreignisTyp::CheckResult,
            Payload::ReviewRecorded(_) => EreignisTyp::ReviewRecorded,
            Payload::ChainReady(_) => EreignisTyp::ChainReady,
            Payload::ChainWait(_) => EreignisTyp::ChainWait,
            Payload::ChainStepReset(_) => EreignisTyp::ChainStepReset,
        }
    }
}

/// Logged quota query; values contain only normalized, secret-free provider
/// fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaBeobachtet {
    /// Backend ID of the queried provider.
    pub backend: String,
    /// Kind of observed quota data.
    pub kind: QuotaArt,
    /// Normalized, secret-free provider values.
    pub values: Value,
    /// Source of the observation.
    pub source: String,
    /// Observation time in Unix seconds.
    pub observed_at: u64,
}

/// Kind of observed quota reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaArt {
    /// Account balance.
    Balance,
    /// Time-window quota.
    Window,
}

/// Payload of `task_submitted`; preserves the prompt verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuftragEingereicht {
    /// Verbatim task prompt.
    pub prompt: String,
    /// Predecessor run of this conversation; absent on the first task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Access level of the run; absent in events before contract 0.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ZugriffArt>,
}

/// Access level of a run in the `task_submitted` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZugriffArt {
    /// No file access.
    #[serde(rename = "none")]
    Kein,
    /// Read-only tools.
    #[serde(rename = "read")]
    Lesen,
    /// Additionally allows write tools.
    #[serde(rename = "write")]
    Schreiben,
    /// Additionally allows command execution.
    #[serde(rename = "execute")]
    Ausfuehren,
}

/// Payload of `changes_applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AenderungenAngewandt {
    /// Session or working-copy key.
    pub session_id: String,
    /// Number of newly created files.
    pub files_new: u64,
    /// Number of modified files.
    pub files_changed: u64,
    /// Number of deleted files.
    pub files_deleted: u64,
    /// Total bytes applied.
    pub bytes: u64,
    /// Number of intentionally overridden conflicts.
    pub conflicts_overridden: u64,
    /// File list of the apply operation (contract 0.17.0, additive); absent in
    /// older events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<DateiEintrag>>,
    /// True when pending changes remain in the working copy after a partial
    /// apply (contract 0.24.0, additive); absent on full applies and older
    /// events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

/// A file entry in `changes_applied`/`changes_discarded` (contract 0.17.0).
/// `kind` is `new`, `changed`, or `deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateiEintrag {
    /// Relative file path within the working copy.
    pub path: String,
    /// Change kind (`new`, `changed`, or `deleted`).
    pub kind: String,
    /// File size in bytes.
    pub size: u64,
}

/// Payload of `changes_discarded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AenderungenVerworfen {
    /// Session or working-copy key.
    pub session_id: String,
    /// Number of discarded files.
    pub files: u64,
    /// File list of the discarded changes (contract 0.17.0, additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<DateiEintrag>>,
}

/// Payload of `approval_requested` (contract 0.16.0): a tool call awaits
/// human approval while the run is in `waiting_input`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreigabeAngefragt {
    /// Unique ID of the approval request.
    pub approval_id: String,
    /// `call_id` of the associated `tool_call`.
    pub call_id: String,
    /// Name of the MCP server.
    pub server: String,
    /// Name of the invoked tool.
    pub tool: String,
    /// Tool parameters passed in.
    pub input: Value,
}

/// Approval decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreigabeEntscheidung {
    /// Allow the tool call.
    Allow,
    /// Deny the tool call.
    Deny,
}

/// Payload of `approval_decided` (contract 0.16.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreigabeEntschieden {
    /// ID of the decided approval request.
    pub approval_id: String,
    /// Decision taken.
    pub decision: FreigabeEntscheidung,
    /// Who decided: `terminal`, `cli`, `web`, `timeout`, or `policy`.
    pub decided_by: String,
}

/// Payload of `run_started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufGestartet {
    /// Backend ID of the run.
    pub backend: String,
    /// Provider session ID, if known.
    pub session_id: Wert<String>,
    /// Model used, if known.
    pub model: Wert<String>,
    /// Working directory of the run, if known.
    pub cwd: Wert<String>,
    /// Local server (`local` backend), e.g., `strata`; absent before contract 0.14.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Kind of local server (`ollama`, `strata`, `lmstudio`, `llamacpp`, `openai`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_kind: Option<String>,
    /// Reasoning level of the run (`--reasoning`) so follow-up tasks inherit it; absent before contract 0.15.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Selected MCP servers for the run (provider backends only, only when selected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Vec<String>>,
    /// Servers with write tools allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_write: Option<Vec<String>>,
    /// Whether `--mcp-allow-risk` was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_risk: Option<bool>,
    /// Skill selection: `all`, `none`, or a list of names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Value>,
    /// Working-copy ID (`wc_` plus 32 hex chars) of a chain step run
    /// (contract 0.18.0); absent otherwise. Working-copy lookup prefers this
    /// ID, then `session_id` (see [`LaufGestartet::arbeitskopie_schluessel`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workcopy_id: Option<String>,
    /// Effective effort (`low|medium|high|xhigh|max`, contract 0.18.0);
    /// absent when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl LaufGestartet {
    /// Working-copy key for this run: `workcopy_id`, otherwise the known,
    /// non-empty `session_id`. Single source of truth for this lookup
    /// (`changes`, `apply`, `discard`, preview, results).
    #[must_use]
    pub fn arbeitskopie_schluessel(&self) -> Option<&str> {
        self.workcopy_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .or_else(|| {
                self.session_id
                    .bekannt()
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
            })
    }
}

/// Chain role (backend and model); `model` is `null` when the backend's
/// default model applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRolle {
    /// Backend ID for this role.
    pub backend: String,
    /// Model name or `None` for the backend default model.
    pub model: Option<String>,
    /// Optional effort level.
    pub effort: Option<String>,
}

/// Role assignment of a chain (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRollen {
    /// Role for the plan step.
    pub plan: KettenRolle,
    /// Role for the implementation step.
    pub implement: KettenRolle,
    /// Role for the review step.
    pub review: KettenRolle,
}

/// Router basis of a chain in `--route auto` mode (contract 0.19.0, additive):
/// policy, directory features, quota snapshot, and measurements used by the
/// router at startup. Absent in `fixed` mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRouter {
    /// `embedded` or `override`.
    pub policy_source: String,
    /// Canonical hash of the policy (`router.v1.json`).
    pub policy_sha256: String,
    /// Entries in the base tree (excluding ignored files).
    pub repo_files: u64,
    /// Total size of regular files in the base tree.
    pub repo_bytes: u64,
    /// `snapshot` or `not_queried`.
    pub quota_source: String,
    /// Quota status per backend (`ok`, `low`, `empty`, `exhausted`, `unknown`).
    pub quota_status: BTreeMap<String, String>,
    /// Number of chains from which measurements were collected.
    pub measured_chains: u64,
    /// API-equivalent budget in micro-USD; `null` when unbounded.
    pub budget_equiv_micro_usd: Option<u64>,
}

/// Payload of `chain_started` (contract 0.18.0; `router` optional from 0.19.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteGestartet {
    /// ID of the shared working copy.
    pub workcopy_id: String,
    /// SHA-256 of the check command set.
    pub check_set_sha256: String,
    /// SHA-256 of the base file tree.
    pub base_tree_sha256: String,
    /// Configured role assignment.
    pub roles: KettenRollen,
    /// Confidentiality class: `local`, `subscription`, or `external`.
    pub class: String,
    /// Optional budget in micro-USD.
    pub budget_micro_usd: Option<u64>,
    /// Maximum allowed repair rounds.
    pub max_repairs: u64,
    /// Present only in `--route auto` mode (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<KettenRouter>,
}

/// Step of a chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenSchritt {
    /// Planning step.
    Plan,
    /// Implementation step.
    Implement,
    /// Host check commands.
    Check,
    /// Independent review.
    Review,
    /// Repair step after findings.
    Repair,
}

/// Payload of `chain_step_started` (contract 0.18.0). `step_run_id` and
/// `grant_sha256` are `null` for the `check` step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittGestartet {
    /// Started chain step.
    pub step: KettenSchritt,
    /// Attempt number of the step.
    pub attempt: u64,
    /// Run ID of the step run; `None` for `check`.
    pub step_run_id: Option<String>,
    /// SHA-256 of the step grant; `None` for `check`.
    pub grant_sha256: Option<String>,
    /// Effective role of the step run (matching the step grant); only in
    /// `--route auto` mode and never for the `check` step (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_spec: Option<KettenRolle>,
}

/// Outcome of a chain step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenAusgang {
    /// Step completed successfully.
    Ok,
    /// Output did not satisfy the contract.
    InvalidOutput,
    /// Disallowed file path was touched.
    PathViolation,
    /// At least one check command failed.
    CheckFailed,
    /// Runtime or provider error.
    Error,
    /// Time limit exceeded.
    Timeout,
    /// Step was cancelled.
    Cancelled,
}

/// Payload of `chain_step_finished` (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittBeendet {
    /// Finished chain step.
    pub step: KettenSchritt,
    /// Attempt number of the step.
    pub attempt: u64,
    /// Run ID of the step run; `None` for `check`.
    pub step_run_id: Option<String>,
    /// SHA-256 of the step grant; `None` for `check`.
    pub grant_sha256: Option<String>,
    /// Outcome of the step.
    pub outcome: KettenAusgang,
    /// SHA-256 of the produced candidate, if any.
    pub candidate_sha256: Option<String>,
    /// For the `check` step: ignored entries removed from the working copy
    /// before checking (at most 100; present only when non-empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_removed: Option<Vec<String>>,
    /// Same as in `chain_step_started` (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_spec: Option<KettenRolle>,
    /// Failure class of the step run (contract 0.21.0, additive); present only
    /// on a failure with a known class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FehlerKlasse>,
}

/// Payload of `chain_wait` (contract 0.22.0): the chain waits after a failure
/// of class `class` on backend `backend` until `until`, then retries the same
/// entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteWartet {
    /// Affected chain step.
    pub step: KettenSchritt,
    /// Attempt number of the step.
    pub attempt: u64,
    /// Backend ID of the failed provider.
    pub backend: String,
    /// Failure class.
    pub class: FehlerKlasse,
    /// End of the wait period, RFC 3339 UTC.
    pub until: String,
}

/// Payload of `chain_step_reset` (contract 0.22.0): the failed implementer's
/// working copy was discarded before retrying; `files` counts discarded files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittZurueckgesetzt {
    /// Affected chain step.
    pub step: KettenSchritt,
    /// Attempt number of the step.
    pub attempt: u64,
    /// Number of discarded files.
    pub files: u64,
}

/// Payload of `chain_plan_accepted` (contract 0.18.0); `plan` is the
/// validated PlanTicket and `plan_sha256` is its canonical hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettePlanAngenommen {
    /// Canonical SHA-256 hash of the accepted plan.
    pub plan_sha256: String,
    /// Contract-validated `PlanTicket` document.
    pub plan: Value,
}

/// Payload of `chain_plan_rejected` (contract 0.18.0); `reason` is truncated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettePlanAbgelehnt {
    /// Truncated rejection reason.
    pub reason: String,
}

/// Payload of `check_result` (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruefErgebnis {
    /// Label of the check command.
    pub label: String,
    /// SHA-256 of the executed argument vector.
    pub argv_sha256: String,
    /// Process exit code, if exited normally.
    pub exit_code: Option<i64>,
    /// Termination signal, if killed by signal.
    pub signal: Option<String>,
    /// True if the command exceeded the time limit.
    pub timed_out: bool,
    /// SHA-256 of the captured output.
    pub output_sha256: String,
    /// True if the output was truncated.
    pub truncated: bool,
    /// Duration of the check command in milliseconds.
    pub duration_ms: u64,
    /// SHA-256 of the checked candidate.
    pub candidate_sha256: String,
}

/// Payload of `review_recorded` (contract 0.18.0); `review` is a
/// `chain_review` document (host- and contract-validated).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewAufgezeichnet {
    /// Host- and contract-validated `chain_review` document.
    pub review: Value,
}

/// Chain verdict in `chain_ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenUrteil {
    /// All check commands and the review passed.
    Pass,
    /// Review is clean with no configured check commands.
    PassUnchecked,
    /// Open defects or check failures remain.
    ChangesRemaining,
}

/// Payload of `chain_ready` (contract 0.18.0). For `changes_remaining`,
/// `note` states the reason (for example, an incomplete plan).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteBereit {
    /// Final verdict of the chain.
    pub verdict: KettenUrteil,
    /// SHA-256 of the produced candidate.
    pub candidate_sha256: String,
    /// Changed paths in the candidate.
    pub changed_paths: Vec<String>,
    /// Number of repair rounds executed.
    pub repairs: u64,
    /// Optional note, especially for `changes_remaining`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Payload of `assistant_text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistentText {
    /// Text output from the model.
    pub text: String,
    /// True when the text is the visible portion of an interrupted response
    /// (stream dropped after first content, run aborted); contract 0.25.0,
    /// additive. Absent on complete responses and older events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

/// Payload of `tool_call`; `input` is an arbitrary JSON object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugAufruf {
    /// Unique call ID to match with the result.
    pub call_id: String,
    /// Name of the invoked tool.
    pub name: String,
    /// Free-form parameter object for the tool call.
    pub input: Value,
}

/// Payload of `tool_result`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugErgebnis {
    /// Matching `call_id` from `tool_call`.
    pub call_id: String,
    /// Text output of the tool.
    pub output: String,
    /// Flag indicating whether the tool reported an error.
    pub is_error: Wert<bool>,
    /// Exit code of the tool, if applicable.
    pub exit_code: Wert<i64>,
    /// Contract 0.23.0: images forwarded by the gateway from the result to the
    /// model. References only, never image bytes. Absent when no images exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<BildVerweis>,
}

/// Reference to a stored image from a tool result (contract 0.23.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BildVerweis {
    /// One-based image index within the run.
    pub n: u32,
    /// File path relative to the data directory (`bilder/<run_id>/<n>.<png|jpg|webp>`).
    pub path: String,
    /// SHA-256 of the file (hex).
    pub sha256: String,
    /// File size in bytes.
    pub size: u64,
    /// `image/png`, `image/jpeg`, or `image/webp`.
    pub mime: String,
}

/// Token counters and cost of a `usage` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nutzung {
    /// Input tokens.
    pub input_tokens: Wert<u64>,
    /// Output tokens.
    pub output_tokens: Wert<u64>,
    /// Tokens read from cache.
    pub cache_read_tokens: Wert<u64>,
    /// Tokens written to cache.
    pub cache_write_tokens: Wert<u64>,
    /// Reasoning tokens.
    pub reasoning_tokens: Wert<u64>,
    /// Cost in micro-USD.
    pub cost_micro_usd: Wert<u64>,
    /// Model names involved.
    pub models: Vec<String>,
    /// Normalized provider of the physical request.
    pub provider: String,
    /// Provider request ID, if reported; basis for `dedupe_key`.
    pub provider_request_id: Wert<String>,
    /// Raw usage object from the backend, unmodified.
    pub raw: Value,
    /// Duration of the physical request at the provider in milliseconds;
    /// absent if not measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<Wert<u64>>,
}

/// Payload of `rate_limit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ratenlimit {
    /// Reported limit status.
    pub status: RatenlimitStatus,
    /// Window name, if known.
    pub window: Wert<String>,
    /// Window utilization in permille, if known.
    pub utilization: Wert<u64>,
    /// Reset time in Unix seconds, if known.
    pub resets_at: Wert<u64>,
}

/// Status of a `rate_limit` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatenlimitStatus {
    /// Request allowed.
    Allowed,
    /// Request allowed, limit approaching.
    AllowedWarning,
    /// Request rejected due to rate limit.
    Rejected,
    /// Status unknown.
    Unknown,
}

/// Payload of `run_finished`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufBeendet {
    /// Final status of the run.
    pub status: LaufEndStatus,
    /// Process exit code, if any.
    pub exit_code: Option<i64>,
    /// Termination signal, if any.
    pub signal: Option<String>,
    /// Additional status detail, if known.
    pub detail: Wert<String>,
    /// Backend-reported run cost in micro-USD, rounded to an integer at the
    /// boundary. Absent when no `result` with `total_cost_usd` was present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_micro_usd: Option<Wert<u64>>,
    /// Structured failure cause (contract 0.20.0, additive). Present only for
    /// `error` and `rate_limited`; absent for other outcomes and older runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<LaufFehler>,
}

/// Failure class of a failed run (contract 0.20.0). One class per run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FehlerKlasse {
    /// Overload, 5xx, network error, response timeout.
    Overloaded,
    /// Rate limit (429), retryable after a short wait.
    RateLimited,
    /// Subscription or daily window exhausted; resets at reset time.
    QuotaWindow,
    /// Balance exhausted or billing issue.
    Billing,
    /// Invalid key or unauthorized (401, 403).
    Auth,
    /// Input longer than the model's context window.
    ContextLength,
    /// Rejected by a provider content policy.
    Policy,
    /// Request rejected as invalid by provider (other 4xx).
    InvalidRequest,
    /// Everything else.
    Other,
}

impl FehlerKlasse {
    /// All classes in fixed order.
    pub const ALLE: [FehlerKlasse; 9] = [
        FehlerKlasse::Overloaded,
        FehlerKlasse::RateLimited,
        FehlerKlasse::QuotaWindow,
        FehlerKlasse::Billing,
        FehlerKlasse::Auth,
        FehlerKlasse::ContextLength,
        FehlerKlasse::Policy,
        FehlerKlasse::InvalidRequest,
        FehlerKlasse::Other,
    ];

    /// Name in the contract (snake_case).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FehlerKlasse::Overloaded => "overloaded",
            FehlerKlasse::RateLimited => "rate_limited",
            FehlerKlasse::QuotaWindow => "quota_window",
            FehlerKlasse::Billing => "billing",
            FehlerKlasse::Auth => "auth",
            FehlerKlasse::ContextLength => "context_length",
            FehlerKlasse::Policy => "policy",
            FehlerKlasse::InvalidRequest => "invalid_request",
            FehlerKlasse::Other => "other",
        }
    }

    /// Human-readable English summary for terminal, chat, and web UI.
    #[must_use]
    pub fn beschreibung(self) -> &'static str {
        match self {
            FehlerKlasse::Overloaded => "Provider overloaded or unreachable",
            FehlerKlasse::RateLimited => "Request rate limit reached",
            FehlerKlasse::QuotaWindow => "Quota window exhausted",
            FehlerKlasse::Billing => "Out of credit or billing issue",
            FehlerKlasse::Auth => "Invalid key or unauthorized",
            FehlerKlasse::ContextLength => "Input exceeds context window",
            FehlerKlasse::Policy => "Rejected by provider content policy",
            FehlerKlasse::InvalidRequest => "Request rejected as invalid by provider",
            FehlerKlasse::Other => "Other error",
        }
    }

    /// Parses the contract name.
    #[must_use]
    pub fn aus_name(name: &str) -> Option<FehlerKlasse> {
        FehlerKlasse::ALLE.into_iter().find(|k| k.name() == name)
    }
}

/// Structured failure cause in `run_finished.failure` (contract 0.20.0). Never
/// contains free-form provider text: `code` is a short, sanitized error code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufFehler {
    /// Classified failure kind.
    pub class: FehlerKlasse,
    /// Backend or provider ID (`claude`, `codex`, `deepseek`, ...).
    pub provider: String,
    /// Requested model.
    pub model: Wert<String>,
    /// HTTP status code of the failed response, if known.
    pub http_status: Wert<u16>,
    /// Provider error code (`[A-Za-z0-9_.:-]`, at most 48 characters).
    pub code: Wert<String>,
    /// Wait time requested by the provider in milliseconds.
    pub retry_after_ms: Wert<u64>,
    /// Reset time in Unix seconds (same as `rate_limit.resets_at`).
    pub resets_at: Wert<u64>,
}

impl LaufFehler {
    /// Failure cause with only class and provider; all other fields `unknown`.
    #[must_use]
    pub fn neu(class: FehlerKlasse, provider: &str) -> LaufFehler {
        LaufFehler {
            class,
            provider: provider.to_owned(),
            model: Wert::Unbekannt,
            http_status: Wert::Unbekannt,
            code: Wert::Unbekannt,
            retry_after_ms: Wert::Unbekannt,
            resets_at: Wert::Unbekannt,
        }
    }

    /// Sanitizes a provider error code for the event; anything invalid becomes
    /// `unknown` so no free text reaches the ledger. Conservative against keys:
    /// codes starting with key prefixes (`sk-`, `sk_`, `key-`, `Bearer`) or
    /// exceeding 48 characters are dropped; genuine provider codes are short
    /// identifiers.
    #[must_use]
    pub fn code_bereinigt(roh: Option<&str>) -> Wert<String> {
        match roh {
            Some(code)
                if !code.is_empty()
                    && code.len() <= 48
                    && !["sk-", "sk_", "key-", "key_", "bearer"]
                        .iter()
                        .any(|p| code.to_ascii_lowercase().starts_with(p))
                    && code.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')
                    }) =>
            {
                Wert::Bekannt(code.to_owned())
            }
            _ => Wert::Unbekannt,
        }
    }
}

/// Terminal status of a `run_finished` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaufEndStatus {
    /// Completed normally.
    Completed,
    /// Finished with error.
    Error,
    /// Stopped by rate limit.
    RateLimited,
    /// Terminated externally.
    Killed,
    /// Time limit exceeded.
    Timeout,
    /// Orphaned after process loss.
    Orphaned,
    /// Crashed unexpectedly.
    Crashed,
    /// Final status unknown.
    Unknown,
}

/// Payload of `unknown`; preserves the raw line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unbekannt {
    /// Backend ID that produced the line.
    pub backend: String,
    /// Reason the line could not be mapped.
    pub reason: String,
    /// Unmodified raw line.
    pub raw_line: String,
}

/// Payload of `run_resolved`; records a lifecycle decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufAufgeloest {
    /// New resolution state of the run.
    pub state: Aufloesungszustand,
    /// Reason for the decision.
    pub reason: String,
}

/// Target state of a `run_resolved` event. Contains only states reached by
/// decision rather than process exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Aufloesungszustand {
    /// Cancelled normally.
    Cancelled,
    /// Cancelled by the operator.
    CancelledByOperator,
    /// Marked as orphaned.
    Tombstoned,
    /// Replaced by a follow-up run.
    Superseded,
}

/// Reason for a chain routing decision (contract 0.21.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingAnlass {
    /// Initial role selection.
    Initial,
    /// Planner attempt 2 after invalid output.
    PlanRetry,
    /// Repair escalated one tier higher.
    Escalation,
    /// Same entry retried once more.
    Repeat,
    /// Fallback after a failure to another entry at the same tier.
    Sidestep,
    /// Resuming after a restart.
    Resume,
}

impl RoutingAnlass {
    /// Name in the contract (snake_case).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            RoutingAnlass::Initial => "initial",
            RoutingAnlass::PlanRetry => "plan_retry",
            RoutingAnlass::Escalation => "escalation",
            RoutingAnlass::Repeat => "repeat",
            RoutingAnlass::Sidestep => "sidestep",
            RoutingAnlass::Resume => "resume",
        }
    }
}

/// The failure that triggered a routing decision (contract 0.21.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NachAusfall {
    /// Step run that failed.
    pub step_run_id: String,
    /// Class of the failure.
    pub class: FehlerKlasse,
}

/// Payload of `routing_decision`. `basis` is `null` for a pinned chain role
/// (contract 0.19.0). `reason` and `after_failure` were added in contract
/// 0.21.0 and appear only on chain-router decisions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingEntscheidung {
    /// Step for the routing decision.
    pub step: Schritt,
    /// Task type used for selection.
    pub task_type: String,
    /// Candidates considered.
    pub candidates: Vec<String>,
    /// Excluded candidates with reasons.
    pub filtered_out: Vec<GefilterterKandidat>,
    /// Selected candidate, if any.
    pub chosen: Option<String>,
    /// Integer score per candidate.
    pub scores: BTreeMap<String, u64>,
    /// Scoring basis; `None` for a pinned chain role.
    pub basis: Option<Grundlage>,
    /// Version or hash of the routing policy.
    pub policy_version: String,
    /// Reason for the choice (contract 0.21.0); absent for single runs and older chains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RoutingAnlass>,
    /// Failure prompting this choice (contract 0.21.0); required for `sidestep`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_failure: Option<NachAusfall>,
}

/// Plan step of a `routing_decision` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schritt {
    /// Context gathering.
    Context,
    /// Planning.
    Plan,
    /// Implementation.
    Implement,
    /// Check.
    Check,
    /// Review.
    Review,
    /// Chain repair (contract 0.19.0).
    Repair,
    /// Compaction.
    Compact,
    /// Embedding.
    Embed,
    /// Vision analysis.
    Vision,
    /// Grading.
    Grade,
    /// Linting.
    Lint,
    /// Orchestration.
    Orchestrate,
    /// Image generation.
    Image,
    /// Video generation.
    Video,
    /// Audio generation.
    Audio,
}

/// A candidate excluded by filtering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GefilterterKandidat {
    /// Name of the excluded candidate.
    pub candidate: String,
    /// Reason for exclusion.
    pub reason: String,
}

/// Scoring basis for a routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grundlage {
    /// Decision is based on measured chain metrics.
    Measured,
    /// Decision uses the unmeasured initial start order.
    UnmeasuredStartOrder,
}

#[cfg(test)]
mod tests {
    use super::{
        AuftragEingereicht, Ereignis, FehlerKlasse, LaufBeendet, LaufFehler, Nutzung, Payload,
        RoutingEntscheidung, Wert,
    };

    #[test]
    fn usage_mit_kosten_rundtrip() {
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run-1",
            "seq": 5,
            "ts": "2026-11-08T10:00:05.000Z",
            "type": "usage",
            "actor_id": "runner",
            "payload": {
                "input_tokens": 12,
                "output_tokens": "unknown",
                "cache_read_tokens": 65000,
                "cache_write_tokens": 42000,
                "reasoning_tokens": "unknown",
                "cost_micro_usd": 41200,
                "models": ["claude-sonnet-5-5"],
                "provider": "anthropic",
                "provider_request_id": "msg_1",
                "raw": {"input": 12, "output": 340}
            },
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        let ereignis: Ereignis = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(
            ereignis.payload,
            Payload::Usage(Nutzung {
                cost_micro_usd: Wert::Bekannt(41200),
                ..
            })
        ));
        assert_eq!(serde_json::to_value(&ereignis).unwrap(), json);
    }

    #[test]
    fn task_submitted_bewahrt_den_prompt_woertlich() {
        let prompt = "Erste Zeile\nZweite \"Zeile\" \u{00e4}\u{00f6}\u{00fc} \u{1f600}";
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": 1,
            "ts": "2026-11-08T10:00:01.000Z",
            "type": "task_submitted",
            "actor_id": "runner",
            "payload": {
                "prompt": prompt
            },
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        let ereignis: Ereignis = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(
            &ereignis.payload,
            Payload::TaskSubmitted(AuftragEingereicht {
                prompt: gelesen,
                parent_run_id: None,
                access: None,
            })
                if gelesen == prompt
        ));
        assert_eq!(serde_json::to_value(&ereignis).unwrap(), json);
    }

    #[test]
    fn routing_wird_richtig_gelesen() {
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run-1",
            "seq": 1,
            "ts": "2026-11-08T10:00:01.000Z",
            "type": "routing_decision",
            "actor_id": "runner",
            "payload": {
                "step": "implement",
                "task_type": "code_change",
                "candidates": ["a"],
                "filtered_out": [],
                "chosen": "a",
                "scores": {"a": 800},
                "basis": "measured",
                "policy_version": "v"
            },
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        let ereignis: Ereignis = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(
            ereignis.payload,
            Payload::RoutingDecision(RoutingEntscheidung { ref chosen, .. })
                if chosen.as_deref() == Some("a")
        ));
        assert_eq!(serde_json::to_value(&ereignis).unwrap(), json);
    }

    /// Contract 0.19.0 is additive: events from 0.18.0 (without `router`, without
    /// `role_spec`, with `basis` set) read unchanged and serialize without the
    /// new fields, keeping `fixed`-mode chains byte-identical and readable by
    /// older readers. Conversely, the new fields round-trip losslessly.
    #[test]
    fn ketten_ereignisse_0_19_sind_additiv_zu_0_18() {
        let umschlag = |typ: &str, payload: serde_json::Value| {
            serde_json::json!({
                "schema_version": 0,
                "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "seq": 1,
                "ts": "2026-11-14T10:00:00.000Z",
                "type": typ,
                "actor_id": "chain-supervisor",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let rolle = serde_json::json!({"backend": "codex", "model": "gpt-6-luna", "effort": null});
        let start_alt = serde_json::json!({
            "workcopy_id": "wc_dddddddddddddddddddddddddddddddd",
            "check_set_sha256": "5".repeat(64), "base_tree_sha256": "6".repeat(64),
            "roles": {"plan": rolle, "implement": rolle, "review": rolle},
            "class": "subscription", "budget_micro_usd": null, "max_repairs": 1
        });
        let schritt_alt = serde_json::json!({
            "step": "repair", "attempt": 1,
            "step_run_id": "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "grant_sha256": "7".repeat(64)
        });
        let ende_alt = serde_json::json!({
            "step": "repair", "attempt": 1,
            "step_run_id": "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "grant_sha256": "7".repeat(64),
            "outcome": "ok", "candidate_sha256": null
        });
        let routing_alt = serde_json::json!({
            "step": "implement", "task_type": "cli.run", "candidates": ["claude"],
            "filtered_out": [], "chosen": "claude", "scores": {},
            "basis": "unmeasured_start_order", "policy_version": "start-0.2.0"
        });
        for (typ, alt) in [
            ("chain_started", start_alt.clone()),
            ("chain_step_started", schritt_alt.clone()),
            ("chain_step_finished", ende_alt.clone()),
            ("routing_decision", routing_alt),
        ] {
            let dokument = umschlag(typ, alt);
            let e: Ereignis = serde_json::from_value(dokument.clone()).unwrap();
            assert_eq!(serde_json::to_value(&e).unwrap(), dokument, "{typ}");
        }
        // New fields: router basis, role per step, repair with basis null.
        let mut start_neu = start_alt;
        start_neu["router"] = serde_json::json!({
            "policy_source": "embedded", "policy_sha256": "a".repeat(64),
            "repo_files": 5, "repo_bytes": 3120, "quota_source": "snapshot",
            "quota_status": {"codex": "ok"}, "measured_chains": 3,
            "budget_equiv_micro_usd": null
        });
        let mut schritt_neu = schritt_alt;
        schritt_neu["role_spec"] = rolle.clone();
        let mut ende_neu = ende_alt;
        ende_neu["role_spec"] = rolle;
        let routing_neu = serde_json::json!({
            "step": "repair", "task_type": "implement.routine",
            "candidates": ["codex:gpt-6-luna"], "filtered_out": [],
            "chosen": "codex:gpt-6-luna", "scores": {}, "basis": null,
            "policy_version": "a".repeat(64)
        });
        for (typ, neu) in [
            ("chain_started", start_neu),
            ("chain_step_started", schritt_neu),
            ("chain_step_finished", ende_neu),
            ("routing_decision", routing_neu),
        ] {
            let dokument = umschlag(typ, neu);
            let e: Ereignis = serde_json::from_value(dokument.clone()).unwrap();
            assert_eq!(serde_json::to_value(&e).unwrap(), dokument, "{typ}");
        }
    }

    #[test]
    fn typ_und_payload_muessen_zusammenpassen() {
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": 2,
            "ts": "2026-11-08T10:00:02.000Z",
            "type": "tool_call",
            "actor_id": "runner",
            "payload": {"text": "x"},
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(serde_json::from_value::<Ereignis>(json).is_err());
    }

    #[test]
    fn unbekanntes_umschlagfeld_wird_abgelehnt() {
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": 0,
            "ts": "2026-11-08T10:00:00.000Z",
            "type": "run_started",
            "actor_id": "runner",
            "payload": {"backend": "claude", "session_id": "s", "model": "m", "cwd": "/"},
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000",
            "extra": 1
        });
        assert!(serde_json::from_value::<Ereignis>(json).is_err());
    }

    #[test]
    fn negative_kosten_werden_abgelehnt() {
        let json = serde_json::json!({
            "schema_version": 0,
            "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "seq": 5,
            "ts": "2026-11-08T10:00:05.000Z",
            "type": "usage",
            "actor_id": "runner",
            "payload": {
                "input_tokens": 12,
                "output_tokens": "unknown",
                "cache_read_tokens": 65000,
                "cache_write_tokens": 42000,
                "reasoning_tokens": "unknown",
                "cost_micro_usd": -1,
                "models": ["claude-sonnet-5-5"],
                "provider": "anthropic",
                "provider_request_id": "msg_1",
                "raw": {"input": 12}
            },
            "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        assert!(serde_json::from_value::<Ereignis>(json).is_err());
    }

    /// Contract 0.20.0 is additive: `run_finished` from 0.19.0 (without `failure`)
    /// reads unchanged and serializes without the field; `failure` round-trips
    /// losslessly.
    #[test]
    fn run_finished_failure_0_20_ist_additiv_zu_0_19() {
        let umschlag = |payload: serde_json::Value| {
            serde_json::json!({
                "schema_version": 0,
                "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "seq": 6,
                "ts": "2026-11-14T10:00:00.000Z",
                "type": "run_finished",
                "actor_id": "claude-runner",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let alt = umschlag(serde_json::json!({
            "status": "error", "exit_code": 1, "signal": null, "detail": "http:429"
        }));
        let gelesen: Ereignis = serde_json::from_value(alt.clone()).unwrap();
        assert!(matches!(&gelesen.payload, Payload::RunFinished(b) if b.failure.is_none()));
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), alt);

        let neu = umschlag(serde_json::json!({
            "status": "rate_limited", "exit_code": 1, "signal": null, "detail": "x",
            "failure": {
                "class": "quota_window", "provider": "claude", "model": "unknown",
                "http_status": "unknown", "code": "unknown", "retry_after_ms": "unknown",
                "resets_at": 1_794_141_600_u64
            }
        }));
        let gelesen: Ereignis = serde_json::from_value(neu.clone()).unwrap();
        assert!(matches!(
            &gelesen.payload,
            Payload::RunFinished(LaufBeendet { failure: Some(f), .. })
                if f.class == FehlerKlasse::QuotaWindow && f.resets_at == Wert::Bekannt(1_794_141_600)
        ));
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), neu);
    }

    /// Contract 0.21.0 is additive: `routing_decision` and `chain_step_finished`
    /// from 0.20.0 (without `reason`, `after_failure`, `failure_class`) read
    /// unchanged and serialize without those fields; the new fields round-trip
    /// losslessly.
    #[test]
    fn ausweichen_0_21_ist_additiv_zu_0_20() {
        let umschlag = |typ: &str, payload: serde_json::Value| {
            serde_json::json!({
                "schema_version": 0,
                "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "seq": 3,
                "ts": "2026-11-14T10:00:00.000Z",
                "type": typ,
                "actor_id": "chain-supervisor",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let routing = |extra: serde_json::Value| {
            let mut p = serde_json::json!({
                "step": "review", "task_type": "review.hard", "candidates": ["codex:x"],
                "filtered_out": [], "chosen": "codex:x", "scores": {},
                "basis": "unmeasured_start_order", "policy_version": "p"
            });
            if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            umschlag("routing_decision", p)
        };
        let alt = routing(serde_json::json!({}));
        let gelesen: Ereignis = serde_json::from_value(alt.clone()).unwrap();
        assert!(matches!(
            &gelesen.payload,
            Payload::RoutingDecision(RoutingEntscheidung {
                reason: None,
                after_failure: None,
                ..
            })
        ));
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), alt);

        let neu = routing(serde_json::json!({
            "reason": "sidestep",
            "after_failure": {"step_run_id": "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "class": "billing"}
        }));
        let gelesen: Ereignis = serde_json::from_value(neu.clone()).unwrap();
        assert!(matches!(
            &gelesen.payload,
            Payload::RoutingDecision(RoutingEntscheidung {
                reason: Some(super::RoutingAnlass::Sidestep),
                after_failure: Some(super::NachAusfall {
                    class: FehlerKlasse::Billing,
                    ..
                }),
                ..
            })
        ));
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), neu);

        let ende = |extra: serde_json::Value| {
            let mut p = serde_json::json!({
                "step": "implement", "attempt": 1, "step_run_id": "run_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "grant_sha256": null, "outcome": "error", "candidate_sha256": null
            });
            if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            umschlag("chain_step_finished", p)
        };
        for (json, klasse) in [
            (ende(serde_json::json!({})), None),
            (
                ende(serde_json::json!({"failure_class": "context_length"})),
                Some(FehlerKlasse::ContextLength),
            ),
        ] {
            let gelesen: Ereignis = serde_json::from_value(json.clone()).unwrap();
            assert!(matches!(
                &gelesen.payload,
                Payload::ChainStepFinished(b) if b.failure_class == klasse
            ));
            assert_eq!(serde_json::to_value(&gelesen).unwrap(), json);
        }
    }

    /// Contract 0.22.0: `chain_wait` and `chain_step_reset` are new event types;
    /// chains without them stay unchanged, and the new payloads round-trip
    /// losslessly while rejecting unknown fields.
    #[test]
    fn ausfallpfad_0_22_ereignisse_laufen_verlustfrei() {
        let umschlag = |typ: &str, payload: serde_json::Value| {
            serde_json::json!({
                "schema_version": 0,
                "run_id": "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "seq": 3,
                "ts": "2026-11-14T10:00:00.000Z",
                "type": typ,
                "actor_id": "chain-supervisor",
                "payload": payload,
                "prev_hash": "0000000000000000000000000000000000000000000000000000000000000000"
            })
        };
        let wait = umschlag(
            "chain_wait",
            serde_json::json!({"step": "plan", "attempt": 1, "backend": "deepseek",
                "class": "rate_limited", "until": "2026-11-14T10:01:00.000Z"}),
        );
        let gelesen: Ereignis = serde_json::from_value(wait.clone()).unwrap();
        assert!(matches!(
            &gelesen.payload,
            Payload::ChainWait(super::KetteWartet {
                class: FehlerKlasse::RateLimited,
                ..
            })
        ));
        assert_eq!(gelesen.payload.typ(), super::EreignisTyp::ChainWait);
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), wait);
        let reset = umschlag(
            "chain_step_reset",
            serde_json::json!({"step": "implement", "attempt": 1, "files": 3}),
        );
        let gelesen: Ereignis = serde_json::from_value(reset.clone()).unwrap();
        assert!(matches!(
            &gelesen.payload,
            Payload::ChainStepReset(super::KetteSchrittZurueckgesetzt { files: 3, .. })
        ));
        assert_eq!(serde_json::to_value(&gelesen).unwrap(), reset);
        let fremd = umschlag(
            "chain_step_reset",
            serde_json::json!({"step": "implement", "attempt": 1, "files": 3, "x": 1}),
        );
        assert!(serde_json::from_value::<Ereignis>(fremd).is_err());
    }

    #[test]
    fn fehlerklassen_namen_und_code_bereinigung() {
        for klasse in FehlerKlasse::ALLE {
            assert_eq!(FehlerKlasse::aus_name(klasse.name()), Some(klasse));
            assert_eq!(
                serde_json::to_value(klasse).unwrap(),
                serde_json::json!(klasse.name())
            );
        }
        assert_eq!(
            LaufFehler::code_bereinigt(Some("rate_limit.error:429")),
            Wert::Bekannt("rate_limit.error:429".to_owned())
        );
        assert_eq!(LaufFehler::code_bereinigt(Some("a b")), Wert::Unbekannt);
        assert_eq!(
            LaufFehler::code_bereinigt(Some(&"x".repeat(65))),
            Wert::Unbekannt
        );
        assert_eq!(LaufFehler::code_bereinigt(None), Wert::Unbekannt);
    }
}
