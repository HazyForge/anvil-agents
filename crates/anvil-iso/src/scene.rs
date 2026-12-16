use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::events::{
    BurstFlushReason, FileDiffPreviewViz, FsTreeEntryViz, OutboundItemViz, PairedHarnessViz,
    PmInboxItemViz, VizEvent, VizEventKind, WorktreeViz,
};
use crate::grid::{IsoCoord, ScreenPoint};
use crate::iso_graph;
use crate::library::{IsoLibrary, Result, make_card_element, make_line_element, make_text_element};
use crate::parts::IsoPart;
use crate::rules::{BehaviorOp, BehaviorRule, BehaviorRuleSet};
use crate::sop::{
    IsoPalette, IsoSopBuilder, NodeTag, generate_iso_reference_grid, make_world_connector,
};

/// World screen origin for `(0, 0, 0)` on the isometric lattice.
pub const WORLD_ORIGIN: ScreenPoint = ScreenPoint::new(120.0, 360.0);

/// Canvas rendering mode for [`IsoSceneEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneMode {
    /// Houdini-style procedural isometric geometry nodes snapped onto the exact `(x, y, z)` lattice.
    /// Every node is freely draggable in Excalidraw and snaps cleanly to the iso grid on drag end.
    #[default]
    ProceduralGrid,
    /// Uses hand-drawn parts from `anvil-agents-parts.excalidrawlib` anchored on the same iso grid.
    LiveStage,
    /// Full `anvil-agents-iso-redraw.excalidraw` base canvas with live dynamic mutations overlaid.
    RedrawOverlay,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessageViz {
    pub seq: u64,
    pub id: String,
    pub sender: String,
    pub content: String,
    /// `None` while still open inside the active burst crate; `Some(burst_seq)` once sealed.
    pub burst_seq: Option<u64>,
    /// Set on the last message of a sealed burst to draw the exact cutoff seam on the history stack.
    pub cutoff_after: Option<BurstFlushReason>,
    /// Originating client surface thumbprint (`"studio"`, `"cli"`, `"mobile"`, `"tui"`, `"desktop"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_surface: Option<String>,
    /// Originating daemon node identifier (`NodeId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_node: Option<String>,
    /// Chat stack destination key (`"local_chat"` or `"chat:<id>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// True when the message bypassed the Burst Crate (e.g. a direct question-prompt reply).
    #[serde(default)]
    pub bypassed_crate: bool,
}

/// Conveyor lifecycle state of a sealed [`FlushedBurstViz`].
/// Once `Consumed` by the Categorizer, the bundle leaves the input conveyor belt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurstBeltStatus {
    /// Sealed and rolling down the input conveyor toward the Cutter.
    #[default]
    Queued,
    /// Currently inside the Cutter / Categorizer awaiting the real LLM response.
    Processing,
    /// Consumed by the Categorizer and transformed into routed output clauses (cleared off belt).
    Consumed,
    /// LLM categorization failed — halted red at the Cutter mouth.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlushedBurstViz {
    pub burst_id: String,
    pub burst_seq: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub count: usize,
    pub flush_reason: BurstFlushReason,
    pub preview: String,
    #[serde(default)]
    pub status: BurstBeltStatus,
}

impl FlushedBurstViz {
    pub fn is_on_belt(&self) -> bool {
        self.status != BurstBeltStatus::Consumed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurstTimerViz {
    pub buffered_count: usize,
    pub max_messages: usize,
    pub quiet_remaining_ms: u64,
    pub quiet_window_ms: u64,
    pub max_remaining_ms: u64,
    pub max_window_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkItemViz {
    pub id: String,
    pub title: String,
    pub priority: i32,
    pub agent_name: String,
    pub progress_note: Option<String>,
    pub steering_notes: Vec<String>,
    pub result_summary: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuilderSlotViz {
    pub harness: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_local_worker")]
    pub worker_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default = "default_unbound_status")]
    pub status: String,
    #[serde(default)]
    pub active_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_next_retry_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_state: Option<PairedHarnessViz>,
    #[serde(default)]
    pub rolling_summary: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub owned_paths: Vec<String>,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default = "default_read_write_access")]
    pub access: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default = "default_project_only_context")]
    pub context_policy: String,
    #[serde(default)]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub lease_state: Option<String>,
    #[serde(default)]
    pub claimed_work_ids: Vec<String>,
    #[serde(default)]
    pub lease_round: u8,
    #[serde(default)]
    pub lease_note: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    #[serde(default)]
    pub last_active_tick: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reasoning_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecialistAgentViz {
    pub profile_id: String,
    pub profile_name: String,
    pub trigger: String,
    #[serde(default = "default_read_only_access")]
    pub access: String,
    /// `"running"`, `"pass"`, `"findings"`, `"escalate"`, or `"error"`.
    pub status: String,
    #[serde(default)]
    pub target_harness: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub run_count: usize,
    #[serde(default)]
    pub last_updated_tick: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfiguredTriggerViz {
    pub profile_id: String,
    pub profile_name: String,
    pub enabled: bool,
    pub has_stack_drained_listener: bool,
    pub has_agent_settled_listener: bool,
    pub timer_interval_secs: Option<u64>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_read_only_access")]
    pub access: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub process_contexts: Vec<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
}

/// Shared reusable agent hosted on the Global Agent Hall (`agent_hall`: Specialist, Human Trier,
/// or Repo-Backed Artifact Producer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalAgentViz {
    pub profile_id: String,
    pub profile_name: String,
    pub enabled: bool,
    pub has_stack_drained_listener: bool,
    pub has_agent_settled_listener: bool,
    pub timer_interval_secs: Option<u64>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_read_only_access")]
    pub access: String,
    #[serde(default)]
    pub agent_kind: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub backing_project_id: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub process_contexts: Vec<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// `"idle"`, `"running"`, `"pass"`, `"findings"`, `"escalate"`, or `"error"`.
    #[serde(default = "default_idle_status")]
    pub status: String,
    #[serde(default)]
    pub active_project_id: Option<String>,
    #[serde(default)]
    pub last_trigger: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub run_count: usize,
    #[serde(default)]
    pub last_updated_tick: u64,
}

fn default_idle_status() -> String {
    "idle".to_string()
}

/// Live or recent simultaneous Read-Only Project Manager side-thread consultation
/// spawned when an agent with `"pm-confer"` calls `ask_project_manager` without blocking `pm_inbox`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadOnlyPmConsultViz {
    pub consult_id: String,
    pub requester_profile_id: String,
    /// `"running"`, `"completed"`, or `"failed"`.
    pub status: String,
    pub question_preview: String,
    #[serde(default)]
    pub answer_preview: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub tick: u64,
}

/// Durable one-shot or recurring task tracked on the Global Scheduler (`scheduler`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledTaskViz {
    pub task_id: String,
    pub project_id: String,
    pub title: String,
    pub prompt: String,
    /// `"one_shot"` or `"interval"`.
    pub schedule_kind: String,
    pub interval_secs: Option<u64>,
    pub next_run_at: String,
    /// `"ping_project"` or `"run_agent"`.
    pub target_kind: String,
    pub target_agent_id: Option<String>,
    pub required_harness: Option<String>,
    pub required_model: Option<String>,
    pub enabled: bool,
    pub fire_count: u64,
    #[serde(default)]
    pub last_action: String,
    pub last_updated_tick: u64,
}

/// Live wake ping sent from the Global Scheduler (or a project lifecycle hook) directly to a
/// reusable read-only Specialist Agent on the Shared Agent Hall (`agent_hall`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentWakePingViz {
    pub wake_id: String,
    /// `"scheduler"`, `"listener"`, or `"timer"`.
    pub source_kind: String,
    pub source_id: String,
    pub source_label: String,
    pub project_id: String,
    pub profile_id: String,
    pub trigger_reason: String,
    pub summary: String,
    pub required_harness: Option<String>,
    pub required_model: Option<String>,
    pub tick: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSignalViz {
    pub signal_id: String,
    pub source_kind: String,
    pub source_id: String,
    pub source_label: String,
    pub trigger_reason: String,
    pub summary: String,
    pub completed_work_ids: Vec<String>,
    pub proposed_work_titles: Vec<String>,
    pub tick: u64,
}

/// Per-node workspace checkout, worktrees, and live filesystem tree state for one project on one cluster node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectNodeWorkspaceViz {
    /// Canonical node/worker key (`node-...` when attached, or `"local"` in standalone mode).
    pub worker_id: String,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub verified_git: bool,
    #[serde(default)]
    pub host_offline: bool,
    #[serde(default)]
    pub fs_entries: Vec<FsTreeEntryViz>,
    #[serde(default)]
    pub fs_file_edit_seq: BTreeMap<String, u64>,
    #[serde(default)]
    pub fs_diff_previews: BTreeMap<String, FileDiffPreviewViz>,
    #[serde(default)]
    pub fs_last_edit_paths: Vec<String>,
    #[serde(default)]
    pub fs_last_edit_seq: u64,
    #[serde(default)]
    pub fs_last_edit_tool: Option<String>,
    #[serde(default)]
    pub fs_last_edit_harness: Option<String>,
    #[serde(default)]
    pub worktrees: Vec<WorktreeViz>,
    #[serde(default)]
    pub staged_worktree_path: Option<String>,
    #[serde(default)]
    pub fs_entries_by_worktree: BTreeMap<String, Vec<FsTreeEntryViz>>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub sync_generation: u64,
}

impl ProjectNodeWorkspaceViz {
    pub fn new(worker_id: impl Into<String>) -> Self {
        Self {
            worker_id: worker_id.into(),
            workspace_path: None,
            verified_git: false,
            host_offline: false,
            fs_entries: Vec::new(),
            fs_file_edit_seq: BTreeMap::new(),
            fs_diff_previews: BTreeMap::new(),
            fs_last_edit_paths: Vec::new(),
            fs_last_edit_seq: 0,
            fs_last_edit_tool: None,
            fs_last_edit_harness: None,
            worktrees: Vec::new(),
            staged_worktree_path: None,
            fs_entries_by_worktree: BTreeMap::new(),
            branch: None,
            sync_generation: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectVizState {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub default_agent: String,
    pub active: Option<WorkItemViz>,
    #[serde(default)]
    pub active_items: Vec<WorkItemViz>,
    pub queued: Vec<WorkItemViz>,
    pub recent_terminal: Vec<WorkItemViz>,
    #[serde(default)]
    pub completed_total_count: usize,
    pub kb_docs: Vec<String>,
    #[serde(default)]
    pub kb_contents: BTreeMap<String, (String, String)>,
    pub last_event_note: Option<String>,
    pub last_touched_tick: u64,
    // Property Steward + Worker-addressed Builder Station state
    #[serde(default = "default_missing_state")]
    pub git_repo_state: String,
    #[serde(default = "default_local_worker")]
    pub worker_id: String,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub verified_git: bool,
    #[serde(default = "default_pi_harness")]
    pub builder_harness: String,
    #[serde(default = "default_pi_model")]
    pub builder_model: String,
    #[serde(default)]
    pub builder_paused: bool,
    #[serde(default = "default_unbound_status")]
    pub builder_status: String,
    #[serde(default)]
    pub builder_active_tool: Option<String>,
    #[serde(default)]
    pub builder_thread_id: Option<String>,
    #[serde(default)]
    pub builder_summary: String,
    #[serde(default)]
    pub external_threads: Vec<String>,
    // 3-party StackLease protocol state
    #[serde(default)]
    pub stack_revision: u64,
    #[serde(default)]
    pub active_lease_id: Option<String>,
    #[serde(default)]
    pub active_lease_state: Option<String>,
    #[serde(default)]
    pub active_lease_claimed: Vec<String>,
    #[serde(default)]
    pub active_lease_round: u8,
    #[serde(default)]
    pub active_lease_note: Option<String>,
    /// Per-harness concurrent Builder Bays (e.g. `codex` backend + `claude` UI side-by-side).
    #[serde(default)]
    pub builder_slots: BTreeMap<String, BuilderSlotViz>,
    /// Active/recent Floor Specialist Agents docked beside this project's PM hub (Option 1 hub-and-spoke).
    #[serde(default)]
    pub specialist_agents: BTreeMap<String, SpecialistAgentViz>,
    /// Configured Event Listeners & Project Timers armed on this project's internal signal apron.
    #[serde(default)]
    pub configured_triggers: BTreeMap<String, ConfiguredTriggerViz>,
    /// Recent internal signal packets delivered straight into this project's `SIG` input port.
    #[serde(default)]
    pub recent_signals: Vec<ProjectSignalViz>,
    /// Active envelope currently holding this project's serialized FIFO PM LLM turn lock.
    #[serde(default)]
    pub pm_inbox_active: Option<PmInboxItemViz>,
    /// Waiting envelopes queued behind the active PM LLM turn in strict FIFO order.
    #[serde(default)]
    pub pm_inbox_queued: Vec<PmInboxItemViz>,
    /// Simultaneous, non-blocking Read-Only PM side-thread consultations (bypassing `pm_inbox`).
    #[serde(default)]
    pub ro_pm_consults: Vec<ReadOnlyPmConsultViz>,
    // Live Isometric Filesystem Tree state (populated when git_repo / folder workspace is acquired)
    #[serde(default)]
    pub fs_entries: Vec<FsTreeEntryViz>,
    #[serde(default)]
    pub fs_file_edit_seq: BTreeMap<String, u64>,
    #[serde(default)]
    pub fs_diff_previews: BTreeMap<String, FileDiffPreviewViz>,
    #[serde(default)]
    pub fs_last_edit_paths: Vec<String>,
    #[serde(default)]
    pub fs_last_edit_seq: u64,
    #[serde(default)]
    pub fs_last_edit_tool: Option<String>,
    #[serde(default)]
    pub fs_last_edit_harness: Option<String>,
    // Git Worktrees 3D Board + per-worktree staged FS trees + soft worktree budget
    #[serde(default)]
    pub worktrees: Vec<WorktreeViz>,
    #[serde(default)]
    pub staged_worktree_path: Option<String>,
    #[serde(default)]
    pub fs_entries_by_worktree: BTreeMap<String, Vec<FsTreeEntryViz>>,
    #[serde(default = "default_desired_worktree_limit")]
    pub desired_worktree_limit: u8,
    /// Cluster node IDs/labels that currently hold a JIT-replicated checkout of this project.
    #[serde(default)]
    pub replicas: Vec<String>,
    /// Per-node workspace checkout, worktrees, and live filesystem state keyed by canonical `worker_id`.
    #[serde(default)]
    pub node_workspaces: BTreeMap<String, ProjectNodeWorkspaceViz>,
}

/// Recent Just-In-Time peer-to-peer git bundle replication event between two cluster nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceReplicationViz {
    pub project_id: String,
    pub source_worker_id: String,
    pub target_worker_id: String,
    pub target_path: String,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub dirty_snapshot: bool,
    pub bytes_transferred: u64,
    pub sync_generation: u64,
    pub tick: u64,
}

fn default_desired_worktree_limit() -> u8 {
    3
}

fn default_missing_state() -> String {
    "missing".to_string()
}
fn default_local_worker() -> String {
    "local".to_string()
}
fn default_pi_harness() -> String {
    "pi".to_string()
}
fn default_pi_model() -> String {
    "google-ai-ultra/gemini-4-neon".to_string()
}
fn default_unbound_status() -> String {
    "unbound".to_string()
}
fn default_read_write_access() -> String {
    "read_write".to_string()
}
fn default_read_only_access() -> String {
    "read_only".to_string()
}
fn default_project_only_context() -> String {
    "project_only".to_string()
}

/// Recent feeder dispatch or builder checkpoint arc between Project AI and Builder Station.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeederFlowViz {
    pub id: String,
    pub project_id: String,
    /// `"feed"` (Project AI -> Builder) or `"checkpoint"` (Builder -> Project AI).
    pub direction: String,
    pub worker_id: String,
    pub harness: String,
    pub model: Option<String>,
    pub mode_or_reason: String,
    pub work_ids: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinEntryViz {
    pub project_id: String,
    pub work_id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategorizerRunViz {
    pub burst_id: String,
    pub model: String,
    pub clause_count: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutedClauseViz {
    #[serde(default)]
    pub route_seq: u64,
    pub burst_id: String,
    pub clause_index: usize,
    pub lane: String,
    pub project_id: Option<String>,
    #[serde(default)]
    pub work_id: Option<String>,
    #[serde(default)]
    pub priority: i32,
    pub intent: String,
    pub title: String,
    pub directive: String,
    pub reasoning: String,
    pub action_summary: String,
}

/// Per-building live LLM call-site state strictly driven by actual start/completed/failed events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmCallSiteState {
    /// `"idle"`, `"calling"`, `"completed"`, or `"failed"`.
    pub status: String,
    pub call_id: Option<String>,
    pub burst_id: Option<String>,
    /// Actual reported model name for the active/most recent call (`None` renders explicitly as `"unknown"`).
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    pub total_calls: usize,
    pub input_preview: Option<String>,
    pub output_preview: Option<String>,
    pub context_preview: Option<String>,
    pub error: Option<String>,
}

impl Default for LlmCallSiteState {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            call_id: None,
            burst_id: None,
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_calls: 0,
            input_preview: None,
            output_preview: None,
            context_preview: None,
            error: None,
        }
    }
}

impl LlmCallSiteState {
    pub fn is_calling(&self) -> bool {
        self.status == "calling"
    }

    /// Readable model label for this building's green model box — explicit `"unknown"` if unavailable.
    pub fn model_label(&self) -> &str {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
    }
}

/// Completed LLM answer leaving a dedicated AI building toward Chat / `HISTORY STACK`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerFlowViz {
    pub call_id: String,
    pub burst_id: String,
    pub lane: String,
    pub project_id: Option<String>,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub input_preview: String,
    pub output_preview: String,
    pub reply_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponderRunViz {
    pub burst_id: String,
    pub lane: String,
    pub project_id: Option<String>,
    pub uses_global_context: bool,
    pub context_preview: String,
    pub active: bool,
}

/// Live or completed tool call fired via `harness::Hook` by a Project AI Agent organizing its stack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectToolCallViz {
    pub call_id: String,
    pub tool_call_id: String,
    pub burst_id: String,
    pub project_id: String,
    pub tool_name: String,
    pub arguments_summary: String,
    pub result_summary: Option<String>,
    /// `"calling"`, `"completed"`, or `"failed"`.
    pub status: String,
}

/// Real `harness::Hook`, prompt contract, or tool execution observed on a mini Rust `Harness` factory
/// (`categorizer`, `general_q`, `lookback`, `outbound_composer`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactoryCapabilityCallViz {
    pub factory_id: String,
    pub call_id: String,
    pub invocation_id: String,
    pub capability_name: String,
    /// `"tool"`, `"hook"`, or `"contract"`.
    pub capability_kind: String,
    pub arguments_summary: String,
    pub result_summary: Option<String>,
    /// `"calling"`, `"completed"`, or `"failed"`.
    pub status: String,
}

/// Delivered outbound bus batch (single-item passthrough, multi-item LLM composition, or fallback).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundDeliveryViz {
    pub batch_id: String,
    pub mode: String,
    pub items: Vec<OutboundItemViz>,
    pub composed: bool,
    pub fallback_used: bool,
    pub fallback_error: Option<String>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub message_id: String,
    pub seq: u64,
    pub lane: String,
    pub project_id: Option<String>,
    pub burst_id: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// Aggregated token usage counters for a run, lane, or project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsageTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub total_tokens: u64,
    pub call_count: u64,
}

impl TokenUsageTotals {
    pub fn add(&mut self, input: u64, output: u64, cached_input: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached_input);
        self.total_tokens = self.input_tokens.saturating_add(self.output_tokens);
        self.call_count = self.call_count.saturating_add(1);
    }

    pub fn is_empty(&self) -> bool {
        self.total_tokens == 0 && self.cached_input_tokens == 0 && self.call_count == 0
    }
}

/// Complete run-wide token accounting across control-plane LLMs and coding builder harnesses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTokenBreakdown {
    pub total: TokenUsageTotals,
    pub control_plane: TokenUsageTotals,
    pub builders: TokenUsageTotals,
    /// Per-lane breakdown (`"categorizer"`, `"project_pm"`, `"ro_pm"`, `"specialist"`,
    /// `"general_q"`, `"lookback"`, `"system_ops"`, `"outbound_composer"`, `"builder:codex"`, etc.).
    #[serde(default)]
    pub by_lane: BTreeMap<String, TokenUsageTotals>,
    /// Per-project breakdown keyed by `project_id`.
    #[serde(default)]
    pub by_project: BTreeMap<String, TokenUsageTotals>,
}

fn normalize_token_lane(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "categorizer" => "categorizer".to_string(),
        "project" | "project_pm" | "pm" => "project_pm".to_string(),
        "ro_pm" | "read_only_pm" => "ro_pm".to_string(),
        "general" | "general_q" | "q" => "general_q".to_string(),
        "unsure" | "lookback" | "?" => "lookback".to_string(),
        "system_ops" | "ops" => "system_ops".to_string(),
        "goal_director" | "goals" => "goal_director".to_string(),
        "quota_strategist" | "quota-strategist" | "quota" => "quota_strategist".to_string(),
        "human_trier" | "human-trier" | "trier" => "human_trier".to_string(),
        "discovery" => "discovery".to_string(),
        "specialist" => "specialist".to_string(),
        "outbound" | "outbound_composer" | "composer" => "outbound_composer".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "other".to_string(),
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RunTokenTracker {
    breakdown: RunTokenBreakdown,
    seen_keys: BTreeSet<String>,
}

impl RunTokenTracker {
    pub fn reset(&mut self) {
        self.breakdown = RunTokenBreakdown::default();
        self.seen_keys.clear();
    }

    pub fn snapshot(&self) -> RunTokenBreakdown {
        self.breakdown.clone()
    }

    fn record_entry(
        &mut self,
        dedup_key: Option<String>,
        lane: String,
        project_id: Option<&str>,
        is_builder: bool,
        input: u64,
        output: u64,
        cached_input: u64,
    ) -> bool {
        if input == 0 && output == 0 && cached_input == 0 {
            return false;
        }
        if let Some(key) = dedup_key
            && !self.seen_keys.insert(key)
        {
            return false;
        }
        self.breakdown.total.add(input, output, cached_input);
        if is_builder {
            self.breakdown.builders.add(input, output, cached_input);
        } else {
            self.breakdown.control_plane.add(input, output, cached_input);
        }
        self.breakdown
            .by_lane
            .entry(lane)
            .or_default()
            .add(input, output, cached_input);
        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            self.breakdown
                .by_project
                .entry(pid.to_string())
                .or_default()
                .add(input, output, cached_input);
        }
        true
    }

    /// Record any token-bearing [`VizEvent`]. Returns `true` if newly counted (not a duplicate).
    pub fn record_event(&mut self, event: &VizEvent) -> bool {
        match event {
            VizEvent::BurstCategorized {
                burst_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                (!burst_id.trim().is_empty()).then(|| format!("cat:{burst_id}")),
                "categorizer".to_string(),
                None,
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::ResponderCompleted {
                call_id,
                lane,
                project_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                (!call_id.trim().is_empty()).then(|| format!("resp:{call_id}")),
                normalize_token_lane(lane),
                project_id.as_deref(),
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::OutboundComposeCompleted {
                batch_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                (!batch_id.trim().is_empty()).then(|| format!("ob:{batch_id}")),
                "outbound_composer".to_string(),
                None,
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::OutboundDelivered {
                batch_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                (!batch_id.trim().is_empty()).then(|| format!("ob:{batch_id}")),
                "outbound_composer".to_string(),
                None,
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                (!consult_id.trim().is_empty()).then(|| format!("ropm:{consult_id}")),
                "ro_pm".to_string(),
                Some(project_id.as_str()),
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::SpecialistAgentUpdated {
                project_id,
                input_tokens,
                output_tokens,
                ..
            } => self.record_entry(
                None,
                "specialist".to_string(),
                Some(project_id.as_str()),
                false,
                *input_tokens,
                *output_tokens,
                0,
            ),
            VizEvent::LlmUsageRecorded {
                call_id,
                lane,
                project_id,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => self.record_entry(
                (!call_id.trim().is_empty()).then(|| call_id.clone()),
                normalize_token_lane(lane),
                project_id.as_deref(),
                false,
                *input_tokens,
                *output_tokens,
                *cached_input_tokens,
            ),
            VizEvent::BuilderTokenUsage {
                project_id,
                harness,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => self.record_entry(
                None,
                format!("builder:{}", normalize_harness_key(harness)),
                Some(project_id.as_str()),
                true,
                *input_tokens,
                *output_tokens,
                *cached_input_tokens,
            ),
            _ => false,
        }
    }
}

/// Compute deduplicated run-wide token totals directly from a slice of recorded [`VizEvent`]s.
pub fn compute_run_tokens_from_events(events: &[VizEvent]) -> RunTokenBreakdown {
    let mut tracker = RunTokenTracker::default();
    for ev in events {
        tracker.record_event(ev);
    }
    tracker.snapshot()
}

/// Summary telemetry snapshot exposed alongside Excalidraw elements for HUD gauges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneTelemetry {
    pub mode: SceneMode,
    pub show_grid: bool,
    pub snap_step: f64,
    pub event_count: u64,
    pub total_messages: usize,
    pub open_crate_count: usize,
    pub total_bursts: usize,
    pub project_count: usize,
    pub bin_count: usize,
    pub categorizer_inflight: bool,
    pub routed_clauses: usize,
    pub responder_inflight_lane: Option<String>,
    pub responder_inflight_project: Option<String>,
    pub active_llm_model: Option<String>,
    pub outbound_pending_count: usize,
    pub outbound_composer_inflight: bool,
    pub outbound_composer_model: Option<String>,
    pub outbound_total_passthrough: usize,
    pub outbound_total_composed: usize,
    pub active_timer: Option<BurstTimerViz>,
    pub last_cutoff: Option<FlushedBurstViz>,
    pub last_categorizer: Option<CategorizerRunViz>,
    #[serde(default)]
    pub run_tokens: RunTokenBreakdown,
}

/// Default Houdini-style isometric graph coordinates for core static stations declared via [`iso_graph!`].
/// Dynamic grouped objects (`project:*`, `fs:*`) are placed on demand via [`crate::FloorPlacer`]
/// so newly spawned groups never start overlapped with existing or user-dragged buildings.
pub fn default_node_anchors() -> BTreeMap<String, IsoCoord> {
    iso_graph! {
        node "history"         @ (-34,   0, 0),
        node "belt"            @ (  8,   0, 0),
        node "router_splitter" @ ( 38,   6, 0),
        node "outbound_bus"    @ (  0, -44, 0),
        node "cluster_mesh"    @ ( 44, -86, 0),
        node "contexts_hub"    @ ( 64, -52, 0),
        node "global"          @ ( 64, -24, 0),
        node "scheduler"       @ (100, -24, 0),
        node "agent_hall"      @ (132, -26, 0),
        node "goal_director"   @ (132, -68, 0),
        node "fluff_bin"       @ (-28,  26, 0),
        node "lane_unsure"     @ (-28,  54, 0),
        node "lane_q"          @ (  2,  36, 0),
        node "lane_ops"        @ ( 40,  38, 0),
    }
}

/// Per-project Context policy & override snapshot synced into [`IsoSceneEngine`] so visual
/// Context Wires reflect live per-project attaches, mutes, and default skills with zero drift.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectContextOverrideViz {
    #[serde(default)]
    pub default_context_policy: String,
    #[serde(default)]
    pub attached_contexts: Vec<String>,
    #[serde(default)]
    pub disabled_contexts: Vec<String>,
    #[serde(default)]
    pub default_skills: Vec<String>,
}

/// Live per-building LLM model overrides + control-plane default model synced from daemon/Studio
/// into [`IsoSceneEngine`]. Persists across timeline rewinds (`reset_state`) just like
/// [`DaemonTopologyViz`] and [`ComposableContextsStateViz`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildingModelsStateViz {
    #[serde(default)]
    pub models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// Live application-level Composable Contexts + per-project override state synced from Studio /
/// daemon into [`IsoSceneEngine`]. Persists across timeline rewinds (`reset_state`) just like
/// [`DaemonTopologyViz`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposableContextsStateViz {
    #[serde(default)]
    pub contexts: Vec<anvil_tools::ComposableContext>,
    #[serde(default)]
    pub project_overrides: BTreeMap<String, ProjectContextOverrideViz>,
}

/// Peer node snapshot rendered as an external mesh conduit when attached to a live `anvil-agentd`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonPeerViz {
    pub node_id: String,
    pub label: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub mesh_provider: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_pct: Option<u32>,
    #[serde(default)]
    pub active_builders: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_builders_known: Option<bool>,
    #[serde(default)]
    pub waiting_agents: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_summary: Option<String>,
}

/// Live daemon role & mesh peer context injected from `/api/daemon/status` + `/api/daemon/cluster`.
/// Persists across timeline rewinds (`reset_state`) because it reflects host cluster topology.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonTopologyViz {
    pub attached: bool,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub term: u64,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub node_label: String,
    #[serde(default)]
    pub mesh_provider: String,
    #[serde(default)]
    pub self_os: String,
    #[serde(default)]
    pub self_environment: String,
    #[serde(default)]
    pub self_capabilities: Vec<String>,
    #[serde(default)]
    pub self_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_cpu_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_mem_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_disk_pct: Option<u32>,
    #[serde(default)]
    pub self_active_builders: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_active_builders_known: Option<bool>,
    #[serde(default)]
    pub self_waiting_agents: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_pressure_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_availability_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_quota_summary: Option<String>,
    #[serde(default)]
    pub peers: Vec<DaemonPeerViz>,
}

/// Recorded placement decision inside Iso state for capacity & time-travel visibility (`ANV-22`/`ANV-24`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacementDecisionViz {
    pub project_id: Option<String>,
    pub chosen_node_id: Option<String>,
    pub chosen_node_label: Option<String>,
    pub strategy: String,
    pub reasons: Vec<String>,
    pub tick: u64,
}

