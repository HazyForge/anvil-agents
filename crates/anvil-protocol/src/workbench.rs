use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::goals::GoalDirectorConfigDto;
use crate::node::{ClusterHealthState, FailoverPolicy, NodeId, ToolchainInfo};
use crate::ops::OpsPolicySummary;
use crate::peer::{SharedHostPoolDto, SubscriptionQuotaDto, TelemetryWatchConfig};
use crate::profiles::BurstConfigSnapshot;
use crate::update::ClusterUpdatePolicy;

// ============================================================================
// ANV-14 — Iso Interactive Execution Debugger & ANV-20 — Transparent Context
// ============================================================================

/// One tool call executed inside a building span (builder or control-plane AI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionToolCallDto {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input_summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output_summary: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub duration_ms: u64,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// A database or state mutation causally attributed to an execution span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbChangeRecordDto {
    pub table: String,
    pub operation: String,
    pub entity_id: String,
    pub summary: String,
    pub timestamp: DateTime<Utc>,
}

/// One piece of included context in a pre-execution composition report (`ANV-20`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSelectionItemDto {
    pub id: String,
    pub category: String,
    pub title: String,
    pub source: String,
    pub chars: usize,
    pub estimated_tokens: u64,
    pub selection_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Full verbatim text of this context piece or system prompt (never truncated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_content: Option<String>,
    /// Machine-readable provenance kind (e.g. `"built_in_prompt"`, `"sub_agent_prompt"`,
    /// `"harness_contract"`, `"composable_context"`, `"process_context"`, `"repo_file"`,
    /// `"project_kb"`, `"skill"`, `"stack_state"`, `"conversation_tail"`, `"agent_profile"`,
    /// `"cluster_state"`, `"tool_schema"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_kind: Option<String>,
    /// Concise human-readable origin badge shown on hover (e.g. `"Built-in Crate Prompt"`,
    /// `"Laws & Contexts Hub"`, `"Project KB"`, `"Repository Root"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_label: Option<String>,
    /// Exact source code path + symbol, filesystem path, or durable store origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_location: Option<String>,
    /// Exact delivery channel into the LLM call (e.g. `"system_prompt (core prefix)"`,
    /// `"stack-contract.md -> developerInstructions"`, `"user_prompt (live snapshot)"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection_channel: Option<String>,
    /// Optional Iso 3D node ID where this context originates (e.g. `"contexts_hub"`, `"history"`,
    /// `"global"`, `"cluster_mesh"`, `"agent_hall"`, `"project:<pid>"`) for visual source beams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node_id: Option<String>,
}

/// One verbatim system prompt or prompt contract registered anywhere in Anvil Agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPromptCatalogEntryDto {
    pub id: String,
    pub building_id: String,
    pub building_label: String,
    pub role_id: String,
    pub title: String,
    pub category: String,
    pub source_crate: String,
    pub source_file: String,
    pub source_symbol: String,
    pub injection_channel: String,
    pub summary: String,
    pub prompt_text: String,
    pub chars: usize,
    pub estimated_tokens: u64,
    /// `true` when a live hot-reloadable override is currently active over the canonical Rust prompt.
    #[serde(default)]
    pub is_overridden: bool,
    /// Monotonic override version (0 when running the canonical built-in Rust prompt).
    #[serde(default)]
    pub override_version: u32,
    /// When `true`, autonomous privileged agents cannot modify this prompt without human approval.
    #[serde(default)]
    pub pinned_by_operator: bool,
    /// Verbatim canonical Rust baseline text whenever `is_overridden == true` (for live diff & revert).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_rationale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_updated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_updated_at: Option<DateTime<Utc>>,
}

/// Complete, zero-omission catalog of every system prompt & prompt template in Anvil Agents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPromptCatalogDto {
    #[serde(default)]
    pub entries: Vec<SystemPromptCatalogEntryDto>,
    pub total_prompts: usize,
    pub total_chars: usize,
    pub total_estimated_tokens: u64,
    pub generated_at: DateTime<Utc>,
}

/// One piece of candidate context that was excluded and why (`ANV-20`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextExclusionItemDto {
    pub id: String,
    pub category: String,
    pub title: String,
    pub source: String,
    pub chars: usize,
    pub estimated_tokens: u64,
    pub exclusion_reason: String,
}

/// Token estimation breakdown across context composition buckets (`ANV-20`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTokenBreakdownDto {
    pub kb_tokens: u64,
    pub project_history_tokens: u64,
    pub skills_tokens: u64,
    pub instructions_tokens: u64,
    pub conversations_tokens: u64,
    pub total_estimated_tokens: u64,
    pub excluded_estimated_tokens: u64,
}

