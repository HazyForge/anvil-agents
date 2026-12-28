use serde::{Deserialize, Serialize};

/// Structured reply provenance linking a stored user message to the specific question prompt,
/// pending reply, or project query it is answering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyContextViz {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_preview: Option<String>,
}

/// Live dual-harness visualization state for a `HarnessKind::Master` paired bay (`master -> subordinate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedHarnessViz {
    pub master_harness: String,
    pub master_model: String,
    #[serde(default)]
    pub master_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_active_tool: Option<String>,
    #[serde(default)]
    pub master_access: String,
    #[serde(default)]
    pub master_input_tokens: u64,
    #[serde(default)]
    pub master_output_tokens: u64,
    pub subordinate_harness: String,
    pub subordinate_model: String,
    #[serde(default)]
    pub subordinate_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subordinate_active_tool: Option<String>,
    #[serde(default)]
    pub subordinate_input_tokens: u64,
    #[serde(default)]
    pub subordinate_output_tokens: u64,
    #[serde(default)]
    pub handoff_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handoff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_playbooks: Vec<String>,
}

/// Why a burst crate sealed and cut off incoming messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurstFlushReason {
    QuietWindow,
    MaxWindow,
    MaxMessages,
    ManualFlush,
    Shutdown,
}

impl BurstFlushReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuietWindow => "quiet_window",
            Self::MaxWindow => "max_window",
            Self::MaxMessages => "max_messages",
            Self::ManualFlush => "manual_flush",
            Self::Shutdown => "shutdown",
        }
    }
}

/// Discriminant used by [`iso_behaviors!`](crate::iso_behaviors) to bind Rust runtime
/// events to isometric library parts and scene mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VizEventKind {
    MessageStored,
    HistoryMessageSeeded,
    BurstWindowTick,
    BurstFlushed,
    CategorizationStarted,
    BurstCategorized,
    ClauseRouted,
    ResponderStarted,
    ResponderCompleted,
    ResponderFailed,
    ProjectToolCallStarted,
    ProjectToolCallCompleted,
    FactoryCapabilityStarted,
    FactoryCapabilityCompleted,
    AssistantReplied,
    OutboundQueued,
    OutboundComposeStarted,
    OutboundComposeCompleted,
    OutboundComposeFailed,
    OutboundDelivered,
    CategorizationFailed,
    ProjectUpserted,
    ProjectInventory,
    ProjectSummaryUpdated,
    WorkQueued,
    WorkActivated,
    WorkProgressUpdated,
    WorkSteered,
    WorkAmended,
    WorkCompleted,
    WorkCancelled,
    WorkFailed,
    KbUpdated,
    ProjectPropertiesUpdated,
    BuilderThreadUpdated,
    BuilderToolActivity,
    FeederDispatched,
    BuilderCheckpointReceived,
    LeaseUpdated,
    SpecialistAgentUpdated,
    ProjectSignalEmitted,
    AgentProfileChanged,
    ScheduledTaskChanged,
    SchedulerPingedAgent,
    PmInboxUpdated,
    ReadOnlyPmConsultUpdated,
    WorkspaceTreeSnapshot,
    WorkspaceFileEdited,
    WorkspaceWorktreesSnapshot,
    WorkspaceReplicated,
    LlmUsageRecorded,
    BuilderTokenUsage,
    BuilderReasoningUpdated,
    PlacementDecisionRecorded,
    GoalDirectorStatus,
    QuestionPromptUpdated,
    ComposableContextUpdated,
}

