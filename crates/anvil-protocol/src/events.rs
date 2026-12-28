use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::AuthScope;
use crate::browser::BrowserHandoffSessionDto;
use crate::chat::{
    ChatActivityState, ChatDeliveryItemDto, ChatProcessingStage, ChatWidgetDto, QuestionPromptDto,
    ReplyContextDto,
};
use crate::cursor::{ClientSurface, EventCursor, SubscriptionTopic};
use crate::goals::{
    GlobalGoalDto, GoalDirectorConfigDto, GoalDispatchDto, ModelExpertiseKbDto,
    QuotaDrainCampaignDto,
};
use crate::node::{
    ClusterHealthState, NodeId, NodeRole, PeerInfo, ReconciliationSummaryDto,
};
use crate::ops::{OpsCodeLanguage, OpsStreamKind};
use crate::peer::{WorkspaceSyncConflictDto, WorkspaceSyncResolution};
use crate::workbench::{
    ExecutionCheckpointDto, ExecutionSpanDto, InboxStewardConfigDto, InterventionRecordDto,
    PlacementDecisionRecordDto,
};

/// Availability status of the host that owns a project's bound git workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WorkspaceHostStatus {
    Unbound,
    Online {
        host_id: NodeId,
    },
    HostOffline {
        host_id: NodeId,
        reason: String,
    },
}

impl WorkspaceHostStatus {
    pub fn is_offline(&self) -> bool {
        matches!(self, Self::HostOffline { .. })
    }
}

/// One envelope inside a Project Manager's per-project serialized FIFO Inbox Queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmInboxItemDto {
    pub id: String,
    /// `"chat"`, `"scheduler"`, `"agent"`, `"checkpoint"`, `"stack"`, or `"property"`.
    pub source_kind: String,
    pub label: String,
    pub active: bool,
}

/// Ordered, durable daemon event stamped with `(term, seq)` and originating `NodeId`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonEventEnvelope {
    pub cursor: EventCursor,
    pub origin_node: NodeId,
    pub timestamp: DateTime<Utc>,
    pub topic: SubscriptionTopic,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    pub event: DaemonEvent,
}

impl DaemonEventEnvelope {
    pub fn matches_filter(
        &self,
        topics: &[SubscriptionTopic],
        destination_filter: Option<&str>,
    ) -> bool {
        if !topics.is_empty() && !topics.contains(&self.topic) {
            return false;
        }
        if let Some(dest) = destination_filter
            && let Some(ev_dest) = self.destination.as_deref()
            && ev_dest != dest
        {
            return false;
        }
        true
    }
}

