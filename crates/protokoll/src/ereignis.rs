//! Ereignis-Umschlag und typisierte Payloads des Ereignisprotokolls.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::wert::Wert;

/// Ereignis-Umschlag: ein einzelner Eintrag der Hash-Kette. Der Typ steckt
/// nur in der Payload-Variante; ein unpassendes Paar ist nicht darstellbar.
#[derive(Debug, Clone, PartialEq)]
pub struct Ereignis {
    pub schema_version: u64,
    pub run_id: String,
    pub seq: u64,
    pub ts: String,
    pub actor_id: String,
    pub payload: Payload,
    pub prev_hash: String,
}

impl Ereignis {
    /// Ereignistyp, abgeleitet aus dem Payload.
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
        let payload = match roh.typ {
            EreignisTyp::RunStarted => Payload::RunStarted(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::AssistantText => Payload::AssistantText(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ToolCall => Payload::ToolCall(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ToolResult => Payload::ToolResult(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::Usage => Payload::Usage(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::RateLimit => Payload::RateLimit(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::QuotaObserved => Payload::QuotaObserved(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::RunFinished => Payload::RunFinished(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::Unknown => Payload::Unknown(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::RoutingDecision => Payload::RoutingDecision(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::TaskSubmitted => Payload::TaskSubmitted(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::RunResolved => Payload::RunResolved(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChangesApplied => Payload::ChangesApplied(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChangesDiscarded => Payload::ChangesDiscarded(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ApprovalRequested => Payload::ApprovalRequested(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ApprovalDecided => Payload::ApprovalDecided(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainStarted => Payload::ChainStarted(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainStepStarted => Payload::ChainStepStarted(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainStepFinished => Payload::ChainStepFinished(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainPlanAccepted => Payload::ChainPlanAccepted(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainPlanRejected => Payload::ChainPlanRejected(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::CheckResult => Payload::CheckResult(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ReviewRecorded => Payload::ReviewRecorded(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainReady => Payload::ChainReady(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainWait => Payload::ChainWait(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
            EreignisTyp::ChainStepReset => Payload::ChainStepReset(
                serde_json::from_value(roh.payload).map_err(serde::de::Error::custom)?,
            ),
        };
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

/// Neues Ereignis ohne die vom Speicher vergebenen Felder.
///
/// `run_id`, `seq` und `prev_hash` setzt ausschliesslich der Speicher.
#[derive(Debug, Clone, PartialEq)]
pub struct NeuesEreignis {
    pub schema_version: u64,
    pub ts: String,
    pub actor_id: String,
    pub payload: Payload,
}

impl NeuesEreignis {
    /// Ereignistyp, abgeleitet aus dem Payload.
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

/// Die Ereignistypen des Vertrags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EreignisTyp {
    RunStarted,
    AssistantText,
    ToolCall,
    ToolResult,
    Usage,
    RateLimit,
    QuotaObserved,
    RunFinished,
    Unknown,
    RoutingDecision,
    TaskSubmitted,
    RunResolved,
    ChangesApplied,
    ChangesDiscarded,
    ApprovalRequested,
    ApprovalDecided,
    ChainStarted,
    ChainStepStarted,
    ChainStepFinished,
    ChainPlanAccepted,
    ChainPlanRejected,
    CheckResult,
    ReviewRecorded,
    ChainReady,
    ChainWait,
    ChainStepReset,
}

/// Typisierter Payload; die Variante entspricht dem Ereignistyp.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Payload {
    RunStarted(LaufGestartet),
    AssistantText(AssistentText),
    ToolCall(WerkzeugAufruf),
    ToolResult(WerkzeugErgebnis),
    Usage(Nutzung),
    RateLimit(Ratenlimit),
    QuotaObserved(QuotaBeobachtet),
    RunFinished(LaufBeendet),
    Unknown(Unbekannt),
    RoutingDecision(RoutingEntscheidung),
    TaskSubmitted(AuftragEingereicht),
    RunResolved(LaufAufgeloest),
    ChangesApplied(AenderungenAngewandt),
    ChangesDiscarded(AenderungenVerworfen),
    ApprovalRequested(FreigabeAngefragt),
    ApprovalDecided(FreigabeEntschieden),
    ChainStarted(KetteGestartet),
    ChainStepStarted(KetteSchrittGestartet),
    ChainStepFinished(KetteSchrittBeendet),
    ChainPlanAccepted(KettePlanAngenommen),
    ChainPlanRejected(KettePlanAbgelehnt),
    CheckResult(PruefErgebnis),
    ReviewRecorded(ReviewAufgezeichnet),
    ChainReady(KetteBereit),
    ChainWait(KetteWartet),
    ChainStepReset(KetteSchrittZurueckgesetzt),
}

impl Payload {
    /// Ereignistyp dieser Variante.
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

/// Protokollierte Abfrage eines Kontingents; Werte enthalten ausschliesslich
/// normalisierte, geheimnisfreie Anbieterfelder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaBeobachtet {
    pub backend: String,
    pub kind: QuotaArt,
    pub values: Value,
    pub source: String,
    pub observed_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaArt {
    Balance,
    Window,
}

/// Payload von `task_submitted`; bewahrt den Auftrag woertlich.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuftragEingereicht {
    pub prompt: String,
    /// Vorgaenger-Lauf dieser Unterhaltung; fehlt beim ersten Auftrag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Zugriffsstufe des Laufs; fehlt bei Ereignissen vor contract 0.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ZugriffArt>,
}

/// Zugriffsstufe eines Laufs im `task_submitted`-Ereignis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZugriffArt {
    /// Kein Dateizugriff.
    #[serde(rename = "none")]
    Kein,
    /// Nur lesende Werkzeuge.
    #[serde(rename = "read")]
    Lesen,
    /// Zusaetzlich schreibende Werkzeuge.
    #[serde(rename = "write")]
    Schreiben,
    /// Zusaetzlich Befehlsausfuehrung.
    #[serde(rename = "execute")]
    Ausfuehren,
}

/// Payload von `changes_applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AenderungenAngewandt {
    pub session_id: String,
    pub files_new: u64,
    pub files_changed: u64,
    pub files_deleted: u64,
    pub bytes: u64,
    pub conflicts_overridden: u64,
    /// Dateiliste der Uebernahme (contract 0.17.0, additiv); alte Ereignisse
    /// haben sie nicht.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<DateiEintrag>>,
    /// True, wenn nach einer Teiluebernahme noch offene Aenderungen in der
    /// Arbeitskopie verbleiben (contract 0.24.0, additiv); fehlt bei
    /// vollstaendiger Uebernahme und Altereignissen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

/// Eine Datei in `changes_applied`/`changes_discarded` (contract 0.17.0).
/// `kind` ist `new`, `changed` oder `deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DateiEintrag {
    pub path: String,
    pub kind: String,
    pub size: u64,
}

/// Payload von `changes_discarded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AenderungenVerworfen {
    pub session_id: String,
    pub files: u64,
    /// Dateiliste der verworfenen Aenderungen (contract 0.17.0, additiv).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<DateiEintrag>>,
}

/// Payload von `approval_requested` (contract 0.16.0): ein Werkzeugaufruf
/// wartet auf die Freigabe durch einen Menschen; der Lauf steht in `waiting_input`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreigabeAngefragt {
    pub approval_id: String,
    /// `call_id` des zugehoerigen `tool_call`.
    pub call_id: String,
    pub server: String,
    pub tool: String,
    pub input: Value,
}

/// Entscheidung zu einer Freigabe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreigabeEntscheidung {
    Allow,
    Deny,
}

/// Payload von `approval_decided` (contract 0.16.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreigabeEntschieden {
    pub approval_id: String,
    pub decision: FreigabeEntscheidung,
    /// Wer entschieden hat: `terminal`, `cli`, `web`, `timeout` oder `policy`.
    pub decided_by: String,
}

/// Payload von `run_started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufGestartet {
    pub backend: String,
    pub session_id: Wert<String>,
    pub model: Wert<String>,
    pub cwd: Wert<String>,
    /// Lokaler Server (Backend `local`), z. B. `strata`; fehlt vor contract 0.14.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Art des lokalen Servers (`ollama`, `strata`, `lmstudio`, `llamacpp`, `openai`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_kind: Option<String>,
    /// Reasoning-Stufe des Laufs (`--reasoning`), damit Folgeauftraege sie erben; fehlt vor contract 0.15.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Gewaehlte MCP-Server des Laufs (nur Provider-Backends, nur wenn gewaehlt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Vec<String>>,
    /// Server mit erlaubten schreibenden Werkzeugen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_write: Option<Vec<String>>,
    /// `--mcp-allow-risk` war gesetzt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_risk: Option<bool>,
    /// Skill-Auswahl: `all`, `none` oder eine Liste von Namen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Value>,
    /// Arbeitskopie-ID (`wc_` plus 32 Hex) eines Schrittlaufs einer Kette
    /// (contract 0.18.0); fehlt sonst. Aufloesung der Arbeitskopie: zuerst
    /// diese ID, sonst `session_id` (siehe [`LaufGestartet::arbeitskopie_schluessel`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workcopy_id: Option<String>,
    /// Tatsaechlich gesetzter Effort (`low|medium|high|xhigh|max`, contract 0.18.0);
    /// fehlt, wenn keiner gesetzt war.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl LaufGestartet {
    /// Schluessel der Arbeitskopie dieses Laufs: `workcopy_id`, sonst die
    /// bekannte, nicht leere `session_id`. Die einzige Stelle, die das
    /// entscheidet (`changes`, `apply`, `discard`, Vorschau, Ergebnisse).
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

/// Rolle einer Kette (Backend und Modell); `model` ist `null`, wenn das
/// Standardmodell des Backends gilt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRolle {
    pub backend: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Rollenbelegung einer Kette (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRollen {
    pub plan: KettenRolle,
    pub implement: KettenRolle,
    pub review: KettenRolle,
}

/// Router-Grundlage einer Kette im Modus `--route auto` (contract 0.19.0, additiv):
/// Politik, Ordnermerkmale, Kontingent-Snapshot und Messwerte, mit denen der Router
/// beim Start rechnet. Fehlt im Modus `fixed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettenRouter {
    /// `embedded` oder `override`.
    pub policy_source: String,
    /// Kanonischer Hash der Politik (`router.v1.json`).
    pub policy_sha256: String,
    /// Eintraege des Basis-Baums (ohne Ignoriertes).
    pub repo_files: u64,
    /// Summe der Groessen regulaerer Dateien des Basis-Baums.
    pub repo_bytes: u64,
    /// `snapshot` oder `not_queried`.
    pub quota_source: String,
    /// Kontingentstatus je Backend (`ok`, `low`, `empty`, `exhausted`, `unknown`).
    pub quota_status: BTreeMap<String, String>,
    /// Zahl der Ketten, aus denen die Messwerte stammen.
    pub measured_chains: u64,
    /// Budget auf den API-Gegenwert in Mikro-USD; `null` ohne Budget.
    pub budget_equiv_micro_usd: Option<u64>,
}

/// Payload von `chain_started` (contract 0.18.0; `router` ab 0.19.0, optional).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteGestartet {
    pub workcopy_id: String,
    pub check_set_sha256: String,
    pub base_tree_sha256: String,
    pub roles: KettenRollen,
    /// Vertraulichkeitsklasse: `local`, `subscription` oder `external`.
    pub class: String,
    pub budget_micro_usd: Option<u64>,
    pub max_repairs: u64,
    /// Nur im Modus `--route auto` (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<KettenRouter>,
}

/// Schritt einer Kette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenSchritt {
    Plan,
    Implement,
    Check,
    Review,
    Repair,
}

/// Payload von `chain_step_started` (contract 0.18.0). `step_run_id` und
/// `grant_sha256` sind beim Schritt `check` `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittGestartet {
    pub step: KettenSchritt,
    pub attempt: u64,
    pub step_run_id: Option<String>,
    pub grant_sha256: Option<String>,
    /// Tatsaechliche Rolle des Schrittlaufs (wie die Schrittfreigabe); nur im Modus
    /// `--route auto` und nie beim Schritt `check` (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_spec: Option<KettenRolle>,
}

/// Ergebnis eines Kettenschritts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenAusgang {
    Ok,
    InvalidOutput,
    PathViolation,
    CheckFailed,
    Error,
    Timeout,
    Cancelled,
}

/// Payload von `chain_step_finished` (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittBeendet {
    pub step: KettenSchritt,
    pub attempt: u64,
    pub step_run_id: Option<String>,
    pub grant_sha256: Option<String>,
    pub outcome: KettenAusgang,
    pub candidate_sha256: Option<String>,
    /// Beim Schritt `check`: die vor dem Pruefen aus der Arbeitskopie entfernten
    /// ignorierten Eintraege (hoechstens 100; nur wenn es welche gab).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_removed: Option<Vec<String>>,
    /// Wie bei `chain_step_started` (contract 0.19.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_spec: Option<KettenRolle>,
    /// Fehlerklasse des Schrittlaufs (contract 0.21.0, additiv); nur bei einem Ausfall mit
    /// bekannter Klasse, fehlt sonst.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FehlerKlasse>,
}

/// Payload von `chain_wait` (contract 0.22.0): die Kette wartet nach einem Ausfall der Klasse
/// `class` des Backends `backend` bis `until`, dann folgt derselbe Eintrag noch einmal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteWartet {
    pub step: KettenSchritt,
    pub attempt: u64,
    pub backend: String,
    pub class: FehlerKlasse,
    /// Ende der Wartezeit, RFC 3339 UTC.
    pub until: String,
}

/// Payload von `chain_step_reset` (contract 0.22.0): die Arbeitskopie des gescheiterten
/// Umsetzers wurde vor dem neuen Versuch verworfen; `files` zaehlt die verworfenen Dateien.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteSchrittZurueckgesetzt {
    pub step: KettenSchritt,
    pub attempt: u64,
    pub files: u64,
}

/// Payload von `chain_plan_accepted` (contract 0.18.0); `plan` ist das
/// gepruefte PlanTicket, `plan_sha256` dessen kanonischer Hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettePlanAngenommen {
    pub plan_sha256: String,
    pub plan: Value,
}

/// Payload von `chain_plan_rejected` (contract 0.18.0); `reason` ist gekuerzt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KettePlanAbgelehnt {
    pub reason: String,
}

/// Payload von `check_result` (contract 0.18.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruefErgebnis {
    pub label: String,
    pub argv_sha256: String,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub timed_out: bool,
    pub output_sha256: String,
    pub truncated: bool,
    pub duration_ms: u64,
    pub candidate_sha256: String,
}

/// Payload von `review_recorded` (contract 0.18.0); `review` ist ein
/// `chain_review`-Dokument (host- und vertragsgeprueft).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewAufgezeichnet {
    pub review: Value,
}

/// Urteil der Kette in `chain_ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KettenUrteil {
    Pass,
    PassUnchecked,
    ChangesRemaining,
}

/// Payload von `chain_ready` (contract 0.18.0). `note` benennt bei
/// `changes_remaining` den Grund (etwa einen unvollstaendigen Plan).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KetteBereit {
    pub verdict: KettenUrteil,
    pub candidate_sha256: String,
    pub changed_paths: Vec<String>,
    pub repairs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Payload von `assistant_text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistentText {
    pub text: String,
    /// True, wenn der Text der sichtbare Teil einer abgebrochenen Antwort ist (Strom nach
    /// dem ersten Inhalt abgerissen, Lauf abgebrochen); contract 0.25.0, additiv. Fehlt bei
    /// vollstaendigen Antworten und Altereignissen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

/// Payload von `tool_call`; `input` ist ein freies Objekt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugAufruf {
    pub call_id: String,
    pub name: String,
    pub input: Value,
}

/// Payload von `tool_result`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WerkzeugErgebnis {
    pub call_id: String,
    pub output: String,
    pub is_error: Wert<bool>,
    pub exit_code: Wert<i64>,
    /// Contract 0.23.0: Bilder, die das Gateway aus dem Ergebnis an das Modell weitergegeben
    /// hat. Nur Verweise, nie die Bilddaten. Fehlt bei Ergebnissen ohne Bild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<BildVerweis>,
}

/// Verweis auf ein abgelegtes Bild eines Werkzeugergebnisses (contract 0.23.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BildVerweis {
    /// Nummer des Bildes im Lauf (ab 1).
    pub n: u32,
    /// Pfad der Datei relativ zum Datenordner (`bilder/<run_id>/<n>.<png|jpg|webp>`).
    pub path: String,
    /// SHA-256 der Datei (Hex).
    pub sha256: String,
    /// Groesse der Datei in Bytes.
    pub size: u64,
    /// `image/png`, `image/jpeg` oder `image/webp`.
    pub mime: String,
}

/// Token-Zaehler und Kosten eines `usage`-Ereignisses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nutzung {
    pub input_tokens: Wert<u64>,
    pub output_tokens: Wert<u64>,
    pub cache_read_tokens: Wert<u64>,
    pub cache_write_tokens: Wert<u64>,
    pub reasoning_tokens: Wert<u64>,
    pub cost_micro_usd: Wert<u64>,
    pub models: Vec<String>,
    /// Normalisierter Anbieter der physischen Anfrage.
    pub provider: String,
    /// Anbieter-Request-ID, falls gemeldet; Grundlage des `dedupe_key`.
    pub provider_request_id: Wert<String>,
    /// Usage-Rohobjekt des Backends, unveraendert.
    pub raw: Value,
    /// Dauer der physischen Anfrage beim Anbieter in Millisekunden; fehlt,
    /// wenn sie nicht gemessen wurde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<Wert<u64>>,
}

/// Payload von `rate_limit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ratenlimit {
    pub status: RatenlimitStatus,
    pub window: Wert<String>,
    pub utilization: Wert<u64>,
    pub resets_at: Wert<u64>,
}

/// Status eines `rate_limit`-Ereignisses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatenlimitStatus {
    Allowed,
    AllowedWarning,
    Rejected,
    Unknown,
}

/// Payload von `run_finished`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufBeendet {
    pub status: LaufEndStatus,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub detail: Wert<String>,
    /// Vom Backend gemeldete Laufkosten in Mikro-USD, an der Grenze ganzzahlig
    /// gerundet. Fehlt, wenn kein `result` mit `total_cost_usd` vorlag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_micro_usd: Option<Wert<u64>>,
    /// Strukturierte Fehlerursache (contract 0.20.0, additiv). Nur bei `error` und
    /// `rate_limited`; fehlt bei allen anderen Ausgaengen und in aelteren Laeufen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<LaufFehler>,
}

/// Fehlerklasse eines gescheiterten Laufs (contract 0.20.0). Eine Klasse je Lauf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FehlerKlasse {
    /// Ueberlast, 5xx, Netzfehler, Antwort-Timeout.
    Overloaded,
    /// Rate-Limit (429), nach kurzer Wartezeit wieder moeglich.
    RateLimited,
    /// Abo- oder Tagesfenster erschoepft; Reset erst zur Reset-Zeit.
    QuotaWindow,
    /// Guthaben leer oder Zahlungsproblem.
    Billing,
    /// Schluessel ungueltig oder nicht berechtigt (401, 403).
    Auth,
    /// Eingabe laenger als das Kontextfenster des Modells.
    ContextLength,
    /// Ablehnung durch eine Inhaltsregel des Anbieters.
    Policy,
    /// Anfrage vom Anbieter als ungueltig abgelehnt (uebrige 4xx).
    InvalidRequest,
    /// Alles uebrige.
    Other,
}

impl FehlerKlasse {
    /// Alle Klassen in fester Reihenfolge.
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

    /// Name im Vertrag (snake_case).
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

    /// Verstaendliche deutsche Kurzbeschreibung fuer Terminal, Chat und Web.
    #[must_use]
    pub fn beschreibung(self) -> &'static str {
        match self {
            FehlerKlasse::Overloaded => "Anbieter überlastet oder nicht erreichbar",
            FehlerKlasse::RateLimited => "Anfragegrenze erreicht (Rate-Limit)",
            FehlerKlasse::QuotaWindow => "Kontingentfenster erschöpft",
            FehlerKlasse::Billing => "Guthaben leer oder Abrechnungsproblem",
            FehlerKlasse::Auth => "Schlüssel ungültig oder nicht berechtigt",
            FehlerKlasse::ContextLength => "Eingabe länger als das Kontextfenster",
            FehlerKlasse::Policy => "Vom Anbieter durch eine Inhaltsregel abgelehnt",
            FehlerKlasse::InvalidRequest => "Anfrage vom Anbieter als ungültig abgelehnt",
            FehlerKlasse::Other => "Sonstiger Fehler",
        }
    }

    /// Liest den Vertragsnamen.
    #[must_use]
    pub fn aus_name(name: &str) -> Option<FehlerKlasse> {
        FehlerKlasse::ALLE.into_iter().find(|k| k.name() == name)
    }
}

/// Strukturierte Fehlerursache in `run_finished.failure` (contract 0.20.0). Enthaelt nie
/// Freitext des Anbieters: `code` ist ein kurzer, bereinigter Fehlercode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufFehler {
    pub class: FehlerKlasse,
    /// Backend bzw. Anbieter-ID (`claude`, `codex`, `deepseek`, ...).
    pub provider: String,
    /// Angefordertes Modell.
    pub model: Wert<String>,
    pub http_status: Wert<u16>,
    /// Fehlercode des Anbieters (`[A-Za-z0-9_.:-]`, hoechstens 48 Zeichen).
    pub code: Wert<String>,
    /// Vom Anbieter genannte Wartezeit in Millisekunden.
    pub retry_after_ms: Wert<u64>,
    /// Reset-Zeitpunkt in Unix-Sekunden (wie `rate_limit.resets_at`).
    pub resets_at: Wert<u64>,
}

impl LaufFehler {
    /// Fehlerursache mit nur Klasse und Anbieter; alles andere `unknown`.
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

    /// Bereinigt einen Anbieter-Fehlercode fuer das Ereignis; alles Unpassende ist
    /// `unknown`, damit kein Freitext ins Ledger gelangt. Konservativ gegen Schluessel: Codes
    /// mit Schluesselpraefix (`sk-`, `sk_`, `key-`, `Bearer`) oder ueber 48 Zeichen werden
    /// verworfen; echte Anbietercodes sind kurze Bezeichner.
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

/// Endstatus eines `run_finished`-Ereignisses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaufEndStatus {
    Completed,
    Error,
    RateLimited,
    Killed,
    Timeout,
    Orphaned,
    Crashed,
    Unknown,
}

/// Payload von `unknown`; bewahrt die Rohzeile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unbekannt {
    pub backend: String,
    pub reason: String,
    pub raw_line: String,
}

/// Payload von `run_resolved`; protokolliert eine Lebenszyklus-Entscheidung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaufAufgeloest {
    pub state: Aufloesungszustand,
    pub reason: String,
}