impl VizEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MessageStored => "message_stored",
            Self::HistoryMessageSeeded => "history_message_seeded",
            Self::BurstWindowTick => "burst_window_tick",
            Self::BurstFlushed => "burst_flushed",
            Self::CategorizationStarted => "categorization_started",
            Self::BurstCategorized => "burst_categorized",
            Self::ClauseRouted => "clause_routed",
            Self::ResponderStarted => "responder_started",
            Self::ResponderCompleted => "responder_completed",
            Self::ResponderFailed => "responder_failed",
            Self::ProjectToolCallStarted => "project_tool_call_started",
            Self::ProjectToolCallCompleted => "project_tool_call_completed",
            Self::FactoryCapabilityStarted => "factory_capability_started",
            Self::FactoryCapabilityCompleted => "factory_capability_completed",
            Self::AssistantReplied => "assistant_replied",
            Self::OutboundQueued => "outbound_queued",
            Self::OutboundComposeStarted => "outbound_compose_started",
            Self::OutboundComposeCompleted => "outbound_compose_completed",
            Self::OutboundComposeFailed => "outbound_compose_failed",
            Self::OutboundDelivered => "outbound_delivered",
            Self::CategorizationFailed => "categorization_failed",
            Self::ProjectInventory => "project_inventory",
            Self::ProjectUpserted => "project_upserted",
            Self::ProjectSummaryUpdated => "project_summary_updated",
            Self::WorkQueued => "work_queued",
            Self::WorkActivated => "work_activated",
            Self::WorkProgressUpdated => "work_progress_updated",
            Self::WorkSteered => "work_steered",
            Self::WorkAmended => "work_amended",
            Self::WorkCompleted => "work_completed",
            Self::WorkCancelled => "work_cancelled",
            Self::WorkFailed => "work_failed",
            Self::KbUpdated => "kb_updated",
            Self::ProjectPropertiesUpdated => "project_properties_updated",
            Self::BuilderThreadUpdated => "builder_thread_updated",
            Self::BuilderToolActivity => "builder_tool_activity",
            Self::FeederDispatched => "feeder_dispatched",
            Self::BuilderCheckpointReceived => "builder_checkpoint_received",
            Self::LeaseUpdated => "lease_updated",
            Self::SpecialistAgentUpdated => "specialist_agent_updated",
            Self::ProjectSignalEmitted => "project_signal_emitted",
            Self::AgentProfileChanged => "agent_profile_changed",
            Self::ScheduledTaskChanged => "scheduled_task_changed",
            Self::SchedulerPingedAgent => "scheduler_pinged_agent",
            Self::PmInboxUpdated => "pm_inbox_updated",
            Self::ReadOnlyPmConsultUpdated => "read_only_pm_consult_updated",
            Self::WorkspaceTreeSnapshot => "workspace_tree_snapshot",
            Self::WorkspaceFileEdited => "workspace_file_edited",
            Self::WorkspaceWorktreesSnapshot => "workspace_worktrees_snapshot",
            Self::WorkspaceReplicated => "workspace_replicated",
            Self::LlmUsageRecorded => "llm_usage_recorded",
            Self::BuilderTokenUsage => "builder_token_usage",
            Self::BuilderReasoningUpdated => "builder_reasoning_updated",
            Self::PlacementDecisionRecorded => "placement_decision_recorded",
            Self::GoalDirectorStatus => "goal_director_status",
            Self::QuestionPromptUpdated => "question_prompt_updated",
            Self::ComposableContextUpdated => "composable_context_updated",
        }
    }
}

/// Single file or folder entry in a project's live isometric filesystem tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsTreeEntryViz {
    /// Relative POSIX path from the workspace root (e.g. `"src"`, `"src/main.rs"`, `"Cargo.toml"`).
    pub path: String,
    pub is_dir: bool,
    /// `"clean"`, `"modified"`, `"added"`, `"deleted"`, or `"renamed"`.
    #[serde(default = "default_fs_status")]
    pub status: String,
    #[serde(default)]
    pub added_lines: u32,
    #[serde(default)]
    pub removed_lines: u32,
}

fn default_fs_status() -> String {
    "clean".to_string()
}

fn default_desired_worktree_limit() -> u8 {
    3
}

/// Single git worktree entry attached to a project's bound repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeViz {
    /// Canonical filesystem path of this worktree checkout.
    pub path: String,
    /// Short display name (directory basename).
    pub name: String,
    /// Checked-out branch name (e.g. `"master"`, `"feat/auth"`), or `None` when detached HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Short commit hash at HEAD (e.g. `"857c30e"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// `true` for the repository's primary/main worktree (cannot be removed via `git worktree remove`).
    #[serde(default)]
    pub is_main: bool,
    /// `true` when HEAD is detached.
    #[serde(default)]
    pub is_detached: bool,
    /// `true` when `git worktree lock` is active on this worktree.
    #[serde(default)]
    pub is_locked: bool,
    /// `true` when the worktree directory is missing / prunable.
    #[serde(default)]
    pub is_prunable: bool,
    /// Number of modified, staged, or untracked files reported by `git status --porcelain`.
    #[serde(default)]
    pub dirty_count: usize,
    /// `true` when this worktree is the currently active/checked-out workspace bound to the builder (`git ws`).
    #[serde(default)]
    pub is_active_workspace: bool,
    /// Commits ahead of the repository's target/main branch.
    #[serde(default)]
    pub ahead_count: usize,
    /// Commits behind the repository's target/main branch.
    #[serde(default)]
    pub behind_count: usize,
    /// Compact app sections / directories touched by commits or dirty files in this worktree.
    #[serde(default)]
    pub touched_areas: Vec<String>,
}

