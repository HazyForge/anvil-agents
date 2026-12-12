use anvil_messages::BurstId;
use serde::{Deserialize, Serialize};

use crate::types::clause::{CutBurst, CutClause};
use crate::types::routing::RouteAction;

/// One envelope sitting inside a Project Manager's per-project serialized FIFO Inbox Queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmInboxItemSummary {
    pub id: String,
    /// `"chat"`, `"scheduler"`, `"agent"`, `"checkpoint"`, `"stack"`, or `"property"`.
    pub source_kind: String,
    pub label: String,
    pub active: bool,
}

/// Real-time observability events emitted as bursts flow through the Cutter, Categorizer, and Router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CategorizerEvent {
    /// Real LLM categorization request dispatched for `burst_id`.
    CategorizationStarted {
        burst_id: BurstId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        message_count: usize,
        preview: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_ids: Vec<String>,
    },
    /// Real LLM returned validated structured `CutBurst` clauses.
    BurstCategorized { cut_burst: CutBurst },
    /// Deterministic Router applied a single clause onto `ProjectRegistry` (or `Q`/`?`/Fluff lane).
    ClauseRouted {
        burst_id: BurstId,
        clause: Box<CutClause>,
        action: Box<RouteAction>,
    },
    /// Outbound AI responder (`Q` General AI, `?` Clarifier, or Project Q&A) began an actual LLM call.
    ResponderStarted {
        call_id: String,
        burst_id: BurstId,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        uses_global_context: bool,
        input_preview: String,
        context_preview: String,
    },
    /// Outbound AI responder completed its actual LLM call with real model & token metrics.
    ResponderCompleted {
        call_id: String,
        burst_id: BurstId,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        output_preview: String,
    },
    /// Per-invocation context composition & cached/uncached token telemetry (AA-012 / AA-013).
    ContextMeasured {
        call_id: String,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default)]
        cached_input_tokens: u64,
        #[serde(default)]
        uncached_input_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_report_json: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latency_json: Option<serde_json::Value>,
    },
    /// Outbound AI responder's actual LLM call failed (surfaced explicitly — never faked).
    ResponderFailed {
        call_id: String,
        burst_id: BurstId,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_ids: Vec<String>,
    },
    /// Real `harness::Hook::before_tool` fired when a Project AI Agent invoked a stack-organizing tool.
    ProjectToolCallStarted {
        call_id: String,
        tool_call_id: String,
        burst_id: BurstId,
        project_id: String,
        tool_name: String,
        arguments_summary: String,
    },
    /// Real `harness::Hook::after_tool` fired when a Project AI Agent's stack tool completed.
    ProjectToolCallCompleted {
        call_id: String,
        tool_call_id: String,
        burst_id: BurstId,
        project_id: String,
        tool_name: String,
        success: bool,
        result_summary: String,
    },
    /// Real hook, contract, or tool execution began on a mini Rust `Harness` factory
    /// (`categorizer`, `general_q`, `lookback`, `outbound_composer`).
    FactoryCapabilityStarted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        arguments_summary: String,
    },
    /// Real hook, contract, or tool execution completed on a mini Rust `Harness` factory.
    FactoryCapabilityCompleted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        success: bool,
        result_summary: String,
    },
    /// Project Floor Agent dispatched work (`prompt`, `follow_up`, or `steer`) to a builder harness thread.
    FeederDispatched {
        project_id: String,
        worker_id: String,
        harness: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_model: Option<String>,
        mode: String,
        work_ids: Vec<String>,
        prompt_preview: String,
        disposition: String,
    },
    /// Builder harness thread emitted a checkpoint (`agent_settled`, `scheduled_tick`, etc.) into the Project Floor Agent.
    BuilderCheckpointReceived {
        project_id: String,
        worker_id: String,
        harness: String,
        reason: String,
        delta_preview: String,
    },
    /// Project Manager initiated a bounded `StackLease` negotiation round with the active builder.
    NegotiationStarted {
        project_id: String,
        lease_id: String,
        round: u32,
        message_preview: String,
    },
    /// A configured Floor / Specialist Agent profile ran (triggered on `agent_settled` or via PM `invoke_agent`)
    /// and returned structured findings to the Project Manager.
    SpecialistAgentUpdated {
        project_id: String,
        profile_id: String,
        profile_name: String,
        trigger: String,
        access: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_harness: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
    /// Global Scheduler (or a project lifecycle hook like `on_stack_drained`) pinged a reusable
    /// read-only Specialist Agent on the Shared Agent Hall with target project context and
    /// PM-configured references to wake it up. The Agent runs on `agent_hall` first and only
    /// delivers its finished message (`ProjectSignalEmitted` with `source_kind="agent"`) to
    /// the target Project Manager's Docking Pad afterward.
    SchedulerPingedAgent {
        wake_id: String,
        /// `"scheduler"`, `"listener"`, or `"timer"`.
        source_kind: String,
        /// Origin ID (e.g. `sched-f57b9677` or `on_stack_drained`).
        source_id: String,
        source_label: String,
        project_id: String,
        profile_id: String,
        trigger_reason: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_model: Option<String>,
    },
    /// Internal system signal packet delivered into a project's Docking Pad (`DOCK`)
    /// from an Agent delivering its completed report/proposal (`source_kind="agent"`)
    /// or a direct `PingProject` schedule (`source_kind="scheduler"`).
    ProjectSignalEmitted {
        signal_id: String,
        project_id: String,
        /// `"listener"`, `"timer"`, or `"agent"`.
        source_kind: String,
        source_id: String,
        source_label: String,
        trigger_reason: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        completed_work_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        proposed_work_titles: Vec<String>,
    },
    /// Per-project Project Manager Inbox Queue snapshot emitted whenever an envelope is queued,
    /// promoted to the active serialized PM LLM turn, or drained on completion.
    PmInboxUpdated {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active: Option<PmInboxItemSummary>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queued: Vec<PmInboxItemSummary>,
    },
    /// A Specialist Agent conferred directly with a simultaneous, non-blocking Read-Only Project
    /// Manager side-thread (`ask_project_manager` auto-registered via `"pm-confer"` Process Context)
    /// WITHOUT acquiring or blocking the working Project Manager's serialized Inbox Queue.
    ReadOnlyPmConsultUpdated {
        consult_id: String,
        project_id: String,
        requester_profile_id: String,
        /// `"running"`, `"completed"`, or `"failed"`.
        status: String,
        question_preview: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_preview: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
    /// System / assistant emitted an outbound reply persisted to `HistoryStore` for the Chat Window.
    AssistantReplied {
        burst_id: BurstId,
        message_id: String,
        seq: u64,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        content: String,
    },
    /// LLM call or schema validation failed (surfaced explicitly — never faked!).
    CategorizationFailed {
        burst_id: BurstId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_ids: Vec<String>,
    },
}