/// Zielzustand eines `run_resolved`-Ereignisses. Nur Zustaende, die per
/// Entscheidung statt per Prozessende erreicht werden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Aufloesungszustand {
    Cancelled,
    CancelledByOperator,
    Tombstoned,
    Superseded,
}

/// Anlass einer Routing-Entscheidung einer Kette (contract 0.21.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingAnlass {
    /// Erste Wahl der Rolle.
    Initial,
    /// Planer, Versuch 2 nach ungueltiger Ausgabe.
    PlanRetry,
    /// Reparatur eine Stufe hoeher.
    Escalation,
    /// Derselbe Eintrag noch einmal.
    Repeat,
    /// Ausweichen nach einem Fehler auf einen anderen Eintrag derselben Stufe.
    Sidestep,
    /// Fortsetzen nach einem Neustart.
    Resume,
}

impl RoutingAnlass {
    /// Name im Vertrag (snake_case).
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

/// Der Ausfall, auf den eine Entscheidung folgt (contract 0.21.0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NachAusfall {
    /// Schrittlauf, der gescheitert ist.
    pub step_run_id: String,
    /// Klasse des Ausfalls.
    pub class: FehlerKlasse,
}

/// Payload von `routing_decision`. `basis` ist `null` bei einer fest vorgegebenen
/// (gepinnten) Rolle einer Kette (contract 0.19.0). `reason` und `after_failure`
/// kommen mit contract 0.21.0 und nur bei Entscheidungen des Ketten-Routers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingEntscheidung {
    pub step: Schritt,
    pub task_type: String,
    pub candidates: Vec<String>,
    pub filtered_out: Vec<GefilterterKandidat>,
    pub chosen: Option<String>,
    pub scores: BTreeMap<String, u64>,
    pub basis: Option<Grundlage>,
    pub policy_version: String,
    /// Anlass der Wahl (contract 0.21.0); fehlt bei Einzelaeufen und aelteren Ketten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RoutingAnlass>,
    /// Ausfall, auf den die Wahl folgt (contract 0.21.0); Pflicht bei `sidestep`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_failure: Option<NachAusfall>,
}