/// Full transparent pre-execution context report for an AI component (`ANV-20`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCompositionReportDto {
    pub target_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub context_policy: String,
    #[serde(default)]
    pub included_kb_docs: Vec<ContextSelectionItemDto>,
    #[serde(default)]
    pub project_history: Vec<ContextSelectionItemDto>,
    #[serde(default)]
    pub selected_skills: Vec<ContextSelectionItemDto>,
    #[serde(default)]
    pub active_instructions: Vec<ContextSelectionItemDto>,
    #[serde(default)]
    pub relevant_conversations: Vec<ContextSelectionItemDto>,
    #[serde(default)]
    pub excluded_context: Vec<ContextExclusionItemDto>,
    pub token_breakdown: ContextTokenBreakdownDto,
    #[serde(default)]
    pub composed_prompt_preview: String,
    /// Context blocks whose content hash was identical to the previous invocation (AA-012).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeated_unchanged_blocks: Vec<String>,
    /// Estimated tokens in repeated unchanged context blocks (AA-012).
    #[serde(default)]
    pub repeated_unchanged_estimated_tokens: u64,
    /// Estimated tokens in the stable cacheable prefix (system prompt + tool schemas; AA-012).
    #[serde(default)]
    pub stable_prefix_estimated_tokens: u64,
    /// Estimated tokens in serialized tool schemas supplied to this invocation (AA-012).
    #[serde(default)]
    pub tool_schema_estimated_tokens: u64,
    pub generated_at: DateTime<Utc>,
}

/// Phase-level latency breakdown for queue, planning, dispatch, startup, and settlement (AA-013).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLatencyMetricsDto {
    #[serde(default)]
    pub queue_wait_ms: u64,
    #[serde(default)]
    pub planning_ms: u64,
    #[serde(default)]
    pub dispatch_ms: u64,
    #[serde(default)]
    pub harness_startup_ms: u64,
    #[serde(default)]
    pub settlement_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followup_dispatch_ms: Option<u64>,
    #[serde(default)]
    pub total_ms: u64,
    /// True when the follow-up item was dispatched via the 0-LLM deterministic post-settlement fast path.
    #[serde(default)]
    pub deterministic_fast_path: bool,
}

/// One recorded execution span for any Iso building (`ANV-14`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionSpanDto {
    pub span_id: String,
    /// Canonical Iso building/node identifier (e.g. `"belt"`, `"outbound_bus"`, `"lane_q"`,
    /// `"lane_unsure"`, `"lane_ops"`, `"goal_director"`, `"human_trier"`, `"project:<pid>"`,
    /// `"builder:<pid>:<harness>"`).
    pub building_id: String,
    pub building_label: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_message_ids: Vec<String>,
    /// `"running"`, `"completed"`, `"failed"`, `"paused"`, or `"aborted"`.
    pub status: String,
    #[serde(default)]
    pub input_text: String,
    #[serde(default)]
    pub output_text: String,
    #[serde(default)]
    pub actual_prompt: String,
    #[serde(default)]
    pub supplied_context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_report: Option<ContextCompositionReportDto>,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Uncached input tokens (`input_tokens - cached_input_tokens`) reported separately (AA-012).
    #[serde(default)]
    pub uncached_input_tokens: u64,
    /// Phase-level queue/planning/dispatch/startup/settlement latency breakdown (AA-013).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<WorkLatencyMetricsDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ExecutionToolCallDto>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub db_changes: Vec<DbChangeRecordDto>,
}

impl ExecutionSpanDto {
    pub fn normalize_prompt_cache(&mut self) {
        self.cached_input_tokens = self.cached_input_tokens.min(self.input_tokens);
        self.uncached_input_tokens = self.input_tokens - self.cached_input_tokens;
    }
}

/// Complete live & recent execution debugger snapshot for a clicked Iso building (`ANV-14`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildingDebugSnapshotDto {
    pub building_id: String,
    pub building_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_span: Option<ExecutionSpanDto>,
    #[serde(default)]
    pub recent_spans: Vec<ExecutionSpanDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_context: Option<ContextCompositionReportDto>,
    #[serde(default)]
    pub recent_db_changes: Vec<DbChangeRecordDto>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_uncached_input_tokens: u64,
    pub generated_at: DateTime<Utc>,
}