/// Compact unified diff snapshot captured when a harness modifies a file (enables Visual Diff even in recorded replay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffPreviewViz {
    pub path: String,
    #[serde(default = "default_fs_status")]
    pub status: String,
    #[serde(default)]
    pub added_lines: u32,
    #[serde(default)]
    pub removed_lines: u32,
    #[serde(default)]
    pub unified_diff: String,
}

/// Compact typed outbound message summary carried on shared bus visualization events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundItemViz {
    pub id: String,
    pub source_component: String,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    /// `"progress_report"`, `"blocker"`, `"question"`, or `"result"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(default)]
    pub requires_reply: bool,
}

/// One app-verified task item displayed inside a multi-item inline Chat receipt board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueReceiptItemViz {
    pub title: String,
    /// `"queued"`, `"in_progress"`, `"updated"`, `"waiting_to_start"`, or `"completed"`.
    pub status: String,
}

/// Validated, inert, read-only inline project queue receipt carried on `VizEvent::OutboundDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQueueReceiptViz {
    pub version: u8,
    pub receipt_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_key: Option<String>,
    pub project_id: String,
    pub project_name: String,
    /// `"queued"`, `"in_progress"`, `"updated"`, `"waiting_to_start"`, or `"completed"`.
    pub status: String,
    pub goal: String,
    pub understood: String,
    pub next_step: String,
    pub stack_revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<QueueReceiptItemViz>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_item_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executing_node: Option<String>,
    #[serde(default)]
    pub project_remaining_active: usize,
    #[serde(default)]
    pub project_remaining_queued: usize,
    #[serde(default)]
    pub cluster_remaining_active: usize,
    #[serde(default)]
    pub cluster_remaining_queued: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cluster_active_projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub technical_caveats: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_modified: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_paths: Vec<String>,
}

/// Current registry entry, including projects without activity in the event history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInventoryEntry {
    pub project_id: String,
    pub name: String,
    pub summary: String,
    pub default_agent: String,
    pub stack_revision: u64,
    pub active: Vec<crate::scene::WorkItemViz>,
    pub queued: Vec<crate::scene::WorkItemViz>,
    pub recent_terminal: Vec<crate::scene::WorkItemViz>,
}

/// Inline interactive Goal Director pre-flight notice card carried on `VizEvent::OutboundDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDispatchNoticeViz {
    pub dispatch_id: String,
    pub goal_id: String,
    pub goal_title: String,
    pub project_id: String,
    pub title: String,
    pub provider: String,
    pub required_harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    pub rationale: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_countdown_label: Option<String>,
}

/// One selectable option inside an inline interactive question card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOptionViz {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

/// One question inside an inline interactive question card (supports single-select, multi-select,
/// custom "Other" text input, and optional secret masking).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredQuestionViz {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOptionViz>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default = "default_allow_other_viz")]
    pub allow_other: bool,
    #[serde(default)]
    pub is_secret: bool,
}

fn default_allow_other_viz() -> bool {
    true
}

/// Submitted answer for one question inside a [`QuestionPromptViz`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswerViz {
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_text: Option<String>,
}

/// Inline interactive single-choice / multi-choice / multi-question card carried on `VizEvent::OutboundDelivered`
/// and updated live via `VizEvent::QuestionPromptUpdated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionPromptViz {
    pub prompt_id: String,
    /// `"anvil_agent"` or `"builder_harness"`.
    pub source: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    pub questions: Vec<StructuredQuestionViz>,
    /// `"pending"`, `"answered"`, `"answered_by_pm"`, `"dismissed"`, or `"expired"`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<QuestionAnswerViz>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

/// One media/file item rendered inside an interactive [`ArtifactGalleryViz`] in Studio Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryItemViz {
    pub artifact_id: String,
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub artifact_kind: String,
    pub mime_type: String,
    pub url: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_kind: String,
    #[serde(default)]
    pub retention: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewed_at: Option<String>,
    #[serde(default)]
    pub view_count: u64,
}

/// Interactive media gallery widget carried on `VizEvent::OutboundDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryViz {
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub artifacts: Vec<ArtifactGalleryItemViz>,
}