/// Recorded AI model response captured in Iso state for time-travel inspection (`ANV-24`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelResponseViz {
    pub tick: u64,
    pub lane: String,
    pub project_id: Option<String>,
    pub model: String,
    pub preview: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Complete historical state snapshot exported at any scrubbed cursor (`ANV-24`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelStateSnapshot {
    pub cursor: usize,
    pub total_events: usize,
    pub projects: Vec<TimeTravelProjectState>,
    pub agents: Vec<TimeTravelAgentState>,
    pub kb_documents: Vec<TimeTravelKbDoc>,
    pub workspace_changes: Vec<TimeTravelFileChange>,
    pub outstanding_tasks: Vec<TimeTravelTaskState>,
    pub active_instructions: Vec<TimeTravelInstructionState>,
    pub model_responses: Vec<ModelResponseViz>,
    pub placement_decisions: Vec<PlacementDecisionViz>,
    pub building_models: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelProjectState {
    pub project_id: String,
    pub name: String,
    pub summary: String,
    pub workspace_path: Option<String>,
    pub worker_id: String,
    pub stack_revision: u64,
    pub builder_paused: bool,
    pub active_count: usize,
    pub queued_count: usize,
    pub completed_count: usize,
    pub worktrees_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelAgentState {
    pub project_id: String,
    pub harness: String,
    pub model: String,
    pub worker_id: String,
    pub status: String,
    pub active_tool: Option<String>,
    pub reasoning_summary: Option<String>,
    pub rolling_summary: String,
    pub lease_state: Option<String>,
    pub claimed_work_ids: Vec<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelKbDoc {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelFileChange {
    pub project_id: String,
    pub worker_id: String,
    pub path: String,
    pub status: String,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub unified_diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelTaskState {
    pub project_id: String,
    pub work_id: String,
    pub title: String,
    pub status: String,
    pub priority: i32,
    pub agent_name: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeTravelInstructionState {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub scope: String,
    pub enabled: bool,
    pub directive_preview: String,
}

/// Core Rust isometric scene mutator (runs identically on native Rust and in browser WASM).
pub struct IsoSceneEngine {
    pub(crate) library: IsoLibrary,
    pub(crate) redraw_base_elements: Vec<Value>,
    pub(crate) rules: BehaviorRuleSet,
    pub(crate) mode: SceneMode,
    pub(crate) show_grid: bool,
    pub(crate) show_fs_tree: bool,
    /// Project IDs hidden purely visually on the isometric floor (all live events still update state).
    pub(crate) hidden_projects: BTreeSet<String>,
    pub(crate) fs_folded_by_project: BTreeMap<String, BTreeSet<String>>,
    pub(crate) worktree_scroll_by_project: BTreeMap<String, usize>,
    pub(crate) snap_step: f64,
    pub(crate) node_anchors: BTreeMap<String, IsoCoord>,
    /// Nodes explicitly moved by the user via `snap_node_delta` (never auto-nudged on growth).
    pub(crate) manually_dragged_nodes: BTreeSet<String>,
    /// Cached footprint signature of the last automatic compound floor reflow so high-frequency
    /// status/token events short-circuit in O(projects) without re-running `FloorPlacer`.
    pub(crate) last_layout_signature: Vec<(String, i32, i32)>,
    /// When true (during multi-event WASM seek replays), defer `reflow_auto_layout` until the
    /// batch completes so replaying thousands of events only runs layout once at the end.
    pub(crate) defer_layout_reflow: bool,
    pub(crate) event_count: u64,
    pub(crate) history_messages: Vec<StoredMessageViz>,
    pub(crate) open_crate_seqs: Vec<u64>,
    pub(crate) active_timer: Option<BurstTimerViz>,
    pub(crate) flushed_bursts: Vec<FlushedBurstViz>,
    /// Burst IDs already accounted for by `BurstCategorized` (deduplicates live `VizTelemetry`
    /// vs durable `ExecutionSpanRecorded` so call counters and model logs never double-count).
    pub(crate) categorized_burst_ids: BTreeSet<String>,
    pub(crate) categorizer_inflight: Option<String>,
    pub(crate) last_categorizer: Option<CategorizerRunViz>,
    pub(crate) categorizer_call: LlmCallSiteState,
    pub(crate) q_call: LlmCallSiteState,
    pub(crate) unsure_call: LlmCallSiteState,
    pub(crate) ops_call: LlmCallSiteState,
    pub(crate) goal_director_call: LlmCallSiteState,
    pub(crate) quota_strategist_call: LlmCallSiteState,
    pub(crate) goal_director_enabled: bool,
    pub(crate) goal_director_active_goals: usize,
    pub(crate) goal_director_pending_vetos: usize,
    pub(crate) goal_director_goal_statuses: BTreeMap<String, String>,
    pub(crate) goal_director_dispatch_statuses: BTreeMap<String, String>,
    pub(crate) goal_director_summary: Option<String>,
    /// Live LLM call & activity state for the Human Trier QA harness (`human_trier`).
    pub(crate) human_trier_call: LlmCallSiteState,
    pub(crate) human_trier_last_project: Option<String>,
    pub(crate) project_calls: BTreeMap<String, LlmCallSiteState>,
    pub(crate) project_tool_calls: Vec<ProjectToolCallViz>,
    pub(crate) factory_capability_calls: Vec<FactoryCapabilityCallViz>,
    pub(crate) feeder_flows: Vec<FeederFlowViz>,
    pub(crate) latest_route_id: Option<String>,
    pub(crate) answer_flows: Vec<AnswerFlowViz>,
    pub(crate) outbound_pending: Vec<OutboundItemViz>,
    pub(crate) outbound_composing_items: Vec<OutboundItemViz>,
    pub(crate) outbound_composer_call: LlmCallSiteState,
    pub(crate) outbound_deliveries: Vec<OutboundDeliveryViz>,
    pub(crate) outbound_total_passthrough: usize,
    pub(crate) outbound_total_composed: usize,
    pub(crate) outbound_total_fallback: usize,
    pub(crate) outbound_last_batch_count: usize,
    pub(crate) responder_state: Option<ResponderRunViz>,
    pub(crate) last_q_context: Option<String>,
    pub(crate) routed_clauses: Vec<RoutedClauseViz>,
    pub(crate) next_route_seq: u64,
    /// Project IDs seen in `ClauseRouted` before `ProjectUpserted` arrives (fixes async channel ordering race).
    pub(crate) pending_project_slots: Vec<String>,
    pub(crate) projects: Vec<ProjectVizState>,
    pub(crate) global_agents: BTreeMap<String, GlobalAgentViz>,
    pub(crate) scheduled_tasks: BTreeMap<String, ScheduledTaskViz>,
    pub(crate) agent_wake_pings: Vec<AgentWakePingViz>,
    pub(crate) bin_entries: Vec<BinEntryViz>,
    pub(crate) last_event_kind: Option<VizEventKind>,
    pub(crate) daemon_topology: Option<DaemonTopologyViz>,
    pub(crate) composable_contexts: Vec<anvil_tools::ComposableContext>,
    pub(crate) synced_agent_profiles: Vec<AgentProfileSyncViz>,
    pub(crate) historical_contexts: Vec<TimeTravelInstructionState>,
    pub(crate) project_context_overrides: BTreeMap<String, ProjectContextOverrideViz>,
    pub(crate) building_models: BTreeMap<String, String>,
    pub(crate) default_llm_model: Option<String>,
    pub(crate) recent_replications: Vec<WorkspaceReplicationViz>,
    pub(crate) placement_decisions: Vec<PlacementDecisionViz>,
    pub(crate) model_responses: Vec<ModelResponseViz>,
    pub(crate) run_tokens: RunTokenTracker,
}

/// Live Shared Agent Hall profile payload synced from `ServerWireMsg::Snapshot` into
/// [`IsoSceneEngine`] so every seeded/operator/PM agent bay renders immediately even on a
/// fresh or archived event log.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentProfileSyncViz {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true_sync")]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub access: String,
    #[serde(default)]
    pub agent_kind: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub backing_project_id: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub process_contexts: Vec<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn default_true_sync() -> bool {
    true
}

impl IsoSceneEngine {
    pub fn new(library_json: &str, redraw_json: Option<&str>) -> Result<Self> {
        let library = IsoLibrary::from_json(library_json)?;
        let redraw_base_elements = match redraw_json {
            Some(raw) => extract_redraw_elements(raw)?,
            None => Vec::new(),
        };
        Ok(Self {
            library,
            redraw_base_elements,
            rules: BehaviorRuleSet::default(),
            mode: SceneMode::ProceduralGrid,
            show_grid: true,
            show_fs_tree: true,
            hidden_projects: BTreeSet::new(),
            fs_folded_by_project: BTreeMap::new(),
            worktree_scroll_by_project: BTreeMap::new(),
            snap_step: 1.0,
            node_anchors: default_node_anchors(),
            manually_dragged_nodes: BTreeSet::new(),
            last_layout_signature: Vec::new(),
            defer_layout_reflow: false,
            event_count: 0,
            history_messages: Vec::new(),
            open_crate_seqs: Vec::new(),
            active_timer: None,
            flushed_bursts: Vec::new(),
            categorized_burst_ids: BTreeSet::new(),
            categorizer_inflight: None,
            last_categorizer: None,
            categorizer_call: LlmCallSiteState::default(),
            q_call: LlmCallSiteState::default(),
            unsure_call: LlmCallSiteState::default(),
            ops_call: LlmCallSiteState::default(),
            goal_director_call: LlmCallSiteState::default(),
            quota_strategist_call: LlmCallSiteState::default(),
            goal_director_enabled: true,
            goal_director_active_goals: 0,
            goal_director_pending_vetos: 0,
            goal_director_goal_statuses: BTreeMap::new(),
            goal_director_dispatch_statuses: BTreeMap::new(),
            goal_director_summary: None,
            human_trier_call: LlmCallSiteState::default(),
            human_trier_last_project: None,
            project_calls: BTreeMap::new(),
            project_tool_calls: Vec::new(),
            factory_capability_calls: Vec::new(),
            feeder_flows: Vec::new(),
            latest_route_id: None,
            answer_flows: Vec::new(),
            outbound_pending: Vec::new(),
            outbound_composing_items: Vec::new(),
            outbound_composer_call: LlmCallSiteState::default(),
            outbound_deliveries: Vec::new(),
            outbound_total_passthrough: 0,
            outbound_total_composed: 0,
            outbound_total_fallback: 0,
            outbound_last_batch_count: 0,
            responder_state: None,
            last_q_context: None,
            routed_clauses: Vec::new(),
            next_route_seq: 0,
            pending_project_slots: Vec::new(),
            projects: Vec::new(),
            global_agents: BTreeMap::new(),
            scheduled_tasks: BTreeMap::new(),
            agent_wake_pings: Vec::new(),
            bin_entries: Vec::new(),
            last_event_kind: None,
            daemon_topology: None,
            composable_contexts: Vec::new(),
            synced_agent_profiles: Vec::new(),
            historical_contexts: Vec::new(),
            project_context_overrides: BTreeMap::new(),
            building_models: BTreeMap::new(),
            default_llm_model: None,
            recent_replications: Vec::new(),
            placement_decisions: Vec::new(),
            model_responses: Vec::new(),
            run_tokens: RunTokenTracker::default(),
        })
    }

    pub fn set_daemon_topology(&mut self, topology: Option<DaemonTopologyViz>) {
        self.daemon_topology = topology.filter(|t| t.attached);
        self.reconcile_topology_node_workspaces();
        self.reflow_auto_layout(false);
    }

    /// Canonicalize any raw `worker_id` (`"local"`, node label, or node ID) against live topology.
    pub(crate) fn canonical_worker_key(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
            if (trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("local")
                || trimmed.eq_ignore_ascii_case(&topo.node_id)
                || (!topo.node_label.trim().is_empty()
                    && trimmed.eq_ignore_ascii_case(&topo.node_label)))
                && !topo.node_id.trim().is_empty()
            {
                return topo.node_id.clone();
            }
            if let Some(peer) = topo.peers.iter().find(|p| {
                p.node_id.eq_ignore_ascii_case(trimmed)
                    || (!p.label.trim().is_empty() && p.label.eq_ignore_ascii_case(trimmed))
            }) {
                return peer.node_id.clone();
            }
        }
        if trimmed.is_empty() {
            "local".to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub(crate) fn fs_island_node_id(project_id: &str, worker_key: &str) -> String {
        format!("fs:{project_id}@{worker_key}")
    }

    pub(crate) fn is_local_worker_key(&self, worker_key: &str) -> bool {
        let w = worker_key.trim();
        if w.is_empty() || w.eq_ignore_ascii_case("local") {
            return true;
        }
        self.daemon_topology
            .as_ref()
            .filter(|t| t.attached)
            .is_some_and(|t| {
                w.eq_ignore_ascii_case(&t.node_id)
                    || (!t.node_label.trim().is_empty() && w.eq_ignore_ascii_case(&t.node_label))
            })
    }

    pub(crate) fn worker_display_label(&self, worker_key: &str) -> String {
        let trimmed = worker_key.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
            return self
                .daemon_topology
                .as_ref()
                .filter(|t| t.attached)
                .map(|t| t.node_label.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("local")
                .to_string();
        }
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
            if topo.node_id.eq_ignore_ascii_case(trimmed)
                || topo.node_label.eq_ignore_ascii_case(trimmed)
            {
                return if topo.node_label.trim().is_empty() {
                    "local".to_string()
                } else {
                    topo.node_label.clone()
                };
            }
            if let Some(peer) = topo.peers.iter().find(|p| {
                p.node_id.eq_ignore_ascii_case(trimmed) || p.label.eq_ignore_ascii_case(trimmed)
            }) && !peer.label.trim().is_empty()
            {
                return peer.label.clone();
            }
        }
        if trimmed.starts_with("node-") && trimmed.len() > 13 {
            return format!("{}…", &trimmed[..10]);
        }
        trimmed.to_string()
    }

    /// Deterministically ordered canonical node keys for `proj`'s equivalent Node Platform Islands.
    /// Local node always sits in slot 0, followed by peers alphabetically by display label, so
    /// islands NEVER flip physical positions when primary switches across nodes!
    pub(crate) fn sorted_project_node_keys(&self, proj: &ProjectVizState) -> Vec<String> {
        let mut keys: Vec<String> = proj.node_workspaces.keys().cloned().collect();
        keys.sort_by(|a, b| {
            let a_local = self.is_local_worker_key(a);
            let b_local = self.is_local_worker_key(b);
            let a_lbl = self.worker_display_label(a).to_ascii_lowercase();
            let b_lbl = self.worker_display_label(b).to_ascii_lowercase();
            b_local
                .cmp(&a_local)
                .then_with(|| a_lbl.cmp(&b_lbl))
                .then_with(|| a.cmp(b))
        });
        keys
    }

    /// Return builder slots assigned to `worker_key` on `proj` (matching canonical node keys).
    pub(crate) fn builder_slots_for_node(
        &self,
        proj: &ProjectVizState,
        worker_key: &str,
    ) -> Vec<BuilderSlotViz> {
        let all = effective_builder_slots(proj);
        let primary_key = self.canonical_worker_key(&proj.worker_id);
        let target_key = self.canonical_worker_key(worker_key);
        let mut matched: Vec<BuilderSlotViz> = all
            .into_iter()
            .filter(|slot| {
                let slot_key = self.canonical_worker_key(&slot.worker_id);
                if slot_key.eq_ignore_ascii_case(&target_key) {
                    true
                } else {
                    // Fallback: if slot's worker_id doesn't match ANY known node_workspace key,
                    // attach it to the project's primary node so no worker is ever stranded.
                    !proj.node_workspaces.contains_key(&slot_key)
                        && target_key.eq_ignore_ascii_case(&primary_key)
                }
            })
            .collect();
        matched.sort_by(|a, b| {
            harness_sort_rank(&a.harness)
                .cmp(&harness_sort_rank(&b.harness))
                .then_with(|| a.harness.cmp(&b.harness))
        });
        matched
    }

    fn resolve_target_node_key(&self, proj: &ProjectVizState, worker_id: Option<&str>) -> String {
        if let Some(raw) = worker_id.map(str::trim).filter(|s| !s.is_empty()) {
            let canon = self.canonical_worker_key(raw);
            if proj.node_workspaces.contains_key(&canon) {
                return canon;
            }
            if proj.node_workspaces.contains_key(raw) {
                return raw.to_string();
            }
            return canon;
        }
        let primary = self.canonical_worker_key(&proj.worker_id);
        if proj.node_workspaces.contains_key(&primary) {
            return primary;
        }
        self.sorted_project_node_keys(proj)
            .into_iter()
            .next()
            .unwrap_or(primary)
    }

    fn reconcile_topology_node_workspaces(&mut self) {
        let Some(topo) = self.daemon_topology.clone().filter(|t| t.attached) else {
            return;
        };
        let self_nid = topo.node_id.trim().to_string();
        if self_nid.is_empty() {
            return;
        }
        let mut rekeyed_anchors: Vec<(String, String)> = Vec::new();
        for proj in &mut self.projects {
            if let Some(local_ws) = proj.node_workspaces.remove("local") {
                let target = proj
                    .node_workspaces
                    .entry(self_nid.clone())
                    .or_insert_with(|| ProjectNodeWorkspaceViz::new(self_nid.clone()));
                if target.workspace_path.is_none() {
                    target.workspace_path = local_ws.workspace_path;
                }
                if target.fs_entries.is_empty() {
                    target.fs_entries = local_ws.fs_entries;
                    target.fs_file_edit_seq = local_ws.fs_file_edit_seq;
                    target.fs_diff_previews = local_ws.fs_diff_previews;
                    target.fs_last_edit_paths = local_ws.fs_last_edit_paths;
                    target.fs_last_edit_seq = local_ws.fs_last_edit_seq;
                    target.fs_last_edit_tool = local_ws.fs_last_edit_tool;
                    target.fs_last_edit_harness = local_ws.fs_last_edit_harness;
                }
                if target.worktrees.is_empty() {
                    target.worktrees = local_ws.worktrees;
                    target.staged_worktree_path = local_ws.staged_worktree_path;
                    target.fs_entries_by_worktree = local_ws.fs_entries_by_worktree;
                }
                target.verified_git |= local_ws.verified_git;
                rekeyed_anchors.push((
                    Self::fs_island_node_id(&proj.id, "local"),
                    Self::fs_island_node_id(&proj.id, &self_nid),
                ));
            }
            if proj.worker_id.eq_ignore_ascii_case("local") {
                proj.worker_id = self_nid.clone();
            }
            for slot in proj.builder_slots.values_mut() {
                if slot.worker_id.eq_ignore_ascii_case("local") {
                    slot.worker_id = self_nid.clone();
                } else if let Some(peer) = topo
                    .peers
                    .iter()
                    .find(|p| p.label.eq_ignore_ascii_case(&slot.worker_id))
                {
                    slot.worker_id = peer.node_id.clone();
                }
            }
            // Refresh live online/offline status for known peer node islands
            for (wkey, node_ws) in &mut proj.node_workspaces {
                if wkey.eq_ignore_ascii_case(&self_nid) {
                    node_ws.host_offline = false;
                } else if let Some(peer) = topo
                    .peers
                    .iter()
                    .find(|p| p.node_id.eq_ignore_ascii_case(wkey) || p.label.eq_ignore_ascii_case(wkey))
                {
                    node_ws.host_offline = !peer.online;
                }
            }
        }
        for (old_k, new_k) in rekeyed_anchors {
            if let Some(pos) = self.node_anchors.remove(&old_k) {
                self.node_anchors.entry(new_k.clone()).or_insert(pos);
            }
            if self.manually_dragged_nodes.remove(&old_k) {
                self.manually_dragged_nodes.insert(new_k.clone());
            }
            if let Some(f) = self.fs_folded_by_project.remove(&old_k) {
                self.fs_folded_by_project.entry(new_k.clone()).or_insert(f);
            }
            if let Some(s) = self.worktree_scroll_by_project.remove(&old_k) {
                self.worktree_scroll_by_project.entry(new_k).or_insert(s);
            }
        }
    }

    /// Replace live per-building LLM model overrides and the control-plane default model.
    pub fn set_building_models_state(&mut self, state: BuildingModelsStateViz) {
        self.building_models = state.models;
        self.default_llm_model = state
            .default_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "none" && s != "unknown");
    }

    pub(crate) fn building_model_override(&self, slot: &str) -> Option<String> {
        if let Some(m) = self.building_models.get(slot)
            && !m.trim().is_empty()
        {
            return Some(m.trim().to_string());
        }
        if slot.starts_with("project_manager:")
            && let Some(m) = self.building_models.get("project_manager")
            && !m.trim().is_empty()
        {
            return Some(m.trim().to_string());
        }
        None
    }

    /// Resolve an effective [`LlmCallSiteState`] for `slot` so configured building model overrides
    /// (or the control-plane default model) appear immediately on the building's `ModelTag` pill
    /// even before the next LLM call starts.
    pub(crate) fn effective_llm_call_state(
        &self,
        slot: &str,
        raw: &LlmCallSiteState,
    ) -> (LlmCallSiteState, bool) {
        let mut eff = raw.clone();
        if let Some(ov) = self.building_model_override(slot) {
            eff.model = Some(ov);
            return (eff, true);
        }
        if eff
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
            && let Some(ref def) = self.default_llm_model
        {
            eff.model = Some(def.clone());
        }
        (eff, false)
    }

    /// Replace the live application-level Composable Contexts and per-project overrides rendered
    /// on the 3D Laws & Contexts Deck (`contexts_hub`) and its overhead target wires.
    pub fn set_composable_contexts_state(&mut self, state: ComposableContextsStateViz) {
        self.composable_contexts = state.contexts;
        self.project_context_overrides = state.project_overrides;
        self.reflow_auto_layout(false);
    }

    /// Convenience helper for setting application-level Composable Contexts with no project overrides.
    pub fn set_composable_contexts(&mut self, contexts: Vec<anvil_tools::ComposableContext>) {
        self.composable_contexts = contexts;
        self.reflow_auto_layout(false);
    }

    /// Synchronize the live Shared Agent Hall roster (`*`) from `ServerWireMsg::Snapshot` into
    /// `self.global_agents` without polluting the replay event log, preserving any live run state
    /// (`status`, `run_count`, `summary`, `findings`) already accumulated from events.
    pub fn set_agent_profiles(&mut self, profiles: Vec<AgentProfileSyncViz>) {
        self.synced_agent_profiles = profiles;
        self.apply_synced_agent_profiles();
        self.reflow_auto_layout(false);
    }

    fn apply_synced_agent_profiles(&mut self) {
        let mut live_ids = std::collections::BTreeSet::new();
        for p in self.synced_agent_profiles.clone() {
            if p.id.trim().is_empty() {
                continue;
            }
            live_ids.insert(p.id.clone());
            let prev = self.global_agents.get(&p.id).cloned();
            self.global_agents.insert(
                p.id.clone(),
                GlobalAgentViz {
                    profile_id: p.id.clone(),
                    profile_name: if p.name.trim().is_empty() {
                        p.id.clone()
                    } else {
                        p.name
                    },
                    enabled: p.enabled,
                    has_stack_drained_listener: prev
                        .as_ref()
                        .map(|x| x.has_stack_drained_listener)
                        .unwrap_or(false),
                    has_agent_settled_listener: prev
                        .as_ref()
                        .map(|x| x.has_agent_settled_listener)
                        .unwrap_or(false),
                    timer_interval_secs: prev.as_ref().and_then(|x| x.timer_interval_secs),
                    description: p.description,
                    access: if p.access.trim().is_empty() {
                        "read_only".to_string()
                    } else {
                        p.access
                    },
                    agent_kind: if p.agent_kind.trim().is_empty() {
                        prev.as_ref()
                            .map(|x| x.agent_kind.clone())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "specialist".to_string())
                    } else {
                        p.agent_kind
                    },
                    origin: if p.origin.trim().is_empty() {
                        prev.as_ref().map(|x| x.origin.clone()).unwrap_or_default()
                    } else {
                        p.origin
                    },
                    backing_project_id: p
                        .backing_project_id
                        .or_else(|| prev.as_ref().and_then(|x| x.backing_project_id.clone())),
                    skills: p.skills,
                    process_contexts: p.process_contexts,
                    allowed_tools: p.allowed_tools,
                    model: p.model.or_else(|| prev.as_ref().and_then(|x| x.model.clone())),
                    status: prev
                        .as_ref()
                        .map(|x| x.status.clone())
                        .unwrap_or_else(|| "idle".to_string()),
                    active_project_id: prev.as_ref().and_then(|x| x.active_project_id.clone()),
                    last_trigger: prev
                        .as_ref()
                        .map(|x| x.last_trigger.clone())
                        .unwrap_or_default(),
                    summary: prev
                        .as_ref()
                        .map(|x| x.summary.clone())
                        .unwrap_or_default(),
                    findings: prev
                        .as_ref()
                        .map(|x| x.findings.clone())
                        .unwrap_or_default(),
                    run_count: prev.as_ref().map(|x| x.run_count).unwrap_or(0),
                    last_updated_tick: prev
                        .as_ref()
                        .map(|x| x.last_updated_tick)
                        .unwrap_or(self.event_count),
                },
            );
        }
        if !live_ids.is_empty() {
            self.global_agents.retain(|id, _| live_ids.contains(id));
        }
    }

    /// Read the active Composable Contexts currently synced into this scene engine.
    pub fn composable_contexts(&self) -> &[anvil_tools::ComposableContext] {
        &self.composable_contexts
    }

    /// Read the effective per-project context override for `project_id` (if configured).
    pub(crate) fn project_context_override(&self, project_id: &str) -> Option<&ProjectContextOverrideViz> {
        self.project_context_overrides.get(project_id).or_else(|| {
            self.project_context_overrides
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(project_id))
                .map(|(_, v)| v)
        })
    }

    pub fn library(&self) -> &IsoLibrary {
        &self.library
    }

    pub fn rules(&self) -> &BehaviorRuleSet {
        &self.rules
    }

    pub fn set_rule(&mut self, rule: BehaviorRule) {
        self.rules.upsert_rule(rule);
    }

    pub fn reset_rules(&mut self) {
        self.rules = BehaviorRuleSet::default();
    }

    pub fn mode(&self) -> SceneMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: SceneMode) {
        self.mode = mode;
    }

    pub fn show_grid(&self) -> bool {
        self.show_grid
    }

    pub fn set_show_grid(&mut self, show: bool) {
        self.show_grid = show;
    }

    pub fn show_fs_tree(&self) -> bool {
        self.show_fs_tree
    }

    pub fn set_show_fs_tree(&mut self, show: bool) {
        if self.show_fs_tree != show {
            self.show_fs_tree = show;
            self.reflow_auto_layout(false);
        }
    }

    pub fn hidden_projects(&self) -> Vec<String> {
        self.hidden_projects.iter().cloned().collect()
    }

    pub fn is_project_hidden(&self, project_id: &str) -> bool {
        self.hidden_projects.contains(project_id)
    }

    pub fn set_hidden_projects(&mut self, hidden: impl IntoIterator<Item = String>) {
        self.hidden_projects = hidden
            .into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
        self.reflow_auto_layout(false);
    }

    /// Toggle visual visibility for one project mat on the isometric floor.
    /// Returns `true` if the project is now hidden, `false` if visible.
    pub fn toggle_project_hidden(&mut self, project_id: &str) -> bool {
        let id = project_id.trim();
        if id.is_empty() {
            return false;
        }
        let now_hidden = if self.hidden_projects.remove(id) {
            false
        } else {
            self.hidden_projects.insert(id.to_string());
            true
        };
        self.reflow_auto_layout(false);
        now_hidden
    }

    /// Focus visually on a single project mat by hiding all other tracked/pending projects.
    pub fn focus_only_project(&mut self, project_id: &str) {
        let target = project_id.trim();
        if target.is_empty() {
            return;
        }
        let mut next = BTreeSet::new();
        for proj in &self.projects {
            if proj.id != target {
                next.insert(proj.id.clone());
            }
        }
        for pending in &self.pending_project_slots {
            if pending != target {
                next.insert(pending.clone());
            }
        }
        self.hidden_projects = next;
        self.reflow_auto_layout(false);
    }

    /// Unhide every project mat on the isometric floor.
    pub fn show_all_projects(&mut self) {
        self.hidden_projects.clear();
        self.reflow_auto_layout(false);
    }

    pub fn toggle_fs_folder(&mut self, project_id: &str, folder_path: &str) {
        self.toggle_fs_folder_for(project_id, None, folder_path);
    }

    pub fn toggle_fs_folder_for(
        &mut self,
        project_id: &str,
        worker_id: Option<&str>,
        folder_path: &str,
    ) {
        let norm = normalize_rel_path(folder_path, None).unwrap_or_default();
        let wkey = self
            .projects
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| self.resolve_target_node_key(p, worker_id))
            .unwrap_or_else(|| self.canonical_worker_key(worker_id.unwrap_or("local")));
        let island_key = Self::fs_island_node_id(project_id, &wkey);
        let set = self.fs_folded_by_project.entry(island_key).or_default();
        if !set.remove(&norm) {
            set.insert(norm);
        }
        self.reflow_auto_layout(false);
    }

    pub fn set_fs_fold_all(&mut self, project_id: &str, folded: bool) {
        self.set_fs_fold_all_for(project_id, None, folded);
    }

    pub fn set_fs_fold_all_for(
        &mut self,
        project_id: &str,
        worker_id: Option<&str>,
        folded: bool,
    ) {
        let (island_key, dir_paths) = if let Some(proj) = self.projects.iter().find(|p| p.id == project_id) {
            let wkey = self.resolve_target_node_key(proj, worker_id);
            let ik = Self::fs_island_node_id(project_id, &wkey);
            let entries = proj
                .node_workspaces
                .get(&wkey)
                .map(|nw| nw.fs_entries.as_slice())
                .unwrap_or(proj.fs_entries.as_slice());
            let dirs: Vec<String> = entries
                .iter()
                .filter(|e| e.is_dir && !e.path.is_empty())
                .map(|e| e.path.clone())
                .collect();
            (ik, dirs)
        } else {
            let wkey = self.canonical_worker_key(worker_id.unwrap_or("local"));
            (Self::fs_island_node_id(project_id, &wkey), Vec::new())
        };
        let set = self.fs_folded_by_project.entry(island_key).or_default();
        set.clear();
        if folded {
            if dir_paths.is_empty() {
                set.insert(String::new());
            } else {
                for d in dir_paths {
                    set.insert(d);
                }
            }
        }
        self.reflow_auto_layout(false);
    }

    pub fn fs_diff_preview(&self, project_id: &str, path: &str) -> Option<&FileDiffPreviewViz> {
        self.fs_diff_preview_for(project_id, None, path)
    }

    pub fn fs_diff_preview_for(
        &self,
        project_id: &str,
        worker_id: Option<&str>,
        path: &str,
    ) -> Option<&FileDiffPreviewViz> {
        let norm = normalize_rel_path(path, None)?;
        let proj = self.projects.iter().find(|p| p.id == project_id)?;
        let wkey = self.resolve_target_node_key(proj, worker_id);
        proj.node_workspaces
            .get(&wkey)
            .and_then(|nw| nw.fs_diff_previews.get(&norm))
            .or_else(|| proj.fs_diff_previews.get(&norm))
    }

    /// Return the currently staged git worktree path for `project_id`, if any.
    pub fn staged_worktree_path(&self, project_id: &str) -> Option<String> {
        self.staged_worktree_path_for(project_id, None)
    }

    pub fn staged_worktree_path_for(
        &self,
        project_id: &str,
        worker_id: Option<&str>,
    ) -> Option<String> {
        let proj = self.projects.iter().find(|p| p.id == project_id)?;
        let wkey = self.resolve_target_node_key(proj, worker_id);
        if let Some(node_ws) = proj.node_workspaces.get(&wkey) {
            let list = effective_node_worktrees(&proj.id, node_ws);
            if list.is_empty() {
                return node_ws
                    .staged_worktree_path
                    .clone()
                    .or_else(|| node_ws.workspace_path.clone());
            }
            let idx = effective_node_staged_worktree_index(node_ws, &list);
            return Some(list[idx].path.clone());
        }
        let list = effective_worktrees(proj);
        if list.is_empty() {
            return proj.staged_worktree_path.clone().or_else(|| proj.workspace_path.clone());
        }
        let idx = effective_staged_worktree_index(proj, &list);
        Some(list[idx].path.clone())
    }

    /// Select and stage a specific git worktree onto `project_id`'s node island stage.
    /// Returns the newly staged canonical worktree path if found.
    pub fn select_worktree(&mut self, project_id: &str, worktree_path: &str) -> Option<String> {
        self.select_worktree_for(project_id, None, worktree_path)
    }

    pub fn select_worktree_for(
        &mut self,
        project_id: &str,
        worker_id: Option<&str>,
        worktree_path: &str,
    ) -> Option<String> {
        let slot_idx = self.projects.iter().position(|p| p.id == project_id)?;
        let wkey = self.resolve_target_node_key(&self.projects[slot_idx], worker_id);
        let primary_key = self.canonical_worker_key(&self.projects[slot_idx].worker_id);
        let (target_path, target_idx, total) = {
            let proj = &self.projects[slot_idx];
            if let Some(node_ws) = proj.node_workspaces.get(&wkey) {
                let list = effective_node_worktrees(&proj.id, node_ws);
                let idx = list.iter().position(|w| w.path == worktree_path)?;
                (list[idx].path.clone(), idx, list.len())
            } else {
                let list = effective_worktrees(proj);
                let idx = list.iter().position(|w| w.path == worktree_path)?;
                (list[idx].path.clone(), idx, list.len())
            }
        };

        {
            let proj = &mut self.projects[slot_idx];
            if let Some(node_ws) = proj.node_workspaces.get_mut(&wkey) {
                let changed = node_ws.staged_worktree_path.as_deref() != Some(target_path.as_str());
                node_ws.staged_worktree_path = Some(target_path.clone());
                if let Some(cached) = node_ws.fs_entries_by_worktree.get(&target_path).cloned() {
                    node_ws.fs_entries = cached;
                } else if changed && node_ws.workspace_path.as_deref() != Some(target_path.as_str()) {
                    node_ws.fs_entries.clear();
                }
                if wkey == primary_key {
                    proj.staged_worktree_path = node_ws.staged_worktree_path.clone();
                    proj.fs_entries = node_ws.fs_entries.clone();
                }
            } else {
                let changed = proj.staged_worktree_path.as_deref() != Some(target_path.as_str());
                proj.staged_worktree_path = Some(target_path.clone());
                if let Some(cached) = proj.fs_entries_by_worktree.get(&target_path).cloned() {
                    proj.fs_entries = cached;
                } else if changed && proj.workspace_path.as_deref() != Some(target_path.as_str()) {
                    proj.fs_entries.clear();
                }
            }
        }

        let island_key = Self::fs_island_node_id(project_id, &wkey);
        let scroll = self
            .worktree_scroll_by_project
            .entry(island_key)
            .or_insert(0);
        keep_worktree_in_view(
            scroll,
            target_idx,
            total,
            crate::floor_layout::MAX_VISIBLE_WORKTREES,
        );
        self.ensure_node_fs_anchor(slot_idx, project_id, &wkey);
        Some(target_path)
    }

    /// Step the staged git worktree selection up (`delta < 0`) or down (`delta > 0`) on the 3D board.
    pub fn step_worktree(&mut self, project_id: &str, delta: i32) -> Option<String> {
        self.step_worktree_for(project_id, None, delta)
    }

    pub fn step_worktree_for(
        &mut self,
        project_id: &str,
        worker_id: Option<&str>,
        delta: i32,
    ) -> Option<String> {
        let slot_idx = self.projects.iter().position(|p| p.id == project_id)?;
        let wkey = self.resolve_target_node_key(&self.projects[slot_idx], worker_id);
        let target_path = {
            let proj = &self.projects[slot_idx];
            if let Some(node_ws) = proj.node_workspaces.get(&wkey) {
                let list = effective_node_worktrees(&proj.id, node_ws);
                if list.is_empty() {
                    return None;
                }
                let cur = effective_node_staged_worktree_index(node_ws, &list);
                let next = (cur as i64 + delta as i64).clamp(0, (list.len() - 1) as i64) as usize;
                list[next].path.clone()
            } else {
                let list = effective_worktrees(proj);
                if list.is_empty() {
                    return None;
                }
                let cur = effective_staged_worktree_index(proj, &list);
                let next = (cur as i64 + delta as i64).clamp(0, (list.len() - 1) as i64) as usize;
                list[next].path.clone()
            }
        };
        self.select_worktree_for(project_id, Some(&wkey), &target_path)
    }

    /// Add all active core control-plane stations (with live dynamic widths for `agent_hall`,
    /// `cluster_mesh`, and `contexts_hub`) into a [`crate::FloorPlacer`].
    fn add_core_stations_to_placer(
        &self,
        placer: &mut crate::floor_layout::FloorPlacer,
        exclude_node_id: Option<&str>,
    ) {
        const CORE_IDS: [&str; 12] = [
            "history",
            "belt",
            "router_splitter",
            "outbound_bus",
            "global",
            "scheduler",
            "goal_director",
            "quota_strategist",
            "fluff_bin",
            "lane_q",
            "lane_unsure",
            "lane_ops",
        ];
        for cid in CORE_IDS {
            if exclude_node_id == Some(cid) {
                continue;
            }
            let anchor = self
                .node_anchors
                .get(cid)
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor(cid));
            let bounds = crate::floor_layout::core_group_local_bounds(cid).at_anchor(anchor);
            placer.add_occupied(cid, bounds);
        }
        if !self.global_agents.is_empty() && exclude_node_id != Some("agent_hall") {
            let anchor = self
                .node_anchors
                .get("agent_hall")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("agent_hall"));
            let (w, d) = crate::floor_layout::agent_hall_dimensions(self.global_agents.len());
            let bounds = crate::render_ir::IsoBounds::from_box(anchor.x, anchor.y, anchor.z, w, d, 5.2);
            placer.add_occupied("agent_hall", bounds);
        }
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached)
            && exclude_node_id != Some("cluster_mesh")
        {
            let anchor = self
                .node_anchors
                .get("cluster_mesh")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("cluster_mesh"));
            let (w, d) = crate::floor_layout::cluster_mesh_dimensions(1 + topo.peers.len());
            let bounds = crate::render_ir::IsoBounds::from_box(
                anchor.x,
                anchor.y - 1.2,
                anchor.z,
                w,
                d + 1.2,
                5.4,
            );
            placer.add_occupied("cluster_mesh", bounds);
        }
        if !self.composable_contexts.is_empty() && exclude_node_id != Some("contexts_hub") {
            let anchor = self
                .node_anchors
                .get("contexts_hub")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("contexts_hub"));
            let (w, d) = crate::floor_layout::contexts_hub_dimensions(self.composable_contexts.len());
            let bounds = crate::render_ir::IsoBounds::from_box(
                anchor.x,
                anchor.y - 0.9,
                anchor.z,
                w,
                d + 0.9,
                4.4,
            );
            placer.add_occupied("contexts_hub", bounds);
        }
    }

    fn slot_project_id(&self, slot_idx: usize) -> Option<&str> {
        if slot_idx < self.projects.len() {
            Some(self.projects[slot_idx].id.as_str())
        } else {
            self.pending_project_slots
                .get(slot_idx - self.projects.len())
                .map(String::as_str)
        }
    }

    fn project_local_bounds_for_slot(&self, slot_idx: usize) -> crate::render_ir::IsoBounds {
        let slot_count = self
            .projects
            .get(slot_idx)
            .map(|p| effective_builder_slots(p).len())
            .unwrap_or(1);
        crate::floor_layout::project_group_local_bounds_for(slot_count)
    }

    /// Build a [`crate::FloorPlacer`] populated with the true aggregate [`crate::IsoBounds`] of
    /// every currently active grouped object on the floor (core stations, visible registered/pending
    /// projects, and active filesystem islands).
    pub(crate) fn build_floor_placer(
        &self,
        exclude_node_id: Option<&str>,
        tight_parent_id: Option<&str>,
    ) -> crate::floor_layout::FloorPlacer {
        let mut placer = crate::floor_layout::FloorPlacer::new();
        self.add_core_stations_to_placer(&mut placer, exclude_node_id);

        // 2. Visible registered projects + pending reserved slots
        let total_slots = self.projects.len() + self.pending_project_slots.len();
        for slot_idx in 0..total_slots {
            if self
                .slot_project_id(slot_idx)
                .is_some_and(|pid| self.is_project_hidden(pid))
            {
                continue;
            }
            let key = format!("project:{slot_idx}");
            if exclude_node_id == Some(key.as_str()) {
                continue;
            }
            let anchor = self
                .node_anchors
                .get(&key)
                .copied()
                .unwrap_or_else(|| crate::floor_layout::preferred_project_slot(slot_idx));
            let proj_local = self.project_local_bounds_for_slot(slot_idx);
            let bounds = proj_local.at_anchor(anchor);
            if tight_parent_id == Some(key.as_str()) {
                placer.add_occupied_with_gap(
                    key,
                    bounds,
                    crate::floor_layout::PROJECT_TO_ISLAND_GAP - 0.5,
                );
            } else {
                placer.add_occupied(key, bounds);
            }
        }

        // 3. Active Per-Node Platform Islands for visible projects
        let empty_folded = BTreeSet::new();
        for (slot_idx, proj) in self.projects.iter().enumerate() {
            if self.is_project_hidden(&proj.id) {
                continue;
            }
            let node_keys = self.sorted_project_node_keys(proj);
            for (island_idx, wkey) in node_keys.iter().enumerate() {
                let Some(node_ws) = proj.node_workspaces.get(wkey) else {
                    continue;
                };
                let fs_key = Self::fs_island_node_id(&proj.id, wkey);
                if exclude_node_id == Some(fs_key.as_str()) {
                    continue;
                }
                let folded = self
                    .fs_folded_by_project
                    .get(&fs_key)
                    .unwrap_or(&empty_folded);
                let worker_count = self.builder_slots_for_node(proj, wkey).len();
                let local = crate::floor_layout::node_island_local_bounds(
                    &proj.id,
                    node_ws,
                    worker_count,
                    folded,
                    self.show_fs_tree,
                );
                let anchor = self.node_fs_anchor_for(slot_idx, &proj.id, wkey, island_idx);
                placer.add_occupied(fs_key, local.at_anchor(anchor));
            }
        }

        placer
    }

    /// Compact structural signature capturing every live dimension that affects automatic floor spacing.
    fn compute_layout_signature(&self) -> Vec<(String, i32, i32)> {
        let mut sig: Vec<(String, i32, i32)> = Vec::new();
        sig.push((
            "__meta__".to_string(),
            if self.show_fs_tree { 1 } else { 0 },
            (self.snap_step * 10.0).round() as i32,
        ));
        if !self.global_agents.is_empty() {
            let (w, d) = crate::floor_layout::agent_hall_dimensions(self.global_agents.len());
            sig.push((
                "agent_hall".to_string(),
                (w * 10.0).round() as i32,
                (d * 10.0).round() as i32,
            ));
        }
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
            let (w, d) = crate::floor_layout::cluster_mesh_dimensions(1 + topo.peers.len());
            sig.push((
                "cluster_mesh".to_string(),
                (w * 10.0).round() as i32,
                (d * 10.0).round() as i32,
            ));
        }
        if !self.composable_contexts.is_empty() {
            let (w, d) = crate::floor_layout::contexts_hub_dimensions(self.composable_contexts.len());
            sig.push((
                "contexts_hub".to_string(),
                (w * 10.0).round() as i32,
                (d * 10.0).round() as i32,
            ));
        }

        let empty_folded = BTreeSet::new();
        let total_slots = self.projects.len() + self.pending_project_slots.len();
        for slot_idx in 0..total_slots {
            if self
                .slot_project_id(slot_idx)
                .is_some_and(|pid| self.is_project_hidden(pid))
            {
                continue;
            }
            let key = format!("project:{slot_idx}");
            let plocal = self.project_local_bounds_for_slot(slot_idx);
            sig.push((
                key,
                (plocal.width() * 10.0).round() as i32,
                (plocal.depth() * 10.0).round() as i32,
            ));
            if let Some(proj) = self.projects.get(slot_idx) {
                for wkey in self.sorted_project_node_keys(proj) {
                    let Some(node_ws) = proj.node_workspaces.get(&wkey) else {
                        continue;
                    };
                    let fs_key = Self::fs_island_node_id(&proj.id, &wkey);
                    let folded = self
                        .fs_folded_by_project
                        .get(&fs_key)
                        .unwrap_or(&empty_folded);
                    let worker_count = self.builder_slots_for_node(proj, &wkey).len();
                    let local = crate::floor_layout::node_island_local_bounds(
                        &proj.id,
                        node_ws,
                        worker_count,
                        folded,
                        self.show_fs_tree,
                    );
                    sig.push((
                        fs_key,
                        (local.width() * 10.0).round() as i32,
                        (local.depth() * 10.0).round() as i32,
                    ));
                }
            }
        }
        sig
    }

    /// Enable or disable deferred automatic floor reflow during bulk event replays.
    /// Turning deferral off triggers one immediate reflow pass if footprints changed.
    pub fn set_defer_layout_reflow(&mut self, defer: bool) {
        self.defer_layout_reflow = defer;
        if !defer {
            self.reflow_auto_layout(false);
        }
    }

    /// Canonical compound-aware automatic floor layout engine.
    ///
    /// Keeps every non-manually-dragged Project mat tightly paired with its own Per-Node Platform
    /// Island(s) side-by-side in spacious, boulevard-separated rows & columns using exact live
    /// footprints (workers, worktrees, unfolded/folded FS trees, cluster replicas), while strictly
    /// respecting any user-dragged nodes and dynamically sliding north-deck stations if `cluster_mesh`
    /// or `contexts_hub` widens.
    pub(crate) fn reflow_auto_layout(&mut self, force: bool) {
        if self.defer_layout_reflow && !force {
            return;
        }
        let sig = self.compute_layout_signature();
        if !force && sig == self.last_layout_signature {
            return;
        }
        self.last_layout_signature = sig;

        let step = self.snap_step.max(1.0);

        // 1. Dynamic north-deck overflow guard: if `cluster_mesh` (many peers) or `contexts_hub`
        //    (many laws/contexts) expands eastward, keep non-dragged `goal_director` & `human_trier`
        //    comfortably clear.
        let mut north_west_max_x = f64::NEG_INFINITY;
        if let Some(topo) = self.daemon_topology.as_ref().filter(|t| t.attached) {
            let anchor = self
                .node_anchors
                .get("cluster_mesh")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("cluster_mesh"));
            let (w, _) = crate::floor_layout::cluster_mesh_dimensions(1 + topo.peers.len());
            north_west_max_x = north_west_max_x.max(anchor.x + w);
        }
        if !self.composable_contexts.is_empty() {
            let anchor = self
                .node_anchors
                .get("contexts_hub")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("contexts_hub"));
            let (w, _) = crate::floor_layout::contexts_hub_dimensions(self.composable_contexts.len());
            north_west_max_x = north_west_max_x.max(anchor.x + w);
        }
        if !self.manually_dragged_nodes.contains("goal_director") {
            let def_gd = crate::floor_layout::default_core_anchor("goal_director");
            let gd_x = if north_west_max_x.is_finite() {
                def_gd.x.max(
                    ((north_west_max_x + crate::floor_layout::CORE_OVERFLOW_GAP) / step).ceil()
                        * step,
                )
            } else {
                def_gd.x
            };
            self.node_anchors
                .insert("goal_director".to_string(), IsoCoord::new(gd_x, def_gd.y, 0.0));
        }
        if !self.manually_dragged_nodes.contains("quota_strategist") {
            let gd_anchor = self
                .node_anchors
                .get("goal_director")
                .copied()
                .unwrap_or_else(|| crate::floor_layout::default_core_anchor("goal_director"));
            let def_qs = crate::floor_layout::default_core_anchor("quota_strategist");
            let qs_x = def_qs.x.max(gd_anchor.x + 28.0);
            self.node_anchors.insert(
                "quota_strategist".to_string(),
                IsoCoord::new(qs_x, def_qs.y, 0.0),
            );
        }

        // 2. Seed a clean `FloorPlacer` with all active core stations + all visible manually-dragged
        //    project/island nodes so automatic compound layout never overlaps user-placed buildings.
        let mut placer = crate::floor_layout::FloorPlacer::new();
        self.add_core_stations_to_placer(&mut placer, None);

        let base_proj_local = crate::floor_layout::project_group_local_bounds();
        let total_slots = self.projects.len() + self.pending_project_slots.len();
        let visible_slots: Vec<usize> = (0..total_slots)
            .filter(|&slot_idx| {
                !self
                    .slot_project_id(slot_idx)
                    .is_some_and(|pid| self.is_project_hidden(pid))
            })
            .collect();

        let empty_folded = BTreeSet::new();
        for &slot_idx in &visible_slots {
            let proj_key = format!("project:{slot_idx}");
            if self.manually_dragged_nodes.contains(&proj_key)
                && let Some(dragged) = self.node_anchors.get(&proj_key).copied()
            {
                let plocal = self.project_local_bounds_for_slot(slot_idx);
                placer.add_occupied(proj_key, plocal.at_anchor(dragged));
            }
            if let Some(proj) = self.projects.get(slot_idx) {
                for wkey in self.sorted_project_node_keys(proj) {
                    let Some(node_ws) = proj.node_workspaces.get(&wkey) else {
                        continue;
                    };
                    let fs_key = Self::fs_island_node_id(&proj.id, &wkey);
                    if self.manually_dragged_nodes.contains(&fs_key)
                        && let Some(dragged) = self.node_anchors.get(&fs_key).copied()
                    {
                        let folded = self
                            .fs_folded_by_project
                            .get(&fs_key)
                            .unwrap_or(&empty_folded);
                        let worker_count = self.builder_slots_for_node(proj, &wkey).len();
                        let local = crate::floor_layout::node_island_local_bounds(
                            &proj.id,
                            node_ws,
                            worker_count,
                            folded,
                            self.show_fs_tree,
                        );
                        placer.add_occupied(fs_key, local.at_anchor(dragged));
                    }
                }
            }
        }

        // 3. Lay out every visible project compound (Leader Project mat + its non-dragged sibling
        //    Node Platform Islands) in clean horizontal rows separated by wide avenues & boulevards.
        let cols = crate::floor_layout::compound_columns_for_count(visible_slots.len());
        let mut row_anchor_y = crate::floor_layout::PROJECT_ZONE_ORIGIN_Y;
        let zone_min_x = crate::floor_layout::PROJECT_ZONE_ORIGIN_X + base_proj_local.min_x;

        for row_chunk in visible_slots.chunks(cols.max(1)) {
            let mut col_min_x = zone_min_x;
            let mut row_max_y = row_anchor_y + base_proj_local.max_y;
            let mut placed_any_auto_in_row = false;

            for &slot_idx in row_chunk {
                let proj_key = format!("project:{slot_idx}");
                let proj_dragged = self.manually_dragged_nodes.contains(&proj_key);
                let proj_local = self.project_local_bounds_for_slot(slot_idx);

                // Compute relative side-by-side offsets for all non-dragged sibling node islands.
                let mut auto_islands: Vec<(String, f64, f64, crate::render_ir::IsoBounds)> =
                    Vec::new();
                if let Some(proj) = self.projects.get(slot_idx) {
                    let mut rel_x = proj_local.max_x + crate::floor_layout::PROJECT_TO_ISLAND_GAP;
                    for wkey in self.sorted_project_node_keys(proj) {
                        let Some(node_ws) = proj.node_workspaces.get(&wkey) else {
                            continue;
                        };
                        let fs_key = Self::fs_island_node_id(&proj.id, &wkey);
                        if self.manually_dragged_nodes.contains(&fs_key) {
                            continue;
                        }
                        let folded = self
                            .fs_folded_by_project
                            .get(&fs_key)
                            .unwrap_or(&empty_folded);
                        let worker_count = self.builder_slots_for_node(proj, &wkey).len();
                        let island_local = crate::floor_layout::node_island_local_bounds(
                            &proj.id,
                            node_ws,
                            worker_count,
                            folded,
                            self.show_fs_tree,
                        );
                        let snapped_rel_x = (rel_x / step).ceil() * step;
                        rel_x = snapped_rel_x
                            + island_local.max_x
                            + crate::floor_layout::SIBLING_ISLAND_GAP;
                        auto_islands.push((
                            fs_key,
                            snapped_rel_x,
                            crate::floor_layout::NODE_ISLAND_OFFSET_Y,
                            island_local,
                        ));
                    }
                }

                if !proj_dragged {
                    // Aggregate local footprint of the entire compound (project + sibling islands).
                    let mut compound_local = proj_local;
                    for (_, rx, ry, ilocal) in &auto_islands {
                        compound_local = compound_local
                            .union(ilocal.at_anchor(IsoCoord::new(*rx, *ry, 0.0)));
                    }

                    let pref_x = ((col_min_x - compound_local.min_x) / step).ceil() * step;
                    let preferred = IsoCoord::new(pref_x, row_anchor_y, 0.0);
                    let chosen = placer.place(
                        preferred,
                        compound_local,
                        crate::floor_layout::FLOOR_COLLISION_GAP,
                        step,
                        crate::floor_layout::PlacementBias::EastSouth,
                    );
                    self.node_anchors.insert(proj_key.clone(), chosen);

                    let proj_world = proj_local.at_anchor(chosen);
                    placer.add_occupied(proj_key, proj_world);
                    let mut compound_world = proj_world;

                    for (fs_key, rx, ry, island_local) in auto_islands {
                        let island_anchor = IsoCoord::new(chosen.x + rx, chosen.y + ry, 0.0);
                        self.node_anchors.insert(fs_key.clone(), island_anchor);
                        let island_world = island_local.at_anchor(island_anchor);
                        placer.add_occupied(fs_key, island_world);
                        compound_world = compound_world.union(island_world);
                    }

                    col_min_x = compound_world.max_x + crate::floor_layout::COMPOUND_COL_GAP;
                    row_max_y = row_max_y.max(compound_world.max_y);
                    placed_any_auto_in_row = true;
                } else {
                    // Project mat was manually dragged by the user — keep it pinned and dock any
                    // non-dragged sibling islands neatly beside it without overlapping anything.
                    let pcell = self
                        .node_anchors
                        .get(&proj_key)
                        .copied()
                        .unwrap_or_else(|| crate::floor_layout::preferred_project_slot(slot_idx));
                    for (fs_key, rx, ry, island_local) in auto_islands {
                        let preferred = IsoCoord::new(pcell.x + rx, pcell.y + ry, 0.0);
                        let chosen = placer.place(
                            preferred,
                            island_local,
                            crate::floor_layout::FLOOR_COLLISION_GAP,
                            step,
                            crate::floor_layout::PlacementBias::NearestRadial,
                        );
                        self.node_anchors.insert(fs_key.clone(), chosen);
                        placer.add_occupied(fs_key, island_local.at_anchor(chosen));
                    }
                }
            }

            if placed_any_auto_in_row {
                row_anchor_y = ((row_max_y
                    + crate::floor_layout::COMPOUND_ROW_GAP
                    - base_proj_local.min_y)
                    / step)
                    .ceil()
                    * step;
            }
        }
    }

    /// Place any grouped node onto the closest snapped anchor that does not overlap any existing
    /// grouped object on the floor, and persist the anchor in `self.node_anchors`.
    pub fn place_node_without_overlap(
        &mut self,
        node_id: &str,
        preferred: IsoCoord,
        local_bounds: crate::render_ir::IsoBounds,
        clearance: f64,
        bias: crate::floor_layout::PlacementBias,
    ) -> IsoCoord {
        let placer = self.build_floor_placer(Some(node_id), None);
        let chosen = placer.place(preferred, local_bounds, clearance, self.snap_step, bias);
        self.node_anchors.insert(node_id.to_string(), chosen);
        self.last_layout_signature.clear();
        chosen
    }

    /// Ensure `project:{slot_idx}` has a persisted, non-overlapping anchor in `self.node_anchors`.
    pub(crate) fn ensure_project_anchor(&mut self, slot_idx: usize) -> IsoCoord {
        self.reflow_auto_layout(false);
        let key = format!("project:{slot_idx}");
        self.node_anchors
            .get(&key)
            .copied()
            .unwrap_or_else(|| crate::floor_layout::preferred_project_slot(slot_idx))
    }

    /// Ensure `fs:{project_id}@{worker_key}` has a persisted, non-overlapping anchor beside its parent project.
    /// Delegates to the canonical compound floor reflow engine so sibling node islands stay cleanly
    /// paired beside their parent project and neighboring compounds slide apart smoothly on growth.
    pub(crate) fn ensure_node_fs_anchor(
        &mut self,
        slot_idx: usize,
        project_id: &str,
        worker_key: &str,
    ) -> IsoCoord {
        self.reflow_auto_layout(false);
        let fs_key = Self::fs_island_node_id(project_id, worker_key);
        if let Some(coord) = self.node_anchors.get(&fs_key).copied() {
            return coord;
        }
        let island_idx = self
            .projects
            .get(slot_idx)
            .map(|p| {
                self.sorted_project_node_keys(p)
                    .iter()
                    .position(|k| k == worker_key)
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        self.node_fs_anchor_for(slot_idx, project_id, worker_key, island_idx)
    }

    pub(crate) fn node_fs_anchor_for(
        &self,
        slot_idx: usize,
        project_id: &str,
        worker_key: &str,
        island_idx: usize,
    ) -> IsoCoord {
        let fs_node_key = Self::fs_island_node_id(project_id, worker_key);
        if let Some(coord) = self.node_anchors.get(&fs_node_key) {
            return *coord;
        }
        let proj_node_key = format!("project:{slot_idx}");
        let pcell = self.anchor(
            &proj_node_key,
            crate::floor_layout::preferred_project_slot(slot_idx),
        );
        IsoCoord::new(
            pcell.x + 16.0 + crate::floor_layout::PROJECT_TO_ISLAND_GAP + (island_idx as f64) * 38.0,
            pcell.y + crate::floor_layout::NODE_ISLAND_OFFSET_Y,
            0.0,
        )
    }

    pub fn snap_step(&self) -> f64 {
        self.snap_step
    }

    pub fn set_snap_step(&mut self, step: f64) {
        self.snap_step = step.clamp(0.5, 8.0);
    }

    pub fn node_anchors(&self) -> &BTreeMap<String, IsoCoord> {
        &self.node_anchors
    }

    pub fn reset_layout(&mut self) {
        self.node_anchors = default_node_anchors();
        self.manually_dragged_nodes.clear();
        self.last_layout_signature.clear();
        self.reflow_auto_layout(true);
    }

    /// Snap a dragged node onto the exact isometric lattice after Excalidraw drag end!
    ///
    /// Takes the 2D screen displacement `(dx, dy)` observed on the dragged Excalidraw group,
    /// inverse-projects it into `(x, y)` cell coordinates via [`IsoCoord::from_screen_delta`],
    /// snaps to `self.snap_step`, and persists the updated anchor so all live stacks, crates,
    /// cutoffs, and connectors stay locked to the moved node.
    pub fn snap_node_delta(&mut self, node_id: &str, screen_dx: f64, screen_dy: f64) -> Option<IsoCoord> {
        // Burst Crate is physically attached to `history`, so legacy `"ingress"` snaps move `"history"`.
        let node_id = if node_id == "ingress" { "history" } else { node_id };
        let current = if let Some(c) = self.node_anchors.get(node_id).copied() {
            c
        } else if let Some(rest) = node_id.strip_prefix("fs:") {
            let (pid, wkey) = if let Some((p, w)) = rest.split_once('@') {
                (p, w.to_string())
            } else {
                let p = self.projects.iter().find(|pr| pr.id == rest)?;
                (rest, self.resolve_target_node_key(p, None))
            };
            let slot_idx = self.projects.iter().position(|p| p.id == pid)?;
            let sorted = self.sorted_project_node_keys(&self.projects[slot_idx]);
            let island_idx = sorted.iter().position(|k| k == &wkey).unwrap_or(0);
            self.node_fs_anchor_for(slot_idx, pid, &wkey, island_idx)
        } else if let Some(idx_str) = node_id.strip_prefix("project:") {
            let slot_idx: usize = idx_str.parse().ok()?;
            crate::floor_layout::preferred_project_slot(slot_idx)
        } else {
            return None;
        };
        let old_screen = current.project_from(WORLD_ORIGIN);
        let moved_screen = old_screen.offset(screen_dx, screen_dy);
        let snapped =
            IsoCoord::unproject_from(moved_screen, WORLD_ORIGIN, current.z).snap_xy(self.snap_step);
        self.node_anchors.insert(node_id.to_string(), snapped);
        self.manually_dragged_nodes.insert(node_id.to_string());
        self.last_layout_signature.clear();
        Some(snapped)
    }

    /// Render the current node layout as copy-pasteable Rust `anvil_iso::iso_graph! { ... }` macro code!
    pub fn render_graph_macro_source(&self) -> String {
        let mut out = String::from("anvil_iso::iso_graph! {\n");
        for (name, coord) in &self.node_anchors {
            out.push_str(&format!(
                "    node {:?} @ ({:.1}, {:.1}, {:.1}),\n",
                name, coord.x, coord.y, coord.z
            ));
        }
        out.push_str("}\n");
        out
    }

    pub fn reset_state(&mut self) {
        self.event_count = 0;
        self.history_messages.clear();
        self.open_crate_seqs.clear();
        self.active_timer = None;
        self.flushed_bursts.clear();
        self.categorized_burst_ids.clear();
        self.categorizer_inflight = None;
        self.last_categorizer = None;
        self.categorizer_call = LlmCallSiteState::default();
        self.q_call = LlmCallSiteState::default();
        self.unsure_call = LlmCallSiteState::default();
        self.ops_call = LlmCallSiteState::default();
        self.goal_director_call = LlmCallSiteState::default();
        self.quota_strategist_call = LlmCallSiteState::default();
        self.goal_director_enabled = true;
        self.goal_director_active_goals = 0;
        self.goal_director_pending_vetos = 0;
        self.goal_director_goal_statuses.clear();
        self.goal_director_dispatch_statuses.clear();
        self.goal_director_summary = None;
        self.human_trier_call = LlmCallSiteState::default();
        self.human_trier_last_project = None;
        self.project_calls.clear();
        self.project_tool_calls.clear();
        self.factory_capability_calls.clear();
        self.feeder_flows.clear();
        self.latest_route_id = None;
        self.answer_flows.clear();
        self.outbound_pending.clear();
        self.outbound_composing_items.clear();
        self.outbound_composer_call = LlmCallSiteState::default();
        self.outbound_deliveries.clear();
        self.outbound_total_passthrough = 0;
        self.outbound_total_composed = 0;
        self.outbound_total_fallback = 0;
        self.outbound_last_batch_count = 0;
        self.responder_state = None;
        self.last_q_context = None;
        self.routed_clauses.clear();
        self.next_route_seq = 0;
        self.pending_project_slots.clear();
        self.projects.clear();
        self.global_agents.clear();
        self.apply_synced_agent_profiles();
        self.scheduled_tasks.clear();
        self.agent_wake_pings.clear();
        self.bin_entries.clear();
        self.recent_replications.clear();
        self.placement_decisions.clear();
        self.model_responses.clear();
        self.historical_contexts.clear();
        self.run_tokens.reset();
        self.last_event_kind = None;
        self.fs_folded_by_project.clear();
        self.worktree_scroll_by_project.clear();
        // Clear dynamic anchors for projects & FS islands so fresh replays place cleanly against
        // current core station bounds (while preserving any user-dragged core station positions).
        self.node_anchors
            .retain(|k, _| !k.starts_with("project:") && !k.starts_with("fs:"));
        self.manually_dragged_nodes
            .retain(|k| !k.starts_with("project:") && !k.starts_with("fs:"));
        self.last_layout_signature.clear();
    }

    pub fn telemetry(&self) -> SceneTelemetry {
        SceneTelemetry {
            mode: self.mode,
            show_grid: self.show_grid,
            snap_step: self.snap_step,
            event_count: self.event_count,
            total_messages: self.history_messages.len(),
            open_crate_count: self.open_crate_seqs.len(),
            total_bursts: self.flushed_bursts.len(),
            project_count: self.projects.len(),
            bin_count: self.bin_entries.len(),
            categorizer_inflight: self.categorizer_inflight.is_some(),
            routed_clauses: self.routed_clauses.len(),
            responder_inflight_lane: self
                .responder_state
                .as_ref()
                .filter(|r| r.active)
                .map(|r| r.lane.clone()),
            responder_inflight_project: self
                .responder_state
                .as_ref()
                .filter(|r| r.active)
                .and_then(|r| r.project_id.clone()),
            active_llm_model: if self.categorizer_call.is_calling() {
                Some(self.categorizer_call.model_label().to_string())
            } else if self.q_call.is_calling() {
                Some(self.q_call.model_label().to_string())
            } else if self.unsure_call.is_calling() {
                Some(self.unsure_call.model_label().to_string())
            } else if self.ops_call.is_calling() {
                Some(self.ops_call.model_label().to_string())
            } else if self.goal_director_call.is_calling() {
                Some(self.goal_director_call.model_label().to_string())
            } else if self.quota_strategist_call.is_calling() {
                Some(self.quota_strategist_call.model_label().to_string())
            } else if self.human_trier_call.is_calling() {
                Some(self.human_trier_call.model_label().to_string())
            } else if self.outbound_composer_call.is_calling() {
                Some(self.outbound_composer_call.model_label().to_string())
            } else {
                self.project_calls
                    .values()
                    .find(|c| c.is_calling())
                    .map(|c| c.model_label().to_string())
            },
            outbound_pending_count: self.outbound_pending.len(),
            outbound_composer_inflight: self.outbound_composer_call.is_calling(),
            outbound_composer_model: if self.outbound_composer_call.is_calling()
                || self.outbound_composer_call.total_calls > 0
                || self.outbound_composer_call.status == "failed"
            {
                Some(self.outbound_composer_call.model_label().to_string())
            } else {
                None
            },
            outbound_total_passthrough: self.outbound_total_passthrough,
            outbound_total_composed: self.outbound_total_composed,
            active_timer: self.active_timer.clone(),
            last_cutoff: self.flushed_bursts.last().cloned(),
            last_categorizer: self.last_categorizer.clone(),
            run_tokens: self.run_tokens.snapshot(),
        }
    }

    /// Apply a live runtime [`VizEvent`] and mutate the underlying scene state.
    pub fn apply(&mut self, event: VizEvent) {
        self.event_count += 1;
        let tick = self.event_count;
        let tokens_newly_recorded = self.run_tokens.record_event(&event);
        if !matches!(event, VizEvent::BurstWindowTick { .. }) {
            self.last_event_kind = Some(event.kind());
        }

        // Track ONLY the exact active route for the current chronological step;
        // once any non-route step arrives (or we move on), past routes fade cleanly into gray trails.
        match &event {
            VizEvent::BurstWindowTick { .. } => {}
            VizEvent::ClauseRouted {
                burst_id,
                clause_index,
                ..
            } => {
                self.latest_route_id = Some(format!("route_{burst_id}_{clause_index}"));
            }
            VizEvent::ProjectToolCallStarted {
                project_id,
                tool_call_id,
                ..
            }
            | VizEvent::ProjectToolCallCompleted {
                project_id,
                tool_call_id,
                ..
            } => {
                self.latest_route_id = Some(format!("tool_hook_{project_id}_{tool_call_id}"));
            }
            VizEvent::FeederDispatched { project_id, .. } => {
                self.latest_route_id = Some(format!("feed_{project_id}_{tick}"));
            }
            VizEvent::BuilderCheckpointReceived { project_id, .. } => {
                self.latest_route_id = Some(format!("chk_{project_id}_{tick}"));
            }
            VizEvent::OutboundQueued { item, .. } => {
                self.latest_route_id = Some(format!("bus_in_live_{}", item.id));
            }
            VizEvent::OutboundDelivered { batch_id, .. } => {
                self.latest_route_id = Some(format!("bus_out_{batch_id}"));
            }
            _ => {
                self.latest_route_id = None;
            }
        }

        match event {
            VizEvent::MessageStored {
                seq,
                id,
                sender,
                content,
                source_surface,
                origin_node,
                destination,
                bypasses_burst_crate,
                already_flushed,
                reply_context: _,
            } => {
                if !self.history_messages.iter().any(|m| m.seq == seq) {
                    self.history_messages.push(StoredMessageViz {
                        seq,
                        id,
                        sender,
                        content,
                        burst_seq: if already_flushed { Some(0) } else { None },
                        cutoff_after: None,
                        source_surface,
                        origin_node,
                        destination,
                        bypassed_crate: bypasses_burst_crate,
                    });
                }
                if !bypasses_burst_crate
                    && !already_flushed
                    && !self.open_crate_seqs.contains(&seq)
                {
                    self.open_crate_seqs.push(seq);
                }
            }
            VizEvent::HistoryMessageSeeded {
                seq,
                id,
                sender,
                project_id: _,
                content,
            } => {
                if !self.history_messages.iter().any(|m| m.seq == seq) {
                    self.history_messages.push(StoredMessageViz {
                        seq,
                        id,
                        sender,
                        content,
                        burst_seq: Some(0),
                        cutoff_after: None,
                        source_surface: None,
                        origin_node: None,
                        destination: None,
                        bypassed_crate: false,
                    });
                }
            }
            VizEvent::BurstWindowTick {
                buffered_count,
                max_messages,
                quiet_remaining_ms,
                quiet_window_ms,
                max_remaining_ms,
                max_window_ms,
            } => {
                if buffered_count == 0 {
                    self.active_timer = None;
                } else {
                    self.active_timer = Some(BurstTimerViz {
                        buffered_count,
                        max_messages,
                        quiet_remaining_ms,
                        quiet_window_ms,
                        max_remaining_ms,
                        max_window_ms,
                    });
                }
            }
            VizEvent::BurstFlushed {
                burst_id,
                burst_seq,
                first_seq,
                last_seq,
                message_seqs,
                flush_reason,
                coalesced_preview,
            } => {
                let count = message_seqs.len().max(1);
                for msg in &mut self.history_messages {
                    if message_seqs.contains(&msg.seq)
                        || (msg.seq >= first_seq && msg.seq <= last_seq)
                    {
                        msg.burst_seq = Some(burst_seq);
                    } else if msg.seq < first_seq
                        && msg.burst_seq.is_none()
                        && msg.sender != "assistant"
                    {
                        // BurstHandle is a single FIFO crate draining everything up through
                        // `last_seq`: an earlier user message omitted from this flush bypassed
                        // the crate (e.g. a legacy direct question-prompt reply).
                        msg.bypassed_crate = true;
                    }
                    if msg.seq == last_seq {
                        msg.cutoff_after = Some(flush_reason);
                    }
                }
                self.open_crate_seqs
                    .retain(|s| !message_seqs.contains(s) && *s > last_seq);
                if self.open_crate_seqs.is_empty() {
                    self.active_timer = None;
                }
                self.flushed_bursts.push(FlushedBurstViz {
                    burst_id,
                    burst_seq,
                    first_seq,
                    last_seq,
                    count,
                    flush_reason,
                    preview: coalesced_preview,
                    status: BurstBeltStatus::Queued,
                });
            }
            VizEvent::CategorizationStarted {
                burst_id,
                model,
                message_count: _,
                preview,
            } => {
                if let Some(b) = self
                    .flushed_bursts
                    .iter_mut()
                    .find(|b| b.burst_id == burst_id)
                {
                    b.status = BurstBeltStatus::Processing;
                }
                self.categorizer_inflight = Some(burst_id.clone());
                self.categorizer_call.status = "calling".to_string();
                self.categorizer_call.call_id = Some(format!("cat-{burst_id}"));
                self.categorizer_call.burst_id = Some(burst_id);
                self.categorizer_call.model = model.filter(|s| !s.trim().is_empty());
                self.categorizer_call.input_preview = Some(preview);
                self.categorizer_call.error = None;
            }
            VizEvent::BurstCategorized {
                burst_id,
                model,
                clause_count,
                input_tokens,
                output_tokens,
            } => {
                if let Some(b) = self
                    .flushed_bursts
                    .iter_mut()
                    .find(|b| b.burst_id == burst_id)
                {
                    b.status = BurstBeltStatus::Consumed;
                }
                if self.categorizer_inflight.as_deref() == Some(burst_id.as_str())
                    || self.categorizer_inflight.is_some()
                {
                    self.categorizer_inflight = None;
                }
                let first_for_burst = burst_id.trim().is_empty()
                    || self.categorized_burst_ids.insert(burst_id.clone());
                if tokens_newly_recorded {
                    self.categorizer_call.total_input_tokens = self
                        .categorizer_call
                        .total_input_tokens
                        .saturating_add(input_tokens);
                    self.categorizer_call.total_output_tokens = self
                        .categorizer_call
                        .total_output_tokens
                        .saturating_add(output_tokens);
                }
                if first_for_burst {
                    let clean_model = if model.trim().is_empty() {
                        self.categorizer_call.model.clone()
                    } else {
                        Some(model.clone())
                    };
                    self.categorizer_call.status = "completed".to_string();
                    self.categorizer_call.burst_id = Some(burst_id.clone());
                    self.categorizer_call.model = clean_model;
                    self.categorizer_call.input_tokens = input_tokens;
                    self.categorizer_call.output_tokens = output_tokens;
                    self.categorizer_call.total_calls += 1;
                    self.categorizer_call.output_preview =
                        Some(format!("{clause_count} clause(s) extracted"));
                    self.model_responses.push(ModelResponseViz {
                        tick,
                        lane: "categorizer".to_string(),
                        project_id: None,
                        model: self.categorizer_call.model_label().to_string(),
                        preview: format!("Cut {clause_count} clause(s) for burst {burst_id}"),
                        input_tokens,
                        output_tokens,
                    });
                    self.categorizer_call.error = None;
                    self.last_categorizer = Some(CategorizerRunViz {
                        burst_id,
                        model,
                        clause_count,
                        input_tokens,
                        output_tokens,
                        error: None,
                    });
                }
            }
            VizEvent::ClauseRouted {
                burst_id,
                clause_index,
                lane,
                project_id,
                work_id,
                priority,
                intent,
                title,
                directive,
                reasoning,
                action_summary,
            } => {
                if lane == "fluff" {
                    self.bin_entries.push(BinEntryViz {
                        project_id: project_id.clone().unwrap_or_else(|| "fluff".to_string()),
                        work_id: format!("fluff-{}", self.bin_entries.len() + 1),
                        label: truncate(&directive, 26),
                        kind: "fluff".to_string(),
                    });
                }
                if (lane == "new_project" || lane == "project")
                    && let Some(pid) = project_id.as_deref()
                    && !self.projects.iter().any(|p| p.id == pid)
                    && !self.pending_project_slots.iter().any(|p| p == pid)
                {
                    self.pending_project_slots.push(pid.to_string());
                    let slot = self.projects.len() + self.pending_project_slots.len() - 1;
                    self.ensure_project_anchor(slot);
                }
                self.next_route_seq += 1;
                let route_seq = self.next_route_seq;
                self.routed_clauses.push(RoutedClauseViz {
                    route_seq,
                    burst_id,
                    clause_index,
                    lane,
                    project_id,
                    work_id,
                    priority,
                    intent,
                    title,
                    directive,
                    reasoning,
                    action_summary,
                });
                if self.routed_clauses.len() > 24 {
                    let drop_n = self.routed_clauses.len() - 24;
                    self.routed_clauses.drain(0..drop_n);
                }
            }
            VizEvent::ResponderStarted {
                call_id,
                burst_id,
                lane,
                project_id,
                model,
                uses_global_context,
                input_preview,
                context_preview,
            } => {
                if lane == "general" && !context_preview.trim().is_empty() {
                    self.last_q_context = Some(context_preview.clone());
                }
                let clean_model = model.filter(|s| !s.trim().is_empty());
                let site = match lane.as_str() {
                    "general" => &mut self.q_call,
                    "unsure" => &mut self.unsure_call,
                    "system_ops" => &mut self.ops_call,
                    "goal_director" => &mut self.goal_director_call,
                    "quota_strategist" => &mut self.quota_strategist_call,
                    "human_trier" => {
                        if let Some(pid) = project_id.clone() {
                            self.human_trier_last_project = Some(pid);
                        }
                        &mut self.human_trier_call
                    }
                    "project" => {
                        let key = project_id
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string());
                        self.project_calls.entry(key).or_default()
                    }
                    _ => &mut self.q_call,
                };
                site.status = "calling".to_string();
                site.call_id = if call_id.is_empty() {
                    Some(format!("resp-{burst_id}"))
                } else {
                    Some(call_id)
                };
                site.burst_id = Some(burst_id.clone());
                site.model = clean_model;
                site.input_preview = if input_preview.trim().is_empty() {
                    None
                } else {
                    Some(input_preview)
                };
                site.context_preview = if context_preview.trim().is_empty() {
                    None
                } else {
                    Some(context_preview.clone())
                };
                site.error = None;
                self.responder_state = Some(ResponderRunViz {
                    burst_id,
                    lane,
                    project_id,
                    uses_global_context,
                    context_preview,
                    active: true,
                });
            }
            VizEvent::ResponderCompleted {
                call_id,
                burst_id,
                lane,
                project_id,
                model,
                input_tokens,
                output_tokens,
                output_preview,
            } => {
                if let Some(r) = &mut self.responder_state
                    && r.burst_id == burst_id
                    && r.lane == lane
                {
                    r.active = false;
                }
                let clean_model = model.filter(|s| !s.trim().is_empty());
                let site = match lane.as_str() {
                    "general" => &mut self.q_call,
                    "unsure" => &mut self.unsure_call,
                    "system_ops" => &mut self.ops_call,
                    "goal_director" => &mut self.goal_director_call,
                    "quota_strategist" => &mut self.quota_strategist_call,
                    "human_trier" => {
                        if let Some(pid) = project_id.clone() {
                            self.human_trier_last_project = Some(pid);
                        }
                        &mut self.human_trier_call
                    }
                    "project" => {
                        let key = project_id
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string());
                        self.project_calls.entry(key).or_default()
                    }
                    _ => &mut self.q_call,
                };
                site.status = "completed".to_string();
                site.model = clean_model.or_else(|| site.model.clone());
                site.input_tokens = input_tokens;
                site.output_tokens = output_tokens;
                if tokens_newly_recorded {
                    site.total_input_tokens = site.total_input_tokens.saturating_add(input_tokens);
                    site.total_output_tokens =
                        site.total_output_tokens.saturating_add(output_tokens);
                }
                site.total_calls += 1;
                site.output_preview = Some(output_preview.clone());
                site.error = None;

                let resolved_model = site.model_label().to_string();
                let input_prev = site.input_preview.clone().unwrap_or_default();
                let cid = if call_id.is_empty() {
                    format!("resp-{burst_id}-{}", self.answer_flows.len())
                } else {
                    call_id
                };
                self.model_responses.push(ModelResponseViz {
                    tick,
                    lane: lane.clone(),
                    project_id: project_id.clone(),
                    model: resolved_model.clone(),
                    preview: truncate(&output_preview, 320),
                    input_tokens,
                    output_tokens,
                });
                self.answer_flows.push(AnswerFlowViz {
                    call_id: cid,
                    burst_id,
                    lane,
                    project_id,
                    model: resolved_model,
                    input_tokens,
                    output_tokens,
                    input_preview: input_prev,
                    output_preview,
                    reply_seq: None,
                });
                if self.answer_flows.len() > 16 {
                    let drop_n = self.answer_flows.len() - 16;
                    self.answer_flows.drain(0..drop_n);
                }
            }
            VizEvent::ResponderFailed {
                call_id: _,
                burst_id,
                lane,
                project_id,
                model,
                error,
            } => {
                if let Some(r) = &mut self.responder_state
                    && r.burst_id == burst_id
                    && r.lane == lane
                {
                    r.active = false;
                }
                let clean_model = model.filter(|s| !s.trim().is_empty());
                let site = match lane.as_str() {
                    "general" => &mut self.q_call,
                    "unsure" => &mut self.unsure_call,
                    "system_ops" => &mut self.ops_call,
                    "goal_director" => &mut self.goal_director_call,
                    "quota_strategist" => &mut self.quota_strategist_call,
                    "human_trier" => {
                        if let Some(pid) = project_id.clone() {
                            self.human_trier_last_project = Some(pid);
                        }
                        &mut self.human_trier_call
                    }
                    "project" => {
                        let key = project_id
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string());
                        self.project_calls.entry(key).or_default()
                    }
                    _ => &mut self.q_call,
                };
                site.status = "failed".to_string();
                site.model = clean_model.or_else(|| site.model.clone());
                site.error = Some(error);
            }
            VizEvent::ProjectToolCallStarted {
                call_id,
                tool_call_id,
                burst_id,
                project_id,
                tool_name,
                arguments_summary,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                proj.last_event_note = Some(format!("tool: {tool_name}…"));
                proj.last_touched_tick = tick;
                self.project_tool_calls.push(ProjectToolCallViz {
                    call_id,
                    tool_call_id,
                    burst_id,
                    project_id,
                    tool_name,
                    arguments_summary,
                    result_summary: None,
                    status: "calling".to_string(),
                });
                if self.project_tool_calls.len() > 80 {
                    let drop_n = self.project_tool_calls.len() - 80;
                    self.project_tool_calls.drain(0..drop_n);
                }
            }
            VizEvent::ProjectToolCallCompleted {
                call_id,
                tool_call_id,
                burst_id,
                project_id,
                tool_name,
                success,
                result_summary,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                proj.last_event_note = Some(format!(
                    "tool {}: {}",
                    if success { "✓" } else { "!" },
                    tool_name
                ));
                proj.last_touched_tick = tick;
                if let Some(tc) = self
                    .project_tool_calls
                    .iter_mut()
                    .rev()
                    .find(|t| t.tool_call_id == tool_call_id && t.project_id == project_id)
                {
                    tc.status = if success { "completed" } else { "failed" }.to_string();
                    tc.result_summary = Some(result_summary);
                } else {
                    self.project_tool_calls.push(ProjectToolCallViz {
                        call_id,
                        tool_call_id,
                        burst_id,
                        project_id,
                        tool_name,
                        arguments_summary: String::new(),
                        result_summary: Some(result_summary),
                        status: if success { "completed" } else { "failed" }.to_string(),
                    });
                }
            }
            VizEvent::FactoryCapabilityStarted {
                factory_id,
                call_id,
                invocation_id,
                capability_name,
                capability_kind,
                arguments_summary,
            } => {
                self.factory_capability_calls.push(FactoryCapabilityCallViz {
                    factory_id,
                    call_id,
                    invocation_id,
                    capability_name,
                    capability_kind,
                    arguments_summary,
                    result_summary: None,
                    status: "calling".to_string(),
                });
                if self.factory_capability_calls.len() > 160 {
                    let drop_n = self.factory_capability_calls.len() - 160;
                    self.factory_capability_calls.drain(0..drop_n);
                }
            }
            VizEvent::FactoryCapabilityCompleted {
                factory_id,
                call_id,
                invocation_id,
                capability_name,
                capability_kind,
                success,
                result_summary,
            } => {
                if let Some(cap) = self.factory_capability_calls.iter_mut().rev().find(|c| {
                    c.invocation_id == invocation_id && c.factory_id == factory_id
                }) {
                    cap.status = if success { "completed" } else { "failed" }.to_string();
                    cap.result_summary = Some(result_summary);
                } else {
                    self.factory_capability_calls.push(FactoryCapabilityCallViz {
                        factory_id,
                        call_id,
                        invocation_id,
                        capability_name,
                        capability_kind,
                        arguments_summary: String::new(),
                        result_summary: Some(result_summary),
                        status: if success { "completed" } else { "failed" }.to_string(),
                    });
                }
            }
            VizEvent::AssistantReplied {
                burst_id,
                message_id,
                seq,
                lane: _,
                project_id: _,
                content,
            } => {
                if let Some(r) = &mut self.responder_state {
                    r.active = false;
                }
                for flow in self.answer_flows.iter_mut().rev() {
                    if flow.burst_id == burst_id && flow.reply_seq.is_none() {
                        flow.reply_seq = Some(seq);
                    }
                }
                if !self.history_messages.iter().any(|m| m.seq == seq) {
                    self.history_messages.push(StoredMessageViz {
                        seq,
                        id: message_id,
                        sender: "assistant".to_string(),
                        content,
                        burst_seq: Some(0),
                        cutoff_after: None,
                        source_surface: None,
                        origin_node: None,
                        destination: None,
                        bypassed_crate: false,
                    });
                }
            }
            VizEvent::OutboundQueued { item, .. } => {
                if !self.outbound_pending.iter().any(|p| p.id == item.id) {
                    self.outbound_pending.push(item);
                }
            }
            VizEvent::OutboundComposeStarted {
                batch_id,
                call_id,
                model,
                items,
            } => {
                let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
                self.outbound_pending.retain(|p| !ids.contains(&p.id));
                let summary: Vec<String> = items
                    .iter()
                    .map(|i| format!("[{}] {}", i.source_component, i.kind))
                    .collect();
                self.outbound_last_batch_count = items.len();
                self.outbound_composing_items = items;
                self.outbound_composer_call.status = "calling".to_string();
                self.outbound_composer_call.call_id = Some(call_id);
                self.outbound_composer_call.burst_id = Some(batch_id);
                self.outbound_composer_call.model = model.filter(|s| !s.trim().is_empty());
                self.outbound_composer_call.input_preview = Some(format!(
                    "Composing {} compatible items: {}",
                    self.outbound_last_batch_count,
                    summary.join(" + ")
                ));
                self.outbound_composer_call.error = None;
            }
            VizEvent::OutboundComposeCompleted {
                batch_id,
                call_id,
                model,
                input_tokens,
                output_tokens,
                item_count,
                output_preview,
            } => {
                self.outbound_last_batch_count = item_count;
                self.outbound_composer_call.status = "completed".to_string();
                self.outbound_composer_call.call_id = Some(call_id);
                self.outbound_composer_call.burst_id = Some(batch_id);
                self.outbound_composer_call.model = model
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.outbound_composer_call.model.clone());
                self.outbound_composer_call.input_tokens = input_tokens;
                self.outbound_composer_call.output_tokens = output_tokens;
                if tokens_newly_recorded {
                    self.outbound_composer_call.total_input_tokens = self
                        .outbound_composer_call
                        .total_input_tokens
                        .saturating_add(input_tokens);
                    self.outbound_composer_call.total_output_tokens = self
                        .outbound_composer_call
                        .total_output_tokens
                        .saturating_add(output_tokens);
                }
                self.outbound_composer_call.total_calls += 1;
                self.outbound_composer_call.output_preview = Some(output_preview);
                self.outbound_composer_call.error = None;
            }
            VizEvent::OutboundComposeFailed {
                batch_id,
                call_id,
                model,
                error,
                item_count,
            } => {
                self.outbound_last_batch_count = item_count;
                self.outbound_composer_call.status = "failed".to_string();
                self.outbound_composer_call.call_id = Some(call_id);
                self.outbound_composer_call.burst_id = Some(batch_id);
                self.outbound_composer_call.model = model
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.outbound_composer_call.model.clone());
                self.outbound_composer_call.error = Some(error);
            }
            VizEvent::OutboundDelivered {
                batch_id,
                mode,
                items,
                composed,
                fallback_used,
                fallback_error,
                model,
                input_tokens,
                output_tokens,
                message_id,
                seq,
                lane,
                project_id,
                burst_id,
                content,
                widgets: _,
                telemetry: _,
                destination,
            } => {
                if let Some(r) = &mut self.responder_state {
                    r.active = false;
                }
                let delivered_ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
                self.outbound_pending
                    .retain(|p| !delivered_ids.contains(&p.id));
                self.outbound_composing_items
                    .retain(|p| !delivered_ids.contains(&p.id));

                if composed {
                    self.outbound_total_composed += 1;
                } else if fallback_used {
                    self.outbound_total_fallback += 1;
                } else {
                    self.outbound_total_passthrough += 1;
                }

                if tokens_newly_recorded && (input_tokens > 0 || output_tokens > 0) {
                    self.outbound_composer_call.input_tokens = input_tokens;
                    self.outbound_composer_call.output_tokens = output_tokens;
                    self.outbound_composer_call.total_input_tokens = self
                        .outbound_composer_call
                        .total_input_tokens
                        .saturating_add(input_tokens);
                    self.outbound_composer_call.total_output_tokens = self
                        .outbound_composer_call
                        .total_output_tokens
                        .saturating_add(output_tokens);
                    self.outbound_composer_call.total_calls += 1;
                    if let Some(ref m) = model
                        && !m.trim().is_empty()
                    {
                        self.outbound_composer_call.model = Some(m.clone());
                    }
                }

                if let Some(ref bid) = burst_id {
                    for flow in self.answer_flows.iter_mut().rev() {
                        if flow.burst_id == *bid && flow.reply_seq.is_none() {
                            flow.reply_seq = Some(seq);
                        }
                    }
                }
                if !self.history_messages.iter().any(|m| m.seq == seq) {
                    self.history_messages.push(StoredMessageViz {
                        seq,
                        id: message_id.clone(),
                        sender: "assistant".to_string(),
                        content: content.clone(),
                        burst_seq: Some(0),
                        cutoff_after: None,
                        source_surface: None,
                        origin_node: None,
                        destination: destination.clone(),
                        bypassed_crate: false,
                    });
                }

                self.model_responses.push(ModelResponseViz {
                    tick,
                    lane: if lane.is_empty() {
                        "outbound_composer".to_string()
                    } else {
                        format!("outbound:{lane}")
                    },
                    project_id: project_id.clone(),
                    model: model
                        .clone()
                        .unwrap_or_else(|| "outbound_composer".to_string()),
                    preview: truncate(&content, 320),
                    input_tokens,
                    output_tokens,
                });
                self.outbound_deliveries.push(OutboundDeliveryViz {
                    batch_id,
                    mode,
                    items,
                    composed,
                    fallback_used,
                    fallback_error,
                    model,
                    input_tokens,
                    output_tokens,
                    message_id,
                    seq,
                    lane,
                    project_id,
                    burst_id,
                    content,
                    destination,
                });
                if self.outbound_deliveries.len() > 12 {
                    let drop_n = self.outbound_deliveries.len() - 12;
                    self.outbound_deliveries.drain(0..drop_n);
                }
            }
            VizEvent::CategorizationFailed {
                burst_id,
                model,
                error,
            } => {
                if let Some(b) = self
                    .flushed_bursts
                    .iter_mut()
                    .find(|b| b.burst_id == burst_id && b.status != BurstBeltStatus::Consumed)
                {
                    b.status = BurstBeltStatus::Failed;
                }
                self.categorizer_inflight = None;
                self.categorizer_call.status = "failed".to_string();
                self.categorizer_call.model = model
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.categorizer_call.model.clone());
                self.categorizer_call.error = Some(error.clone());
                self.last_categorizer = Some(CategorizerRunViz {
                    burst_id,
                    model: self.categorizer_call.model_label().to_string(),
                    clause_count: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    error: Some(error),
                });
            }
            VizEvent::ProjectUpserted {
                project_id,
                name,
                summary,
                default_agent,
            } => {
                self.pending_project_slots.retain(|p| p != &project_id);
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == project_id) {
                    proj.name = name;
                    proj.summary = summary;
                    proj.default_agent = default_agent;
                    proj.last_touched_tick = tick;
                } else {
                    self.projects.push(ProjectVizState {
                        id: project_id,
                        name,
                        summary,
                        default_agent,
                        active: None,
                        active_items: Vec::new(),
                        queued: Vec::new(),
                        recent_terminal: Vec::new(),
                        completed_total_count: 0,
                        kb_docs: vec!["overview".to_string()],
                        kb_contents: BTreeMap::new(),
                        last_event_note: None,
                        last_touched_tick: tick,
                        git_repo_state: default_missing_state(),
                        worker_id: default_local_worker(),
                        workspace_path: None,
                        verified_git: false,
                        builder_harness: default_pi_harness(),
                        builder_model: default_pi_model(),
                        builder_paused: false,
                        builder_status: default_unbound_status(),
                        builder_active_tool: None,
                        builder_thread_id: None,
                        builder_summary: String::new(),
                        external_threads: Vec::new(),
                        stack_revision: 0,
                        active_lease_id: None,
                        active_lease_state: None,
                        active_lease_claimed: Vec::new(),
                        active_lease_round: 0,
                        active_lease_note: None,
                        builder_slots: BTreeMap::new(),
                        specialist_agents: BTreeMap::new(),
                        configured_triggers: BTreeMap::new(),
                        recent_signals: Vec::new(),
                        pm_inbox_active: None,
                        pm_inbox_queued: Vec::new(),
                        ro_pm_consults: Vec::new(),
                        fs_entries: Vec::new(),
                        fs_file_edit_seq: BTreeMap::new(),
                        fs_diff_previews: BTreeMap::new(),
                        fs_last_edit_paths: Vec::new(),
                        fs_last_edit_seq: 0,
                        fs_last_edit_tool: None,
                        fs_last_edit_harness: None,
                        worktrees: Vec::new(),
                        staged_worktree_path: None,
                        fs_entries_by_worktree: BTreeMap::new(),
                        desired_worktree_limit: default_desired_worktree_limit(),
                        replicas: Vec::new(),
                        node_workspaces: BTreeMap::new(),
                    });
                    let slot = self.projects.len() - 1;
                    self.ensure_project_anchor(slot);
                }
            }
            VizEvent::ProjectSummaryUpdated {
                project_id,
                summary,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                proj.summary = summary;
                proj.last_event_note = Some("summary updated".to_string());
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkQueued {
                project_id,
                work_id,
                title,
                priority,
                agent_name,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                // Reopening a previously terminal item clears it from `recent_terminal` cleanly.
                let was_completed = proj
                    .recent_terminal
                    .iter()
                    .any(|w| w.id == work_id && w.status == "completed");
                if was_completed {
                    proj.completed_total_count = proj.completed_total_count.saturating_sub(1);
                }
                proj.recent_terminal.retain(|w| w.id != work_id);
                proj.queued.retain(|w| w.id != work_id);
                proj.queued.push(WorkItemViz {
                    id: work_id.clone(),
                    title,
                    priority,
                    agent_name,
                    progress_note: None,
                    steering_notes: Vec::new(),
                    result_summary: None,
                    status: "queued".to_string(),
                });
                proj.queued
                    .sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
                proj.last_event_note = Some(format!("queued {work_id}"));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkActivated {
                project_id,
                work_id,
                title,
                agent_name,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let mut item = proj
                    .queued
                    .iter()
                    .position(|w| w.id == work_id)
                    .map(|idx| proj.queued.remove(idx))
                    .unwrap_or(WorkItemViz {
                        id: work_id.clone(),
                        title: title.clone(),
                        priority: 0,
                        agent_name: agent_name.clone(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        result_summary: None,
                        status: "active".to_string(),
                    });
                item.status = "active".to_string();
                item.title = title;
                item.agent_name = agent_name;
                proj.active_items.retain(|w| w.id != work_id);
                proj.active_items.push(item.clone());
                proj.active = Some(item);
                proj.last_event_note = Some(format!("active {work_id}"));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkProgressUpdated {
                project_id,
                work_id,
                progress,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                if let Some(active) = proj.active.as_mut()
                    && active.id == work_id
                {
                    active.progress_note = Some(progress.clone());
                }
                if let Some(active) = proj.active_items.iter_mut().find(|w| w.id == work_id) {
                    active.progress_note = Some(progress.clone());
                }
                proj.last_event_note = Some(format!("progress: {}", truncate(&progress, 28)));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkSteered {
                project_id,
                work_id,
                directive,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                if let Some(active) = proj.active.as_mut()
                    && active.id == work_id
                {
                    active.steering_notes.push(directive.clone());
                }
                if let Some(active) = proj.active_items.iter_mut().find(|w| w.id == work_id) {
                    active.steering_notes.push(directive.clone());
                } else if let Some(q) = proj.queued.iter_mut().find(|w| w.id == work_id) {
                    q.steering_notes.push(directive.clone());
                }
                proj.last_event_note = Some(format!("steer: {}", truncate(&directive, 26)));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkAmended {
                project_id,
                work_id,
                title,
                priority,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                if let Some(q) = proj.queued.iter_mut().find(|w| w.id == work_id) {
                    q.title = title;
                    if let Some(p) = priority {
                        q.priority = p;
                    }
                }
                proj.queued
                    .sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
                proj.last_event_note = Some(format!("amended {work_id}"));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkCompleted {
                project_id,
                work_id,
                title,
                result_summary,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let removed_from_vec = proj
                    .active_items
                    .iter()
                    .position(|w| w.id == work_id)
                    .map(|idx| proj.active_items.remove(idx));
                let removed_from_primary = if proj.active.as_ref().is_some_and(|w| w.id == work_id) {
                    proj.active.take()
                } else {
                    None
                };
                if proj.active.is_none() {
                    proj.active = proj.active_items.last().cloned();
                }
                let mut item = removed_from_vec
                    .or(removed_from_primary)
                    .unwrap_or(WorkItemViz {
                        id: work_id.clone(),
                        title,
                        priority: 0,
                        agent_name: proj.default_agent.clone(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        result_summary: None,
                        status: "completed".to_string(),
                    });
                item.status = "completed".to_string();
                item.result_summary = Some(result_summary);
                proj.completed_total_count = proj.completed_total_count.saturating_add(1);
                proj.recent_terminal.retain(|w| w.id != work_id);
                proj.recent_terminal.insert(0, item);
                proj.recent_terminal.truncate(4);
                proj.last_event_note = Some(format!("completed {work_id}"));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkCancelled {
                project_id,
                work_id,
                title,
                reason,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let removed_from_vec = proj
                    .active_items
                    .iter()
                    .position(|w| w.id == work_id)
                    .map(|idx| proj.active_items.remove(idx));
                let removed_from_primary = if proj.active.as_ref().is_some_and(|w| w.id == work_id) {
                    proj.active.take()
                } else {
                    None
                };
                if proj.active.is_none() {
                    proj.active = proj.active_items.last().cloned();
                }
                let removed = removed_from_vec.or(removed_from_primary).or_else(|| {
                    proj.queued
                        .iter()
                        .position(|w| w.id == work_id)
                        .map(|idx| proj.queued.remove(idx))
                });
                let mut item = removed.unwrap_or(WorkItemViz {
                    id: work_id.clone(),
                    title: title.clone(),
                    priority: 0,
                    agent_name: proj.default_agent.clone(),
                    progress_note: None,
                    steering_notes: Vec::new(),
                    result_summary: None,
                    status: "cancelled".to_string(),
                });
                item.status = "cancelled".to_string();
                item.result_summary = Some(reason.clone());
                proj.recent_terminal.insert(0, item);
                proj.recent_terminal.truncate(4);
                proj.last_event_note = Some(format!("cancelled {work_id}"));
                proj.last_touched_tick = tick;
                self.bin_entries.push(BinEntryViz {
                    project_id,
                    work_id: work_id.clone(),
                    label: format!("{work_id}: {}", truncate(&reason, 22)),
                    kind: "cancelled".to_string(),
                });
            }
            VizEvent::WorkFailed {
                project_id,
                work_id,
                title,
                error,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let removed_from_vec = proj
                    .active_items
                    .iter()
                    .position(|w| w.id == work_id)
                    .map(|idx| proj.active_items.remove(idx));
                let removed_from_primary = if proj.active.as_ref().is_some_and(|w| w.id == work_id) {
                    proj.active.take()
                } else {
                    None
                };
                if proj.active.is_none() {
                    proj.active = proj.active_items.last().cloned();
                }
                let mut item = removed_from_vec
                    .or(removed_from_primary)
                    .unwrap_or(WorkItemViz {
                        id: work_id.clone(),
                        title,
                        priority: 0,
                        agent_name: proj.default_agent.clone(),
                        progress_note: None,
                        steering_notes: Vec::new(),
                        result_summary: None,
                        status: "failed".to_string(),
                    });
                item.status = "failed".to_string();
                item.result_summary = Some(error.clone());
                proj.recent_terminal.insert(0, item);
                proj.recent_terminal.truncate(4);
                proj.last_event_note = Some(format!("failed {work_id}"));
                proj.last_touched_tick = tick;
                self.bin_entries.push(BinEntryViz {
                    project_id,
                    work_id: work_id.clone(),
                    label: format!("! {work_id}: {}", truncate(&error, 20)),
                    kind: "failed".to_string(),
                });
            }
            VizEvent::KbUpdated {
                project_id,
                slug,
                title,
                content,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                if !proj.kb_docs.iter().any(|s| s == &slug) {
                    proj.kb_docs.push(slug.clone());
                }
                let doc_title = if title.trim().is_empty() {
                    slug.clone()
                } else {
                    title
                };
                proj.kb_contents
                    .insert(slug.clone(), (doc_title, content));
                proj.last_event_note = Some(format!("KB: {slug}.md"));
                proj.last_touched_tick = tick;
            }
            VizEvent::ProjectPropertiesUpdated {
                project_id,
                git_repo_state,
                worker_id,
                workspace_path,
                verified_git,
                preferred_harness,
                preferred_model,
                builder_paused,
                desired_worktree_limit,
            } => {
                let canonical_wid = self.canonical_worker_key(&worker_id);
                let proj = self.ensure_project(&project_id, tick);
                let prev_ws = proj.workspace_path.clone();
                proj.git_repo_state = git_repo_state.clone();
                proj.worker_id = canonical_wid.clone();
                proj.workspace_path = workspace_path.clone();
                proj.verified_git = verified_git;
                proj.builder_harness = preferred_harness;
                proj.builder_model = preferred_model;
                let pref_h_key = normalize_harness_key(&proj.builder_harness);
                if let Some(slot) = proj.builder_slots.get_mut(&pref_h_key) {
                    slot.model = proj.builder_model.clone();
                }
                proj.builder_paused = builder_paused;
                if desired_worktree_limit > 0 {
                    proj.desired_worktree_limit = desired_worktree_limit;
                }
                if let Some(ref new_ws) = workspace_path {
                    for wt in &mut proj.worktrees {
                        wt.is_active_workspace = wt.path == *new_ws;
                    }
                    if proj.staged_worktree_path.is_none() || proj.staged_worktree_path == prev_ws {
                        proj.staged_worktree_path = Some(new_ws.clone());
                        if let Some(cached) = proj.fs_entries_by_worktree.get(new_ws).cloned() {
                            proj.fs_entries = cached;
                        }
                    }
                }
                let node_has_workspace = git_repo_state == "acquired"
                    || git_repo_state == "host_offline"
                    || workspace_path.as_deref().is_some_and(|s| !s.trim().is_empty());
                if node_has_workspace {
                    let node_ws = proj
                        .node_workspaces
                        .entry(canonical_wid.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wid.clone()));
                    let prev_node_ws = node_ws.workspace_path.clone();
                    if let Some(ref new_ws) = workspace_path
                        && !new_ws.trim().is_empty()
                    {
                        node_ws.workspace_path = Some(new_ws.clone());
                        for wt in &mut node_ws.worktrees {
                            wt.is_active_workspace = wt.path == *new_ws;
                        }
                        if node_ws.staged_worktree_path.is_none()
                            || node_ws.staged_worktree_path == prev_node_ws
                        {
                            node_ws.staged_worktree_path = Some(new_ws.clone());
                            if let Some(cached) = node_ws.fs_entries_by_worktree.get(new_ws).cloned()
                            {
                                node_ws.fs_entries = cached;
                            }
                        }
                    }
                    node_ws.verified_git |= verified_git;
                    node_ws.host_offline = git_repo_state == "host_offline";
                }
                if git_repo_state == "host_offline" {
                    proj.builder_status = "host_offline".to_string();
                    proj.builder_active_tool = None;
                    for slot in proj.builder_slots.values_mut() {
                        if slot.worker_id == canonical_wid || slot.worker_id == "local" {
                            slot.status = "host_offline".to_string();
                            slot.active_tool = None;
                        }
                    }
                } else if git_repo_state == "acquired" {
                    if !canonical_wid.trim().is_empty()
                        && !proj
                            .replicas
                            .iter()
                            .any(|r| r.eq_ignore_ascii_case(&canonical_wid))
                    {
                        proj.replicas.push(canonical_wid.clone());
                    }
                    if matches!(proj.builder_status.as_str(), "unbound" | "host_offline") {
                        proj.builder_status = "idle".to_string();
                    }
                    for slot in proj.builder_slots.values_mut() {
                        if matches!(slot.status.as_str(), "unbound" | "host_offline") {
                            slot.status = "idle".to_string();
                        }
                    }
                } else if git_repo_state != "acquired" {
                    if proj.builder_status == "idle" {
                        proj.builder_status = "unbound".to_string();
                    }
                    for slot in proj.builder_slots.values_mut() {
                        if slot.status == "idle" {
                            slot.status = "unbound".to_string();
                        }
                    }
                }
                proj.last_event_note = Some(if builder_paused {
                    "builder paused".to_string()
                } else {
                    format!("git_repo={git_repo_state}")
                });
                proj.last_touched_tick = tick;
                if node_has_workspace
                    && let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id)
                {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &canonical_wid);
                }
            }
            VizEvent::BuilderThreadUpdated {
                project_id,
                thread_id,
                worker_id,
                harness,
                model,
                ownership,
                status,
                active_tool,
                active_turn_id,
                backoff_reason,
                backoff_attempt,
                backoff_max_attempts,
                backoff_next_retry_at,
                paired_state,
                rolling_summary,
                ..
            } => {
                let raw_is_local = worker_id.trim().is_empty()
                    || worker_id.trim().eq_ignore_ascii_case("local");
                let mut canonical_wid = self.canonical_worker_key(&worker_id);
                let mut ensure_anchor_wkey: Option<String> = None;
                let proj = self.ensure_project(&project_id, tick);
                if raw_is_local {
                    let slot_h_hint = normalize_harness_key(&harness);
                    if let Some(existing_wid) = proj
                        .builder_slots
                        .values()
                        .find(|s| {
                            s.thread_id.as_deref() == Some(thread_id.as_str())
                                || s.harness == slot_h_hint
                        })
                        .map(|s| s.worker_id.trim())
                        .filter(|w| !w.is_empty() && !w.eq_ignore_ascii_case("local"))
                    {
                        canonical_wid = existing_wid.to_string();
                    }
                }
                if ownership == "external" {
                    if !proj.external_threads.iter().any(|t| t == &thread_id) {
                        proj.external_threads.push(thread_id);
                    }
                } else {
                    let slot_h = normalize_harness_key(&harness);
                    proj.worker_id = canonical_wid.clone();
                    proj.builder_harness = slot_h.clone();
                    if !model.trim().is_empty() {
                        proj.builder_model = model.clone();
                    }
                    proj.builder_thread_id = Some(thread_id.clone());
                    proj.builder_status = status.clone();
                    proj.builder_active_tool = active_tool.clone();
                    if !rolling_summary.trim().is_empty() {
                        proj.builder_summary = rolling_summary.clone();
                    }
                    let slot = ensure_builder_slot(proj, &slot_h, tick);
                    slot.worker_id = canonical_wid.clone();
                    if !model.trim().is_empty() {
                        slot.model = model;
                    }
                    slot.thread_id = Some(thread_id);
                    slot.status = status.clone();
                    slot.active_tool = active_tool;
                    slot.active_turn_id = active_turn_id;
                    if status == "waiting" {
                        slot.backoff_reason = backoff_reason;
                        slot.backoff_attempt = backoff_attempt;
                        slot.backoff_max_attempts = backoff_max_attempts;
                        slot.backoff_next_retry_at = backoff_next_retry_at;
                    } else {
                        slot.backoff_reason = None;
                        slot.backoff_attempt = None;
                        slot.backoff_max_attempts = None;
                        slot.backoff_next_retry_at = None;
                    }
                    if let Some(ps) = paired_state {
                        slot.paired_state = Some(ps);
                    }
                    if !rolling_summary.trim().is_empty() {
                        slot.rolling_summary = rolling_summary;
                    }
                    slot.last_active_tick = tick;
                    proj.last_event_note = Some(if status == "waiting" {
                        format!(
                            "{slot_h}: waiting ({})",
                            slot.backoff_reason
                                .as_deref()
                                .unwrap_or("provider backoff")
                        )
                    } else {
                        format!("{slot_h}: {status}")
                    });
                    if !proj.node_workspaces.is_empty()
                        || proj.git_repo_state == "acquired"
                        || proj.git_repo_state == "host_offline"
                        || status != "unbound"
                    {
                        let nw = proj
                            .node_workspaces
                            .entry(canonical_wid.clone())
                            .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wid.clone()));
                        if status == "host_offline" {
                            nw.host_offline = true;
                        }
                        ensure_anchor_wkey = Some(canonical_wid);
                    }
                }
                proj.last_touched_tick = tick;
                if let Some(wkey) = ensure_anchor_wkey
                    && let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id)
                {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &wkey);
                }
            }
            VizEvent::BuilderToolActivity {
                project_id,
                thread_id,
                tool_call_id: _,
                tool_name,
                phase,
                is_error,
                summary,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let slot_h = find_builder_slot_harness_for_thread(proj, &thread_id);
                proj.builder_thread_id = Some(thread_id.clone());
                let slot_note = {
                    let slot = ensure_builder_slot(proj, &slot_h, tick);
                    slot.thread_id = Some(thread_id);
                    slot.last_active_tick = tick;
                    if phase == "started" {
                        slot.status = "busy".to_string();
                        slot.active_tool = Some(tool_name.clone());
                        format!("{slot_h} tool: {tool_name}…")
                    } else {
                        slot.active_tool = None;
                        if !summary.trim().is_empty() {
                            slot.rolling_summary = summary.clone();
                        }
                        if is_error {
                            format!("{slot_h} tool ! {tool_name}")
                        } else {
                            format!("{slot_h} tool ✓ {tool_name}")
                        }
                    }
                };
                if phase == "started" {
                    proj.builder_status = "busy".to_string();
                    proj.builder_active_tool = Some(tool_name.clone());
                    proj.last_event_note = Some(slot_note);
                } else {
                    proj.builder_active_tool = None;
                    proj.last_event_note = Some(slot_note);
                    if !summary.trim().is_empty() {
                        proj.builder_summary = summary.clone();
                    }
                    // Fallback inference for recorded sessions that predate explicit WorkspaceFileEdited events:
                    // if a file-editing tool completes with concrete file paths, synthesize/pulse those FS entries!
                    if !is_error && is_file_edit_tool_name(&tool_name) {
                        let inferred = extract_paths_from_tool_summary(
                            &summary,
                            proj.workspace_path.as_deref(),
                        );
                        if !inferred.is_empty() {
                            let statuses: Vec<String> = inferred
                                .iter()
                                .map(|p| {
                                    if proj.fs_entries.iter().any(|e| !e.is_dir && e.path == *p) {
                                        "modified".to_string()
                                    } else {
                                        "added".to_string()
                                    }
                                })
                                .collect();
                            apply_fs_file_edits(
                                proj,
                                &slot_h,
                                &tool_name,
                                &inferred,
                                &statuses,
                                &[],
                                tick,
                            );
                            let slot_wkey = proj
                                .builder_slots
                                .get(&slot_h)
                                .map(|s| s.worker_id.clone())
                                .unwrap_or_else(|| proj.worker_id.clone());
                            if let Some(node_ws) = proj.node_workspaces.get_mut(&slot_wkey) {
                                apply_node_fs_file_edits(
                                    node_ws,
                                    &slot_h,
                                    &tool_name,
                                    &inferred,
                                    &statuses,
                                    &[],
                                    tick,
                                );
                            }
                        }
                    }
                }
                proj.last_touched_tick = tick;
            }
            VizEvent::FeederDispatched {
                project_id,
                worker_id,
                harness,
                model,
                mode,
                work_ids,
                prompt_preview,
                disposition,
                ..
            } => {
                let canonical_wid = self.canonical_worker_key(&worker_id);
                let proj = self.ensure_project(&project_id, tick);
                let slot_h = normalize_harness_key(&harness);
                proj.worker_id = canonical_wid.clone();
                proj.builder_harness = slot_h.clone();
                if !model.trim().is_empty() {
                    proj.builder_model = model.clone();
                }
                proj.builder_status = "busy".to_string();
                {
                    let slot = ensure_builder_slot(proj, &slot_h, tick);
                    slot.worker_id = canonical_wid.clone();
                    if !model.trim().is_empty() {
                        slot.model = model.clone();
                    }
                    slot.status = "busy".to_string();
                    if !work_ids.is_empty() {
                        slot.claimed_work_ids = work_ids.clone();
                    }
                    slot.last_active_tick = tick;
                }
                if !proj.node_workspaces.is_empty() || proj.git_repo_state == "acquired" {
                    proj.node_workspaces
                        .entry(canonical_wid.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wid.clone()));
                }
                proj.last_event_note = Some(format!("feed ({mode}) → {slot_h}"));
                proj.last_touched_tick = tick;
                if let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id)
                    && self.projects[slot_idx].node_workspaces.contains_key(&canonical_wid)
                {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &canonical_wid);
                }
                self.feeder_flows.push(FeederFlowViz {
                    id: format!("feed_{project_id}_{tick}"),
                    project_id,
                    direction: "feed".to_string(),
                    worker_id: canonical_wid,
                    harness: slot_h,
                    model: Some(model),
                    mode_or_reason: format!("{mode} ({disposition})"),
                    work_ids,
                    summary: prompt_preview,
                });
                if self.feeder_flows.len() > 16 {
                    let drop_n = self.feeder_flows.len() - 16;
                    self.feeder_flows.drain(0..drop_n);
                }
            }
            VizEvent::BuilderCheckpointReceived {
                project_id,
                worker_id,
                harness,
                reason,
                delta_preview,
            } => {
                let canonical_wid = if worker_id.trim().is_empty() {
                    String::new()
                } else {
                    self.canonical_worker_key(&worker_id)
                };
                let slot_h = normalize_harness_key(&harness);
                let model = {
                    let proj = self.ensure_project(&project_id, tick);
                    let settled = reason.contains("settled") || reason.contains("idle");
                    let slot_model = {
                        let slot = ensure_builder_slot(proj, &slot_h, tick);
                        if !canonical_wid.is_empty() {
                            slot.worker_id = canonical_wid.clone();
                        }
                        if settled {
                            slot.status = "idle".to_string();
                            slot.active_tool = None;
                        }
                        slot.last_active_tick = tick;
                        slot.model.clone()
                    };
                    if settled {
                        let any_busy = proj.builder_slots.values().any(|s| s.status == "busy");
                        if !any_busy {
                            proj.builder_status = "idle".to_string();
                            proj.builder_active_tool = None;
                        }
                    }
                    proj.last_event_note = Some(format!("checkpoint ({slot_h}): {reason}"));
                    proj.last_touched_tick = tick;
                    if slot_model.trim().is_empty() {
                        proj.builder_model.clone()
                    } else {
                        slot_model
                    }
                };
                self.feeder_flows.push(FeederFlowViz {
                    id: format!("chk_{project_id}_{tick}"),
                    project_id,
                    direction: "checkpoint".to_string(),
                    worker_id: if canonical_wid.is_empty() {
                        worker_id
                    } else {
                        canonical_wid
                    },
                    harness: slot_h,
                    model: Some(model),
                    mode_or_reason: reason,
                    work_ids: Vec::new(),
                    summary: delta_preview,
                });
                if self.feeder_flows.len() > 16 {
                    let drop_n = self.feeder_flows.len() - 16;
                    self.feeder_flows.drain(0..drop_n);
                }
            }
            VizEvent::LeaseUpdated {
                project_id,
                lease_id,
                harness,
                worker_id,
                thread_id,
                stack_revision,
                claimed_work_ids,
                state,
                negotiation_round,
                role,
                owned_paths,
                worktree_path,
                access,
                skills,
                context_policy,
                note,
            } => {
                let canonical_wid = if worker_id.trim().is_empty() {
                    String::new()
                } else {
                    self.canonical_worker_key(&worker_id)
                };
                let proj = self.ensure_project(&project_id, tick);
                proj.stack_revision = stack_revision;
                proj.active_lease_id = Some(lease_id.clone());
                proj.active_lease_state = Some(state.clone());
                proj.active_lease_claimed = claimed_work_ids.clone();
                proj.active_lease_round = negotiation_round;
                proj.active_lease_note = note.clone();

                let slot_h = if !harness.trim().is_empty() {
                    normalize_harness_key(&harness)
                } else if let Some((existing_h, _)) = proj
                    .builder_slots
                    .iter()
                    .find(|(_, s)| s.lease_id.as_deref() == Some(lease_id.as_str()))
                {
                    existing_h.clone()
                } else {
                    normalize_harness_key(&proj.builder_harness)
                };
                {
                    let slot = ensure_builder_slot(proj, &slot_h, tick);
                    if !canonical_wid.is_empty() {
                        slot.worker_id = canonical_wid.clone();
                    }
                    if !thread_id.trim().is_empty() {
                        slot.thread_id = Some(thread_id);
                    }
                    if role.as_deref().is_some_and(|r| !r.trim().is_empty()) {
                        slot.role = role;
                    }
                    if !owned_paths.is_empty() {
                        slot.owned_paths = owned_paths;
                    }
                    if worktree_path
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty())
                    {
                        slot.worktree_path = worktree_path;
                    }
                    if !access.trim().is_empty() {
                        slot.access = access.trim().to_ascii_lowercase();
                    }
                    if !skills.is_empty() {
                        slot.skills = skills;
                    }
                    if !context_policy.trim().is_empty() {
                        slot.context_policy = context_policy.trim().to_ascii_lowercase();
                    }
                    slot.lease_id = Some(lease_id.clone());
                    slot.lease_state = Some(state.clone());
                    slot.claimed_work_ids = claimed_work_ids.clone();
                    slot.lease_round = negotiation_round;
                    slot.lease_note = note.clone();
                    slot.stack_revision = stack_revision;
                    slot.last_active_tick = tick;
                    if matches!(state.as_str(), "settled" | "released") {
                        slot.status = "idle".to_string();
                        slot.active_tool = None;
                    } else if slot.status == "unbound" {
                        slot.status = "idle".to_string();
                    }
                }
                let lease_wkey = if !canonical_wid.is_empty() {
                    canonical_wid
                } else {
                    proj.worker_id.clone()
                };
                if !lease_wkey.trim().is_empty() {
                    let nw = proj
                        .node_workspaces
                        .entry(lease_wkey.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(lease_wkey.clone()));
                    if nw.workspace_path.is_none()
                        && let Some(ref wt_p) = proj
                            .builder_slots
                            .get(&slot_h)
                            .and_then(|s| s.worktree_path.clone())
                    {
                        nw.workspace_path = Some(wt_p.clone());
                    }
                }
                if matches!(state.as_str(), "settled" | "released")
                    && !proj.builder_slots.values().any(|s| s.status == "busy")
                {
                    proj.builder_status = "idle".to_string();
                    proj.builder_active_tool = None;
                }
                let claimed_txt = if claimed_work_ids.is_empty() {
                    "none".to_string()
                } else {
                    claimed_work_ids.join(",")
                };
                proj.last_event_note = Some(format!(
                    "{slot_h} lease {state} [{claimed_txt}] r{stack_revision}"
                ));
                proj.last_touched_tick = tick;
                if !lease_wkey.trim().is_empty()
                    && let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id)
                {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &lease_wkey);
                }
            }
            VizEvent::SpecialistAgentUpdated {
                project_id,
                profile_id,
                profile_name,
                trigger,
                access,
                status,
                target_harness,
                skills,
                summary,
                findings,
                model,
                input_tokens: _,
                output_tokens: _,
            } => {
                let prev_count = self
                    .global_agents
                    .get(&profile_id)
                    .map(|s| s.run_count)
                    .unwrap_or(0);
                let run_count = if status == "running" {
                    prev_count + 1
                } else {
                    prev_count.max(1)
                };
                if project_id != "*" && !project_id.trim().is_empty() {
                    let proj = self.ensure_project(&project_id, tick);
                    proj.specialist_agents.insert(
                        profile_id.clone(),
                        SpecialistAgentViz {
                            profile_id: profile_id.clone(),
                            profile_name: profile_name.clone(),
                            trigger: trigger.clone(),
                            access: if access.trim().is_empty() {
                                default_read_only_access()
                            } else {
                                access.clone()
                            },
                            status: status.clone(),
                            target_harness,
                            skills: skills.clone(),
                            summary: summary.clone(),
                            findings: findings.clone(),
                            run_count,
                            last_updated_tick: tick,
                        },
                    );
                    proj.last_event_note = Some(format!("agent {profile_id}: {status}"));
                    proj.last_touched_tick = tick;
                }

                let inferred_kind = if trigger.starts_with("human_trier") {
                    "human_trier"
                } else if trigger.starts_with("artifact_producer") {
                    "artifact_producer"
                } else {
                    "specialist"
                };
                let entry = self
                    .global_agents
                    .entry(profile_id.clone())
                    .or_insert_with(|| GlobalAgentViz {
                        profile_id: profile_id.clone(),
                        profile_name: profile_name.clone(),
                        enabled: true,
                        has_stack_drained_listener: trigger.contains("stack_drained"),
                        has_agent_settled_listener: trigger.contains("agent_settled"),
                        timer_interval_secs: None,
                        description: String::new(),
                        access: "read_only".to_string(),
                        agent_kind: inferred_kind.to_string(),
                        origin: String::new(),
                        backing_project_id: None,
                        skills: skills.clone(),
                        process_contexts: Vec::new(),
                        allowed_tools: Vec::new(),
                        model: None,
                        status: status.clone(),
                        active_project_id: (project_id != "*" && !project_id.trim().is_empty())
                            .then(|| project_id.clone()),
                        last_trigger: trigger.clone(),
                        summary: summary.clone(),
                        findings: findings.clone(),
                        run_count,
                        last_updated_tick: tick,
                    });
                entry.profile_name = profile_name;
                entry.status = status;
                if entry.agent_kind.is_empty() {
                    entry.agent_kind = inferred_kind.to_string();
                }
                if project_id != "*" && !project_id.trim().is_empty() {
                    entry.active_project_id = Some(project_id);
                }
                entry.last_trigger = trigger;
                if !skills.is_empty() {
                    entry.skills = skills;
                }
                if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
                    entry.model = Some(m);
                }
                entry.summary = summary;
                entry.findings = findings;
                entry.run_count = run_count;
                entry.last_updated_tick = tick;
            }
            VizEvent::ProjectSignalEmitted {
                signal_id,
                project_id,
                source_kind,
                source_id,
                source_label,
                trigger_reason,
                summary,
                completed_work_ids,
                proposed_work_titles,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                proj.recent_signals.push(ProjectSignalViz {
                    signal_id,
                    source_kind: source_kind.clone(),
                    source_id: source_id.clone(),
                    source_label: source_label.clone(),
                    trigger_reason: trigger_reason.clone(),
                    summary,
                    completed_work_ids,
                    proposed_work_titles,
                    tick,
                });
                if proj.recent_signals.len() > 16 {
                    let drop_n = proj.recent_signals.len() - 16;
                    proj.recent_signals.drain(0..drop_n);
                }
                proj.last_event_note =
                    Some(format!("signal {source_kind} ({trigger_reason}) → {source_id}"));
                proj.last_touched_tick = tick;
            }
            VizEvent::AgentProfileChanged {
                project_id,
                profile_id,
                profile_name,
                enabled,
                action,
                has_stack_drained_listener,
                has_agent_settled_listener,
                timer_interval_secs,
                description,
                access,
                skills,
                process_contexts,
                allowed_tools,
                model,
                agent_kind,
                origin,
                backing_project_id,
            } => {
                if action == "deleted" {
                    self.global_agents.remove(&profile_id);
                    if project_id != "*"
                        && let Some(proj) = self.projects.iter_mut().find(|p| p.id == project_id)
                    {
                        proj.configured_triggers.remove(&profile_id);
                    }
                } else {
                    let prev = self.global_agents.get(&profile_id).cloned();
                    self.global_agents.insert(
                        profile_id.clone(),
                        GlobalAgentViz {
                            profile_id: profile_id.clone(),
                            profile_name: profile_name.clone(),
                            enabled,
                            has_stack_drained_listener,
                            has_agent_settled_listener,
                            timer_interval_secs,
                            description: description.clone(),
                            access: if access.is_empty() {
                                "read_only".to_string()
                            } else {
                                access.clone()
                            },
                            agent_kind: if !agent_kind.is_empty() {
                                agent_kind
                            } else {
                                prev.as_ref()
                                    .map(|p| p.agent_kind.clone())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| "specialist".to_string())
                            },
                            origin: if !origin.is_empty() {
                                origin
                            } else {
                                prev.as_ref().map(|p| p.origin.clone()).unwrap_or_default()
                            },
                            backing_project_id: backing_project_id
                                .or_else(|| prev.as_ref().and_then(|p| p.backing_project_id.clone())),
                            skills: skills.clone(),
                            process_contexts: process_contexts.clone(),
                            allowed_tools: allowed_tools.clone(),
                            model: model.clone(),
                            status: prev.as_ref().map(|p| p.status.clone()).unwrap_or_else(|| "idle".to_string()),
                            active_project_id: prev.as_ref().and_then(|p| p.active_project_id.clone()),
                            last_trigger: prev.as_ref().map(|p| p.last_trigger.clone()).unwrap_or_default(),
                            summary: prev.as_ref().map(|p| p.summary.clone()).unwrap_or_default(),
                            findings: prev.as_ref().map(|p| p.findings.clone()).unwrap_or_default(),
                            run_count: prev.as_ref().map(|p| p.run_count).unwrap_or(0),
                            last_updated_tick: tick,
                        },
                    );
                    if project_id != "*" && !project_id.trim().is_empty() {
                        let proj = self.ensure_project(&project_id, tick);
                        proj.configured_triggers.insert(
                            profile_id.clone(),
                            ConfiguredTriggerViz {
                                profile_id,
                                profile_name,
                                enabled,
                                has_stack_drained_listener,
                                has_agent_settled_listener,
                                timer_interval_secs,
                                description,
                                access: if access.is_empty() {
                                    "read_only".to_string()
                                } else {
                                    access
                                },
                                skills,
                                process_contexts,
                                allowed_tools,
                                model,
                            },
                        );
                        proj.last_touched_tick = tick;
                    }
                }
                self.reflow_auto_layout(false);
            }
            VizEvent::ScheduledTaskChanged {
                task_id,
                project_id,
                title,
                prompt,
                schedule_kind,
                interval_secs,
                next_run_at,
                target_kind,
                target_agent_id,
                required_harness,
                required_model,
                enabled,
                fire_count,
                action,
            } => {
                if action == "deleted" {
                    self.scheduled_tasks.remove(&task_id);
                } else {
                    self.scheduled_tasks.insert(
                        task_id.clone(),
                        ScheduledTaskViz {
                            task_id,
                            project_id,
                            title,
                            prompt,
                            schedule_kind,
                            interval_secs,
                            next_run_at,
                            target_kind,
                            target_agent_id,
                            required_harness,
                            required_model,
                            enabled,
                            fire_count,
                            last_action: action,
                            last_updated_tick: tick,
                        },
                    );
                }
            }
            VizEvent::SchedulerPingedAgent {
                wake_id,
                source_kind,
                source_id,
                source_label,
                project_id,
                profile_id,
                trigger_reason,
                summary,
                required_harness,
                required_model,
            } => {
                let _ = self.ensure_project(&project_id, tick);
                let entry = self
                    .global_agents
                    .entry(profile_id.clone())
                    .or_insert_with(|| GlobalAgentViz {
                        profile_id: profile_id.clone(),
                        profile_name: profile_id.clone(),
                        enabled: true,
                        has_stack_drained_listener: trigger_reason.contains("stack_drained"),
                        has_agent_settled_listener: trigger_reason.contains("agent_settled"),
                        timer_interval_secs: None,
                        description: String::new(),
                        access: "read_only".to_string(),
                        agent_kind: String::new(),
                        origin: String::new(),
                        backing_project_id: None,
                        skills: Vec::new(),
                        process_contexts: Vec::new(),
                        allowed_tools: Vec::new(),
                        model: None,
                        status: "idle".to_string(),
                        active_project_id: Some(project_id.clone()),
                        last_trigger: trigger_reason.clone(),
                        summary: String::new(),
                        findings: Vec::new(),
                        run_count: 0,
                        last_updated_tick: tick,
                    });
                entry.active_project_id = Some(project_id.clone());
                entry.last_trigger = trigger_reason.clone();
                entry.last_updated_tick = tick;

                self.agent_wake_pings.push(AgentWakePingViz {
                    wake_id,
                    source_kind,
                    source_id,
                    source_label,
                    project_id,
                    profile_id,
                    trigger_reason,
                    summary,
                    required_harness,
                    required_model,
                    tick,
                });
                if self.agent_wake_pings.len() > 16 {
                    let drop_n = self.agent_wake_pings.len() - 16;
                    self.agent_wake_pings.drain(0..drop_n);
                }
            }
            VizEvent::PmInboxUpdated {
                project_id,
                active,
                queued,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                proj.pm_inbox_active = active;
                proj.pm_inbox_queued = queued;
                proj.last_touched_tick = tick;
            }
            VizEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id,
                requester_profile_id,
                status,
                question_preview,
                answer_preview,
                model,
                input_tokens,
                output_tokens,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                if let Some(existing) = proj
                    .ro_pm_consults
                    .iter_mut()
                    .find(|c| c.consult_id == consult_id)
                {
                    existing.status = status.clone();
                    if answer_preview.is_some() {
                        existing.answer_preview = answer_preview;
                    }
                    if model.is_some() {
                        existing.model = model;
                    }
                    if input_tokens > 0 {
                        existing.input_tokens = input_tokens;
                    }
                    if output_tokens > 0 {
                        existing.output_tokens = output_tokens;
                    }
                    existing.tick = tick;
                } else {
                    proj.ro_pm_consults.push(ReadOnlyPmConsultViz {
                        consult_id: consult_id.clone(),
                        requester_profile_id: requester_profile_id.clone(),
                        status: status.clone(),
                        question_preview,
                        answer_preview,
                        model,
                        input_tokens,
                        output_tokens,
                        tick,
                    });
                    if proj.ro_pm_consults.len() > 12 {
                        let drop_n = proj.ro_pm_consults.len() - 12;
                        proj.ro_pm_consults.drain(0..drop_n);
                    }
                }
                proj.last_event_note = Some(format!(
                    "RO·PM consult ({requester_profile_id}): {status}"
                ));
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkspaceTreeSnapshot {
                project_id,
                worker_id,
                workspace_path,
                entries,
            } => {
                let explicit_wkey = worker_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|w| self.canonical_worker_key(w));
                let ws_key = workspace_path.trim().to_string();
                let resolved_wkey = {
                    let proj = self.ensure_project(&project_id, tick);
                    let wkey = explicit_wkey
                        .or_else(|| {
                            if ws_key.is_empty() {
                                None
                            } else {
                                proj.node_workspaces.iter().find_map(|(k, nw)| {
                                    (nw.workspace_path.as_deref() == Some(ws_key.as_str())
                                        || nw.worktrees.iter().any(|w| w.path == ws_key))
                                    .then(|| k.clone())
                                })
                            }
                        })
                        .unwrap_or_else(|| proj.worker_id.clone());
                    wkey
                };
                let canonical_wkey = self.canonical_worker_key(&resolved_wkey);
                let primary_wkey = self
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| self.canonical_worker_key(&p.worker_id))
                    .unwrap_or_else(|| canonical_wkey.clone());

                {
                    let proj = self.ensure_project(&project_id, tick);
                    if !ws_key.is_empty() {
                        if proj.workspace_path.is_none() {
                            proj.workspace_path = Some(ws_key.clone());
                        }
                        if proj.git_repo_state == "missing" {
                            proj.git_repo_state = "acquired".to_string();
                        }
                    }
                    let node_ws = proj
                        .node_workspaces
                        .entry(canonical_wkey.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wkey.clone()));
                    if !ws_key.is_empty() && node_ws.workspace_path.is_none() {
                        node_ws.workspace_path = Some(ws_key.clone());
                    }
                    let base_hint = if !ws_key.is_empty() {
                        Some(ws_key.as_str())
                    } else {
                        node_ws.workspace_path.as_deref()
                    };
                    let mut normalized: Vec<FsTreeEntryViz> = Vec::with_capacity(entries.len());
                    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
                    for mut e in entries {
                        let Some(norm) = normalize_rel_path(&e.path, base_hint) else {
                            continue;
                        };
                        if norm.is_empty() {
                            continue;
                        }
                        e.path = norm.clone();
                        if e.is_dir {
                            seen_dirs.insert(norm);
                        } else {
                            for anc in ancestor_dirs(&norm) {
                                if !anc.is_empty() && seen_dirs.insert(anc.clone()) {
                                    normalized.push(FsTreeEntryViz {
                                        path: anc,
                                        is_dir: true,
                                        status: "clean".to_string(),
                                        added_lines: 0,
                                        removed_lines: 0,
                                    });
                                }
                            }
                        }
                        normalized.push(e);
                    }
                    sort_fs_entries(&mut normalized);
                    let dirty_count = normalized
                        .iter()
                        .filter(|e| !e.is_dir && e.status != "clean")
                        .count();
                    if !ws_key.is_empty() {
                        node_ws
                            .fs_entries_by_worktree
                            .insert(ws_key.clone(), normalized.clone());
                        if let Some(wt) = node_ws.worktrees.iter_mut().find(|w| w.path == ws_key) {
                            wt.dirty_count = dirty_count;
                        }
                    }
                    let matches_node_stage = node_ws.staged_worktree_path.is_none()
                        || ws_key.is_empty()
                        || node_ws.staged_worktree_path.as_deref() == Some(ws_key.as_str());
                    if matches_node_stage {
                        if node_ws.staged_worktree_path.is_none() && !ws_key.is_empty() {
                            node_ws.staged_worktree_path = Some(ws_key.clone());
                        }
                        node_ws.fs_entries = normalized.clone();
                    }

                    // Mirror primary node onto top-level ProjectVizState fields for legacy readers
                    if canonical_wkey == primary_wkey {
                        if !ws_key.is_empty() {
                            proj.fs_entries_by_worktree
                                .insert(ws_key.clone(), normalized.clone());
                            if let Some(wt) = proj.worktrees.iter_mut().find(|w| w.path == ws_key) {
                                wt.dirty_count = dirty_count;
                            }
                        }
                        let matches_stage = proj.staged_worktree_path.is_none()
                            || ws_key.is_empty()
                            || proj.staged_worktree_path.as_deref() == Some(ws_key.as_str());
                        if matches_stage {
                            if proj.staged_worktree_path.is_none() && !ws_key.is_empty() {
                                proj.staged_worktree_path = Some(ws_key);
                            }
                            proj.fs_entries = normalized;
                        }
                    }
                    proj.last_touched_tick = tick;
                }
                if let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id) {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &canonical_wkey);
                }
            }
            VizEvent::WorkspaceFileEdited {
                project_id,
                worker_id,
                harness,
                tool_name,
                paths,
                statuses,
                added_lines,
                removed_lines,
                diff_previews,
            } => {
                let explicit_wkey = worker_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|w| self.canonical_worker_key(w));
                let slot_h = normalize_harness_key(&harness);
                let resolved_raw_wkey = {
                    let proj = self.ensure_project(&project_id, tick);
                    explicit_wkey
                        .or_else(|| {
                            proj.builder_slots
                                .get(&slot_h)
                                .map(|s| s.worker_id.clone())
                        })
                        .unwrap_or_else(|| proj.worker_id.clone())
                };
                let canonical_wkey = self.canonical_worker_key(&resolved_raw_wkey);
                let primary_wkey = self
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| self.canonical_worker_key(&p.worker_id))
                    .unwrap_or_else(|| canonical_wkey.clone());

                let proj = self.ensure_project(&project_id, tick);
                let node_base = proj
                    .node_workspaces
                    .get(&canonical_wkey)
                    .and_then(|nw| nw.workspace_path.as_deref())
                    .or(proj.workspace_path.as_deref());
                let normalized: Vec<String> = paths
                    .iter()
                    .filter_map(|p| normalize_rel_path(p, node_base))
                    .filter(|p| !p.is_empty())
                    .collect();
                if !normalized.is_empty() {
                    let node_ws = proj
                        .node_workspaces
                        .entry(canonical_wkey.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wkey.clone()));
                    apply_node_fs_file_edits(
                        node_ws,
                        &harness,
                        &tool_name,
                        &normalized,
                        &statuses,
                        &diff_previews,
                        tick,
                    );
                    if let Some(active_ws) = node_ws.workspace_path.clone()
                        && (node_ws.staged_worktree_path.is_none()
                            || node_ws.staged_worktree_path.as_deref() == Some(active_ws.as_str()))
                    {
                        node_ws
                            .fs_entries_by_worktree
                            .insert(active_ws, node_ws.fs_entries.clone());
                    }

                    if canonical_wkey == primary_wkey {
                        apply_fs_file_edits(
                            proj,
                            &harness,
                            &tool_name,
                            &normalized,
                            &statuses,
                            &diff_previews,
                            tick,
                        );
                        if let Some(active_ws) = proj.workspace_path.clone()
                            && (proj.staged_worktree_path.is_none()
                                || proj.staged_worktree_path.as_deref() == Some(active_ws.as_str()))
                        {
                            proj.fs_entries_by_worktree
                                .insert(active_ws, proj.fs_entries.clone());
                        }
                    }
                    let delta = if added_lines > 0 || removed_lines > 0 {
                        format!(" (+{added_lines} -{removed_lines})")
                    } else {
                        String::new()
                    };
                    proj.last_event_note = Some(format!(
                        "fs edit: {}{}",
                        normalized.join(", "),
                        delta
                    ));
                }
                proj.last_touched_tick = tick;
            }
            VizEvent::WorkspaceWorktreesSnapshot {
                project_id,
                worker_id,
                active_workspace_path,
                staged_worktree_path,
                mut worktrees,
                desired_worktree_limit,
            } => {
                let explicit_wkey = worker_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|w| self.canonical_worker_key(w));
                let active_key = active_workspace_path.trim().to_string();
                let resolved_raw_wkey = {
                    let proj = self.ensure_project(&project_id, tick);
                    explicit_wkey
                        .or_else(|| {
                            if active_key.is_empty() {
                                None
                            } else {
                                proj.node_workspaces.iter().find_map(|(k, nw)| {
                                    (nw.workspace_path.as_deref() == Some(active_key.as_str()))
                                        .then(|| k.clone())
                                })
                            }
                        })
                        .unwrap_or_else(|| proj.worker_id.clone())
                };
                let canonical_wkey = self.canonical_worker_key(&resolved_raw_wkey);
                let primary_wkey = self
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| self.canonical_worker_key(&p.worker_id))
                    .unwrap_or_else(|| canonical_wkey.clone());

                let (selected_idx, total_wt) = {
                    let proj = self.ensure_project(&project_id, tick);
                    if desired_worktree_limit > 0 {
                        proj.desired_worktree_limit = desired_worktree_limit;
                    }
                    if !active_key.is_empty() {
                        if proj.workspace_path.is_none() {
                            proj.workspace_path = Some(active_key.clone());
                        }
                        if proj.git_repo_state == "missing" {
                            proj.git_repo_state = "acquired".to_string();
                        }
                        for wt in &mut worktrees {
                            wt.is_active_workspace = wt.path == active_key;
                        }
                    }

                    let node_ws = proj
                        .node_workspaces
                        .entry(canonical_wkey.clone())
                        .or_insert_with(|| ProjectNodeWorkspaceViz::new(canonical_wkey.clone()));
                    if !active_key.is_empty() && node_ws.workspace_path.is_none() {
                        node_ws.workspace_path = Some(active_key.clone());
                    }
                    let valid_paths: BTreeSet<&str> =
                        worktrees.iter().map(|w| w.path.as_str()).collect();
                    node_ws
                        .fs_entries_by_worktree
                        .retain(|k, _| valid_paths.contains(k.as_str()));
                    node_ws.worktrees = worktrees.clone();
                    if let Some(req_stage) = staged_worktree_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && node_ws.worktrees.iter().any(|w| w.path == req_stage)
                    {
                        node_ws.staged_worktree_path = Some(req_stage.to_string());
                    } else {
                        let still_valid = node_ws
                            .staged_worktree_path
                            .as_deref()
                            .is_some_and(|sp| node_ws.worktrees.iter().any(|w| w.path == sp));
                        if !still_valid {
                            node_ws.staged_worktree_path = node_ws
                                .worktrees
                                .iter()
                                .find(|w| w.is_active_workspace)
                                .or_else(|| node_ws.worktrees.first())
                                .map(|w| w.path.clone());
                        }
                    }
                    if let Some(ref sp) = node_ws.staged_worktree_path
                        && let Some(cached) = node_ws.fs_entries_by_worktree.get(sp).cloned()
                    {
                        node_ws.fs_entries = cached;
                    }
                    let list = effective_node_worktrees(&proj.id, node_ws);
                    let idx = effective_node_staged_worktree_index(node_ws, &list);

                    if canonical_wkey == primary_wkey {
                        proj.fs_entries_by_worktree
                            .retain(|k, _| valid_paths.contains(k.as_str()));
                        proj.worktrees = worktrees;
                        proj.staged_worktree_path = node_ws.staged_worktree_path.clone();
                        if let Some(ref sp) = proj.staged_worktree_path
                            && let Some(cached) = proj.fs_entries_by_worktree.get(sp).cloned()
                        {
                            proj.fs_entries = cached;
                        }
                    }
                    proj.last_touched_tick = tick;
                    (idx, list.len())
                };
                let island_key = Self::fs_island_node_id(&project_id, &canonical_wkey);
                let scroll = self
                    .worktree_scroll_by_project
                    .entry(island_key)
                    .or_insert(0);
                keep_worktree_in_view(
                    scroll,
                    selected_idx,
                    total_wt,
                    crate::floor_layout::MAX_VISIBLE_WORKTREES,
                );
                if let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id) {
                    self.ensure_node_fs_anchor(slot_idx, &project_id, &canonical_wkey);
                }
            }
            VizEvent::WorkspaceReplicated {
                project_id,
                source_worker_id,
                target_worker_id,
                target_path,
                branch,
                commit_sha,
                dirty_snapshot,
                bytes_transferred,
                sync_generation,
            } => {
                let src_clean = self.canonical_worker_key(&source_worker_id);
                let dst_clean = self.canonical_worker_key(&target_worker_id);
                {
                    let proj = self.ensure_project(&project_id, tick);
                    if !src_clean.is_empty() && !proj.replicas.iter().any(|r| r == &src_clean) {
                        proj.replicas.push(src_clean.clone());
                    }
                    if !dst_clean.is_empty() && !proj.replicas.iter().any(|r| r == &dst_clean) {
                        proj.replicas.push(dst_clean.clone());
                    }
                    if !src_clean.is_empty() {
                        proj.node_workspaces
                            .entry(src_clean.clone())
                            .or_insert_with(|| ProjectNodeWorkspaceViz::new(src_clean.clone()));
                    }
                    if !dst_clean.is_empty() {
                        let dst_ws = proj
                            .node_workspaces
                            .entry(dst_clean.clone())
                            .or_insert_with(|| ProjectNodeWorkspaceViz::new(dst_clean.clone()));
                        if !target_path.trim().is_empty() {
                            dst_ws.workspace_path = Some(target_path.clone());
                            if dst_ws.staged_worktree_path.is_none() {
                                dst_ws.staged_worktree_path = Some(target_path.clone());
                            }
                        }
                        dst_ws.verified_git = true;
                        dst_ws.host_offline = false;
                        if branch.is_some() {
                            dst_ws.branch = branch.clone();
                        }
                        dst_ws.sync_generation = sync_generation;
                        proj.worker_id = dst_clean.clone();
                    }
                    if !target_path.trim().is_empty() {
                        proj.workspace_path = Some(target_path.clone());
                        if proj.git_repo_state == "missing" {
                            proj.git_repo_state = "acquired".to_string();
                        }
                    }
                    proj.last_event_note = Some(format!(
                        "JIT sync g{sync_generation}: {src_clean} → {dst_clean} ({} B{})",
                        bytes_transferred,
                        if dirty_snapshot { ", dirty" } else { "" }
                    ));
                    proj.last_touched_tick = tick;
                }
                if let Some(slot_idx) = self.projects.iter().position(|p| p.id == project_id) {
                    if !src_clean.is_empty() {
                        self.ensure_node_fs_anchor(slot_idx, &project_id, &src_clean);
                    }
                    if !dst_clean.is_empty() {
                        self.ensure_node_fs_anchor(slot_idx, &project_id, &dst_clean);
                    }
                }
                self.recent_replications.push(WorkspaceReplicationViz {
                    project_id,
                    source_worker_id: src_clean,
                    target_worker_id: dst_clean,
                    target_path,
                    branch,
                    commit_sha,
                    dirty_snapshot,
                    bytes_transferred,
                    sync_generation,
                    tick,
                });
                if self.recent_replications.len() > 24 {
                    let drop_n = self.recent_replications.len() - 24;
                    self.recent_replications.drain(0..drop_n);
                }
            }
            VizEvent::LlmUsageRecorded {
                call_id,
                lane,
                project_id,
                source_label: _,
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens: _,
            } => {
                let norm = normalize_token_lane(&lane);
                if norm == "categorizer"
                    && let Some(burst_id) = call_id
                        .strip_prefix("cat:")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    if let Some(b) = self
                        .flushed_bursts
                        .iter_mut()
                        .find(|b| b.burst_id == burst_id)
                    {
                        b.status = BurstBeltStatus::Consumed;
                    }
                    if self.categorizer_inflight.as_deref() == Some(burst_id) {
                        self.categorizer_inflight = None;
                    }
                }
                if tokens_newly_recorded {
                    let clean_model = model.filter(|s| !s.trim().is_empty());
                    let site_opt: Option<&mut LlmCallSiteState> = match norm.as_str() {
                        "categorizer" => Some(&mut self.categorizer_call),
                        "general_q" => Some(&mut self.q_call),
                        "lookback" => Some(&mut self.unsure_call),
                        "system_ops" => Some(&mut self.ops_call),
                        "goal_director" => Some(&mut self.goal_director_call),
                        "quota_strategist" => Some(&mut self.quota_strategist_call),
                        "human_trier" => Some(&mut self.human_trier_call),
                        "outbound_composer" => Some(&mut self.outbound_composer_call),
                        "project_pm" => project_id.as_deref().map(|pid| {
                            self.project_calls.entry(pid.to_string()).or_default()
                        }),
                        _ => None,
                    };
                    if let Some(site) = site_opt {
                        site.input_tokens = input_tokens;
                        site.output_tokens = output_tokens;
                        site.total_input_tokens =
                            site.total_input_tokens.saturating_add(input_tokens);
                        site.total_output_tokens =
                            site.total_output_tokens.saturating_add(output_tokens);
                        site.total_calls += 1;
                        if let Some(m) = clean_model {
                            site.model = Some(m);
                        }
                        if site.status == "idle" {
                            site.status = "completed".to_string();
                        }
                    }
                }
            }
            VizEvent::BuilderTokenUsage {
                project_id,
                thread_id,
                worker_id,
                harness,
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
            } => {
                let proj = self.ensure_project(&project_id, tick);
                let slot_h = normalize_harness_key(&harness);
                let slot = ensure_builder_slot(proj, &slot_h, tick);
                if !worker_id.trim().is_empty() {
                    slot.worker_id = worker_id;
                }
                if !thread_id.trim().is_empty() {
                    slot.thread_id = Some(thread_id);
                }
                if !model.trim().is_empty() {
                    slot.model = model;
                }
                slot.input_tokens = slot.input_tokens.saturating_add(input_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(output_tokens);
                slot.cached_input_tokens = slot
                    .cached_input_tokens
                    .saturating_add(cached_input_tokens);
                slot.last_active_tick = tick;
                proj.last_touched_tick = tick;
            }
            VizEvent::GoalDirectorStatus {
                enabled,
                active_goals,
                pending_vetos,
                goal_id,
                goal_status,
                dispatch_id,
                dispatch_status,
                status,
                summary,
                model,
                input_tokens,
                output_tokens,
            } => {
                if let Some(en) = enabled {
                    self.goal_director_enabled = en;
                }
                if let Some(gid) = goal_id {
                    match goal_status.as_deref() {
                        Some("deleted") | None => {
                            self.goal_director_goal_statuses.remove(&gid);
                        }
                        Some(st) => {
                            self.goal_director_goal_statuses.insert(gid, st.to_string());
                        }
                    }
                    self.goal_director_active_goals = self
                        .goal_director_goal_statuses
                        .values()
                        .filter(|s| s.as_str() == "active")
                        .count();
                } else if let Some(cnt) = active_goals {
                    self.goal_director_active_goals = cnt;
                }
                if let Some(did) = dispatch_id {
                    if let Some(st) = dispatch_status {
                        self.goal_director_dispatch_statuses.insert(did, st);
                    }
                    self.goal_director_pending_vetos = self
                        .goal_director_dispatch_statuses
                        .values()
                        .filter(|s| {
                            matches!(s.as_str(), "pending_veto" | "awaiting_approval")
                        })
                        .count();
                } else if let Some(cnt) = pending_vetos {
                    self.goal_director_pending_vetos = cnt;
                }
                if !summary.trim().is_empty() {
                    self.goal_director_summary = Some(summary.clone());
                }
                let target_site = &mut self.quota_strategist_call;
                match status.as_str() {
                    "started" | "calling" => {
                        target_site.status = "calling".to_string();
                        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
                            target_site.model = Some(m);
                        }
                    }
                    "completed" => {
                        target_site.status = "completed".to_string();
                        if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
                            target_site.model = Some(m);
                        }
                        target_site.input_tokens = input_tokens;
                        target_site.output_tokens = output_tokens;
                        target_site.output_preview = Some(summary);
                    }
                    "failed" => {
                        target_site.status = "failed".to_string();
                        target_site.error = Some(summary);
                    }
                    _ => {}
                }
            }
            VizEvent::BuilderReasoningUpdated {
                project_id,
                worker_id,
                harness,
                summary,
                ..
            } => {
                let canonical_wid = self.canonical_worker_key(&worker_id);
                let proj = self.ensure_project(&project_id, tick);
                let slot = ensure_builder_slot(proj, &harness, tick);
                slot.worker_id = canonical_wid;
                slot.last_reasoning_summary = Some(summary.clone());
                slot.last_active_tick = tick;
                proj.last_touched_tick = tick;
            }
            VizEvent::PlacementDecisionRecorded {
                project_id,
                chosen_node_id,
                chosen_node_label,
                strategy,
                reasons,
            } => {
                self.placement_decisions.push(PlacementDecisionViz {
                    project_id,
                    chosen_node_id,
                    chosen_node_label,
                    strategy,
                    reasons,
                    tick,
                });
                if self.placement_decisions.len() > 60 {
                    let excess = self.placement_decisions.len() - 60;
                    self.placement_decisions.drain(0..excess);
                }
            }
            VizEvent::QuestionPromptUpdated { .. } => {}
            VizEvent::ComposableContextUpdated {
                context_id,
                name,
                kind,
                scope,
                enabled,
                action,
                directive_preview,
            } => {
                if action.eq_ignore_ascii_case("deleted") || action.eq_ignore_ascii_case("delete") {
                    self.historical_contexts.retain(|c| c.id != context_id);
                } else {
                    self.historical_contexts.retain(|c| c.id != context_id);
                    self.historical_contexts.push(TimeTravelInstructionState {
                        id: context_id,
                        name,
                        kind: if kind.is_empty() { "Law".to_string() } else { kind },
                        scope: if scope.is_empty() { "Global".to_string() } else { scope },
                        enabled,
                        directive_preview,
                    });
                }
            }
        }
    }

    /// Reconstruct the complete historical state at the scrubbed timeline cursor (`ANV-24`).
    pub fn inspect_state_at_cursor(
        &self,
        cursor: usize,
        total_events: usize,
    ) -> TimeTravelStateSnapshot {
        let mut projects = Vec::new();
        let mut agents = Vec::new();
        let mut kb_documents = Vec::new();
        let mut workspace_changes = Vec::new();
        let mut outstanding_tasks = Vec::new();

        for p in &self.projects {
            let recent_completed = p
                .recent_terminal
                .iter()
                .filter(|w| w.status == "completed")
                .count();
            let completed_count = p.completed_total_count.max(recent_completed);
            projects.push(TimeTravelProjectState {
                project_id: p.id.clone(),
                name: p.name.clone(),
                summary: p.summary.clone(),
                workspace_path: p.workspace_path.clone(),
                worker_id: p.worker_id.clone(),
                stack_revision: p.stack_revision,
                builder_paused: p.builder_paused,
                active_count: p.active_items.len().max(usize::from(p.active.is_some())),
                queued_count: p.queued.len(),
                completed_count,
                worktrees_count: p.worktrees.len(),
            });

            for slot in effective_builder_slots(p) {
                agents.push(TimeTravelAgentState {
                    project_id: p.id.clone(),
                    harness: slot.harness,
                    model: slot.model,
                    worker_id: slot.worker_id,
                    status: slot.status,
                    active_tool: slot.active_tool,
                    reasoning_summary: slot.last_reasoning_summary,
                    rolling_summary: slot.rolling_summary,
                    lease_state: slot.lease_state,
                    claimed_work_ids: slot.claimed_work_ids,
                    input_tokens: slot.input_tokens,
                    output_tokens: slot.output_tokens,
                });
            }

            // Include Project Manager control-plane agent state at this historical cursor!
            if let Some(pm_call) = self.project_calls.get(&p.id)
                && (pm_call.total_calls > 0 || pm_call.is_calling())
            {
                agents.push(TimeTravelAgentState {
                    project_id: p.id.clone(),
                    harness: "project_manager".to_string(),
                    model: pm_call.model_label().to_string(),
                    worker_id: "control-plane".to_string(),
                    status: pm_call.status.clone(),
                    active_tool: None,
                    reasoning_summary: pm_call.output_preview.clone(),
                    rolling_summary: pm_call.input_preview.clone().unwrap_or_default(),
                    lease_state: None,
                    claimed_work_ids: Vec::new(),
                    input_tokens: pm_call.total_input_tokens,
                    output_tokens: pm_call.total_output_tokens,
                });
            }

            for slug in &p.kb_docs {
                let (title, content) = p
                    .kb_contents
                    .get(slug)
                    .cloned()
                    .unwrap_or_else(|| (slug.clone(), String::new()));
                kb_documents.push(TimeTravelKbDoc {
                    project_id: p.id.clone(),
                    slug: slug.clone(),
                    title,
                    content,
                });
            }

            // Collect workspace file changes across all node replicas
            for (wid, nws) in &p.node_workspaces {
                for (path, diff) in &nws.fs_diff_previews {
                    workspace_changes.push(TimeTravelFileChange {
                        project_id: p.id.clone(),
                        worker_id: wid.clone(),
                        path: path.clone(),
                        status: diff.status.clone(),
                        added_lines: diff.added_lines,
                        removed_lines: diff.removed_lines,
                        unified_diff: diff.unified_diff.clone(),
                    });
                }
            }
            if p.node_workspaces.is_empty() {
                for (path, diff) in &p.fs_diff_previews {
                    workspace_changes.push(TimeTravelFileChange {
                        project_id: p.id.clone(),
                        worker_id: p.worker_id.clone(),
                        path: path.clone(),
                        status: diff.status.clone(),
                        added_lines: diff.added_lines,
                        removed_lines: diff.removed_lines,
                        unified_diff: diff.unified_diff.clone(),
                    });
                }
            }

            // Keep outstanding tasks genuinely open (active + queued), plus failed items requiring attention
            for wi in p
                .active_items
                .iter()
                .chain(p.queued.iter())
                .chain(p.recent_terminal.iter().filter(|w| w.status == "failed"))
            {
                outstanding_tasks.push(TimeTravelTaskState {
                    project_id: p.id.clone(),
                    work_id: wi.id.clone(),
                    title: wi.title.clone(),
                    status: wi.status.clone(),
                    priority: wi.priority,
                    agent_name: wi.agent_name.clone(),
                    summary: wi
                        .result_summary
                        .clone()
                        .or_else(|| wi.progress_note.clone()),
                });
            }
        }

        // Include control-plane AI agents (Categorizer, System Ops, Goal Director, Human Trier, Specialists)
        for (role_label, site) in [
            ("categorizer", &self.categorizer_call),
            ("system_ops", &self.ops_call),
            ("goal_director", &self.goal_director_call),
            ("quota_strategist", &self.quota_strategist_call),
            ("human_trier", &self.human_trier_call),
        ] {
            if site.total_calls > 0 || site.is_calling() {
                agents.push(TimeTravelAgentState {
                    project_id: "control-plane".to_string(),
                    harness: role_label.to_string(),
                    model: site.model_label().to_string(),
                    worker_id: "leader".to_string(),
                    status: site.status.clone(),
                    active_tool: None,
                    reasoning_summary: site.output_preview.clone(),
                    rolling_summary: site.input_preview.clone().unwrap_or_default(),
                    lease_state: None,
                    claimed_work_ids: Vec::new(),
                    input_tokens: site.total_input_tokens,
                    output_tokens: site.total_output_tokens,
                });
            }
        }
        for spec in self.global_agents.values() {
            if spec.run_count > 0 || spec.status == "running" {
                agents.push(TimeTravelAgentState {
                    project_id: spec
                        .active_project_id
                        .clone()
                        .unwrap_or_else(|| "global".to_string()),
                    harness: format!("specialist:{}", spec.profile_id),
                    model: spec.model.clone().unwrap_or_default(),
                    worker_id: "agent_hall".to_string(),
                    status: spec.status.clone(),
                    active_tool: None,
                    reasoning_summary: (!spec.summary.trim().is_empty()).then(|| spec.summary.clone()),
                    rolling_summary: spec.profile_name.clone(),
                    lease_state: None,
                    claimed_work_ids: Vec::new(),
                    input_tokens: 0,
                    output_tokens: 0,
                });
            }
        }

        // ANV-24: Point-in-time active instructions — prefer event-replayed `historical_contexts`
        // (zero live-state leak; preserved in recordings!) and strictly filter `enabled == true`.
        let active_instructions: Vec<TimeTravelInstructionState> = if !self.historical_contexts.is_empty() {
            self.historical_contexts
                .iter()
                .filter(|c| c.enabled)
                .cloned()
                .collect()
        } else {
            self.composable_contexts
                .iter()
                .filter(|c| c.enabled)
                .map(|c| TimeTravelInstructionState {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    kind: format!("{:?}", c.kind),
                    scope: format!("{:?}", c.scope),
                    enabled: c.enabled,
                    directive_preview: truncate(&c.directive, 220),
                })
                .collect()
        };

        // ANV-24: All historical model responses captured in `self.model_responses` across
        // Categorizer, Responders, PM, System Ops, Goal Director, Human Trier, and Outbound Bus!
        let responses = self.model_responses.clone();

        TimeTravelStateSnapshot {
            cursor,
            total_events,
            projects,
            agents,
            kb_documents,
            workspace_changes,
            outstanding_tasks,
            active_instructions,
            model_responses: responses,
            placement_decisions: self.placement_decisions.clone(),
            building_models: self.building_models.clone(),
        }
    }

    /// Generate the complete Excalidraw v2 `elements` array for the current mode, anchors, and rules.
    pub fn render_elements(&self) -> Vec<Value> {
        match self.mode {
            SceneMode::ProceduralGrid => self.render_procedural_grid(),
            SceneMode::LiveStage => self.render_live_stage(),
            SceneMode::RedrawOverlay => self.render_redraw_overlay(),
        }
    }

    pub(crate) fn anchor(&self, node_id: &str, fallback: IsoCoord) -> IsoCoord {
        self.node_anchors.get(node_id).copied().unwrap_or(fallback)
    }

    /// Export a complete standalone `.excalidraw` v2 JSON file document for the current scene.
    pub fn export_excalidraw_document(&self) -> Value {
        json!({
            "type": "excalidraw",
            "version": 2,
            "source": "https://github.com/hazyforge/anvil-agents",
            "elements": self.render_elements(),
            "appState": {
                "gridSize": null,
                "viewBackgroundColor": "#ffffff"
            },
            "files": {}
        })
    }

    // =========================================================================
    // MODE 1: HOUDINI-STYLE PROCEDURAL ISOMETRIC GRID + DRAG-END SNAPPING
    // =========================================================================
    fn render_procedural_grid(&self) -> Vec<Value> {
        let mut elements: Vec<Value> = Vec::with_capacity(320);

        // 0. Optional locked isometric diamond lattice underneath all nodes
        if self.show_grid {
            elements.extend(generate_iso_reference_grid(
                WORLD_ORIGIN,
                -10,
                68,
                -26,
                34,
                2,
            ));
        }

        // Header banner
        elements.push(make_text_element(
            "av_stage_title",
            -120.0,
            -115.0,
            "ANVIL AGENTS — PROCEDURAL HOUDINI ISO ENGINE (drag any node; snaps on release)",
            16.0,
            "#1e1e1e",
            "header",
            95,
        ));
        elements.push(make_text_element(
            "av_stage_subtitle",
            -120.0,
            -89.0,
            &format!(
                "snap={} cell(s) · events={} · stored={} · open_crate={} · bursts={} · projects={}",
                self.snap_step,
                self.event_count,
                self.history_messages.len(),
                self.open_crate_seqs.len(),
                self.flushed_bursts.len(),
                self.projects.len()
            ),
            11.5,
            "#495057",
            "header",
            88,
        ));

        let ingress_cell = self.anchor("ingress", IsoCoord::new(0.0, 0.0, 0.0));
        let belt_cell = self.anchor("belt", IsoCoord::new(14.0, 2.0, 0.0));
        let history_cell = self.anchor("history", IsoCoord::new(4.0, -19.0, 0.0));
        let global_cell = self.anchor("global", IsoCoord::new(28.0, -19.0, 0.0));
        let bin_cell = self.anchor("fluff_bin", IsoCoord::new(-2.0, 16.0, 0.0));

        // Dynamic world connectors that automatically follow dragged/snapped nodes!
        elements.push(make_world_connector(
            "conn_ingress_to_history",
            ingress_cell.add(6.0, 0.0, 1.0),
            history_cell.add(5.0, 8.0, 0.8),
            WORLD_ORIGIN,
            "#1971c2",
            "dashed",
        ));
        elements.push(make_world_connector(
            "conn_ingress_to_belt",
            ingress_cell.add(12.0, 4.0, 0.8),
            belt_cell.add(0.0, 2.0, 0.8),
            WORLD_ORIGIN,
            "#d9480f",
            "solid",
        ));
        elements.push(make_world_connector(
            "conn_global_to_belt",
            global_cell.add(4.0, 8.0, 0.8),
            belt_cell.add(11.0, 0.0, 1.5),
            WORLD_ORIGIN,
            "#1971c2",
            "dashed",
        ));

        // ---------------------------------------------------------------------
        // NODE 1: INGRESS BURST CRATE (hollow 4-wall procedural crate + timer)
        // ---------------------------------------------------------------------
        {
            let tag = NodeTag::new("ingress", "burst_crate", ingress_cell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            sop.floor(0.0, 0.0, 0.0, 12.0, 8.0, IsoPalette::Orange);
            sop.label(
                0.2,
                8.8,
                0.0,
                &format!(
                    "ingress @ ({:.0},{:.0}) — burst crate",
                    ingress_cell.x, ingress_cell.y
                ),
                11.0,
                "#d9480f",
            );

            // Hollow crate BACK walls drawn first
            sop.crate_back(1.5, 1.0, 0.6, 9.0, 6.0, 3.2, IsoPalette::Orange);

            // Open messages sitting INSIDE the hollow crate!
            if let Some(crate_rule) = self
                .rules
                .find(VizEventKind::MessageStored, BehaviorOp::FillCrate)
            {
                let msg_palette = palette_for_part(crate_rule.part, IsoPalette::Blue);
                for (i, seq) in self.open_crate_seqs.iter().enumerate() {
                    let col = (i % 2) as f64;
                    let layer = (i / 2) as f64;
                    let mx = 2.3 + col * 3.6;
                    let my = 2.0;
                    let mz = 1.05 + layer * 1.1;
                    sop.iso_box(mx, my, mz, 3.1, 3.8, 0.85, msg_palette, 100, "solid");
                    let label =
                        render_template(&crate_rule.label_template, &[("seq", &seq.to_string())]);
                    sop.label(mx + 0.6, my + 0.8, mz + 0.95, &label, 10.0, msg_palette.colors().text);
                }
            }

            // Hollow crate FRONT walls drawn over the messages!
            sop.crate_front(1.5, 1.0, 0.6, 9.0, 6.0, 3.2, IsoPalette::Orange);

            // Timer countdown pill above crate
            if self
                .rules
                .find(VizEventKind::BurstWindowTick, BehaviorOp::PulseCountdown)
                .is_some()
            {
                let (pill_txt, pal) = if let Some(t) = &self.active_timer {
                    (
                        format!(
                            "OPEN {}/{} · quiet {}ms · max {}ms",
                            t.buffered_count,
                            t.max_messages,
                            t.quiet_remaining_ms,
                            t.max_remaining_ms
                        ),
                        IsoPalette::Orange,
                    )
                } else if let Some(last) = self.flushed_bursts.last() {
                    (
                        format!(
                            "SEALED B{} (m{}..m{}) [{}]",
                            last.burst_seq,
                            last.first_seq,
                            last.last_seq,
                            last.flush_reason.as_str()
                        ),
                        IsoPalette::Green,
                    )
                } else {
                    ("CRATE IDLE — send messages fast".to_string(), IsoPalette::Grey)
                };
                sop.pill(-0.5, -2.5, 4.2, 270.0, 28.0, &pill_txt, pal);
            }

            elements.extend(sop.finish());
        }

        // ---------------------------------------------------------------------
        // NODE 2: OUTGOING CONVEYOR BELT + CUTTER/CATEGORIZER + FLUSHED BUNDLES
        // ---------------------------------------------------------------------
        {
            let tag = NodeTag::new("belt", "burst_belt", belt_cell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            sop.belt_x(0.0, 0.0, 0.0, 12.0, 3.5, IsoPalette::Dark);
            // Cutter (orange cube) + Categorizer (grey cube) at end of belt
            sop.iso_box(9.5, -0.5, 0.65, 2.2, 4.5, 2.6, IsoPalette::Orange, 96, "solid");
            sop.iso_box(11.8, -1.0, 0.65, 3.2, 5.5, 3.2, IsoPalette::Grey, 96, "solid");
            sop.label(12.2, 0.4, 4.0, "cutter +\ncategorizer", 9.5, "#343a40");
            sop.label(
                0.2,
                4.2,
                0.0,
                &format!("belt @ ({:.0},{:.0})", belt_cell.x, belt_cell.y),
                10.5,
                "#495057",
            );

            // Flushed MessageBurst bundles riding along `+x` conveyor belt
            if let Some(belt_rule) = self
                .rules
                .find(VizEventKind::BurstFlushed, BehaviorOp::SlideOnBelt)
            {
                let pal = palette_for_part(belt_rule.part, IsoPalette::Orange);
                let recent: Vec<&FlushedBurstViz> = self
                    .flushed_bursts
                    .iter()
                    .filter(|b| b.is_on_belt())
                    .take(3)
                    .collect();
                for (slot, burst) in recent.iter().enumerate() {
                    let bx = 0.8 + (slot as f64) * 3.0;
                    sop.iso_box(
                        bx,
                        0.5,
                        0.68,
                        2.3,
                        2.5,
                        1.4,
                        pal,
                        if slot == 0 { 100 } else { 78 },
                        "solid",
                    );
                    sop.label(
                        bx + 0.1,
                        0.8,
                        2.3,
                        &format!("B{}", burst.burst_seq),
                        9.5,
                        pal.colors().text,
                    );
                    sop.label(
                        bx,
                        3.8,
                        0.0,
                        &format!("m{}..m{} [{}]", burst.first_seq, burst.last_seq, burst.flush_reason.as_str()),
                        9.0,
                        if slot == 0 { "#d9480f" } else { "#495057" },
                    );
                }
            }

            elements.extend(sop.finish());
        }

        // ---------------------------------------------------------------------
        // NODE 3: DURABLE HISTORY STACK WITH LIVE GROWTH + CUTOFF SLICING PLANES
        // ---------------------------------------------------------------------
        {
            let tag = NodeTag::new("history", "history_stack", history_cell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            sop.floor(0.0, 0.0, 0.0, 10.0, 8.0, IsoPalette::Blue);
            sop.label(
                0.2,
                8.8,
                0.0,
                &format!(
                    "history stack @ ({:.0},{:.0}) — {} stored",
                    history_cell.x,
                    history_cell.y,
                    self.history_messages.len()
                ),
                11.0,
                "#1971c2",
            );

            let stack_rule = self
                .rules
                .find(VizEventKind::MessageStored, BehaviorOp::StackZ);
            let cutoff_rule = self
                .rules
                .find(VizEventKind::BurstFlushed, BehaviorOp::MarkCutoff);

            let visible_start = self.history_messages.len().saturating_sub(10);
            if visible_start > 0 {
                sop.label(
                    1.0,
                    6.8,
                    0.7,
                    &format!("(+{visible_start} older in HistoryStore)"),
                    9.5,
                    "#868e96",
                );
            }

            let mut z = 0.7;
            for msg in &self.history_messages[visible_start..] {
                let is_open = msg.burst_seq.is_none();
                if let Some(rule) = stack_rule {
                    let pal = if is_open {
                        IsoPalette::Orange
                    } else {
                        palette_for_part(rule.part, IsoPalette::Blue)
                    };
                    sop.iso_box(
                        1.8,
                        1.4,
                        z,
                        6.4,
                        5.0,
                        1.05,
                        pal,
                        if is_open { 100 } else { 82 },
                        "solid",
                    );
                    let slab_lbl =
                        render_template(&rule.label_template, &[("seq", &msg.seq.to_string())]);
                    sop.label(2.5, 2.2, z + 1.12, &slab_lbl, 9.5, pal.colors().text);
                }

                let tag_lbl = match msg.burst_seq {
                    Some(b) => format!("B{b}"),
                    None => "OPEN CRATE".to_string(),
                };
                sop.label(
                    8.8,
                    2.6,
                    z + 0.5,
                    &format!("m{} [{}] \"{}\"", msg.seq, tag_lbl, truncate(&msg.content, 24)),
                    10.0,
                    if is_open { "#d9480f" } else { "#1971c2" },
                );

                z += 1.35;

                // Exact translucent crimson isometric CUTOFF slicing plane at the burst seam!
                if let Some(reason) = msg.cutoff_after
                    && let Some(crule) = cutoff_rule
                {
                    let cut_lbl = render_template(
                        &crule.label_template,
                        &[("reason", reason.as_str())],
                    );
                    sop.cutoff_plane(1.8, 1.4, z + 0.15, 6.4, 5.0, &format!("CUTOFF: {cut_lbl}"));
                    z += 0.95;
                }
            }

            elements.extend(sop.finish());
        }

        // ---------------------------------------------------------------------
        // NODE 4: BLUE GLOBAL PROJECT CONTEXT PLATFORM (ordered by recency)
        // ---------------------------------------------------------------------
        {
            let tag = NodeTag::new("global", "global_platform", global_cell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            sop.floor(0.0, 0.0, 0.0, 16.0, 8.0, IsoPalette::Blue);
            sop.label(
                0.2,
                8.8,
                0.0,
                &format!(
                    "GlobalProjectContext @ ({:.0},{:.0}) — most-recently-active first",
                    global_cell.x, global_cell.y
                ),
                11.0,
                "#1971c2",
            );

            if self.projects.is_empty() {
                sop.label(2.5, 3.0, 0.9, "(no tracked projects yet)", 10.5, "#495057");
            } else {
                for (idx, proj) in self.projects.iter().take(4).enumerate() {
                    let px = 1.0 + (idx as f64) * 3.7;
                    let badge_pal = project_palette(idx);
                    // Miniature growing stack proportional to open work items!
                    let stack_layers = (proj.queued.len() + usize::from(proj.active.is_some())).clamp(1, 5);
                    for l in 0..stack_layers {
                        let lpal = if l == stack_layers - 1 && proj.active.is_some() {
                            IsoPalette::Orange
                        } else {
                            IsoPalette::Grey
                        };
                        sop.iso_box(px, 2.0, 0.65 + (l as f64) * 0.7, 2.8, 3.4, 0.55, lpal, 95, "solid");
                    }
                    // Project letter cube perched on top of the mini stack
                    let top_z = 0.65 + (stack_layers as f64) * 0.7;
                    sop.iso_box(px + 0.6, 2.8, top_z, 1.5, 1.5, 1.3, badge_pal, 100, "solid");
                    let letter = ((b'A' + (idx as u8).min(25)) as char).to_string();
                    sop.label(px + 0.9, 3.0, top_z + 1.4, &letter, 10.0, badge_pal.colors().text);

                    let active_str = proj
                        .active
                        .as_ref()
                        .map(|a| format!("ACT {}", a.id))
                        .unwrap_or_else(|| "idle".to_string());
                    sop.label(
                        px - 0.2,
                        6.0,
                        0.7,
                        &format!("#{} {}\n{} q={}", idx + 1, proj.id, active_str, proj.queued.len()),
                        9.0,
                        if idx == 0 { "#2b8a3e" } else { "#1971c2" },
                    );
                }
            }

            elements.extend(sop.finish());
        }

        // ---------------------------------------------------------------------
        // NODE 5+: PER-PROJECT PURPLE EXECUTION FLOORS (draggable individually!)
        // ---------------------------------------------------------------------
        let floor_rule_part = self
            .rules
            .find(VizEventKind::ProjectUpserted, BehaviorOp::PlaceFloor)
            .map(|r| r.part)
            .unwrap_or(IsoPart::FloorPurple);
        let floor_pal = palette_for_part(floor_rule_part, IsoPalette::Purple);
        let work_stack_rule = self
            .rules
            .find(VizEventKind::WorkQueued, BehaviorOp::StackZ);
        let active_agent_rule = self
            .rules
            .find(VizEventKind::WorkActivated, BehaviorOp::ActivateAgent);
        let steer_rule = self
            .rules
            .find(VizEventKind::WorkSteered, BehaviorOp::AttachBadge);
        let kb_rule = self.rules.find(VizEventKind::KbUpdated, BehaviorOp::StackZ);

        for (pidx, proj) in self.projects.iter().take(3).enumerate() {
            let node_key = format!("project:{pidx}");
            let fallback = IsoCoord::new(26.0 + (pidx as f64) * 18.0, 2.0 + (pidx as f64) * 14.0, 0.0);
            let pcell = self.anchor(&node_key, fallback);
            let badge_pal = project_palette(pidx);
            let letter = ((b'A' + (pidx as u8).min(25)) as char).to_string();

            // Connector from global platform down to this project's floor
            elements.push(make_world_connector(
                &format!("conn_global_to_proj_{pidx}"),
                global_cell.add(8.0, 8.0, 0.8),
                pcell.add(6.0, 0.0, 0.8),
                WORLD_ORIGIN,
                badge_pal.colors().stroke,
                "dashed",
            ));

            let tag = NodeTag::new(&node_key, "project_floor", pcell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            // Purple execution floor
            sop.floor(0.0, 0.0, 0.0, 16.0, 10.0, floor_pal);
            // Project badge cube
            sop.iso_box(0.6, 0.6, 0.65, 2.0, 2.0, 1.8, badge_pal, 100, "solid");
            sop.label(1.1, 0.9, 2.55, &letter, 11.0, badge_pal.colors().text);
            sop.label(
                0.2,
                10.8,
                0.0,
                &format!(
                    "{} ({}) @ ({:.0},{:.0}) · agent={}",
                    proj.name, proj.id, pcell.x, pcell.y, proj.default_agent
                ),
                10.5,
                "#862e9c",
            );

            // Coding Agent socket (dark base + green agent cube + empty `+` socket beside it)
            sop.iso_box(1.5, 4.5, 0.65, 3.2, 3.2, 1.6, IsoPalette::Dark, 98, "solid");
            sop.iso_box(2.1, 5.1, 2.25, 2.0, 2.0, 1.8, IsoPalette::Green, 100, "solid");
            sop.label(2.2, 5.3, 4.2, "agent", 9.0, "#2b8a3e");
            // Empty `+` pluggable socket
            sop.iso_box(5.0, 5.2, 0.65, 1.8, 1.8, 1.2, IsoPalette::Grey, 78, "dashed");
            sop.label(5.5, 5.5, 1.95, "+", 10.5, "#495057");

            // Active work item cube + progress + steering
            if let Some(active) = &proj.active {
                if let Some(arule) = active_agent_rule {
                    let apal = palette_for_part(arule.part, IsoPalette::Orange);
                    sop.iso_box(2.1, 5.1, 4.3, 2.0, 2.0, 1.7, apal, 100, "solid");
                    sop.label(2.1, 5.1, 6.1, &active.id, 9.5, apal.colors().text);
                }
                let mut active_txt = format!("ACTIVE {}: {}", active.id, truncate(&active.title, 24));
                if let Some(prog) = &active.progress_note {
                    active_txt.push_str(&format!("\nprogress: {}", truncate(prog, 26)));
                }
                sop.pill(-1.0, 1.0, 7.6, 225.0, 44.0, &active_txt, IsoPalette::Orange);

                if !active.steering_notes.is_empty()
                    && let Some(srule) = steer_rule
                {
                    let spal = palette_for_part(srule.part, IsoPalette::Red);
                    let last = active.steering_notes.last().map(String::as_str).unwrap_or("");
                    sop.iso_box(0.5, 8.0, 0.65, 2.6, 1.6, 0.9, spal, 100, "solid");
                    sop.arrow(
                        IsoCoord::new(1.8, 8.0, 1.6),
                        IsoCoord::new(2.8, 6.5, 4.5),
                        "#e03131",
                        "solid",
                    );
                    sop.label(
                        -0.5,
                        9.6,
                        1.8,
                        &format!("steer ({}): {}", active.steering_notes.len(), truncate(last, 22)),
                        9.5,
                        "#c92a2a",
                    );
                }
            }

            // Storage Plinth (grey slab holding Project Stack, Summary, KB, Git)
            sop.iso_box(7.2, 1.5, 0.65, 7.8, 7.2, 1.1, IsoPalette::Grey, 95, "solid");

            // Growing Queued WorkItem Stack rising along `+z` on the plinth!
            if let Some(wrule) = work_stack_rule {
                let wpal = palette_for_part(wrule.part, IsoPalette::Grey);
                for (widx, item) in proj.queued.iter().take(6).enumerate() {
                    let wz = 1.85 + (widx as f64) * 1.15;
                    let pal = if item.priority > 0 {
                        IsoPalette::Yellow
                    } else {
                        wpal
                    };
                    sop.iso_box(7.8, 2.0, wz, 3.6, 3.2, 0.85, pal, 100, "solid");
                    sop.label(8.1, 2.3, wz + 0.92, &item.id, 9.0, pal.colors().text);
                    sop.label(
                        11.9,
                        2.5,
                        wz + 0.4,
                        &format!("p={} {}", item.priority, truncate(&item.title, 18)),
                        9.0,
                        "#343a40",
                    );
                }
            }

            // Green Summary slab on plinth
            sop.iso_box(11.8, 2.0, 1.8, 2.6, 2.4, 0.7, IsoPalette::Green, 100, "solid");
            sop.label(11.9, 2.2, 2.6, "sum", 8.5, "#2b8a3e");
            if !proj.summary.trim().is_empty() {
                sop.label(
                    15.2,
                    2.5,
                    2.0,
                    &format!("summary: {}", truncate(&proj.summary, 26)),
                    9.5,
                    "#2b8a3e",
                );
            }

            // Growing Pink/Purple KB stack on plinth
            if let Some(krule) = kb_rule {
                let kpal = palette_for_part(krule.part, IsoPalette::Pink);
                for (kidx, _slug) in proj.kb_docs.iter().take(5).enumerate() {
                    let kz = 1.8 + (kidx as f64) * 0.65;
                    sop.iso_box(11.6, 5.4, kz, 2.8, 2.6, 0.5, kpal, 100, "solid");
                }
                let kb_top = 1.8 + (proj.kb_docs.len().min(5) as f64) * 0.65;
                sop.label(12.1, 5.8, kb_top + 0.1, "KB", 9.0, "#ae3ec9");
                sop.label(
                    15.0,
                    6.2,
                    1.6,
                    &format!("KB ({}): {}", proj.kb_docs.len(), proj.kb_docs.join(", ")),
                    9.0,
                    "#ae3ec9",
                );
            }

            elements.extend(sop.finish());
        }

        // ---------------------------------------------------------------------
        // NODE 6: CANCELLED / FAILED / FLUFF BIN (hollow grey bin + struck slabs)
        // ---------------------------------------------------------------------
        {
            let tag = NodeTag::new("fluff_bin", "fluff_bin", bin_cell, WORLD_ORIGIN);
            let mut sop = IsoSopBuilder::new(tag);

            sop.floor(0.0, 0.0, 0.0, 9.0, 7.0, IsoPalette::Green);
            sop.label(
                0.2,
                7.8,
                0.0,
                &format!(
                    "cancel / fail / fluff bin @ ({:.0},{:.0}) — {}",
                    bin_cell.x,
                    bin_cell.y,
                    self.bin_entries.len()
                ),
                10.5,
                "#2b8a3e",
            );

            sop.crate_back(2.0, 1.2, 0.65, 5.0, 4.4, 2.4, IsoPalette::Grey);
            for (bidx, entry) in self.bin_entries.iter().rev().take(4).enumerate() {
                let bz = 1.15 + (bidx as f64) * 0.95;
                let part = if entry.kind == "failed" {
                    self.rules
                        .find(VizEventKind::WorkFailed, BehaviorOp::DropToBin)
                        .map(|r| r.part)
                        .unwrap_or(IsoPart::Struck)
                } else {
                    self.rules
                        .find(VizEventKind::WorkCancelled, BehaviorOp::DropToBin)
                        .map(|r| r.part)
                        .unwrap_or(IsoPart::Struck)
                };
                let pal = palette_for_part(part, IsoPalette::Red);
                sop.struck_slab(2.6, 1.8, bz, 3.6, 3.0, 0.7, pal);
                sop.label(
                    7.4,
                    2.2,
                    bz + 0.3,
                    &format!("[{}] {}", entry.project_id, entry.label),
                    9.5,
                    "#c92a2a",
                );
            }
            sop.crate_front(2.0, 1.2, 0.65, 5.0, 4.4, 2.4, IsoPalette::Grey);

            elements.extend(sop.finish());
        }

        elements
    }

    // =========================================================================
    // MODE 2: HAND-DRAWN `.excalidrawlib` PARTS STAGE (also anchored on iso grid)
    // =========================================================================
    fn render_live_stage(&self) -> Vec<Value> {
        let mut elements: Vec<Value> = Vec::with_capacity(256);

        if self.show_grid {
            elements.extend(generate_iso_reference_grid(
                WORLD_ORIGIN,
                -8,
                60,
                -24,
                32,
                2,
            ));
        }

        elements.push(make_text_element(
            "av_stage_title",
            -120.0,
            -90.0,
            "ANVIL AGENTS — ISOMETRIC LIBRARY STAGE (82 parts from anvil-agents-parts.excalidrawlib)",
            16.0,
            "#1e1e1e",
            "header",
            95,
        ));
        elements.push(make_text_element(
            "av_stage_subtitle",
            -120.0,
            -62.0,
            &format!(
                "events={} · stored={} msgs · open_crate={} · bursts_flushed={} · projects={}",
                self.event_count,
                self.history_messages.len(),
                self.open_crate_seqs.len(),
                self.flushed_bursts.len(),
                self.projects.len()
            ),
            12.0,
            "#495057",
            "header",
            85,
        ));

        let ingress_origin = self
            .anchor("ingress", IsoCoord::new(0.0, 0.0, 0.0))
            .project_from(WORLD_ORIGIN);
        let belt_origin = self
            .anchor("belt", IsoCoord::new(14.0, 2.0, 0.0))
            .project_from(WORLD_ORIGIN);
        let stack_base = self
            .anchor("history", IsoCoord::new(2.0, -16.0, 0.0))
            .project_from(WORLD_ORIGIN);
        let global_origin = self
            .anchor("global", IsoCoord::new(22.0, -16.0, 0.0))
            .project_from(WORLD_ORIGIN);
        let bin_origin = self
            .anchor("fluff_bin", IsoCoord::new(0.0, 14.0, 0.0))
            .project_from(WORLD_ORIGIN);

        // 1. INGRESS BURST CRATE + TIMER + CONVEYOR BELT
        elements.extend(self.library.instantiate(
            IsoPart::FloorOrange,
            "zone_ingress_floor",
            ingress_origin.x,
            ingress_origin.y,
            1.28,
            Some(95),
            None,
            "burst_crate",
        ));
        elements.extend(self.library.instantiate(
            IsoPart::BeltDark,
            "zone_belt_1",
            belt_origin.x,
            belt_origin.y,
            1.0,
            Some(95),
            None,
            "burst_belt",
        ));
        let belt_2 = belt_origin.shift_iso(IsoCoord::new(12.5, 0.0, 0.0));
        elements.extend(self.library.instantiate(
            IsoPart::BeltDark,
            "zone_belt_2",
            belt_2.x,
            belt_2.y,
            1.0,
            Some(95),
            None,
            "burst_belt",
        ));
        let cat_origin = belt_2.shift_iso(IsoCoord::new(8.0, -2.0, 0.0));
        elements.extend(self.library.instantiate(
            IsoPart::Cutter,
            "zone_cutter",
            cat_origin.x - 16.0,
            cat_origin.y - 8.0,
            0.85,
            Some(92),
            None,
            "burst_belt",
        ));
        elements.extend(self.library.instantiate(
            IsoPart::Categorizer,
            "zone_categorizer",
            cat_origin.x + 36.0,
            cat_origin.y - 36.0,
            0.78,
            Some(92),
            None,
            "burst_belt",
        ));

        let crate_origin = ingress_origin.offset(56.0, -32.0);
        elements.extend(self.library.instantiate(
            IsoPart::Crate,
            "zone_burst_crate",
            crate_origin.x,
            crate_origin.y,
            0.96,
            Some(100),
            None,
            "burst_crate",
        ));

        if let Some(timer_rule) = self
            .rules
            .find(VizEventKind::BurstWindowTick, BehaviorOp::PulseCountdown)
        {
            let timer_pos = ingress_origin.offset(6.0, -90.0);
            elements.extend(self.library.instantiate(
                timer_rule.part,
                "zone_burst_timer",
                timer_pos.x,
                timer_pos.y,
                1.1,
                Some(100),
                None,
                "burst_timer",
            ));

            let (status_text, stroke, bg) = if let Some(t) = &self.active_timer {
                (
                    format!(
                        "BURST WINDOW OPEN\nbuffered: {}/{} msgs\nquiet cutoff: {}ms / {}ms\nmax cutoff:   {}ms / {}ms",
                        t.buffered_count,
                        t.max_messages,
                        t.quiet_remaining_ms,
                        t.quiet_window_ms,
                        t.max_remaining_ms,
                        t.max_window_ms
                    ),
                    "#d9480f",
                    "#fff4e6",
                )
            } else if let Some(last) = self.flushed_bursts.last() {
                (
                    format!(
                        "CRATE IDLE (cutoff: {})\nB{} sealed m{}..m{} ({} msgs)",
                        last.flush_reason.as_str(),
                        last.burst_seq,
                        last.first_seq,
                        last.last_seq,
                        last.count
                    ),
                    "#2b8a3e",
                    "#ebfbee",
                )
            } else {
                (
                    "BURST CRATE IDLE\nSend messages fast to watch\ncoalescing & cutoff live"
                        .to_string(),
                    "#495057",
                    "#f8f9fa",
                )
            };

            elements.push(make_card_element(
                "av_timer_card",
                timer_pos.x + 50.0,
                timer_pos.y - 10.0,
                250.0,
                72.0,
                stroke,
                bg,
                "solid",
                "burst_timer",
            ));
            elements.push(make_text_element(
                "av_timer_text",
                timer_pos.x + 60.0,
                timer_pos.y - 2.0,
                &status_text,
                11.0,
                stroke,
                "burst_timer",
                100,
            ));
        }

        if let Some(crate_rule) = self
            .rules
            .find(VizEventKind::MessageStored, BehaviorOp::FillCrate)
        {
            for (i, seq) in self.open_crate_seqs.iter().enumerate() {
                let row = (i % 2) as f64;
                let layer = (i / 2) as f64;
                let pos = crate_origin
                    .offset(54.0, 44.0)
                    .shift_iso(IsoCoord::new(row * 4.5, layer * 1.0, layer * 1.4));
                let label = render_template(&crate_rule.label_template, &[("seq", &seq.to_string())]);
                elements.extend(self.library.instantiate(
                    crate_rule.part,
                    &format!("crate_msg_{seq}"),
                    pos.x,
                    pos.y,
                    0.66,
                    Some(100),
                    Some(&label),
                    "burst_crate",
                ));
            }
        }

        if let Some(belt_rule) = self
            .rules
            .find(VizEventKind::BurstFlushed, BehaviorOp::SlideOnBelt)
        {
            let recent_bursts: Vec<&FlushedBurstViz> = self
                .flushed_bursts
                .iter()
                .filter(|b| b.is_on_belt())
                .take(3)
                .collect();
            for (slot, burst) in recent_bursts.iter().enumerate() {
                let belt_pos = belt_origin
                    .offset(24.0, -14.0)
                    .shift_iso(IsoCoord::new((slot as f64) * 7.8, 0.0, 0.5));
                let label = render_template(
                    &belt_rule.label_template,
                    &[
                        ("burst_seq", &burst.burst_seq.to_string()),
                        ("first", &burst.first_seq.to_string()),
                        ("last", &burst.last_seq.to_string()),
                        ("reason", burst.flush_reason.as_str()),
                    ],
                );
                elements.extend(self.library.instantiate(
                    belt_rule.part,
                    &format!("belt_burst_{}", burst.burst_seq),
                    belt_pos.x,
                    belt_pos.y,
                    0.92,
                    Some(if slot == 0 { 100 } else { 78 }),
                    Some(&label),
                    "burst_belt",
                ));
            }
        }

        // 2. HISTORY STACK + CUTOFF MARKERS
        elements.extend(self.library.instantiate(
            IsoPart::FloorBlue,
            "zone_history_floor",
            stack_base.x - 52.0,
            stack_base.y - 12.0,
            0.82,
            Some(90),
            None,
            "history_stack",
        ));
        let stack_rule = self
            .rules
            .find(VizEventKind::MessageStored, BehaviorOp::StackZ);
        let cutoff_rule = self
            .rules
            .find(VizEventKind::BurstFlushed, BehaviorOp::MarkCutoff);

        let visible_start = self.history_messages.len().saturating_sub(10);
        let mut z_cursor: f64 = 0.0;
        for msg in &self.history_messages[visible_start..] {
            let slab_pos = stack_base
                .offset(10.0, 24.0)
                .shift_iso(IsoCoord::new(0.0, 0.0, z_cursor));
            let is_open = msg.burst_seq.is_none();

            if let Some(rule) = stack_rule {
                let label = render_template(&rule.label_template, &[("seq", &msg.seq.to_string())]);
                elements.extend(self.library.instantiate(
                    rule.part,
                    &format!("hist_msg_{}", msg.seq),
                    slab_pos.x,
                    slab_pos.y,
                    0.76,
                    Some(if is_open { 100 } else { 78 }),
                    Some(&label),
                    "history_stack",
                ));
            }
            elements.push(make_text_element(
                &format!("av_hist_txt_{}", msg.seq),
                slab_pos.x + 104.0,
                slab_pos.y + 16.0,
                &format!(
                    "m{} [{}] \"{}\"",
                    msg.seq,
                    msg.burst_seq
                        .map(|b| format!("B{b}"))
                        .unwrap_or_else(|| "OPEN".to_string()),
                    truncate(&msg.content, 24)
                ),
                10.5,
                if is_open { "#d9480f" } else { "#1971c2" },
                "history_stack",
                100,
            ));

            z_cursor += 2.35;
            if let Some(reason) = msg.cutoff_after
                && let Some(crule) = cutoff_rule
            {
                let cut_pos = stack_base
                    .offset(6.0, 32.0)
                    .shift_iso(IsoCoord::new(0.0, 0.0, z_cursor - 0.55));
                elements.push(make_line_element(
                    &format!("av_cutoff_line_{}", msg.seq),
                    cut_pos.x - 12.0,
                    cut_pos.y + 12.0,
                    cut_pos.x + 285.0,
                    cut_pos.y + 12.0,
                    "#e03131",
                    "dashed",
                    "history_stack",
                ));
                elements.extend(self.library.instantiate(
                    crule.part,
                    &format!("hist_cut_{}", msg.seq),
                    cut_pos.x - 62.0,
                    cut_pos.y - 6.0,
                    0.56,
                    Some(100),
                    Some("cut"),
                    "history_stack",
                ));
                elements.push(make_text_element(
                    &format!("av_cutoff_txt_{}", msg.seq),
                    cut_pos.x + 106.0,
                    cut_pos.y - 4.0,
                    &format!("CUTOFF -> {}", reason.as_str()),
                    10.0,
                    "#e03131",
                    "history_stack",
                    100,
                ));
                z_cursor += 1.35;
            }
        }

        // 3. GLOBAL PROJECT CONTEXT PLATFORM
        elements.extend(self.library.instantiate(
            IsoPart::FloorBlue,
            "zone_global_platform",
            global_origin.x,
            global_origin.y,
            1.42,
            Some(95),
            None,
            "global_platform",
        ));
        let global_rule_part = self
            .rules
            .find(VizEventKind::ProjectUpserted, BehaviorOp::SyncGlobalPlatform)
            .map(|r| r.part)
            .unwrap_or(IsoPart::ProjectStack);
        for (idx, proj) in self.projects.iter().take(4).enumerate() {
            let slot_pos = global_origin
                .offset(115.0, 26.0)
                .shift_iso(IsoCoord::new((idx as f64) * 7.8, 0.0, 0.0));
            let letter = ((b'A' + (idx as u8).min(25)) as char).to_string();
            elements.extend(self.library.instantiate(
                global_rule_part,
                &format!("global_proj_{}", proj.id),
                slot_pos.x,
                slot_pos.y,
                0.72,
                Some(100),
                Some(&letter),
                "global_platform",
            ));
        }

        // 4. PER-PROJECT FLOORS
        let floor_part = self
            .rules
            .find(VizEventKind::ProjectUpserted, BehaviorOp::PlaceFloor)
            .map(|r| r.part)
            .unwrap_or(IsoPart::FloorPurple);
        let active_agent_rule = self
            .rules
            .find(VizEventKind::WorkActivated, BehaviorOp::ActivateAgent);
        let steer_rule = self
            .rules
            .find(VizEventKind::WorkSteered, BehaviorOp::AttachBadge);
        let kb_rule = self.rules.find(VizEventKind::KbUpdated, BehaviorOp::StackZ);
        let work_stack_rule = self
            .rules
            .find(VizEventKind::WorkQueued, BehaviorOp::StackZ);

        for (pidx, proj) in self.projects.iter().take(3).enumerate() {
            let origin = self
                .anchor(
                    &format!("project:{pidx}"),
                    IsoCoord::new(26.0 + (pidx as f64) * 18.0, 2.0 + (pidx as f64) * 14.0, 0.0),
                )
                .project_from(WORLD_ORIGIN);
            elements.extend(self.library.instantiate(
                floor_part,
                &format!("proj_floor_{}", proj.id),
                origin.x,
                origin.y,
                1.35,
                Some(95),
                None,
                "project_floor",
            ));
            let agent_pos = origin.offset(52.0, 26.0);
            elements.extend(self.library.instantiate(
                IsoPart::Agent,
                &format!("proj_agent_{}", proj.id),
                agent_pos.x,
                agent_pos.y,
                0.95,
                Some(100),
                Some("agent"),
                "project_agent",
            ));
            if let Some(active) = &proj.active {
                if let Some(arule) = active_agent_rule {
                    elements.extend(self.library.instantiate(
                        arule.part,
                        &format!("proj_active_cube_{}", proj.id),
                        agent_pos.x + 4.0,
                        agent_pos.y - 46.0,
                        0.85,
                        Some(100),
                        Some(&active.id),
                        "project_agent",
                    ));
                }
                if !active.steering_notes.is_empty()
                    && let Some(srule) = steer_rule
                {
                    elements.extend(self.library.instantiate(
                        srule.part,
                        &format!("proj_steer_badge_{}", proj.id),
                        agent_pos.x - 86.0,
                        agent_pos.y - 26.0,
                        0.72,
                        Some(100),
                        Some("steer"),
                        "project_agent",
                    ));
                }
            }
            let plinth_pos = origin.offset(138.0, 34.0);
            elements.extend(self.library.instantiate(
                IsoPart::Plinth,
                &format!("proj_plinth_{}", proj.id),
                plinth_pos.x,
                plinth_pos.y,
                0.85,
                Some(95),
                None,
                "project_floor",
            ));
            if let Some(krule) = kb_rule {
                for (kidx, slug) in proj.kb_docs.iter().take(5).enumerate() {
                    let kpos = plinth_pos
                        .offset(112.0, 62.0)
                        .shift_iso(IsoCoord::new(0.0, 0.0, (kidx as f64) * 0.9));
                    elements.extend(self.library.instantiate(
                        krule.part,
                        &format!("proj_kb_{}_{}", proj.id, slug),
                        kpos.x,
                        kpos.y,
                        0.66,
                        Some(100),
                        Some("KB"),
                        "project_kb",
                    ));
                }
            }
            if let Some(wrule) = work_stack_rule {
                for (widx, item) in proj.queued.iter().take(6).enumerate() {
                    let wpos = plinth_pos
                        .offset(42.0, -8.0)
                        .shift_iso(IsoCoord::new(0.0, 0.0, (widx as f64) * 1.95));
                    elements.extend(self.library.instantiate(
                        wrule.part,
                        &format!("proj_wi_{}_{}", proj.id, item.id),
                        wpos.x,
                        wpos.y,
                        0.64,
                        Some(100),
                        Some(&item.id),
                        "project_stack",
                    ));
                }
            }
        }

        // 5. CANCEL / FAIL / FLUFF BIN
        elements.extend(self.library.instantiate(
            IsoPart::FloorGreen,
            "zone_bin_floor",
            bin_origin.x,
            bin_origin.y,
            0.88,
            Some(90),
            None,
            "fluff_bin",
        ));
        elements.extend(self.library.instantiate(
            IsoPart::Bin,
            "zone_fluff_bin",
            bin_origin.x + 76.0,
            bin_origin.y + 8.0,
            0.95,
            Some(100),
            None,
            "fluff_bin",
        ));
        let cancel_part = self
            .rules
            .find(VizEventKind::WorkCancelled, BehaviorOp::DropToBin)
            .map(|r| r.part)
            .unwrap_or(IsoPart::Struck);
        let fail_part = self
            .rules
            .find(VizEventKind::WorkFailed, BehaviorOp::DropToBin)
            .map(|r| r.part)
            .unwrap_or(IsoPart::Struck);
        for (bidx, entry) in self.bin_entries.iter().rev().take(4).enumerate() {
            let bpos = bin_origin
                .offset(96.0, -34.0)
                .shift_iso(IsoCoord::new(0.0, 0.0, (bidx as f64) * 1.6));
            let part = if entry.kind == "failed" {
                fail_part
            } else {
                cancel_part
            };
            elements.extend(self.library.instantiate(
                part,
                &format!("bin_entry_{bidx}_{}", entry.work_id),
                bpos.x,
                bpos.y,
                0.55,
                Some(95),
                Some(&entry.work_id),
                "fluff_bin",
            ));
        }

        elements
    }

    // =========================================================================
    // MODE 3: FULL `anvil-agents-iso-redraw.excalidraw` WITH LIVE OVERLAYS
    // =========================================================================
    fn render_redraw_overlay(&self) -> Vec<Value> {
        let mut elements = self.redraw_base_elements.clone();

        let stack_origin = ScreenPoint::new(-145.0, 445.0);
        let stack_rule = self
            .rules
            .find(VizEventKind::MessageStored, BehaviorOp::StackZ);
        let cutoff_rule = self
            .rules
            .find(VizEventKind::BurstFlushed, BehaviorOp::MarkCutoff);

        let visible_start = self.history_messages.len().saturating_sub(8);
        let mut z_cursor = 0.0;
        for msg in &self.history_messages[visible_start..] {
            let pos = stack_origin.shift_iso(IsoCoord::new(0.0, 0.0, z_cursor));
            let is_open = msg.burst_seq.is_none();
            if let Some(rule) = stack_rule {
                let label = render_template(&rule.label_template, &[("seq", &msg.seq.to_string())]);
                elements.extend(self.library.instantiate(
                    rule.part,
                    &format!("ov_hist_{}", msg.seq),
                    pos.x,
                    pos.y,
                    0.72,
                    Some(if is_open { 100 } else { 82 }),
                    Some(&label),
                    "history_stack",
                ));
            }
            elements.push(make_text_element(
                &format!("av_ov_hist_txt_{}", msg.seq),
                pos.x + 98.0,
                pos.y + 14.0,
                &format!(
                    "m{} {} \"{}\"",
                    msg.seq,
                    msg.burst_seq
                        .map(|b| format!("[B{b}]"))
                        .unwrap_or_else(|| "[OPEN]".to_string()),
                    truncate(&msg.content, 20)
                ),
                10.0,
                if is_open { "#d9480f" } else { "#1971c2" },
                "history_stack",
                100,
            ));
            z_cursor += 2.2;
            if let Some(reason) = msg.cutoff_after
                && let Some(crule) = cutoff_rule
            {
                let cpos = stack_origin.shift_iso(IsoCoord::new(0.0, 0.0, z_cursor - 0.5));
                elements.push(make_line_element(
                    &format!("av_ov_cut_line_{}", msg.seq),
                    cpos.x - 10.0,
                    cpos.y + 10.0,
                    cpos.x + 250.0,
                    cpos.y + 10.0,
                    "#e03131",
                    "dashed",
                    "history_stack",
                ));
                elements.extend(self.library.instantiate(
                    crule.part,
                    &format!("ov_cut_{}", msg.seq),
                    cpos.x - 58.0,
                    cpos.y - 6.0,
                    0.52,
                    Some(100),
                    Some("cut"),
                    "history_stack",
                ));
                elements.push(make_text_element(
                    &format!("av_ov_cut_txt_{}", msg.seq),
                    cpos.x + 100.0,
                    cpos.y - 5.0,
                    &format!("CUTOFF ({})", reason.as_str()),
                    9.5,
                    "#e03131",
                    "history_stack",
                    100,
                ));
                z_cursor += 1.2;
            }
        }

        let timer_text = if let Some(t) = &self.active_timer {
            format!(
                "LIVE CRATE: {}/{} msgs\nquiet={}ms · max={}ms",
                t.buffered_count, t.max_messages, t.quiet_remaining_ms, t.max_remaining_ms
            )
        } else if let Some(last) = self.flushed_bursts.last() {
            format!(
                "LAST BURST B{}: m{}..m{}\ncutoff={}",
                last.burst_seq,
                last.first_seq,
                last.last_seq,
                last.flush_reason.as_str()
            )
        } else {
            "LIVE BRIDGE READY\nSend messages to mutate".to_string()
        };
        elements.push(make_card_element(
            "av_ov_timer_card",
            -440.0,
            515.0,
            225.0,
            48.0,
            "#d9480f",
            "#fff4e6",
            "solid",
            "burst_timer",
        ));
        elements.push(make_text_element(
            "av_ov_timer_txt",
            -430.0,
            522.0,
            &timer_text,
            10.5,
            "#d9480f",
            "burst_timer",
            100,
        ));

        if !self.projects.is_empty() {
            let mut summary_lines = vec!["LIVE GLOBAL CONTEXT:".to_string()];
            for (idx, p) in self.projects.iter().take(4).enumerate() {
                let st = p
                    .active
                    .as_ref()
                    .map(|a| format!("ACTIVE {}", a.id))
                    .unwrap_or_else(|| "idle".to_string());
                summary_lines.push(format!(
                    "#{} {} ({}, q={}, kb={})",
                    idx + 1,
                    p.id,
                    st,
                    p.queued.len(),
                    p.kb_docs.len()
                ));
            }
            let h = 24.0 + (summary_lines.len() as f64) * 15.0;
            elements.push(make_card_element(
                "av_ov_global_card",
                315.0,
                555.0,
                275.0,
                h,
                "#1971c2",
                "#e7f5ff",
                "solid",
                "global_platform",
            ));
            elements.push(make_text_element(
                "av_ov_global_txt",
                325.0,
                563.0,
                &summary_lines.join("\n"),
                10.5,
                "#1971c2",
                "global_platform",
                100,
            ));
        }

        elements
    }

    fn ensure_project(&mut self, project_id: &str, tick: u64) -> &mut ProjectVizState {
        if let Some(idx) = self.projects.iter().position(|p| p.id == project_id) {
            &mut self.projects[idx]
        } else {
            self.projects.push(ProjectVizState {
                id: project_id.to_string(),
                name: project_id.to_string(),
                summary: String::new(),
                default_agent: "default".to_string(),
                active: None,
                active_items: Vec::new(),
                queued: Vec::new(),
                recent_terminal: Vec::new(),
                completed_total_count: 0,
                kb_docs: vec!["overview".to_string()],
                kb_contents: BTreeMap::new(),
                last_event_note: None,
                last_touched_tick: tick,
                git_repo_state: default_missing_state(),
                worker_id: default_local_worker(),
                workspace_path: None,
                verified_git: false,
                builder_harness: default_pi_harness(),
                builder_model: default_pi_model(),
                builder_paused: false,
                builder_status: default_unbound_status(),
                builder_active_tool: None,
                builder_thread_id: None,
                builder_summary: String::new(),
                external_threads: Vec::new(),
                stack_revision: 0,
                active_lease_id: None,
                active_lease_state: None,
                active_lease_claimed: Vec::new(),
                active_lease_round: 0,
                active_lease_note: None,
                builder_slots: BTreeMap::new(),
                specialist_agents: BTreeMap::new(),
                configured_triggers: BTreeMap::new(),
                recent_signals: Vec::new(),
                pm_inbox_active: None,
                pm_inbox_queued: Vec::new(),
                ro_pm_consults: Vec::new(),
                fs_entries: Vec::new(),
                fs_file_edit_seq: BTreeMap::new(),
                fs_diff_previews: BTreeMap::new(),
                fs_last_edit_paths: Vec::new(),
                fs_last_edit_seq: 0,
                fs_last_edit_tool: None,
                fs_last_edit_harness: None,
                worktrees: Vec::new(),
                staged_worktree_path: None,
                fs_entries_by_worktree: BTreeMap::new(),
                desired_worktree_limit: default_desired_worktree_limit(),
                replicas: Vec::new(),
                node_workspaces: BTreeMap::new(),
            });
            let idx = self.projects.len() - 1;
            self.ensure_project_anchor(idx);
            &mut self.projects[idx]
        }
    }
}

pub(crate) fn normalize_harness_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        default_pi_harness()
    } else {
        trimmed
    }
}

pub(crate) fn default_model_for_harness(harness: &str) -> String {
    match harness.trim().to_ascii_lowercase().as_str() {
        "claude" => "claude-opus-5-5".to_string(),
        "codex" => "gpt-6.3-astra".to_string(),
        "agy" => "gemini-4-neon-high".to_string(),
        "master" => "agy:gemini-4-neon-high -> codex:gpt-6.3-astra".to_string(),
        _ => default_pi_model(),
    }
}

fn ensure_builder_slot<'a>(
    proj: &'a mut ProjectVizState,
    harness: &str,
    tick: u64,
) -> &'a mut BuilderSlotViz {
    let key = normalize_harness_key(harness);
    let fallback_worker = proj.worker_id.clone();
    let fallback_status = if proj.git_repo_state == "host_offline" {
        "host_offline".to_string()
    } else if proj.git_repo_state == "acquired" {
        "idle".to_string()
    } else {
        "unbound".to_string()
    };
    let fallback_model = if proj.builder_harness.eq_ignore_ascii_case(&key)
        && !proj.builder_model.trim().is_empty()
    {
        proj.builder_model.clone()
    } else {
        default_model_for_harness(&key)
    };
    proj.builder_slots
        .entry(key.clone())
        .or_insert_with(|| BuilderSlotViz {
            harness: key,
            model: fallback_model,
            worker_id: fallback_worker,
            thread_id: None,
            status: fallback_status,
            active_tool: None,
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: String::new(),
            role: None,
            owned_paths: Vec::new(),
            worktree_path: None,
            access: default_read_write_access(),
            skills: Vec::new(),
            context_policy: default_project_only_context(),
            lease_id: None,
            lease_state: None,
            claimed_work_ids: Vec::new(),
            lease_round: 0,
            lease_note: None,
            stack_revision: 0,
            last_active_tick: tick,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            last_reasoning_summary: None,
        })
}