/// Canonical typed event variants streamed by `anvil-agentd` across local UDS, WebSocket, and peer replication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    // --- Chat Topic ---
    UserMessageAccepted {
        message_id: String,
        history_seq: u64,
        sender: String,
        destination: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_surface: Option<ClientSurface>,
        /// True when the message was persisted directly to HistoryStore (e.g. a scoped
        /// question-prompt answer routed straight to a PM or builder) without entering
        /// the timer-driven Burst Crate.
        #[serde(default, skip_serializing_if = "is_false")]
        bypasses_burst_crate: bool,
        /// Structured provenance linking this user message to the specific question,
        /// pending reply, or project query it is answering.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_context: Option<ReplyContextDto>,
    },
    BurstFlushed {
        burst_id: String,
        first_seq: u64,
        last_seq: u64,
        message_seqs: Vec<u64>,
        flush_reason: String,
        coalesced_preview: String,
    },
    OutboundDelivered {
        delivery_id: String,
        message_id: String,
        history_seq: u64,
        destination: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        lane: String,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        widgets: Vec<ChatWidgetDto>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        items: Vec<ChatDeliveryItemDto>,
        #[serde(default)]
        requires_reply: bool,
        #[serde(default)]
        composed: bool,
        #[serde(default)]
        fallback_used: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata_json: Option<serde_json::Value>,
    },
    ChatActivityChanged {
        destination: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        activity: ChatActivityState,
    },
    PendingReplyResolved {
        message_id: String,
        destination: String,
        resolved_by_seq: u64,
    },
    /// Durable update whenever a structured single/multi-choice question prompt is created,
    /// answered (by the user or by the Project Manager), dismissed, or expired.
    QuestionPromptUpdated {
        destination: String,
        prompt: QuestionPromptDto,
    },
    /// Durable failure notice emitted when accepted user message(s) fail downstream processing
    /// (e.g. model provider unavailable during categorization or response generation).
    MessageProcessingFailed {
        #[serde(default)]
        message_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        burst_id: Option<String>,
        destination: String,
        stage: ChatProcessingStage,
        error: String,
        #[serde(default)]
        actionable_hint: String,
        #[serde(default = "default_event_true")]
        retryable: bool,
        failed_at: DateTime<Utc>,
    },
    /// Durable notice emitted when an already-ingested message is re-queued for retry without duplication,
    /// clearing earlier `MessageProcessingFailed` attention entries for that `message_id`.
    MessageProcessingRetrying {
        message_id: String,
        destination: String,
    },

    // --- Projects Topic ---
    ProjectUpserted {
        project_id: String,
        name: String,
        summary: String,
        #[serde(default)]
        aliases: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_host: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
        host_status: WorkspaceHostStatus,
        preferred_harness: String,
        preferred_model: String,
        builder_paused: bool,
        stack_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        properties_json: Option<serde_json::Value>,
    },
    WorkItemChanged {
        project_id: String,
        work_item_id: String,
        title: String,
        status: String,
        priority: i32,
        summary: String,
        stack_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default)]
        agent_name: String,
        #[serde(default)]
        origin: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_json: Option<serde_json::Value>,
    },
    /// First-class replicated verification evidence attachment (Cross-Node #3).
    /// Stored and replayed independently of `result_summary` so completion summaries are never overwritten.
    WorkEvidenceRecorded {
        project_id: String,
        work_item_id: String,
        evidence_json: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_json: Option<serde_json::Value>,
    },
    /// First-class replicated review-state transition (`PendingReview`, `Approved`, `Reopened`, etc.) (Cross-Node #6).
    WorkReviewChanged {
        project_id: String,
        work_item_id: String,
        review_status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_json: Option<serde_json::Value>,
    },
    /// First-class replicated thread/machine assignment & modified-file tracking (Cross-Node #2 & #7).
    WorkAssignmentChanged {
        project_id: String,
        work_item_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assigned_machine: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assigned_thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files_modified: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_json: Option<serde_json::Value>,
    },
    LeaseChanged {
        project_id: String,
        lease_id: String,
        state: String,
        summary: String,
        #[serde(default)]
        harness: String,
        #[serde(default)]
        worker_id: String,
        #[serde(default)]
        thread_id: String,
        #[serde(default)]
        stack_revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        claimed_work_ids: Vec<String>,
        #[serde(default)]
        negotiation_round: u8,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease_json: Option<serde_json::Value>,
    },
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
    ProjectSignalEmitted {
        signal_id: String,
        project_id: String,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_json: Option<serde_json::Value>,
    },
    ComposableContextChanged {
        context_id: String,
        name: String,
        kind: String,
        scope: String,
        enabled: bool,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_json: Option<serde_json::Value>,
    },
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_json: Option<serde_json::Value>,
    },
    /// Global Scheduler (or a project hook) pinged a reusable read-only Specialist Agent on the
    /// Shared Agent Hall with context & references to wake it up before it reports back to the PM.
    SchedulerPingedAgent {
        wake_id: String,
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
        active: Option<PmInboxItemDto>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queued: Vec<PmInboxItemDto>,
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
    WorkspaceHostStatusChanged {
        project_id: String,
        host_id: NodeId,
        status: WorkspaceHostStatus,
    },
    /// Emitted whenever a project's git workspace (and optional dirty working-tree snapshot)
    /// is replicated Just-In-Time between cluster nodes over Anvil's peer mesh.
    WorkspaceReplicated {
        project_id: String,
        source_worker: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        source_label: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        source_path: String,
        target_worker: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        target_label: String,
        target_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sync_commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_tree_oid: Option<String>,
        #[serde(default)]
        sync_generation: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_synced_at: Option<DateTime<Utc>>,
        #[serde(default)]
        has_dirty_snapshot: bool,
        #[serde(default)]
        bytes_transferred: usize,
        #[serde(default)]
        incremental: bool,
        #[serde(default)]
        promoted_primary: bool,
    },
    /// Emitted when workspace replication halts to preserve divergent destination-only changes.
    WorkspaceSyncConflictDetected {
        conflict: WorkspaceSyncConflictDto,
    },
    /// Emitted when a workspace synchronization conflict is resolved or dismissed.
    WorkspaceSyncConflictResolved {
        conflict_id: String,
        project_id: String,
        resolution: WorkspaceSyncResolution,
    },
    KbDocWritten {
        project_id: String,
        slug: String,
        title: String,
        content: String,
    },

    // --- Builder Topic ---
    BuilderThreadChanged {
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
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_turn_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_backoff: Option<crate::peer::ProviderBackoffDto>,
        rolling_summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_json: Option<serde_json::Value>,
    },
    BuilderToolActivity {
        project_id: String,
        thread_id: String,
        tool_call_id: String,
        tool_name: String,
        phase: String,
        is_error: bool,
        summary: String,
    },
    BuilderPlanUpdated {
        project_id: String,
        thread_id: String,
        items: Vec<String>,
    },
    /// Durable incremental token usage delta emitted by a coding builder harness (`codex`, `claude`, `pi`, `agy`).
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
    /// Builder reasoning/thinking summary update (`ANV-14`).
    BuilderReasoningUpdated {
        project_id: String,
        thread_id: String,
        worker_id: String,
        harness: String,
        summary: String,
        #[serde(default)]
        is_final: bool,
    },
    /// Durable recorded execution span for an Iso building (`ANV-14`, `ANV-20`).
    ExecutionSpanRecorded {
        span: ExecutionSpanDto,
    },
    /// Replicated specialist report admission, PM inbox receipt, or processing acknowledgement.
    /// Each update carries the original packet so replay can reconstruct the handoff.
    SpecialistReportHandoffUpdated {
        delivery_id: String,
        project_id: String,
        packet_json: String,
        quota_dispatch_id: Option<String>,
        received: bool,
        delivered: bool,
    },
    /// Durable execution checkpoint snapshot / recovery update (`ANV-19`).
    ExecutionCheckpointUpdated {
        checkpoint: ExecutionCheckpointDto,
    },
    /// Durable live intervention delivery / worker acknowledgment record (`ANV-21`).
    InterventionUpdated {
        intervention: InterventionRecordDto,
    },
    /// Durable machine placement rationale record (`ANV-22`).
    PlacementDecisionRecorded {
        decision: PlacementDecisionRecordDto,
    },
    /// Durable token usage audit record for control-plane LLM calls (Categorizer, PM, RO-PM, Q, ?, System Ops, Specialists, Outbound Composer).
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

    // --- Cluster Topic ---
    LeadershipChanged {
        term: u64,
        role: NodeRole,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_id: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_addr: Option<String>,
    },
    PeerStatusChanged {
        peer: PeerInfo,
    },
    /// Emitted when cluster quorum authority, degraded partition suspension, or reconciliation state changes.
    ClusterQuorumChanged {
        cluster_health: ClusterHealthState,
        has_quorum: bool,
        writable: bool,
        reachable_voting_nodes: usize,
        total_voting_nodes: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_reconciliation: Option<ReconciliationSummaryDto>,
    },
    /// Durable audit record emitted when an Ops code script starts executing on a cluster node.
    OpsCodeStarted {
        exec_id: String,
        target_node_id: NodeId,
        target_node_label: String,
        language: OpsCodeLanguage,
        caller: String,
        code_preview: String,
        /// Full (bounded) script/command text so Studio, Desktop, and Mobile operators can inspect
        /// or copy long commands in full rather than only the 140-char single-line preview.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Real-time ephemeral stdout/stderr chunk streamed live from local or peer execution.
    OpsCodeChunk {
        exec_id: String,
        target_node_id: NodeId,
        target_node_label: String,
        stream: OpsStreamKind,
        seq: u64,
        data: String,
    },
    /// Durable audit record emitted when an Ops code script completes, times out, or is cancelled.
    OpsCodeFinished {
        exec_id: String,
        target_node_id: NodeId,
        target_node_label: String,
        language: OpsCodeLanguage,
        ok: bool,
        exit_code: i32,
        #[serde(default)]
        timed_out: bool,
        #[serde(default)]
        cancelled: bool,
        #[serde(default)]
        truncated: bool,
        duration_ms: u64,
        output_excerpt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Durable update whenever a Live Browser Handoff session is opened, updated, completed, or closed.
    BrowserHandoffUpdated {
        session: BrowserHandoffSessionDto,
    },

    // --- Viz Topic (Studio / Debugger only) ---
    VizTelemetry {
        kind: String,
        payload: Value,
    },
    /// Broadcast when the Leader cleanly resets runtime state (messages, projects, KB, builders)
    /// while preserving node identity, paired devices, notification hooks, and cluster topology.
    RuntimeReset,
    /// Broadcast when the Leader switches active runtime profiles or restores an immutable snapshot,
    /// signalling attached Studio/CLI/Mobile clients to reload their cursor & full runtime state.
    RuntimeStateLoaded {
        active_profile_id: String,
        active_profile_name: String,
        state_epoch: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restored_snapshot_id: Option<String>,
        reason: String,
    },
    /// Broadcast when profiles or snapshots are created, captured, renamed, or deleted without
    /// replacing the active live runtime state.
    ProfilesCatalogChanged,
    /// Broadcast when the Leader updates MessageIngress burst window / checkpoint settings.
    BurstConfigUpdated {
        quiet_window_ms: u64,
        max_window_ms: u64,
        max_messages: usize,
        checkpoint_interval_secs: u64,
    },
    /// Broadcast when per-building LLM model overrides are updated (persisted in `cluster_meta`).
    BuildingModelsUpdated {
        models: BTreeMap<String, String>,
    },
    /// Broadcast when Quota Strategist's durable Model Expertise KB, empirical proofs ledger, or
    /// fleet model audit log is updated (replicated across all cluster peers).
    ModelExpertiseKbUpdated {
        kb: ModelExpertiseKbDto,
    },

    // --- Global Goals & Goal Director ---
    GlobalGoalUpdated {
        goal: GlobalGoalDto,
    },
    GlobalGoalDeleted {
        goal_id: String,
    },
    GoalDirectorConfigUpdated {
        config: GoalDirectorConfigDto,
    },
    GoalDispatchUpdated {
        dispatch: GoalDispatchDto,
    },
    QuotaDrainUpdated {
        drain: QuotaDrainCampaignDto,
    },
    QuotaDrainDeleted {
        drain_id: String,
    },
    GoalDirectorRunStatus {
        run_id: String,
        status: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
    /// Operator dismissed or snoozed an Execution Inbox attention item (`ANV-16`).
    InboxEntryDismissed {
        entry_id: String,
    },
    /// Inbox Steward updated curated inbox state (superseded duplicates, bundles, auto-resolutions, snoozes, or restores).
    InboxCurationUpdated {
        active_curations: usize,
        last_run_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Operator updated Inbox Steward configuration.
    InboxStewardConfigUpdated {
        config: InboxStewardConfigDto,
    },
    /// Durable idempotency cache record replicated from Leader to Followers (`H6`).
    /// Peer-internal only — never broadcast or replayed to client subscribers.
    IdempotencyRecorded {
        key: String,
        response_json: String,
    },
    /// Durable paired-device revocation replicated from Leader to Followers (`M1`).
    DeviceRevoked {
        device_id: String,
    },
    /// Durable paired-device scope update replicated from Leader to Followers (`M2`).
    DeviceScopesUpdated {
        device_id: String,
        scopes: Vec<AuthScope>,
    },
    /// Durable daemon-wide global Pause All / Resume All state transition (`wi-56`).
    GlobalPauseChanged {
        state: crate::wire::GlobalPauseStateDto,
    },
}

impl DaemonEvent {
    pub fn topic(&self) -> SubscriptionTopic {
        match self {
            Self::UserMessageAccepted { .. }
            | Self::BurstFlushed { .. }
            | Self::OutboundDelivered { .. }
            | Self::ChatActivityChanged { .. }
            | Self::PendingReplyResolved { .. }
            | Self::QuestionPromptUpdated { .. }
            | Self::MessageProcessingFailed { .. }
            | Self::MessageProcessingRetrying { .. }
            | Self::RuntimeReset
            | Self::RuntimeStateLoaded { .. } => SubscriptionTopic::Chat,

            Self::ProjectUpserted { .. }
            | Self::WorkItemChanged { .. }
            | Self::WorkEvidenceRecorded { .. }
            | Self::WorkReviewChanged { .. }
            | Self::WorkAssignmentChanged { .. }
            | Self::LeaseChanged { .. }
            | Self::SpecialistAgentUpdated { .. }
            | Self::ProjectSignalEmitted { .. }
            | Self::AgentProfileChanged { .. }
            | Self::ComposableContextChanged { .. }
            | Self::ScheduledTaskChanged { .. }
            | Self::SchedulerPingedAgent { .. }
            | Self::PmInboxUpdated { .. }
            | Self::ReadOnlyPmConsultUpdated { .. }
            | Self::WorkspaceHostStatusChanged { .. }
            | Self::WorkspaceReplicated { .. }
            | Self::WorkspaceSyncConflictDetected { .. }
            | Self::WorkspaceSyncConflictResolved { .. }
            | Self::KbDocWritten { .. }
            | Self::GlobalGoalUpdated { .. }
            | Self::GlobalGoalDeleted { .. }
            | Self::GoalDirectorConfigUpdated { .. }
            | Self::ModelExpertiseKbUpdated { .. }
            | Self::GoalDispatchUpdated { .. }
            | Self::QuotaDrainUpdated { .. }
            | Self::QuotaDrainDeleted { .. }
            | Self::GoalDirectorRunStatus { .. }
            | Self::SpecialistReportHandoffUpdated { .. }
            | Self::ExecutionCheckpointUpdated { .. }
            | Self::InterventionUpdated { .. }
            | Self::InboxEntryDismissed { .. }
            | Self::InboxCurationUpdated { .. }
            | Self::InboxStewardConfigUpdated { .. } => SubscriptionTopic::Projects,

            Self::BuilderThreadChanged { .. }
            | Self::BuilderToolActivity { .. }
            | Self::BuilderPlanUpdated { .. }
            | Self::BuilderTokenUsage { .. }
            | Self::BuilderReasoningUpdated { .. } => SubscriptionTopic::Builder,

            Self::LlmUsageRecorded { project_id, .. } => {
                if project_id.is_some() {
                    SubscriptionTopic::Projects
                } else {
                    SubscriptionTopic::Chat
                }
            }

            Self::LeadershipChanged { .. }
            | Self::PeerStatusChanged { .. }
            | Self::ClusterQuorumChanged { .. }
            | Self::OpsCodeStarted { .. }
            | Self::OpsCodeChunk { .. }
            | Self::OpsCodeFinished { .. }
            | Self::BrowserHandoffUpdated { .. }
            | Self::PlacementDecisionRecorded { .. }
            | Self::IdempotencyRecorded { .. }
            | Self::DeviceRevoked { .. }
            | Self::DeviceScopesUpdated { .. }
            | Self::GlobalPauseChanged { .. } => SubscriptionTopic::Cluster,

            Self::VizTelemetry { .. }
            | Self::ExecutionSpanRecorded { .. }
            | Self::ProfilesCatalogChanged
            | Self::BurstConfigUpdated { .. }
            | Self::BuildingModelsUpdated { .. } => SubscriptionTopic::Viz,
        }
    }

    pub fn destination(&self) -> Option<&str> {
        match self {
            Self::UserMessageAccepted { destination, .. }
            | Self::OutboundDelivered { destination, .. }
            | Self::ChatActivityChanged { destination, .. }
            | Self::PendingReplyResolved { destination, .. }
            | Self::QuestionPromptUpdated { destination, .. }
            | Self::MessageProcessingFailed { destination, .. }
            | Self::MessageProcessingRetrying { destination, .. } => Some(destination.as_str()),
            _ => None,
        }
    }

    /// Returns `true` for durable user/domain state mutations (chat messages, projects, work items,
    /// leases, KB docs, workspaces, schedules, goals, profiles) and `false` for ephemeral cluster
    /// lifecycle / telemetry / progress status events whose loss during a leader failover never
    /// represents a split-brain user data conflict (`AA-007` / `ANV-07`).
    pub fn is_durable_state_mutation(&self) -> bool {
        match self {
            Self::UserMessageAccepted { .. }
            | Self::OutboundDelivered { .. }
            | Self::PendingReplyResolved { .. }
            | Self::QuestionPromptUpdated { .. }
            | Self::RuntimeReset
            | Self::RuntimeStateLoaded { .. }
            | Self::ProjectUpserted { .. }
            | Self::WorkItemChanged { .. }
            | Self::WorkEvidenceRecorded { .. }
            | Self::WorkReviewChanged { .. }
            | Self::WorkAssignmentChanged { .. }
            | Self::LeaseChanged { .. }
            | Self::AgentProfileChanged { .. }
            | Self::ComposableContextChanged { .. }
            | Self::ScheduledTaskChanged { .. }
            | Self::WorkspaceReplicated { .. }
            | Self::WorkspaceSyncConflictDetected { .. }
            | Self::WorkspaceSyncConflictResolved { .. }
            | Self::KbDocWritten { .. }
            | Self::GlobalGoalUpdated { .. }
            | Self::GlobalGoalDeleted { .. }
            | Self::GoalDirectorConfigUpdated { .. }
            | Self::ModelExpertiseKbUpdated { .. }
            | Self::GoalDispatchUpdated { .. }
            | Self::QuotaDrainUpdated { .. }
            | Self::QuotaDrainDeleted { .. }
            | Self::SpecialistReportHandoffUpdated { .. }
            | Self::ExecutionCheckpointUpdated { .. }
            | Self::InterventionUpdated { .. }
            | Self::InboxEntryDismissed { .. }
            | Self::InboxCurationUpdated { .. }
            | Self::InboxStewardConfigUpdated { .. }
            | Self::ProfilesCatalogChanged
            | Self::BurstConfigUpdated { .. }
            | Self::BuildingModelsUpdated { .. }
            | Self::IdempotencyRecorded { .. }
            | Self::DeviceRevoked { .. }
            | Self::DeviceScopesUpdated { .. }
            | Self::GlobalPauseChanged { .. } => true,

            Self::BurstFlushed { .. }
            | Self::ChatActivityChanged { .. }
            | Self::MessageProcessingFailed { .. }
            | Self::MessageProcessingRetrying { .. }
            | Self::SpecialistAgentUpdated { .. }
            | Self::ProjectSignalEmitted { .. }
            | Self::SchedulerPingedAgent { .. }
            | Self::PmInboxUpdated { .. }
            | Self::ReadOnlyPmConsultUpdated { .. }
            | Self::WorkspaceHostStatusChanged { .. }
            | Self::GoalDirectorRunStatus { .. }
            | Self::BuilderThreadChanged { .. }
            | Self::BuilderToolActivity { .. }
            | Self::BuilderPlanUpdated { .. }
            | Self::BuilderTokenUsage { .. }
            | Self::BuilderReasoningUpdated { .. }
            | Self::LlmUsageRecorded { .. }
            | Self::LeadershipChanged { .. }
            | Self::PeerStatusChanged { .. }
            | Self::ClusterQuorumChanged { .. }
            | Self::OpsCodeStarted { .. }
            | Self::OpsCodeChunk { .. }
            | Self::OpsCodeFinished { .. }
            | Self::BrowserHandoffUpdated { .. }
            | Self::PlacementDecisionRecorded { .. }
            | Self::VizTelemetry { .. }
            | Self::ExecutionSpanRecorded { .. } => false,
        }
    }

    /// True for internal cluster-replication events that MUST NEVER be broadcast or replayed to
    /// client WS/UDS/HTTP event subscribers (replicated exclusively over authenticated `/v1/peer/*`).
    pub fn is_peer_internal(&self) -> bool {
        matches!(self, Self::IdempotencyRecorded { .. })
    }

    /// True if this event belongs in the Leader-assigned durable replicated log (vs. ephemeral or
    /// node-local cluster topology notifications that must never collide with Leader `seq` slots).
    pub fn is_durable(&self) -> bool {
        !matches!(
            self,
            Self::ChatActivityChanged { .. }
                | Self::VizTelemetry { .. }
                | Self::RuntimeReset
                | Self::RuntimeStateLoaded { .. }
                | Self::ProfilesCatalogChanged
                | Self::BurstConfigUpdated { .. }
                | Self::LeadershipChanged { .. }
                | Self::PeerStatusChanged { .. }
                | Self::ClusterQuorumChanged { .. }
                | Self::OpsCodeChunk { .. }
                | Self::WorkspaceHostStatusChanged { .. }
                | Self::BuilderReasoningUpdated { is_final: false, .. }
        )
    }
}

fn default_event_true() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}