/// Strictly typed Chat widget union carried on `VizEvent::OutboundDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatWidgetViz {
    ProjectQueueReceipt(ProjectQueueReceiptViz),
    GoalDispatchNotice(GoalDispatchNoticeViz),
    QuestionPrompt(QuestionPromptViz),
    ArtifactGallery(ArtifactGalleryViz),
}

/// Non-blocking latency & fidelity telemetry carried on `VizEvent::OutboundDelivered`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDeliveryTelemetryViz {
    pub queue_wait_ms: u64,
    pub verify_ms: u64,
    pub model_ms: u64,
    pub end_to_end_ms: u64,
    #[serde(default)]
    pub fast_path_downgraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downgrade_reason: Option<String>,
    #[serde(default)]
    pub anchors_offered: usize,
    #[serde(default)]
    pub anchors_rejected: usize,
    #[serde(default)]
    pub widgets_emitted: usize,
    #[serde(default)]
    pub requires_reply_preserved: bool,
}

/// One envelope sitting inside a Project Manager's per-project serialized FIFO Inbox Queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmInboxItemViz {
    pub id: String,
    /// `"chat"`, `"scheduler"`, `"agent"`, `"checkpoint"`, `"stack"`, or `"property"`.
    pub source_kind: String,
    pub label: String,
    #[serde(default)]
    pub active: bool,
}