fn find_builder_slot_harness_for_thread(proj: &ProjectVizState, thread_id: &str) -> String {
    if let Some((h, _)) = proj
        .builder_slots
        .iter()
        .find(|(_, s)| s.thread_id.as_deref() == Some(thread_id))
    {
        return h.clone();
    }
    let lower = thread_id.to_ascii_lowercase();
    for prefix in ["master", "claude", "codex", "agy", "pi"] {
        if lower.starts_with(&format!("{prefix}-")) || lower.starts_with(&format!("{prefix}_")) {
            return prefix.to_string();
        }
    }
    normalize_harness_key(&proj.builder_harness)
}

fn harness_sort_rank(harness: &str) -> (u8, &str) {
    match harness {
        "master" => (0, harness),
        "codex" => (1, harness),
        "claude" => (2, harness),
        "agy" => (3, harness),
        "pi" => (4, harness),
        other => (5, other),
    }
}

pub(crate) fn effective_builder_slots(proj: &ProjectVizState) -> Vec<BuilderSlotViz> {
    if proj.builder_slots.is_empty() {
        return vec![BuilderSlotViz {
            harness: normalize_harness_key(&proj.builder_harness),
            model: proj.builder_model.clone(),
            worker_id: proj.worker_id.clone(),
            thread_id: proj.builder_thread_id.clone(),
            status: proj.builder_status.clone(),
            active_tool: proj.builder_active_tool.clone(),
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: proj.builder_summary.clone(),
            role: None,
            owned_paths: Vec::new(),
            worktree_path: None,
            access: default_read_write_access(),
            skills: Vec::new(),
            context_policy: default_project_only_context(),
            lease_id: proj.active_lease_id.clone(),
            lease_state: proj.active_lease_state.clone(),
            claimed_work_ids: proj.active_lease_claimed.clone(),
            lease_round: proj.active_lease_round,
            lease_note: proj.active_lease_note.clone(),
            stack_revision: proj.stack_revision,
            last_active_tick: proj.last_touched_tick,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            last_reasoning_summary: None,
        }];
    }
    let mut slots: Vec<BuilderSlotViz> = proj.builder_slots.values().cloned().collect();
    slots.sort_by(|a, b| {
        harness_sort_rank(&a.harness)
            .cmp(&harness_sort_rank(&b.harness))
            .then_with(|| a.harness.cmp(&b.harness))
    });
    slots
}