/// Plan-Schritt eines `routing_decision`-Ereignisses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schritt {
    Context,
    Plan,
    Implement,
    Check,
    Review,
    /// Reparatur einer Kette (contract 0.19.0).
    Repair,
    Compact,
    Embed,
    Vision,
    Grade,
    Lint,
    Orchestrate,
    Image,
    Video,
    Audio,
}

/// Ein herausgefilterter Kandidat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GefilterterKandidat {
    pub candidate: String,
    pub reason: String,
}

/// Grundlage der Bewertung einer Routing-Entscheidung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grundlage {
    Measured,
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

    /// Contract 0.19.0 ist additiv: Ereignisse von 0.18.0 (ohne `router`, ohne
    /// `role_spec`, `basis` gesetzt) lesen sich unveraendert und werden ohne die neuen
    /// Felder zurueckgeschrieben; Ketten im Modus fixed bleiben damit byte-gleich und fuer
    /// aeltere Leser lesbar. Umgekehrt lesen sich die neuen Felder verlustfrei.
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
        // Neue Felder: Router-Grundlage, Rolle je Schritt, Reparatur mit basis null.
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

    /// Contract 0.20.0 ist additiv: `run_finished` von 0.19.0 (ohne `failure`) liest sich
    /// unveraendert und wird ohne das Feld zurueckgeschrieben; `failure` laeuft verlustfrei.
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

    /// Contract 0.21.0 ist additiv: `routing_decision` und `chain_step_finished` von 0.20.0
    /// (ohne `reason`, `after_failure`, `failure_class`) lesen sich unveraendert und werden
    /// ohne die Felder zurueckgeschrieben; die neuen Felder laufen verlustfrei.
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

    /// Contract 0.22.0: `chain_wait` und `chain_step_reset` sind neue Typen; Ketten ohne sie
    /// bleiben unveraendert, die neuen Payloads laufen verlustfrei und lehnen fremde Felder ab.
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