/// Typed visualization event emitted by the real `anvil-messages` & `anvil-projects` runtime
/// (or in-browser WASM simulator) into [`IsoSceneEngine`](crate::scene::IsoSceneEngine).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VizEvent {
    /// Emitted when `HistoryStore::append` commits a verbatim message and pushes it into `BurstHandle`.
    MessageStored {
        seq: u64,
        id: String,
        sender: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_surface: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_node: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        /// True when the message was persisted directly to HistoryStore (e.g. a direct
        /// question-prompt answer) and bypassed the timer-driven Burst Crate.
        #[serde(default, skip_serializing_if = "is_false")]
        bypasses_burst_crate: bool,
        /// True when a baseline-compacted historical message was already flushed prior to an
        /// archive cutoff so `IsoSceneEngine` restores chat history without re-opening the Burst Crate.
        #[serde(default, skip_serializing_if = "is_false")]
        already_flushed: bool,
        /// Optional structured reply provenance linking this user message to a prior question/query.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_context: Option<ReplyContextViz>,
    },
    /// Prior historical chat turn pre-seeded into `HistoryStore` before live ingress begins
    /// (populates `HISTORY STACK` and Chat Window without entering the open orange Burst Crate).
    HistoryMessageSeeded {
        seq: u64,
        id: String,
        sender: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        content: String,
    },
    /// Live burst-timer heartbeat while messages are buffered in the orange crate awaiting cutoff.
    BurstWindowTick {
        buffered_count: usize,
        max_messages: usize,
        quiet_remaining_ms: u64,
        quiet_window_ms: u64,
        max_remaining_ms: u64,
        max_window_ms: u64,
    },
    /// Emitted when `BurstHandle` seals a crate (cutoff!) and delivers a `MessageBurst` downstream.
    BurstFlushed {
        burst_id: String,
        burst_seq: u64,
        first_seq: u64,
        last_seq: u64,
        message_seqs: Vec<u64>,
        flush_reason: BurstFlushReason,
        coalesced_preview: String,
    },
    /// Real LLM categorization request dispatched for a flushed burst.
    CategorizationStarted {
        burst_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        message_count: usize,
        preview: String,
    },
    /// Real LLM returned validated structured clauses for a burst.
    BurstCategorized {
        burst_id: String,
        model: String,
        clause_count: usize,
        input_tokens: u64,
        output_tokens: u64,
    },
    /// Deterministic Router routed a single clause onto a project stack, `Q`, `?`, or Fluff bin.
    ClauseRouted {
        burst_id: String,
        clause_index: usize,
        lane: String,
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_id: Option<String>,
        #[serde(default)]
        priority: i32,
        intent: String,
        title: String,
        directive: String,
        reasoning: String,
        action_summary: String,
    },
    /// Outbound AI responder (`Q` General AI, `?` Lookback AI, or Project Q&A) began an actual LLM call.
    ResponderStarted {
        #[serde(default)]
        call_id: String,
        burst_id: String,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        uses_global_context: bool,
        #[serde(default)]
        input_preview: String,
        #[serde(default)]
        context_preview: String,
    },
    /// Outbound AI responder completed its actual LLM call with real model & token usage.
    ResponderCompleted {
        #[serde(default)]
        call_id: String,
        burst_id: String,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default)]
        output_preview: String,
    },
    /// Outbound AI responder's actual LLM call failed.
    ResponderFailed {
        #[serde(default)]
        call_id: String,
        burst_id: String,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
    },
    /// Real `harness::Hook::before_tool` fired when a Project AI Agent invoked a stack-organizing tool.
    ProjectToolCallStarted {
        call_id: String,
        tool_call_id: String,
        burst_id: String,
        project_id: String,
        tool_name: String,
        arguments_summary: String,
    },
    /// Real `harness::Hook::after_tool` fired when a Project AI Agent's stack tool completed.
    ProjectToolCallCompleted {
        call_id: String,
        tool_call_id: String,
        burst_id: String,
        project_id: String,
        tool_name: String,
        success: bool,
        result_summary: String,
    },
    /// Real hook, prompt contract, or tool invocation began on a mini Rust `Harness` factory.
    FactoryCapabilityStarted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        arguments_summary: String,
    },
    /// Real hook, prompt contract, or tool invocation completed on a mini Rust `Harness` factory.
    FactoryCapabilityCompleted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        success: bool,
        result_summary: String,
    },
    /// Outbound assistant message emitted to the Chat Window and stored in `HistoryStore`.
    AssistantReplied {
        burst_id: String,
        message_id: String,
        seq: u64,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        content: String,
    },
    /// Any component published a typed update onto the shared Outbound Chat Bus.
    OutboundQueued {
        item: OutboundItemViz,
        pending_count: usize,
        quiet_window_ms: u64,
        max_window_ms: u64,
    },
    /// Two or more compatible items started LLM composition at the Outbound Composer building.
    OutboundComposeStarted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        items: Vec<OutboundItemViz>,
    },
    /// Outbound Composer building completed its single LLM call with real model & token metrics.
    OutboundComposeCompleted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        item_count: usize,
        output_preview: String,
    },
    /// Outbound Composer LLM call failed; originals fall back to local Chat unchanged.
    OutboundComposeFailed {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        item_count: usize,
    },
    /// Shared Outbound Chat Bus delivered a validated fast-path, instant-cleanup, composed, or fallback update to local Chat.
    OutboundDelivered {
        batch_id: String,
        /// `"validated_fast_path"`, `"instant_cleanup"`, `"composed"`, `"passthrough"`, `"timeout_fallback"`, or `"fallback_originals"`.
        mode: String,
        items: Vec<OutboundItemViz>,
        composed: bool,
        fallback_used: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        message_id: String,
        seq: u64,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        burst_id: Option<String>,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        widgets: Vec<ChatWidgetViz>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        telemetry: Option<OutboundDeliveryTelemetryViz>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
    },
    /// Real LLM categorization failed (surfaced explicitly — never faked).
    CategorizationFailed {
        burst_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
    },
    /// Registry membership checkpoint at the live end of a historical replay.
    ProjectInventory {
        projects: Vec<ProjectInventoryEntry>,
    },
    /// Project registered or updated in `ProjectRegistry`.
    ProjectUpserted {
        project_id: String,
        name: String,
        summary: String,
        default_agent: String,
    },
    /// Rolling high-level project summary updated (visible globally in `GlobalProjectContext`).
    ProjectSummaryUpdated {
        project_id: String,
        summary: String,
    },
    /// Work item pushed onto a project's job stack (`wi-N`).
    WorkQueued {
        project_id: String,
        work_id: String,
        title: String,
        priority: i32,
        agent_name: String,
    },
    /// Top queued item claimed by a coding agent and promoted to `Active`.
    WorkActivated {
        project_id: String,
        work_id: String,
        title: String,
        agent_name: String,
    },
    /// Live progress breadcrumb written by a coding agent mid-run.
    WorkProgressUpdated {
        project_id: String,
        work_id: String,
        progress: String,
    },
    /// Coordinator attached a steering directive to an open work item.
    WorkSteered {
        project_id: String,
        work_id: String,
        directive: String,
    },
    /// Coordinator amended or reprioritized a queued work item before activation.
    WorkAmended {
        project_id: String,
        work_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
    },
    /// Coding agent completed an active work item.
    WorkCompleted {
        project_id: String,
        work_id: String,
        title: String,
        result_summary: String,
    },
    /// Coordinator cancelled an active or queued work item.
    WorkCancelled {
        project_id: String,
        work_id: String,
        title: String,
        reason: String,
    },
    /// Coding agent failed an active work item.
    WorkFailed {
        project_id: String,
        work_id: String,
        title: String,
        error: String,
    },
    /// Local `.md` knowledge base document created or updated by an agent or user.
    KbUpdated {
        project_id: String,
        slug: String,
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        content: String,
    },
    /// Project Property Steward / workspace properties changed (`git_repo`, worker, harness, pause).
    ProjectPropertiesUpdated {
        project_id: String,
        git_repo_state: String,
        worker_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
        verified_git: bool,
        preferred_harness: String,
        preferred_model: String,
        builder_paused: bool,
        #[serde(default = "default_desired_worktree_limit")]
        desired_worktree_limit: u8,
    },
    /// Managed or read-only external builder thread state updated on a project floor.
    BuilderThreadUpdated {
        project_id: String,
        thread_id: String,
        worker_id: String,
        harness: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_access: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_sandbox: Option<String>,
        ownership: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_turn_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backoff_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backoff_attempt: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backoff_max_attempts: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backoff_next_retry_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paired_state: Option<PairedHarnessViz>,
        #[serde(default)]
        rolling_summary: String,
    },
    /// Live zero-LLM-cost tool execution activity streamed from a running builder harness (`pi`, etc.).
    BuilderToolActivity {
        project_id: String,
        thread_id: String,
        tool_call_id: String,
        tool_name: String,
        phase: String,
        is_error: bool,
        summary: String,
    },
    /// Unified Project Floor Agent dispatched work (`prompt`, `follow_up`, or `steer`) to a builder.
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
    /// Builder harness emitted a checkpoint (`agent_settled`, scheduled tick) into the Project Floor Agent.
    BuilderCheckpointReceived {
        project_id: String,
        worker_id: String,
        harness: String,
        reason: String,
        delta_preview: String,
    },
    /// Project Manager brokered or transitioned a 3-party `StackLease` (`active`, `negotiating`, `waiting_for_user`, `settled`, `released`).
    LeaseUpdated {
        project_id: String,
        lease_id: String,
        stack_revision: u64,
        claimed_work_ids: Vec<String>,
        state: String,
        negotiation_round: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default)]
        harness: String,
        #[serde(default)]
        worker_id: String,
        #[serde(default)]
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        owned_paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<String>,
        #[serde(default)]
        access: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        #[serde(default)]
        context_policy: String,
    },
    /// Floor / Specialist Agent (`harness-core`) started, passed, reported findings, or errored (hub-and-spoke to PM).
    SpecialistAgentUpdated {
        project_id: String,
        profile_id: String,
        profile_name: String,
        trigger: String,
        #[serde(default)]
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
    /// Internal system signal packet delivered directly into a project's Internal Input Port (`SIG`)
    /// from an Event Listener (`on_stack_drained`), Project Timer, or Specialist Agent.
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
    /// Configured Specialist Agent / Listener / Timer profile added, updated, or removed on a project.
    AgentProfileChanged {
        project_id: String,
        profile_id: String,
        profile_name: String,
        enabled: bool,
        action: String,
        #[serde(default)]
        has_stack_drained_listener: bool,
        #[serde(default)]
        has_agent_settled_listener: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timer_interval_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        description: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        access: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        process_contexts: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allowed_tools: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        agent_kind: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        origin: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backing_project_id: Option<String>,
    },
    /// Global Scheduler durable task created, updated, fired, or deleted.
    ScheduledTaskChanged {
        task_id: String,
        project_id: String,
        title: String,
        prompt: String,
        /// `"one_shot"` or `"interval"`.
        schedule_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interval_secs: Option<u64>,
        next_run_at: String,
        /// `"ping_project"` or `"run_agent"`.
        target_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_model: Option<String>,
        enabled: bool,
        fire_count: u64,
        action: String,
    },
    /// Global Scheduler (or a project hook) pinged a reusable read-only Specialist Agent on the
    /// Shared Agent Hall with context & references to wake it up before it reports back to the PM.
    SchedulerPingedAgent {
        wake_id: String,
        /// `"scheduler"`, `"listener"`, or `"timer"`.
        source_kind: String,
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
    /// Per-project Project Manager Inbox Queue snapshot (enqueued, promoted to active, or drained).
    PmInboxUpdated {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active: Option<PmInboxItemViz>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queued: Vec<PmInboxItemViz>,
    },
    /// A Specialist Agent conferred directly with a simultaneous, non-blocking Read-Only Project
    /// Manager side-thread (`ask_project_manager`) WITHOUT touching or blocking `pm_inbox`.
    ReadOnlyPmConsultUpdated {
        consult_id: String,
        project_id: String,
        requester_profile_id: String,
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
    /// Full or refreshed filesystem tree snapshot for a project's bound git/folder workspace.
    WorkspaceTreeSnapshot {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        workspace_path: String,
        #[serde(default)]
        entries: Vec<FsTreeEntryViz>,
    },
    /// A builder harness modified, created, or deleted one or more files inside a project's workspace.
    WorkspaceFileEdited {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        harness: String,
        tool_name: String,
        #[serde(default)]
        paths: Vec<String>,
        #[serde(default)]
        statuses: Vec<String>,
        #[serde(default)]
        added_lines: u32,
        #[serde(default)]
        removed_lines: u32,
        #[serde(default)]
        diff_previews: Vec<FileDiffPreviewViz>,
    },
    /// Refreshed list of git worktrees discovered for a project's bound repository.
    WorkspaceWorktreesSnapshot {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        active_workspace_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        staged_worktree_path: Option<String>,
        #[serde(default)]
        worktrees: Vec<WorktreeViz>,
        #[serde(default = "default_desired_worktree_limit")]
        desired_worktree_limit: u8,
    },
    /// A project workspace was JIT-replicated across cluster peer nodes via git bundle transport.
    WorkspaceReplicated {
        project_id: String,
        source_worker_id: String,
        target_worker_id: String,
        target_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit_sha: Option<String>,
        #[serde(default)]
        dirty_snapshot: bool,
        #[serde(default)]
        bytes_transferred: u64,
        #[serde(default)]
        sync_generation: u64,
    },
    /// Durable control-plane LLM token usage audit record (Categorizer, PM, Q, ?, System Ops, Discovery, etc.).
    LlmUsageRecorded {
        call_id: String,
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default)]
        source_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cached_input_tokens: u64,
    },
    /// Incremental token usage delta reported by a coding builder harness (`codex`, `claude`, `pi`, `agy`).
    BuilderTokenUsage {
        project_id: String,
        thread_id: String,
        worker_id: String,
        harness: String,
        #[serde(default)]
        model: String,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cached_input_tokens: u64,
    },
    /// Live status update from the cross-project Goal Director station (active goals, pending vetoes, sweep state).
    GoalDirectorStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_goals: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_vetos: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dispatch_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dispatch_status: Option<String>,
        #[serde(default)]
        status: String,
        #[serde(default)]
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
    /// Builder reasoning / thinking summary update (`ANV-14` / `ANV-24`).
    BuilderReasoningUpdated {
        project_id: String,
        thread_id: String,
        worker_id: String,
        harness: String,
        summary: String,
        #[serde(default)]
        is_final: bool,
    },
    /// Machine placement rationale record (`ANV-22`).
    PlacementDecisionRecorded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chosen_node_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chosen_node_label: Option<String>,
        strategy: String,
        #[serde(default)]
        reasons: Vec<String>,
    },
    /// Live lifecycle update for an interactive structured question prompt card (pending -> answered/dismissed).
    QuestionPromptUpdated {
        destination: String,
        prompt: QuestionPromptViz,
    },
    /// Point-in-time ComposableContext mutation for accurate ANV-24 time-travel `active_instructions`.
    ComposableContextUpdated {
        context_id: String,
        name: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        scope: String,
        #[serde(default)]
        enabled: bool,
        #[serde(default)]
        action: String,
        #[serde(default)]
        directive_preview: String,
    },
}