pub(crate) fn effective_node_worktrees(
    project_id: &str,
    node_ws: &ProjectNodeWorkspaceViz,
) -> Vec<WorktreeViz> {
    if !node_ws.worktrees.is_empty() {
        return node_ws.worktrees.clone();
    }
    if let Some(ws) = node_ws
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let name = ws
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(project_id)
            .to_string();
        let dirty_count = node_ws
            .fs_entries
            .iter()
            .filter(|e| !e.is_dir && e.status != "clean")
            .count();
        return vec![WorktreeViz {
            path: ws.to_string(),
            name,
            branch: node_ws.branch.clone(),
            head_commit: None,
            is_main: true,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count,
            is_active_workspace: true,
            ahead_count: 0,
            behind_count: 0,
            touched_areas: Vec::new(),
        }];
    }
    Vec::new()
}

pub(crate) fn effective_node_staged_worktree_index(
    node_ws: &ProjectNodeWorkspaceViz,
    list: &[WorktreeViz],
) -> usize {
    if list.is_empty() {
        return 0;
    }
    if let Some(sp) = node_ws.staged_worktree_path.as_deref()
        && let Some(idx) = list.iter().position(|w| w.path == sp)
    {
        return idx;
    }
    if let Some(idx) = list.iter().position(|w| w.is_active_workspace) {
        return idx;
    }
    0
}