// ============================================================================
// ANV-15 — Follow a Message Through the Entire Factory
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceMessageDto {
    pub message_id: String,
    pub history_seq: u64,
    pub destination: String,
    pub sender: String,
    pub content: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceBurstDto {
    pub burst_id: String,
    pub message_ids: Vec<String>,
    pub flush_reason: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceClauseDto {
    pub clause_index: usize,
    pub text: String,
    pub intent: String,
    pub subject: String,
    pub confidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRouteDto {
    pub route_id: String,
    pub clause_index: usize,
    pub lane: String,
    pub action: String,
    pub target_node_id: String,
    pub target_label: String,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceProjectDto {
    pub project_id: String,
    pub project_name: String,
    pub iso_node_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceWorkItemDto {
    pub project_id: String,
    pub work_item_id: String,
    pub title: String,
    pub status: String,
    pub priority: i32,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_machine: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceAgentDispatchDto {
    pub project_id: String,
    pub worker_id: String,
    pub harness: String,
    pub model: String,
    pub thread_id: String,
    pub iso_node_id: String,
    pub status: String,
    #[serde(default)]
    pub work_item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFileChangeDto {
    pub project_id: String,
    pub worker_id: String,
    pub path: String,
    pub status: String,
    #[serde(default)]
    pub added_lines: u32,
    #[serde(default)]
    pub removed_lines: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceVerificationDto {
    pub kind: String,
    pub title: String,
    pub status: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceResponseDto {
    pub message_id: String,
    pub text_preview: String,
    pub timestamp: DateTime<Utc>,
    #[serde(default)]
    pub widgets_count: usize,
}

/// Complete causal trace of a user message through every stage of the Anvil factory (`ANV-15`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageTraceDto {
    pub original_message: TraceMessageDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst: Option<TraceBurstDto>,
    #[serde(default)]
    pub clauses: Vec<TraceClauseDto>,
    #[serde(default)]
    pub routing_decisions: Vec<TraceRouteDto>,
    #[serde(default)]
    pub projects_affected: Vec<TraceProjectDto>,
    #[serde(default)]
    pub work_items_created: Vec<TraceWorkItemDto>,
    #[serde(default)]
    pub agents_dispatched: Vec<TraceAgentDispatchDto>,
    #[serde(default)]
    pub files_changed: Vec<TraceFileChangeDto>,
    #[serde(default)]
    pub verification: Vec<TraceVerificationDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_response: Option<TraceResponseDto>,
    /// Iso visual node IDs to highlight while dimming unrelated activity.
    #[serde(default)]
    pub highlighted_node_ids: Vec<String>,
    /// Iso route IDs traversed by this message.
    #[serde(default)]
    pub highlighted_route_ids: Vec<String>,
    /// Iso belt route keys traversed by this message.
    #[serde(default)]
    pub highlighted_belt_keys: Vec<String>,
    /// Project IDs touched by this message.
    #[serde(default)]
    pub highlighted_project_ids: Vec<String>,
    /// File paths modified by this message.
    #[serde(default)]
    pub highlighted_file_paths: Vec<String>,
    /// Whether any work associated with this message is still open/running.
    #[serde(default)]
    pub has_active_work: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageTraceSummaryDto {
    pub message_id: String,
    pub history_seq: u64,
    pub destination: String,
    pub content_preview: String,
    pub timestamp: DateTime<Utc>,
    pub projects_count: usize,
    pub work_items_count: usize,
    pub has_response: bool,
    pub has_active_work: bool,
}

// ============================================================================
// ANV-16 — Real Execution Inbox
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxCategory {
    QuestionAwaitingAnswer,
    BlockedAgent,
    FailedTask,
    ConflictingChange,
    CompletedAwaitingInspection,
    DecisionAwaitingApproval,
    AgentWaitingResources,
}

impl InboxCategory {
    pub const ALL: &'static [Self] = &[
        Self::QuestionAwaitingAnswer,
        Self::BlockedAgent,
        Self::FailedTask,
        Self::ConflictingChange,
        Self::CompletedAwaitingInspection,
        Self::DecisionAwaitingApproval,
        Self::AgentWaitingResources,
    ];

    /// Default action-required inbox categories eligible for mobile push notifications.
    pub fn default_push_categories() -> Vec<Self> {
        vec![
            Self::QuestionAwaitingAnswer,
            Self::BlockedAgent,
            Self::FailedTask,
            Self::ConflictingChange,
            Self::DecisionAwaitingApproval,
        ]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuestionAwaitingAnswer => "question_awaiting_answer",
            Self::BlockedAgent => "blocked_agent",
            Self::FailedTask => "failed_task",
            Self::ConflictingChange => "conflicting_change",
            Self::CompletedAwaitingInspection => "completed_awaiting_inspection",
            Self::DecisionAwaitingApproval => "decision_awaiting_approval",
            Self::AgentWaitingResources => "agent_waiting_resources",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::QuestionAwaitingAnswer => "Question",
            Self::BlockedAgent => "Blocked",
            Self::FailedTask => "Failed",
            Self::ConflictingChange => "Conflict",
            Self::CompletedAwaitingInspection => "Review",
            Self::DecisionAwaitingApproval => "Approval",
            Self::AgentWaitingResources => "Resources",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "question_awaiting_answer" | "question" | "questions" => {
                Some(Self::QuestionAwaitingAnswer)
            }
            "blocked_agent" | "blocked" => Some(Self::BlockedAgent),
            "failed_task" | "failed" => Some(Self::FailedTask),
            "conflicting_change" | "conflict" | "conflicts" => Some(Self::ConflictingChange),
            "completed_awaiting_inspection" | "review" | "inspection" => {
                Some(Self::CompletedAwaitingInspection)
            }
            "decision_awaiting_approval" | "approval" | "approvals" | "decision" => {
                Some(Self::DecisionAwaitingApproval)
            }
            "agent_waiting_resources" | "resources" => Some(Self::AgentWaitingResources),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxSeverity {
    Critical,
    High,
    Normal,
    Low,
}

impl InboxSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }

    /// Higher number means more severe (Low=0, Normal=1, High=2, Critical=3).
    pub const fn urgency_level(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Normal => 1,
            Self::High => 2,
            Self::Critical => 3,
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" => Some(Self::Critical),
            "high" => Some(Self::High),
            "normal" | "medium" => Some(Self::Normal),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxActionDto {
    /// Action discriminator handled directly by Studio & Desktop UIs (`"answer_question"`,
    /// `"dismiss_question"`, `"resolve_pending_reply"`, `"open_browser_handoff"`,
    /// `"complete_browser_handoff"`, `"close_browser_handoff"`, `"retry_message"`,
    /// `"reopen_work"`, `"cancel_work"`, `"approve_work"`, `"inspect_work"`,
    /// `"resume_checkpoint"`, `"resolve_conflict"`, `"reconcile_cluster"`,
    /// `"approve_goal_dispatch"`, `"veto_goal_dispatch"`, `"unpause_builder"`,
    /// `"trigger_feeder"`, `"reassign_machine"`, `"open_resources_view"`,
    /// `"ask_ops_disk_cleanup"`, `"dismiss_inbox_entry"`, `"focus_iso_node"`).
    pub kind: String,
    pub label: String,
    /// `"primary"`, `"danger"`, `"secondary"`.
    #[serde(default = "default_action_style")]
    pub style: String,
    #[serde(default)]
    pub payload: Value,
}

fn default_action_style() -> String {
    "secondary".to_string()
}

/// Color-coded attention level shown on operator-friendly Execution Inbox cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxAttentionLevel {
    /// Routine update or completed work with no issues reported (`🟢 Informational`).
    Informational,
    /// Caveat, warning, or non-blocking anomaly worth a quick glance (`🟠 Review recommended`).
    ReviewRecommended,
    /// Product decision, direction/flavor choice, external authorization, or live blocker (`🔴 Decision required`).
    DecisionRequired,
}

impl InboxAttentionLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Informational => "informational",
            Self::ReviewRecommended => "review_recommended",
            Self::DecisionRequired => "decision_required",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Informational => "Informational",
            Self::ReviewRecommended => "Review recommended",
            Self::DecisionRequired => "Decision required",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "informational" | "info" | "routine" | "green" => Some(Self::Informational),
            "review_recommended" | "review" | "caution" | "amber" | "orange" => {
                Some(Self::ReviewRecommended)
            }
            "decision_required" | "decision" | "action_required" | "critical" | "red" => {
                Some(Self::DecisionRequired)
            }
            _ => None,
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::DecisionRequired => 0,
            Self::ReviewRecommended => 1,
            Self::Informational => 2,
        }
    }
}

/// Operator-friendly executive brief attached to an [`InboxEntryDto`].
///
/// Surfaces plain-English value, grounded results, risks, attention posture, and next-step
/// visibility while tucking raw tool output and technical implementation logs behind an
/// expandable `technical_details` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxOperatorBriefDto {
    /// Crisp plain-English headline without acronym walls or raw IDs.
    pub headline: String,
    /// Plain-English explanation of what was done or what happened.
    pub what_was_done: String,
    /// Plain-English explanation of why this matters to the operator's goals or product.
    pub why_it_matters: String,
    /// Strictly evidence-grounded verified outcomes (never invented).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<String>,
    /// Strictly evidence-grounded caveats, risks, or unresolved gaps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
    /// Color-coded attention level (`informational`, `review_recommended`, `decision_required`).
    pub attention_level: InboxAttentionLevel,
    /// Plain-English explanation of whether and why operator input is needed.
    pub attention_reason: String,
    /// What the agent or project is doing next (e.g. active/queued follow-up work).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whats_next: Option<String>,
    /// Raw execution output, file/evidence counts, and technical implementation details
    /// tucked behind expandable "Technical details" UI controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technical_details: Option<String>,
    /// Provenance tag (e.g. `"grounded_synthesis"` or `"inbox_steward:<model>"`).
    #[serde(default)]
    pub generated_by: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEntryDto {
    pub id: String,
    pub category: InboxCategory,
    pub severity: InboxSeverity,
    pub title: String,
    /// For individual failed work and goal cards, the recorded diagnostic.
    /// Bundles carry each diagnostic in `metadata.bundle_members[].summary`.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iso_node_id: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub actions: Vec<InboxActionDto>,
    /// Canonical topic/idempotency key used for deterministic deduplication across producers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    /// Normalized content/state fingerprint for idempotency & stale-curation invalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Underlying raw entry IDs rolled into this card when curated as a bundle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundled_entry_ids: Vec<String>,
    /// Duplicate raw entry IDs superseded into this canonical card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_entry_ids: Vec<String>,
    /// Concise human-readable curation note explaining how the Inbox Steward shaped this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curation_note: Option<String>,
    /// Operator-friendly plain-English brief (grounded deterministic baseline or Steward LLM enrichment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_brief: Option<InboxOperatorBriefDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxCurationDecisionKind {
    Supersede,
    AutoResolve,
    Bundle,
    Reprioritize,
    Snooze,
}

impl InboxCurationDecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supersede => "supersede",
            Self::AutoResolve => "auto_resolve",
            Self::Bundle => "bundle",
            Self::Reprioritize => "reprioritize",
            Self::Snooze => "snooze",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "supersede" => Some(Self::Supersede),
            "auto_resolve" => Some(Self::AutoResolve),
            "bundle" => Some(Self::Bundle),
            "reprioritize" => Some(Self::Reprioritize),
            "snooze" | "suppress" => Some(Self::Snooze),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxCurationRecordDto {
    pub entry_id: String,
    #[serde(default)]
    pub fingerprint: String,
    pub decision_kind: InboxCurationDecisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_severity: Option<InboxSeverity>,
    /// Optional structured plain-English operator brief persisted by Inbox Steward for this card or bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_brief: Option<InboxOperatorBriefDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_category: Option<InboxCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law_id: Option<String>,
    pub curated_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub user_restored: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_steward_enabled() -> bool {
    true
}

fn default_steward_min_interval_secs() -> u64 {
    180
}

fn default_steward_coalesce_ms() -> u64 {
    2500
}

fn default_steward_max_entries() -> usize {
    60
}

fn default_topic_reask_cooldown_hours() -> u64 {
    12
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxStewardConfigDto {
    #[serde(default = "default_steward_enabled")]
    pub enabled: bool,
    #[serde(default = "default_steward_min_interval_secs")]
    pub min_sweep_interval_secs: u64,
    #[serde(default = "default_steward_coalesce_ms")]
    pub coalesce_window_ms: u64,
    #[serde(default = "default_steward_max_entries")]
    pub max_entries_per_pass: usize,
    /// Opt-in flag allowing the Steward to auto-approve verified completed review items.
    /// Defaults to `false` (bundle instead of auto-approve unless opted in or authorized by an Inbox Law).
    #[serde(default)]
    pub allow_auto_approve_reviews: bool,
    /// Hours during which an identical answered/dismissed `(project_id, topic_key, fingerprint)` is suppressed from re-asking.
    #[serde(default = "default_topic_reask_cooldown_hours")]
    pub topic_reask_cooldown_hours: u64,
    /// Optional System One / Decisions API pre-triage model (`openai-decisions/gpt-6-luna`,
    /// `jev/jev-latest`, or `decisions/gemini-decision-2`). When `None`, auto-uses Jev, Gemini
    /// Decisions API, or OpenAI Decisions API if credentials are configured, otherwise proceeds
    /// directly to the generative Steward pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_triage_model: Option<String>,
}

impl Default for InboxStewardConfigDto {
    fn default() -> Self {
        Self {
            enabled: default_steward_enabled(),
            min_sweep_interval_secs: default_steward_min_interval_secs(),
            coalesce_window_ms: default_steward_coalesce_ms(),
            max_entries_per_pass: default_steward_max_entries(),
            allow_auto_approve_reviews: false,
            topic_reask_cooldown_hours: default_topic_reask_cooldown_hours(),
            pre_triage_model: None,
        }
    }
}

impl InboxStewardConfigDto {
    pub fn clamped(mut self) -> Self {
        self.min_sweep_interval_secs = self.min_sweep_interval_secs.clamp(5, 3600);
        self.coalesce_window_ms = self.coalesce_window_ms.clamp(250, 15_000);
        self.max_entries_per_pass = self.max_entries_per_pass.clamp(10, 200);
        self.topic_reask_cooldown_hours = self.topic_reask_cooldown_hours.clamp(1, 168);
        self.pre_triage_model = self
            .pre_triage_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxStewardStatusDto {
    pub enabled: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub active_curations_count: usize,
    /// Raw inbox snapshot for the last reported pass, before filtering out
    /// active curations. The current visible inbox count is separate.
    #[serde(default)]
    pub total_open_count: usize,
    #[serde(default)]
    pub inspected_open_count: usize,
    #[serde(default)]
    pub remaining_open_count: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub total_passes: u64,
    #[serde(default)]
    pub total_zero_llm_skips: u64,
    #[serde(default)]
    pub last_input_tokens: u64,
    #[serde(default)]
    pub last_output_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExecutionInboxDto {
    pub total_count: usize,
    pub critical_count: usize,
    pub counts_by_category: std::collections::BTreeMap<String, usize>,
    pub entries: Vec<InboxEntryDto>,
    /// Auditable, reversible Steward decisions hiding/merging/snoozing raw entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub curated_entries: Vec<InboxCurationRecordDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steward_status: Option<InboxStewardStatusDto>,
    pub generated_at: DateTime<Utc>,
}

// ============================================================================
// ANV-18 & ANV-23 — Inspectable Work Item & Evidence-Based Completion
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkVerificationEvidenceDto {
    #[serde(default)]
    pub id: String,
    pub kind: String,
    pub title: String,
    pub summary: String,
    #[serde(default = "default_info_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_behavior: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<String>,
    #[serde(default = "Utc::now")]
    pub recorded_at: DateTime<Utc>,
}

fn default_info_status() -> String {
    "info".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLifecycleEntryDto {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub actor: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDependencyStatusDto {
    pub work_item_id: String,
    pub title: String,
    pub status: String,
    pub satisfied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSteeringEntryDto {
    pub id: String,
    pub directive: String,
    #[serde(default)]
    pub source_message_ids: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// Complete inspectable work item object with permanent identity and navigable history (`ANV-18`, `ANV-23`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkItemDetailDto {
    pub project_id: String,
    pub project_name: String,
    pub work_item_id: String,
    pub permanent_uri: String,
    pub title: String,
    pub prompt: String,
    pub status: String,
    pub priority: i32,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_reason: Option<String>,
    #[serde(default)]
    pub source_messages: Vec<TraceMessageDto>,
    #[serde(default)]
    pub dependencies: Vec<WorkDependencyStatusDto>,
    pub assigned_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    /// The work item's result, including the reported error when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_summary: Option<String>,
    #[serde(default)]
    pub files_modified: Vec<String>,
    #[serde(default)]
    pub steering_history: Vec<WorkSteeringEntryDto>,
    #[serde(default)]
    pub lifecycle_history: Vec<WorkLifecycleEntryDto>,
    #[serde(default)]
    pub execution_spans: Vec<ExecutionSpanDto>,
    #[serde(default)]
    pub verification_evidence: Vec<WorkVerificationEvidenceDto>,
    #[serde(default)]
    pub checkpoints: Vec<ExecutionCheckpointDto>,
    pub review_status: String,
    #[serde(default = "default_delivery_kind")]
    pub delivery_kind: String,
    #[serde(default)]
    pub has_implementation_evidence: bool,
    pub reopen_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reopen_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_decision: Option<PlacementDecisionRecordDto>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// ============================================================================
// ANV-19 — Agent Execution Checkpoints & Recovery
// ============================================================================

fn default_true_workbench() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionCheckpointDto {
    pub checkpoint_id: String,
    pub project_id: String,
    #[serde(default)]
    pub work_item_ids: Vec<String>,
    pub worker_id: String,
    pub harness_kind: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
    pub objective: String,
    pub progress_summary: String,
    #[serde(default)]
    pub completed_actions: Vec<String>,
    #[serde(default)]
    pub outstanding_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_checkpoint_ref: Option<String>,
    #[serde(default)]
    pub dirty_files: Vec<String>,
    #[serde(default)]
    pub workspace_fingerprint: String,
    /// False when the workspace's owning node was unreachable or the repo did not exist on that node (Cross-Node #1).
    #[serde(default = "default_true_workbench")]
    pub workspace_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_unavailable_reason: Option<String>,
    /// `"manual"`, `"periodic"`, `"pre_intervention"`, `"worker_error"`, `"host_offline"`, `"quota_exhausted"`.
    pub trigger_reason: String,
    /// `"active"`, `"resumed"`, `"recovery_failed"`, `"superseded"`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_by_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_by_worker_id: Option<String>,
    /// Originating `StackLease::lease_id` captured at checkpoint time (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Originating `StackLease::access` (`"read_only"` or `"read_write"`).
    /// `None` indicates a legacy checkpoint without persisted scope metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_access: Option<String>,
    /// Exact path ownership boundaries from the originating lease (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lease_owned_paths: Vec<String>,
    /// Optional builder role label from the originating lease (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_role: Option<String>,
    /// Context isolation policy from the originating lease (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_context_policy: Option<String>,
    /// Explicit skill names from the originating lease (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lease_skills: Vec<String>,
    /// Optional isolated worktree checkout path from the originating lease (`wi-67` / C1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_worktree_path: Option<String>,
    /// Replacement `StackLease::lease_id` durably created on checkpoint recovery (`wi-67` / M6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_lease_id: Option<String>,
    /// Replacement thread ID durably bound on checkpoint recovery (`wi-67` / M6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_thread_id: Option<String>,
    /// Last recovery error recorded when recovery failed and remains retryable (`wi-67` / M6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recovery_error: Option<String>,
    /// Consensus leader term active when this checkpoint was captured (`wi-68` / H3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_term: Option<u64>,
    /// Project stack revision associated with the checkpoint's originating lease/stack (`wi-68` / H3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_revision: Option<u64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecoveryAssessmentDto {
    pub checkpoint_id: String,
    /// False when the workspace's owning node could not be reached or the repository is unavailable (Cross-Node #1).
    #[serde(default = "default_true_workbench")]
    pub workspace_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_unavailable_reason: Option<String>,
    pub workspace_drifted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_git_head: Option<String>,
    #[serde(default)]
    pub current_dirty_files: Vec<String>,
    #[serde(default)]
    pub already_succeeded_actions: Vec<String>,
    #[serde(default)]
    pub still_outstanding_actions: Vec<String>,
    pub recommended_resume_prompt: String,
    pub assessed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointResumeResultDto {
    pub checkpoint: ExecutionCheckpointDto,
    pub assessment: CheckpointRecoveryAssessmentDto,
    pub dispatched_worker_id: String,
    pub dispatched_harness: String,
    pub dispatched_model: String,
    pub message: String,
}

// ============================================================================
// ANV-21 — Live Intervention Mode
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum InterventionActionDto {
    PauseAgent {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    ResumeAgent {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    UpdateInstructions {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        directive: String,
    },
    ModifyScope {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owned_paths: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
    },
    ReassignMachine {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        target_worker_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
    },
    ChangeModel {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        new_model: String,
    },
    AskUnderstanding {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question: Option<String>,
    },
    StopMessageWork {
        message_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterventionAckStatus {
    Pending,
    Delivered,
    Acknowledged,
    Failed,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterventionRecordDto {
    pub intervention_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_worker_id: Option<String>,
    pub action: InterventionActionDto,
    pub ack_status: InterventionAckStatus,
    pub ack_detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<DateTime<Utc>>,
}

// ============================================================================
// ANV-22 — Make Resource Allocation Visible
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachinePressureLevel {
    Healthy,
    Elevated,
    High,
    Critical,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineActiveAgentDto {
    pub project_id: String,
    pub harness: String,
    pub model: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_backoff: Option<crate::peer::ProviderBackoffDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineCapacityDto {
    pub node_id: String,
    pub node_label: String,
    pub role: String,
    pub os: String,
    pub arch: String,
    pub environment: String,
    pub online: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub available_harnesses: Vec<String>,
    pub logical_cpus: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg_1m: Option<f64>,
    pub mem_total_mib: u64,
    pub mem_used_mib: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_percent: Option<f64>,
    pub disk_total_gib: f64,
    pub disk_used_gib: f64,
    pub disk_available_gib: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_used_percent: Option<f64>,
    /// Actual used disk percentage (`used_bytes / total_bytes * 100`), distinct from reserved blocks (ANV-34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_actual_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_percent: Option<f64>,
    #[serde(default)]
    pub disk_reserved_gib: f64,
    /// False when telemetry for this node is absent/errored/offline (distinguishing unknown from measured `0`, ANV-30).
    #[serde(default = "default_true_workbench")]
    pub active_builders_known: bool,
    /// Physical-host fingerprint shared by sibling nodes (e.g. WSL2 Ubuntu + Arch; AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_hardware_peers: Vec<String>,
    /// Combined active builders across all sibling nodes sharing this physical host (AA-011).
    #[serde(default)]
    pub combined_host_active_builders: usize,
    /// Discovered toolchains and versions installed on this machine (AA-014).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchains: Vec<ToolchainInfo>,
    pub pressure_level: MachinePressureLevel,
    #[serde(default)]
    pub active_agents: Vec<MachineActiveAgentDto>,
    pub waiting_agents_count: usize,
    #[serde(default)]
    pub provider_quotas: Vec<SubscriptionQuotaDto>,
    pub estimated_availability: String,
    pub availability_score: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacementCandidateScoreDto {
    pub node_id: String,
    pub node_label: String,
    pub online: bool,
    pub eligible: bool,
    pub score: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_available_percent: Option<f64>,
    pub active_builders: usize,
    #[serde(default = "default_true_workbench")]
    pub active_builders_known: bool,
    #[serde(default)]
    pub combined_host_active_builders: usize,
    #[serde(default)]
    pub has_existing_repo: bool,
    #[serde(default)]
    pub has_warm_build_cache: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacementDecisionRecordDto {
    pub decision_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub task_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_node_label: Option<String>,
    pub strategy: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<PlacementCandidateScoreDto>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterCapacityReportDto {
    pub sampled_at: DateTime<Utc>,
    pub machines: Vec<MachineCapacityDto>,
    /// Deduplicated physical-host CPU/RAM pools (AA-011).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_host_pools: Vec<SharedHostPoolDto>,
    pub provider_quotas: Vec<SubscriptionQuotaDto>,
    pub recent_placements: Vec<PlacementDecisionRecordDto>,
}

// ============================================================================
// ANV-24 — Time-Travel Historical Branching
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalBranchResultDto {
    pub profile_id: String,
    pub profile_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched_at_seq: Option<u64>,
    pub switched: bool,
    pub summary: String,
}

fn default_delivery_kind() -> String {
    "implementation".to_string()
}

// ============================================================================
// Mobile-Native Guidelines Viewer — Skill Content & Consolidated Runtime Policies
// ============================================================================

/// Full readable `SKILL.md` document returned by `ClientRequest::GetSkillContent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillContentDto {
    pub name: String,
    pub description: String,
    /// Origin bucket (`"project:.anvil/skills"`, `"project:skills"`, `"anvil"`, `"agents"`, `"claude"`).
    pub source: String,
    pub path: String,
    pub content_md: String,
    pub chars: usize,
    pub estimated_tokens: u64,
    #[serde(default)]
    pub truncated: bool,
}

/// Read-only summary of one project's isolation, model lock, machine lock, and worktree policies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPolicySummaryDto {
    pub project_id: String,
    pub project_name: String,
    /// `"strict"`, `"project_only"`, or `"host_default"`.
    pub context_policy: String,
    /// Human-readable summary of exact harness isolation applied for `(preferred_harness, context_policy)`.
    pub isolation_summary: String,
    pub preferred_harness: String,
    pub preferred_model: String,
    #[serde(default)]
    pub strict_model_lock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_min_tier: Option<String>,
    #[serde(default = "default_true_workbench")]
    pub non_coding_flexible: bool,
    #[serde(default = "default_true_workbench")]
    pub machine_locked: bool,
    #[serde(default)]
    pub builder_paused: bool,
    pub desired_worktree_limit: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_contexts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_contexts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_rank: Option<u32>,
}

/// Consolidated read-only snapshot of active Leader ops, cluster, runtime, and per-project policies
/// returned by `ClientRequest::GetRuntimePolicies` (`AuthScope::View`, leader-forwarded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimePoliciesDto {
    pub leader_node_id: NodeId,
    pub leader_node_label: String,
    pub failover_policy: FailoverPolicy,
    pub cluster_health: ClusterHealthState,
    pub ops_policy: OpsPolicySummary,
    pub burst_config: BurstConfigSnapshot,
    pub goal_director: GoalDirectorConfigDto,
    pub inbox_steward: InboxStewardConfigDto,
    pub telemetry_watch: TelemetryWatchConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_update_policy: Option<ClusterUpdatePolicy>,
    #[serde(default)]
    pub projects: Vec<ProjectPolicySummaryDto>,
    pub generated_at: DateTime<Utc>,
}