impl VizEvent {
    pub const fn kind(&self) -> VizEventKind {
        match self {
            Self::MessageStored { .. } => VizEventKind::MessageStored,
            Self::HistoryMessageSeeded { .. } => VizEventKind::HistoryMessageSeeded,
            Self::BurstWindowTick { .. } => VizEventKind::BurstWindowTick,
            Self::BurstFlushed { .. } => VizEventKind::BurstFlushed,
            Self::CategorizationStarted { .. } => VizEventKind::CategorizationStarted,
            Self::BurstCategorized { .. } => VizEventKind::BurstCategorized,
            Self::ClauseRouted { .. } => VizEventKind::ClauseRouted,
            Self::ResponderStarted { .. } => VizEventKind::ResponderStarted,
            Self::ResponderCompleted { .. } => VizEventKind::ResponderCompleted,
            Self::ResponderFailed { .. } => VizEventKind::ResponderFailed,
            Self::ProjectToolCallStarted { .. } => VizEventKind::ProjectToolCallStarted,
            Self::ProjectToolCallCompleted { .. } => VizEventKind::ProjectToolCallCompleted,
            Self::FactoryCapabilityStarted { .. } => VizEventKind::FactoryCapabilityStarted,
            Self::FactoryCapabilityCompleted { .. } => VizEventKind::FactoryCapabilityCompleted,
            Self::AssistantReplied { .. } => VizEventKind::AssistantReplied,
            Self::OutboundQueued { .. } => VizEventKind::OutboundQueued,
            Self::OutboundComposeStarted { .. } => VizEventKind::OutboundComposeStarted,
            Self::OutboundComposeCompleted { .. } => VizEventKind::OutboundComposeCompleted,
            Self::OutboundComposeFailed { .. } => VizEventKind::OutboundComposeFailed,
            Self::OutboundDelivered { .. } => VizEventKind::OutboundDelivered,
            Self::CategorizationFailed { .. } => VizEventKind::CategorizationFailed,
            Self::ProjectInventory { .. } => VizEventKind::ProjectInventory,
            Self::ProjectUpserted { .. } => VizEventKind::ProjectUpserted,
            Self::ProjectSummaryUpdated { .. } => VizEventKind::ProjectSummaryUpdated,
            Self::WorkQueued { .. } => VizEventKind::WorkQueued,
            Self::WorkActivated { .. } => VizEventKind::WorkActivated,
            Self::WorkProgressUpdated { .. } => VizEventKind::WorkProgressUpdated,
            Self::WorkSteered { .. } => VizEventKind::WorkSteered,
            Self::WorkAmended { .. } => VizEventKind::WorkAmended,
            Self::WorkCompleted { .. } => VizEventKind::WorkCompleted,
            Self::WorkCancelled { .. } => VizEventKind::WorkCancelled,
            Self::WorkFailed { .. } => VizEventKind::WorkFailed,
            Self::KbUpdated { .. } => VizEventKind::KbUpdated,
            Self::ProjectPropertiesUpdated { .. } => VizEventKind::ProjectPropertiesUpdated,
            Self::BuilderThreadUpdated { .. } => VizEventKind::BuilderThreadUpdated,
            Self::BuilderToolActivity { .. } => VizEventKind::BuilderToolActivity,
            Self::FeederDispatched { .. } => VizEventKind::FeederDispatched,
            Self::BuilderCheckpointReceived { .. } => VizEventKind::BuilderCheckpointReceived,
            Self::LeaseUpdated { .. } => VizEventKind::LeaseUpdated,
            Self::SpecialistAgentUpdated { .. } => VizEventKind::SpecialistAgentUpdated,
            Self::ProjectSignalEmitted { .. } => VizEventKind::ProjectSignalEmitted,
            Self::AgentProfileChanged { .. } => VizEventKind::AgentProfileChanged,
            Self::ScheduledTaskChanged { .. } => VizEventKind::ScheduledTaskChanged,
            Self::SchedulerPingedAgent { .. } => VizEventKind::SchedulerPingedAgent,
            Self::PmInboxUpdated { .. } => VizEventKind::PmInboxUpdated,
            Self::ReadOnlyPmConsultUpdated { .. } => VizEventKind::ReadOnlyPmConsultUpdated,
            Self::WorkspaceTreeSnapshot { .. } => VizEventKind::WorkspaceTreeSnapshot,
            Self::WorkspaceFileEdited { .. } => VizEventKind::WorkspaceFileEdited,
            Self::WorkspaceWorktreesSnapshot { .. } => VizEventKind::WorkspaceWorktreesSnapshot,
            Self::WorkspaceReplicated { .. } => VizEventKind::WorkspaceReplicated,
            Self::LlmUsageRecorded { .. } => VizEventKind::LlmUsageRecorded,
            Self::BuilderTokenUsage { .. } => VizEventKind::BuilderTokenUsage,
            Self::BuilderReasoningUpdated { .. } => VizEventKind::BuilderReasoningUpdated,
            Self::PlacementDecisionRecorded { .. } => VizEventKind::PlacementDecisionRecorded,
            Self::GoalDirectorStatus { .. } => VizEventKind::GoalDirectorStatus,
            Self::QuestionPromptUpdated { .. } => VizEventKind::QuestionPromptUpdated,
            Self::ComposableContextUpdated { .. } => VizEventKind::ComposableContextUpdated,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}