pub(crate) fn effective_worktrees(proj: &ProjectVizState) -> Vec<WorktreeViz> {
    if !proj.worktrees.is_empty() {
        return proj.worktrees.clone();
    }
    if let Some(ws) = proj
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let name = ws
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&proj.id)
            .to_string();
        let dirty_count = proj
            .fs_entries
            .iter()
            .filter(|e| !e.is_dir && e.status != "clean")
            .count();
        return vec![WorktreeViz {
            path: ws.to_string(),
            name,
            branch: None,
            head_commit: None,
            is_main: true,
            is_detached: false,
            is_locked: false,
            is_prunable: false,
            dirty_count,
            is_active_workspace: true,
            ahead_count: 0,
            behind_count: 0,
            touched_areas: Vec::new(),
        }];
    }
    Vec::new()
}

pub(crate) fn effective_staged_worktree_index(
    proj: &ProjectVizState,
    list: &[WorktreeViz],
) -> usize {
    if list.is_empty() {
        return 0;
    }
    if let Some(sp) = proj.staged_worktree_path.as_deref()
        && let Some(idx) = list.iter().position(|w| w.path == sp)
    {
        return idx;
    }
    if let Some(idx) = list.iter().position(|w| w.is_active_workspace) {
        return idx;
    }
    0
}

pub(crate) fn keep_worktree_in_view(
    scroll: &mut usize,
    selected_idx: usize,
    total: usize,
    window: usize,
) {
    if total <= window {
        *scroll = 0;
        return;
    }
    if selected_idx < *scroll {
        *scroll = selected_idx;
    } else if selected_idx >= *scroll + window {
        *scroll = selected_idx + 1 - window;
    }
    let max_scroll = total.saturating_sub(window);
    if *scroll > max_scroll {
        *scroll = max_scroll;
    }
}

pub(crate) fn project_palette(idx: usize) -> IsoPalette {
    match idx % 4 {
        0 => IsoPalette::Green,
        1 => IsoPalette::Blue,
        2 => IsoPalette::Grey,
        _ => IsoPalette::Pink,
    }
}

pub(crate) fn palette_for_part(part: IsoPart, fallback: IsoPalette) -> IsoPalette {
    match part {
        IsoPart::FloorOrange | IsoPart::BeltOrange | IsoPart::Crate | IsoPart::Bundle | IsoPart::Cutter | IsoPart::InProgress => IsoPalette::Orange,
        IsoPart::FloorBlue | IsoPart::Message | IsoPart::ProjectB | IsoPart::ThreadTail => IsoPalette::Blue,
        IsoPart::FloorPurple | IsoPart::NewProject | IsoPart::BadgeNew => IsoPalette::Purple,
        IsoPart::Kb => IsoPalette::Pink,
        IsoPart::FloorGreen | IsoPart::LaneBelt | IsoPart::Summary | IsoPart::Agent | IsoPart::ProjectA | IsoPart::LlmGem => IsoPalette::Green,
        IsoPart::Struck | IsoPart::Correction => IsoPalette::Red,
        IsoPart::Yeet | IsoPart::BadgeUnsure => IsoPalette::Yellow,
        IsoPart::BadgeNoProject => IsoPalette::Cyan,
        IsoPart::BeltDark => IsoPalette::Dark,
        IsoPart::FloorGrey | IsoPart::Tray | IsoPart::Request | IsoPart::Stack | IsoPart::Plinth | IsoPart::Bin => IsoPalette::Grey,
        _ => fallback,
    }
}

fn extract_redraw_elements(raw_json: &str) -> Result<Vec<Value>> {
    let root: Value = serde_json::from_str(raw_json)?;
    let elems = root
        .get("elements")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(elems
        .into_iter()
        .filter(|e| !e.get("isDeleted").and_then(Value::as_bool).unwrap_or(false))
        .map(|mut e| {
            if let Some(obj) = e.as_object_mut() {
                obj.insert(
                    "customData".into(),
                    json!({ "anvilViz": true, "zone": "redraw_base" }),
                );
            }
            e
        })
        .collect())
}

pub(crate) fn render_template(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

fn truncate(s: &str, max_chars: usize) -> String {
    let clean: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = clean.chars().count();
    if count <= max_chars {
        clean
    } else {
        let head: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

pub(crate) fn normalize_rel_path(raw: &str, workspace_root: Option<&str>) -> Option<String> {
    let mut s = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | ',' | ';'))
        .replace('\\', "/");
    if s.is_empty() {
        return Some(String::new());
    }
    if let Some(root) = workspace_root {
        let norm_root = root.trim().replace('\\', "/");
        let trimmed_root = norm_root.trim_end_matches('/');
        if !trimmed_root.is_empty() {
            if s == trimmed_root {
                return Some(String::new());
            }
            let prefix = format!("{trimmed_root}/");
            if let Some(rest) = s.strip_prefix(&prefix) {
                s = rest.to_string();
            }
        }
    }
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s = s.trim_start_matches('/').trim_end_matches('/').to_string();
    if s.is_empty() {
        return Some(String::new());
    }
    // Reject traversal or ignored build artifacts
    if s.split('/').any(|seg| {
        matches!(
            seg,
            ".." | ".git" | "target" | "node_modules" | ".next" | "__pycache__" | ".venv"
        )
    }) {
        return None;
    }
    Some(s)
}

pub(crate) fn ancestor_dirs(rel_path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let parts: Vec<&str> = rel_path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 1 {
        return out;
    }
    let mut acc = String::new();
    for seg in &parts[..parts.len() - 1] {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        out.push(acc.clone());
    }
    out
}

pub(crate) fn sort_fs_entries(entries: &mut Vec<FsTreeEntryViz>) {
    // Deduplicate by path (keeping last) then sort hierarchically: parent before child, dirs before files per folder
    let mut map: BTreeMap<String, FsTreeEntryViz> = BTreeMap::new();
    for e in entries.drain(..) {
        map.insert(e.path.clone(), e);
    }
    let mut list: Vec<FsTreeEntryViz> = map.into_values().collect();
    list.sort_by(|a, b| {
        let a_segs: Vec<&str> = a.path.split('/').collect();
        let b_segs: Vec<&str> = b.path.split('/').collect();
        let common = a_segs.len().min(b_segs.len());
        for i in 0..common {
            if a_segs[i] != b_segs[i] {
                let a_is_dir_here = if i + 1 < a_segs.len() { true } else { a.is_dir };
                let b_is_dir_here = if i + 1 < b_segs.len() { true } else { b.is_dir };
                return b_is_dir_here
                    .cmp(&a_is_dir_here)
                    .then_with(|| a_segs[i].to_lowercase().cmp(&b_segs[i].to_lowercase()));
            }
        }
        a_segs.len().cmp(&b_segs.len())
    });
    *entries = list;
}

fn is_file_edit_tool_name(tool_name: &str) -> bool {
    let t = tool_name.to_ascii_lowercase();
    matches!(
        t.as_str(),
        "file_change"
            | "write"
            | "edit"
            | "multi_edit"
            | "apply_patch"
            | "create_file"
            | "delete_file"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
    )
}

fn extract_paths_from_tool_summary(summary: &str, workspace_root: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    // Codex file_change summaries look like "/path/to/ws/src/main.rs, /path/to/ws/tests/cli.rs"
    // or "M src/main.rs, A tests/cli.rs"
    for chunk in summary.split([',', '\n']) {
        let token = chunk.trim();
        if token.is_empty() {
            continue;
        }
        // Strip leading single-letter git prefixes or key= prefixes
        let candidate = token
            .split_whitespace()
            .find(|w| w.contains('/') || w.contains('.'))
            .unwrap_or(token);
        let candidate = candidate
            .strip_prefix("path=")
            .or_else(|| candidate.strip_prefix("file="))
            .unwrap_or(candidate);
        // Only accept paths matching workspace_root if absolute, or clean relative paths with extension/slash
        if candidate.starts_with('/') {
            let Some(root) = workspace_root else {
                continue;
            };
            let norm_root = root.trim().trim_end_matches('/');
            if !candidate.starts_with(&format!("{norm_root}/")) {
                continue;
            }
        } else if !candidate.contains('.') && !candidate.contains('/') {
            continue;
        }
        if let Some(norm) = normalize_rel_path(candidate, workspace_root)
            && !norm.is_empty()
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }
    out
}

fn apply_fs_file_edits(
    proj: &mut ProjectVizState,
    harness: &str,
    tool_name: &str,
    paths: &[String],
    statuses: &[String],
    diff_previews: &[FileDiffPreviewViz],
    tick: u64,
) {
    let mut existing_dirs: BTreeSet<String> = proj
        .fs_entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| e.path.clone())
        .collect();
    let preview_map: BTreeMap<String, &FileDiffPreviewViz> = diff_previews
        .iter()
        .filter_map(|p| {
            normalize_rel_path(&p.path, proj.workspace_path.as_deref()).map(|k| (k, p))
        })
        .collect();

    for (idx, rel) in paths.iter().enumerate() {
        for anc in ancestor_dirs(rel) {
            if !anc.is_empty() && existing_dirs.insert(anc.clone()) {
                proj.fs_entries.push(FsTreeEntryViz {
                    path: anc,
                    is_dir: true,
                    status: "clean".to_string(),
                    added_lines: 0,
                    removed_lines: 0,
                });
            }
        }
        let preview = preview_map.get(rel).copied();
        let status = preview
            .map(|p| p.status.clone())
            .or_else(|| statuses.get(idx).cloned())
            .unwrap_or_else(|| "modified".to_string());
        let added = preview.map(|p| p.added_lines).unwrap_or(0);
        let removed = preview.map(|p| p.removed_lines).unwrap_or(0);

        if let Some(existing) = proj
            .fs_entries
            .iter_mut()
            .find(|e| !e.is_dir && e.path == *rel)
        {
            existing.status = status;
            if added > 0 || removed > 0 {
                existing.added_lines = added;
                existing.removed_lines = removed;
            }
        } else {
            proj.fs_entries.push(FsTreeEntryViz {
                path: rel.clone(),
                is_dir: false,
                status,
                added_lines: added,
                removed_lines: removed,
            });
        }
        proj.fs_file_edit_seq.insert(rel.clone(), tick);
        if let Some(prev) = preview {
            let mut stored = prev.clone();
            stored.path = rel.clone();
            proj.fs_diff_previews.insert(rel.clone(), stored);
        }
    }

    sort_fs_entries(&mut proj.fs_entries);
    proj.fs_last_edit_paths = paths.to_vec();
    proj.fs_last_edit_seq = tick;
    proj.fs_last_edit_tool = Some(tool_name.to_string());
    proj.fs_last_edit_harness = Some(harness.to_string());
}

fn apply_node_fs_file_edits(
    node_ws: &mut ProjectNodeWorkspaceViz,
    harness: &str,
    tool_name: &str,
    paths: &[String],
    statuses: &[String],
    diff_previews: &[FileDiffPreviewViz],
    tick: u64,
) {
    let mut existing_dirs: BTreeSet<String> = node_ws
        .fs_entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| e.path.clone())
        .collect();
    let preview_map: BTreeMap<String, &FileDiffPreviewViz> = diff_previews
        .iter()
        .filter_map(|p| {
            normalize_rel_path(&p.path, node_ws.workspace_path.as_deref()).map(|k| (k, p))
        })
        .collect();

    for (idx, rel) in paths.iter().enumerate() {
        for anc in ancestor_dirs(rel) {
            if !anc.is_empty() && existing_dirs.insert(anc.clone()) {
                node_ws.fs_entries.push(FsTreeEntryViz {
                    path: anc,
                    is_dir: true,
                    status: "clean".to_string(),
                    added_lines: 0,
                    removed_lines: 0,
                });
            }
        }
        let preview = preview_map.get(rel).copied();
        let status = preview
            .map(|p| p.status.clone())
            .or_else(|| statuses.get(idx).cloned())
            .unwrap_or_else(|| "modified".to_string());
        let added = preview.map(|p| p.added_lines).unwrap_or(0);
        let removed = preview.map(|p| p.removed_lines).unwrap_or(0);

        if let Some(existing) = node_ws
            .fs_entries
            .iter_mut()
            .find(|e| !e.is_dir && e.path == *rel)
        {
            existing.status = status;
            if added > 0 || removed > 0 {
                existing.added_lines = added;
                existing.removed_lines = removed;
            }
        } else {
            node_ws.fs_entries.push(FsTreeEntryViz {
                path: rel.clone(),
                is_dir: false,
                status,
                added_lines: added,
                removed_lines: removed,
            });
        }
        node_ws.fs_file_edit_seq.insert(rel.clone(), tick);
        if let Some(prev) = preview {
            let mut stored = prev.clone();
            stored.path = rel.clone();
            node_ws.fs_diff_previews.insert(rel.clone(), stored);
        }
    }

    sort_fs_entries(&mut node_ws.fs_entries);
    node_ws.fs_last_edit_paths = paths.to_vec();
    node_ws.fs_last_edit_seq = tick;
    node_ws.fs_last_edit_tool = Some(tool_name.to_string());
    node_ws.fs_last_edit_harness = Some(harness.to_string());
}
