use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::{
    ActiveSessionDto, ApnsConfigInputDto, ApnsEnvironment, ApnsStatusDto, AuthScope,
    ClaimedDeviceTokenDto, DevicePushRegistrationDto, NotificationHookDto, NotificationHookTarget,
    PairedDeviceDto, PairingCodeDto, PushPlatform, PushPreferencesDto, PushTestResultDto,
};
use crate::browser::{
    BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto,
    StartHarnessLoginRequest,
};
use crate::chat::{
    ChatArchiveSearchHitDto, ChatAsideAnchorDto, ChatStackSummaryDto, ChatTimelinePage,
    PendingReplyItem, QuestionAnswerDto, QuestionPromptDto, ReplyContextDto,
};
use crate::cursor::{ClientIdentity, ClientSurface, EventCursor, SubscriptionTopic};
use crate::entities::{
    AgentDirectoryDto, AgentPrivilege, CreateCustomEntityRequestDto, InterAgentRouteRequestDto,
    UpsertEntityAttachedToolRequestDto,
    PromptOverrideDto,
};
use crate::events::{DaemonEventEnvelope, WorkspaceHostStatus};
use crate::goals::{
    DailyUsageAnalyticsDto, GlobalGoalDto, GoalDirectorConfigDto, GoalDirectorOverviewDto,
    GoalDispatchDto, ModelExpertiseKbDto, QuotaDrainCampaignDto, QuotaResetNoticeIngestRequestDto,
};
use crate::node::{
    ClusterHealthState, ClusterStatus, DiscoveredMeshPeer, NodeId, NodeIdentity, NodePlatform,
    NodeRole, ReconciliationStrategy, ReconciliationSummaryDto,
};
use crate::ops::{
    OpsCodeBatchResult, OpsCodeExecRequest, OpsPolicySummary,
};
use crate::peer::{
    ClusterResourcesSnapshot, PeerFsDiffResponse, PeerFsTreeResponse, SubscriptionQuotasSnapshot,
    WorkspaceSyncConflictDto, WorkspaceSyncResolution,
};
use crate::profiles::{ProfileCatalogDto, ProfileSeedMode, RuntimeProfileDto, RuntimeSnapshotDto};
use crate::update::{
    ClusterUpdatePolicy, ClusterUpdatePolicyPatch, ClusterUpdateRollbackRequest,
    ClusterUpdateRollbackResponse, ClusterUpdateRolloutRequest, ClusterUpdateRolloutResponse,
    ClusterUpdateStatusDto, NodeBuildInfo,
};
use crate::voice::{
    VoiceBriefingAgendaDto, VoiceCallChannel, VoiceCallRecordDto, VoiceConfigDto,
    VoiceConfigUpdateDto, VoiceProviderKind, VoiceSessionBootstrapDto, VoiceToolExecResponseDto,
};
use crate::workbench::{
    BuildingDebugSnapshotDto, CheckpointRecoveryAssessmentDto, CheckpointResumeResultDto,
    ClusterCapacityReportDto, ContextCompositionReportDto, ExecutionCheckpointDto,
    ExecutionInboxDto, HistoricalBranchResultDto, InboxStewardConfigDto, InterventionActionDto,
    InterventionRecordDto, MessageTraceDto, MessageTraceSummaryDto, RuntimePoliciesDto,
    SkillContentDto, SystemPromptCatalogDto, WorkItemDetailDto, WorkVerificationEvidenceDto,
};

/// Structured wire error returned on failed `ClientRequestFrame` execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireErrorCode {
    Unauthorized,
    InvalidRequest,
    NotFound,
    NotLeader,
    HostOffline,
    Conflict,
    RateLimited,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    pub code: WireErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
}

impl WireError {
    pub fn new(code: WireErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            leader_addr: None,
        }
    }

    pub fn not_leader(leader_addr: Option<String>, message: impl Into<String>) -> Self {
        Self {
            code: WireErrorCode::NotLeader,
            message: message.into(),
            leader_addr,
        }
    }
}

/// Durable daemon-level global Pause All / Resume All state (`wi-56`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalPauseStateDto {
    /// True when Pause All is currently active across the daemon/cluster.
    #[serde(default)]
    pub global_paused: bool,
    /// UTC timestamp when Pause All was activated (`None` when running/unpaused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<DateTime<Utc>>,
    /// Optional operator-supplied reason for pausing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Actor or surface that activated global pause (e.g. `"operator"`, `"cli"`, device label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<String>,
    /// Snapshot of each project's `builder_paused` state captured when Pause All was first
    /// activated (`project_id -> was_builder_paused`). Preserved idempotently on repeated Pause
    /// All calls and restored cleanly on Resume All.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prior_project_paused: BTreeMap<String, bool>,
    /// True while `ResumeAll` is in progress restoring per-project `builder_paused` flags (`wi-67` / H2).
    /// While `resuming == true`, `global_paused` remains `true` and `prior_project_paused` is
    /// retained durably so crashes or per-project write errors can be retried idempotently.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resuming: bool,
    /// Project IDs whose `builder_paused` restoration has already been durably applied during
    /// an in-progress `ResumeAll` transition (`wi-67` / H2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_restored_projects: Vec<String>,
}

/// Summary returned by `PauseAll` and `ResumeAll` RPC/HTTP actions (`wi-56`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalPauseActionResultDto {
    pub state: GlobalPauseStateDto,
    /// True when the daemon actually transitioned global pause state; false on an idempotent call.
    pub changed: bool,
    #[serde(default)]
    pub projects_affected: usize,
    #[serde(default)]
    pub active_builders_aborted: usize,
    /// Total builder cancellation attempts issued during Pause All (`wi-68` / H6).
    #[serde(default)]
    pub active_builders_abort_attempted: usize,
    /// Builder cancellations positively confirmed terminated (`wi-68` / H6).
    #[serde(default)]
    pub active_builders_abort_confirmed: usize,
    #[serde(default)]
    pub agent_hall_tasks_aborted: usize,
    #[serde(default)]
    pub leases_released: usize,
    /// Leases retained in `LeaseState::Fenced` because worker termination could not be confirmed (`wi-68` / H6).
    #[serde(default)]
    pub leases_fenced: usize,
    #[serde(default)]
    pub work_items_requeued: usize,
    /// Explicit per-worker termination or lease-transition errors encountered during Pause All (`wi-68` / H6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub termination_errors: Vec<String>,
    #[serde(default)]
    pub projects_resumed: usize,
    #[serde(default)]
    pub projects_kept_paused: usize,
    #[serde(default)]
    pub projects_woken: usize,
}

/// Daemon health & LLM/mesh summary returned by `GetHealth` and `GET /v1/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonHealthDto {
    pub ok: bool,
    pub service: String,
    pub protocol_version: u32,
    pub node: NodeIdentity,
    pub role: NodeRole,
    pub head_cursor: EventCursor,
    pub llm_configured: bool,
    pub llm_provider: String,
    pub llm_model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub llm_fallback_tiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_error: Option<String>,
    pub mesh_provider: String,
    pub mesh_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_ip: Option<String>,
    #[serde(default)]
    pub platform: NodePlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_name: Option<String>,
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default = "default_true")]
    pub writable: bool,
    #[serde(default)]
    pub cluster_health: ClusterHealthState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_scopes: Vec<AuthScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<NodeBuildInfo>,
    /// True when global Pause All is currently active (`wi-56`).
    #[serde(default)]
    pub global_paused: bool,
    /// Full global pause metadata when available (`wi-56`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pause: Option<GlobalPauseStateDto>,
}

/// Summary of one per-node workspace replica of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReplicaDto {
    pub worker_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    #[serde(default)]
    pub has_dirty_snapshot: bool,
    #[serde(default)]
    pub sync_generation: u64,
    pub last_synced_at: DateTime<Utc>,
}

/// Per-replica safety evaluation produced when assessing recovery from an offline primary host (AA-008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicaRecoveryCandidateDto {
    pub worker_id: String,
    pub worker_label: String,
    pub path: String,
    pub eligible: bool,
    pub online: bool,
    pub sync_generation: u64,
    pub primary_sync_generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_toolchains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_toolchains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub integrity_issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
}

/// Cluster-wide safe execution recovery assessment for a project whose primary workspace host is offline (AA-008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicaRecoveryAssessmentDto {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_worker_id: Option<String>,
    pub primary_offline: bool,
    pub recoverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_worker_label: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ReplicaRecoveryCandidateDto>,
}

/// Compact project overview with live host availability status and replicated copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectOverviewDto {
    pub project_id: String,
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_host: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    pub host_status: WorkspaceHostStatus,
    pub preferred_harness: String,
    pub preferred_model: String,
    pub builder_paused: bool,
    /// When `true` (default), project stays locked to its primary bound machine unless unlocked
    /// for dual-machine work/testing, explicitly targeted by the user, or moved for disk pressure.
    #[serde(default = "default_true")]
    pub machine_locked: bool,
    /// Optional 1-based operator focus importance rank (`1` = highest priority project to focus on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_rank: Option<u32>,
    pub stack_revision: u64,
    pub active_work_title: Option<String>,
    pub queued_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replicas: Vec<WorkspaceReplicaDto>,
    /// Populated when `host_status` is offline to indicate whether a safe replica is eligible for
    /// promotion and explain any blockers preventing automatic recovery (AA-008).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_assessment: Option<ReplicaRecoveryAssessmentDto>,
}

/// Request wrapper sent by clients over UDS (JSONL), WebSocket, or `POST /v1/rpc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientRequestFrame {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(flatten)]
    pub request: ClientRequest,
}

/// Client-to-daemon typed commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Hello {
        protocol_version: u32,
        client: ClientIdentity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    Ping,
    GetHealth,
    GetClusterStatus,
    GetClusterDoctor,
    /// Inspect any pending partition-divergence reconciliation state on this node.
    GetReconciliationStatus,
    /// Explicitly reconcile diverged cluster state after connectivity returns.
    ReconcileCluster {
        strategy: ReconciliationStrategy,
    },
    DiscoverMeshPeers,
    ConnectPeer {
        addr: String,
    },
    RemovePeer {
        addr_or_node: String,
    },
    ProbePeer {
        target: String,
    },
    SetNodeCapabilities {
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },
    /// Execute a short scripting-language diagnostic snippet on the Leader, a specific peer
    /// (e.g. `"archlinux"`), or `"all"` online nodes, streaming live `OpsCodeChunk` events.
    RunOpsCode {
        request: OpsCodeExecRequest,
    },
    /// Cancel an active local or remote-peer Ops code execution by `exec_id`.
    CancelOpsCode {
        exec_id: String,
    },
    /// Inspect live read-only remaining quota percentages across all configured AI subscriptions.
    InspectSubscriptionQuotas {
        #[serde(default)]
        refresh: bool,
    },
    /// Inspect live read-only CPU, load average, RAM, disk, and active builder counts across nodes.
    InspectNodeResources {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_node: Option<String>,
    },
    /// Inspect Global Goals, active/recent Goal Director dispatches, policy config, and daily usage analytics.
    GetGoalDirectorOverview {
        #[serde(default = "default_usage_days")]
        days: u32,
    },
    /// Create or update one cross-project Global Goal.
    UpsertGlobalGoal {
        goal: GlobalGoalDto,
    },
    /// Delete a Global Goal by ID.
    DeleteGlobalGoal {
        goal_id: String,
    },
    /// Update Goal Director autopilot & veto window configuration.
    UpdateGoalDirectorConfig {
        config: GoalDirectorConfigDto,
    },
    /// Trigger an immediate Goal Director evaluation sweep (optionally bypassing idle/interval gates when `force = true`).
    TriggerGoalDirectorSweep {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default)]
        force: bool,
    },
    /// Stop/veto a staged pre-flight or awaiting-approval Goal Director dispatch.
    VetoGoalDispatch {
        dispatch_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Immediately execute a pending pre-flight or awaiting-approval Goal Director dispatch without waiting for the countdown.
    ExecuteGoalDispatchNow {
        dispatch_id: String,
    },
    /// Query daily provider burn & per-model token usage analytics.
    GetDailyUsageAnalytics {
        #[serde(default = "default_usage_days")]
        days: u32,
    },
    /// Read Quota Strategist's durable Model Expertise Knowledge Base.
    GetModelExpertiseKb,
    /// Replace/update Quota Strategist's durable Model Expertise Knowledge Base.
    UpdateModelExpertiseKb {
        kb: ModelExpertiseKbDto,
    },
    /// List active and recent incoming-reset Quota Drain Campaigns.
    ListQuotaDrains,
    /// Create or update an incoming-reset Quota Drain Campaign (starts draining immediately).
    UpsertQuotaDrain {
        drain: QuotaDrainCampaignDto,
    },
    /// Ingest a structured or raw-text incoming quota reset notice (ready for external watchers/webhooks).
    IngestQuotaResetNotice {
        request: QuotaResetNoticeIngestRequestDto,
    },
    /// Stop/cancel an active Quota Drain Campaign.
    CancelQuotaDrain {
        drain_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Delete a Quota Drain Campaign record by ID.
    DeleteQuotaDrain {
        drain_id: String,
    },
    /// Inspect this node's active Ops code execution policy, mode, and detected script interpreters.
    GetOpsPolicy,
    /// List active & recent Live Browser Handoff sessions across the cluster.
    ListBrowserHandoffs,
    /// Capture a live screenshot + metadata frame for an active Live Browser Handoff session.
    CaptureBrowserHandoffFrame {
        session_id: String,
    },
    /// Dispatch a live mouse/keyboard/navigation input to a Live Browser Handoff session and return an updated frame.
    DispatchBrowserHandoffInput {
        session_id: String,
        input: BrowserHandoffInput,
    },
    /// Relay a localhost OAuth callback URL (`http://localhost:<port>/...`) to the target node of a handoff session.
    RelayBrowserOAuthCallback {
        session_id: String,
        callback_url: String,
    },
    /// Mark a Live Browser Handoff session completed so waiting agents/users know sign-in/takeover is done.
    CompleteBrowserHandoff {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Close and dismiss a Live Browser Handoff session.
    CloseBrowserHandoff {
        session_id: String,
    },
    /// Start an interactive in-app harness login flow on a local or remote peer node.
    StartHarnessLogin {
        request: StartHarnessLoginRequest,
    },
    /// Verify credentials for a harness login handoff session and clear any `AuthError` latch.
    VerifyBrowserHandoffAuth {
        session_id: String,
    },

    // --- Conversational Message Passing ---
    SendMessage {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_surface: Option<ClientSurface>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_worker: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_context: Option<ReplyContextDto>,
    },
    /// Retry downstream processing of an already-ingested message without creating a duplicate message.
    RetryMessageProcessing {
        message_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
    },
    FlushBurst,
    UpdateBurstConfig {
        quiet_window_ms: u64,
        max_window_ms: u64,
        max_messages: usize,
        #[serde(default)]
        checkpoint_interval_secs: Option<u64>,
    },
    ResetRuntime,
    // --- Runtime Profiles & Immutable Snapshots ---
    ListProfiles,
    CreateProfile {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        seed_mode: ProfileSeedMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_profile_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_snapshot_id: Option<String>,
        #[serde(default)]
        switch_immediately: bool,
    },
    SwitchProfile {
        profile_id: String,
    },
    UpdateProfile {
        profile_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
    },
    DeleteProfile {
        profile_id: String,
    },
    CaptureSnapshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        /// When true, store as an incremental delta referencing `base_snapshot_id` (or latest snapshot).
        #[serde(default)]
        incremental: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_snapshot_id: Option<String>,
    },
    RestoreSnapshot {
        snapshot_id: String,
        #[serde(default)]
        backup_current: bool,
    },
    UpdateSnapshot {
        snapshot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
    },
    DeleteSnapshot {
        snapshot_id: String,
    },
    PublishOutbound {
        source: String,
        kind: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lane: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default)]
        requires_reply: bool,
        #[serde(default)]
        question: Option<String>,
        #[serde(default)]
        choices: Vec<String>,
    },
    FlushOutbound,
    GetChatTimeline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
        #[serde(default = "default_timeline_limit")]
        limit: usize,
    },
    GetPendingReplies {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
    },
    ResolvePendingReply {
        message_id: String,
    },
    /// Submit structured answers for an open single/multi-choice question prompt (either Anvil-native
    /// or proxied from a paused builder harness).
    AnswerQuestion {
        prompt_id: String,
        answers: Vec<QuestionAnswerDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
    },
    /// Dismiss or cancel an open structured question prompt (cleanly cancels a waiting builder input if proxied).
    DismissQuestion {
        prompt_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// List open (or optionally resolved) structured question prompts for a chat destination.
    ListQuestionPrompts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default)]
        include_resolved: bool,
    },
    /// List all persisted chat stacks ordered most-recently-active first.
    ListChats {
        #[serde(default = "default_chat_list_limit")]
        limit: usize,
    },
    /// Create a fresh isolated chat stack (older chats stay persisted and searchable via archive).
    CreateChat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Full-text search across persisted global chat history (optionally excluding active chat).
    SearchChatArchive {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exclude_destination: Option<String>,
        #[serde(default = "default_chat_search_limit")]
        limit: usize,
    },

    // --- Event Subscriptions ---
    Subscribe {
        #[serde(default)]
        topics: Vec<SubscriptionTopic>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since: Option<EventCursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
    },
    /// Paginated catch-up / gap-recovery fetch of durable events strictly after `after_seq`.
    FetchEventsPage {
        #[serde(default)]
        topics: Vec<SubscriptionTopic>,
        after_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default = "default_events_page_limit")]
        limit: usize,
    },
    Unsubscribe,

    // --- Projects, Stacks, KB & Builders ---
    ListProjects,
    GetGlobalContext,
    RegisterProject {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default)]
        aliases: Vec<String>,
    },
    BindWorkspace {
        project_id: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
    },
    InitScratchWorkspace {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
    },
    /// Explicitly replicate a project's git repository (plus dirty working-tree edits) onto
    /// `target_worker` via peer-to-peer git bundle sync.
    SyncProjectWorkspace {
        project_id: String,
        target_worker: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_worker: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_path: Option<String>,
        #[serde(default)]
        promote_primary: bool,
        #[serde(default)]
        force_overwrite: bool,
        #[serde(default)]
        create_backup_ref: bool,
    },
    /// List unresolved workspace replication conflicts across all projects (or filtered by project).
    ListWorkspaceSyncConflicts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Explicitly resolve a workspace synchronization conflict surfaced in Studio or CLI.
    ResolveWorkspaceSyncConflict {
        conflict_id: String,
        resolution: WorkspaceSyncResolution,
    },
    /// Assess whether a project with an offline primary workspace host can safely recover on an
    /// available online replica (checking freshness, integrity, conflicts, and toolchains) (AA-008).
    InspectReplicaRecovery {
        project_id: String,
    },
    /// Safely promote an eligible online replica to primary so execution can resume after primary
    /// host failure (refuses stale, conflicting, corrupt, or missing-toolchain replicas) (AA-008).
    PromoteReplicaForRecovery {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_worker: Option<String>,
        #[serde(default)]
        force: bool,
    },
    /// Read-only live inspection of a project's filesystem tree + git worktrees on any cluster node.
    InspectWorkspaceFsTree {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<String>,
        #[serde(default = "default_true")]
        include_worktrees: bool,
    },
    /// Read-only visual diff inspection for one file inside a project's workspace on any cluster node.
    InspectWorkspaceFileDiff {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<String>,
        path: String,
    },
    EnqueueWork {
        project_id: String,
        title: String,
        prompt: String,
        #[serde(default)]
        priority: i32,
    },
    ClaimNextWork {
        project_id: String,
    },
    UpdateWorkProgress {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        summary: String,
    },
    SteerWork {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        note: String,
    },
    CompleteWork {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        summary: String,
    },
    FailWork {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        reason: String,
    },
    CancelWork {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        reason: String,
    },
    RerouteWork {
        from_project_id: String,
        to_project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    DismissGitRepo {
        project_id: String,
    },
    GetProjectThreads {
        project_id: String,
    },
    GetProjectHarnessEvents {
        project_id: String,
        #[serde(default = "default_harness_events_limit")]
        limit: usize,
    },
    GetProjectEvidence {
        project_id: String,
    },
    GetProjectLeases {
        project_id: String,
        #[serde(default = "default_leases_limit")]
        limit: usize,
    },
    WriteKbDoc {
        project_id: String,
        slug: String,
        title: String,
        content: String,
    },
    SetBuilderPaused {
        project_id: String,
        paused: bool,
    },
    /// Inspect durable global Pause All / Resume All daemon state (`wi-56`).
    GetGlobalPause,
    /// Pause all autonomous builders, schedulers, Goal Director, Quota Strategist, and Agent Hall
    /// background work across the daemon/cluster while preserving each project's prior pause state
    /// and never cancelling work items (`wi-56`).
    PauseAll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default = "default_true")]
        abort_active: bool,
    },
    /// Clear global Pause All, restore every project's exact prior `builder_paused` state, and
    /// resume unpaused projects with queued work cleanly (`wi-56`).
    ResumeAll,
    /// Lock or unlock a project to its bound primary machine (`locked = true` by default).
    SetProjectMachineLock {
        project_id: String,
        locked: bool,
    },
    /// Atomically set the operator's importance/focus ordering across projects (`#1..#N`).
    SetProjectFocusOrder {
        project_ids: Vec<String>,
    },
    SetBuilderHarness {
        project_id: String,
        #[serde(default)]
        harness: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict_model_lock: Option<bool>,
        /// Minimum intelligence tier for read-write coding dispatches (e.g. `"frontier_xhigh"`,
        /// `"frontier_high"`, `"balanced"`, or `"none"` to clear).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coding_min_tier: Option<String>,
        /// Whether non-coding tasks (research/reviews/specialists) remain flexible (`true` by default).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        non_coding_flexible: Option<bool>,
        /// When set (> 0), installs a timed `TemporaryModelOverride` for this many minutes instead
        /// of overwriting the permanent baseline `preferred_harness`/`preferred_model`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temporary_ttl_mins: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revert_on_pool_reset: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temporary_reason: Option<String>,
        #[serde(default)]
        clear_temporary_override: bool,
    },
    ListHarnesses,
    SetHarnessPersistSessions {
        harness: String,
        persist: bool,
    },
    GetBuildingModels,
    SetBuildingModel {
        slot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    AbortBuilder {
        project_id: String,
    },
    TriggerFeeder {
        project_id: String,
    },
    ListAgentProfiles {
        project_id: String,
    },
    UpsertAgentProfile {
        profile: Value,
    },
    DeleteAgentProfile {
        project_id: String,
        profile_id: String,
    },
    /// Immediately invoke an Agent Hall profile (either a Read-Only Specialist or a Black-Box
    /// Human Trier user persona) against `project_id`, with optional per-run harness/model/URL
    /// overrides so the operator can test with any model (big or small, smart or dumb).
    InvokeAgentProfile {
        project_id: String,
        profile_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directive: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_node: Option<String>,
    },
    /// List first-class project media artifacts (images, videos, audio, documents) for one
    /// project or across all projects (`project_id = None`).
    ListProjectArtifacts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default)]
        include_purged: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Fetch metadata and canonical host path for a single project artifact.
    GetProjectArtifact {
        project_id: String,
        artifact_id: String,
    },
    /// Record that an operator opened/viewed a project artifact ("marked read").
    MarkProjectArtifactViewed {
        project_id: String,
        artifact_id: String,
    },
    /// Ingest a local file into a project's dedicated artifact storage with retention metadata.
    RegisterProjectArtifact {
        project_id: String,
        source_path: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_item_id: Option<String>,
        #[serde(default)]
        requested_by_user: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retention: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_secs: Option<u64>,
    },
    /// Update an artifact's retention policy (`"pinned"`, `"retained"`, `"ephemeral"`).
    SetArtifactRetention {
        project_id: String,
        artifact_id: String,
        retention: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_secs: Option<u64>,
    },
    /// Permanently delete a project artifact file and metadata row.
    DeleteProjectArtifact {
        project_id: String,
        artifact_id: String,
    },
    /// Immediately run the retention & quota purge sweeper for one project or all projects.
    PurgeExpiredArtifacts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Submit user quality/taste feedback on a delivered artifact (e.g. "worked_well",
    /// "needs_work", "mixed" + notes) so the backing capability project (such as
    /// `hazy-media-suite`) receives a structured learning signal at its PM Docking Pad.
    SubmitArtifactFeedback {
        project_id: String,
        artifact_id: String,
        /// `"worked_well"`, `"needs_work"`, or `"mixed"`.
        rating: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backing_project_id: Option<String>,
    },
    FireProjectSignal {
        project_id: String,
        /// `"listener"`, `"timer"`, `"scheduler"`, or `"agent"`.
        source_kind: String,
        source_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
    },
    ListScheduledTasks {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    UpsertScheduledTask {
        task: Value,
    },
    DeleteScheduledTask {
        task_id: String,
    },
    FireScheduledTask {
        task_id: String,
    },
    ListComposableContexts,
    UpsertComposableContext {
        context: Value,
    },
    DeleteComposableContext {
        context_id: String,
    },
    PreviewComposedContexts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
    },
    UpdateProjectContextConfig {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_context_policy: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attached_contexts: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disabled_contexts: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_skills: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_tunings: Option<Value>,
    },
    ListAvailableSkills {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Safely read the full `SKILL.md` body for one allowlisted skill from the Leader filesystem.
    GetSkillContent {
        skill_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// Read-only consolidated snapshot of active Leader ops, cluster, runtime, and per-project policies.
    GetRuntimePolicies {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },

    // --- Device Pairing & Notification Hooks ---
    CreatePairingCode {
        label: String,
        #[serde(default)]
        surface: ClientSurface,
        #[serde(default = "default_pair_ttl_secs")]
        ttl_secs: u64,
        #[serde(default)]
        scopes: Vec<AuthScope>,
    },
    ClaimPairingCode {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        surface: Option<ClientSurface>,
    },
    ListDevices,
    UpdateDeviceScopes {
        device_id: String,
        scopes: Vec<AuthScope>,
    },
    RevokeDevice {
        device_id: String,
    },
    ListActiveSessions,
    DisconnectSession {
        session_id: String,
    },
    RegisterNotificationHook {
        label: String,
        target: NotificationHookTarget,
        #[serde(default)]
        kinds: Vec<String>,
        #[serde(default)]
        requires_reply_only: bool,
    },
    ListNotificationHooks,
    RemoveNotificationHook {
        hook_id: String,
    },
    /// Register or refresh a mobile device push token (APNs) and optional notification preferences.
    RegisterPushToken {
        push_token: String,
        #[serde(default)]
        platform: PushPlatform,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bundle_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<ApnsEnvironment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferences: Option<PushPreferencesDto>,
    },
    /// Update notification category/severity preferences for the caller's device (or a specified device for admins).
    UpdatePushPreferences {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        preferences: PushPreferencesDto,
    },
    /// Remove/unregister a mobile device push token (e.g. on sign-out/unpair or opt-out).
    UnregisterPushToken {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        push_token: Option<String>,
    },
    /// Read daemon APNs configuration status and the calling device's current push registration.
    GetPushStatus,
    /// List all registered mobile push devices on the Leader (admin).
    ListPushDevices,
    /// Configure direct Apple APNs `.p8` credentials on the Leader daemon (admin).
    ConfigureApns {
        config: ApnsConfigInputDto,
    },
    /// Send a test push notification to the calling device (or specified/all devices for admins).
    SendTestPush {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },

    // --- ANV-14..ANV-24: Workbench, Debugger, Trace, Inbox, Checkpoints, Interventions, Capacity & Branching ---
    /// Inspect live & recent execution spans, prompts, tokens, reasoning, tool calls, and DB changes for an Iso building (`ANV-14`).
    InspectBuildingExecution {
        building_id: String,
        #[serde(default = "default_span_limit")]
        limit: usize,
    },
    /// Inspect transparent pre-execution context composition (included/excluded items & token breakdown) (`ANV-20`).
    InspectContextComposition {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        target_role: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
    },
    /// Return the complete, zero-omission verbatim catalog of every system prompt across all LLM buildings.
    ListSystemPrompts,
    /// Trace a user message end-to-end across bursts, clauses, routes, projects, work items, agents, files, verification, and reply (`ANV-15`).
    GetMessageTrace {
        message_id: String,
    },
    /// List recent traceable user messages (`ANV-15`).
    ListRecentMessageTraces {
        #[serde(default = "default_trace_list_limit")]
        limit: usize,
    },
    /// Fetch the unified Execution Inbox aggregating all items requiring operator attention (`ANV-16`).
    GetExecutionInbox,
    /// Dismiss or snooze an Execution Inbox entry by its canonical ID (and optional state fingerprint / snooze duration).
    DismissInboxEntry {
        entry_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snooze_secs: Option<u64>,
    },
    /// Trigger an immediate Inbox Steward curation pass (bypassing rate limit when `force == true`).
    TriggerInboxCuration {
        #[serde(default)]
        force: bool,
    },
    /// Restore a Steward-curated (superseded/snoozed/bundled) entry back into the operator's inbox and pin it against re-suppression.
    RestoreInboxCuration {
        entry_id: String,
    },
    /// Fetch the active Inbox Steward configuration.
    GetInboxStewardConfig,
    /// Update the Inbox Steward configuration.
    UpdateInboxStewardConfig {
        config: InboxStewardConfigDto,
    },
    /// Open one work item as a complete inspectable lifecycle object (`ANV-18`, `ANV-23`).
    GetWorkItemDetail {
        project_id: String,
        work_item_id: String,
    },
    /// List all work items (active, queued, completed, failed, cancelled) across one or all projects (`ANV-18`).
    ListAllWorkItems {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", alias = "work_id")]
        work_item_id: Option<String>,
    },
    /// Attach structured verification evidence to a work item (`ANV-23`).
    RecordWorkEvidence {
        project_id: String,
        work_item_id: String,
        evidence: WorkVerificationEvidenceDto,
    },
    /// Reopen a completed/failed/cancelled work item when evidence is insufficient (`ANV-23`).
    ReopenWork {
        project_id: String,
        work_item_id: String,
        reason: String,
    },
    /// Approve or reject completed work during evidence review (`ANV-16`, `ANV-23`).
    AcknowledgeWorkReview {
        project_id: String,
        work_item_id: String,
        accepted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Modify a work item's scope (title, prompt, priority, dependencies) (`ANV-18`, `ANV-21`).
    UpdateWorkScope {
        project_id: String,
        work_item_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depends_on: Option<Vec<String>>,
    },
    /// List execution checkpoints for recovery (`ANV-19`).
    ListExecutionCheckpoints {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
    },
    /// Capture an execution checkpoint preserving objective, progress, outstanding actions, and workspace state (`ANV-19`).
    CaptureExecutionCheckpoint {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Assess workspace state against a checkpoint to detect which actions already succeeded (`ANV-19`).
    AssessCheckpointRecovery {
        checkpoint_id: String,
    },
    /// Resume work from a checkpoint on the same or another supported agent/machine (`ANV-19`).
    ResumeFromCheckpoint {
        checkpoint_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_worker_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_harness: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extra_instructions: Option<String>,
    },
    /// Execute a live operator intervention with explicit worker acknowledgment tracking (`ANV-21`).
    ExecuteIntervention {
        action: InterventionActionDto,
    },
    /// List recent live interventions and their worker acknowledgment statuses (`ANV-21`).
    ListInterventions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default = "default_span_limit")]
        limit: usize,
    },
    /// Inspect full cluster operational capacity, quotas, availability, and placement reasons (`ANV-22`).
    GetClusterCapacityReport {
        #[serde(default)]
        refresh_quotas: bool,
    },
    /// Branch from a historical checkpoint/sequence into an isolated alternative execution profile (`ANV-24`).
    BranchFromHistory {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_snapshot_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        up_to_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default)]
        switch_immediately: bool,
    },
    /// Inspect fleet-wide daemon build versions, staged releases, and auto-update rollout state.
    GetClusterUpdateStatus,
    /// Update cluster-wide automatic drain-safe peer rollout policy.
    UpdateClusterUpdatePolicy {
        patch: ClusterUpdatePolicyPatch,
    },
    /// Remotely trigger a drain-safe rolling update for outdated peers (or one specific peer).
    TriggerClusterUpdateRollout {
        #[serde(default)]
        request: ClusterUpdateRolloutRequest,
    },
    /// Remotely roll back a peer daemon to its verified `.prev` binary.
    RollbackPeerUpdate {
        request: ClusterUpdateRollbackRequest,
    },

    // --- Unified Agent Entity Directory, Hot Prompt Overrides, Inter-Agent Router & Efficiency Architect ---
    /// Enumerate every live agent entity (control-plane buildings, Efficiency Architect, PMs,
    /// builders, Agent Hall profiles, and custom entities) with loadout, privileges & live telemetry.
    ListAgentDirectory,
    /// List all active hot-reloadable system prompt overrides.
    ListPromptOverrides,
    /// Inspect revision history for one `prompt_id`.
    GetPromptHistory {
        prompt_id: String,
    },
    /// Save or hot-apply a live override for `prompt_id` (immediate effect on next LLM turn).
    UpsertPromptOverride {
        prompt_id: String,
        override_text: String,
        #[serde(default)]
        pinned_by_operator: Option<bool>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        rationale: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
    },
    /// Revert a live system prompt override back to its canonical built-in Rust prompt (or a prior version).
    RevertPromptOverride {
        prompt_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_version: Option<u32>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        rationale: String,
    },
    /// Route a message between agents (or from the operator) via the central hybrid Inter-Agent Router.
    RouteInterAgentMessage {
        request: InterAgentRouteRequestDto,
    },
    /// List recent inter-agent messages routed through the Switchboard (optionally filtered to one entity).
    ListInterAgentMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_id: Option<String>,
        #[serde(default = "default_span_limit")]
        limit: usize,
    },
    /// Summon the Efficiency Architect (backed by `anvil-agents`) to diagnose token/cache/error/prompt issues.
    InvokeEfficiencyArchitect {
        directive: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_context: Option<String>,
    },
    /// Forge a brand-new reusable custom agent entity.
    CreateCustomEntity {
        request: CreateCustomEntityRequestDto,
    },
    /// Update explicit privilege grants for any agent entity (operator-only).
    UpdateEntityPrivileges {
        entity_id: String,
        privileges: Vec<AgentPrivilege>,
    },
    /// List entity-attached tools (optionally filtered to one `entity_id`) plus built-in catalog.
    ListEntityAttachedTools {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_id: Option<String>,
    },
    /// Attach or update an entity-scoped tool and its usage context (operator-only).
    UpsertEntityAttachedTool {
        request: UpsertEntityAttachedToolRequestDto,
    },
    /// Remove an attached tool from an agent entity (operator-only).
    DeleteEntityAttachedTool {
        entity_id: String,
        tool_name: String,
    },
    /// Read a project's canonical filesystem-first Product Spec (`docs/PRODUCT_SPEC.md`, fallback KB),
    /// parsed Markdown sections, and any open per-change / per-conflict spec Question Cards.
    GetProjectProductSpec {
        project_id: String,
    },
    /// Operator-only update of a project's canonical Product Spec (`docs/PRODUCT_SPEC.md` + KB cache).
    UpdateProjectProductSpec {
        project_id: String,
        content: String,
    },
    /// Stage one or more distinct Product Spec change or conflict proposals — each item emits its
    /// own focused Execution Inbox Question Card (never bundled into a monolithic card).
    StageProductSpecChange {
        project_id: String,
        changes: Vec<crate::StageProductSpecChangeRequestDto>,
    },
    /// Operator-only resolution (`approve`, `edit_and_approve`, `reject`) of an individual pending
    /// Product Spec change/conflict Question Card without clobbering sibling pending cards.
    ResolveProductSpecChange {
        request: crate::ResolveProductSpecChangeRequestDto,
    },
    /// Send a turn inside an in-chat Aside discussion with the omniscient read-only `aside_advisor`
    /// (never fires Categorizer, mutates stacks, or closes open Question Cards).
    SendChatAside {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<ChatAsideAnchorDto>,
        message: String,
    },
    /// List persisted in-chat Aside threads (optionally filtered to one `destination`).
    ListChatAsides {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination: Option<String>,
        #[serde(default = "default_chat_list_limit")]
        limit: usize,
    },
    /// Delete / reset one persisted in-chat Aside thread.
    ClearChatAside {
        thread_id: String,
    },
    /// Fetch redacted conversational voice provider configuration & secret availability flags.
    GetVoiceConfig,
    /// Update voice provider configuration and optional provider/webhook secrets (operator-only).
    UpdateVoiceConfig {
        update: VoiceConfigUpdateDto,
    },
    /// Compile the live voice briefing agenda (Decisions vs. Suppressed Routine FYI).
    GetVoiceAgenda,
    /// Start an in-app conversational voice briefing session (`voice_call`).
    StartVoiceSession {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<VoiceProviderKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<VoiceCallChannel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger_reason: Option<String>,
    },
    /// Execute a live tool call issued during an active conversational voice session.
    ExecuteVoiceTool {
        call_id: String,
        tool_name: String,
        #[serde(default)]
        arguments: Value,
    },
    /// End an active voice session and queue any unresolved clarifications back into the inbox.
    EndVoiceSession {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Place an outbound PSTN call via the configured voice provider (ElevenLabs+Twilio / SIP).
    PlaceOutboundVoiceCall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<VoiceProviderKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phone_number: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger_reason: Option<String>,
    },
    /// List recent dedicated voice call transcripts and routed action receipts.
    ListVoiceCalls {
        #[serde(default = "default_chat_list_limit")]
        limit: usize,
    },
}

fn default_timeline_limit() -> usize {
    50
}

fn default_chat_list_limit() -> usize {
    40
}

fn default_chat_search_limit() -> usize {
    12
}

fn default_pair_ttl_secs() -> u64 {
    300
}

fn default_true() -> bool {
    true
}

fn default_usage_days() -> u32 {
    7
}

fn default_events_page_limit() -> usize {
    500
}

fn default_harness_events_limit() -> usize {
    200
}

fn default_leases_limit() -> usize {
    50
}

fn default_span_limit() -> usize {
    25
}

fn default_trace_list_limit() -> usize {
    30
}

/// Typed response payload inside [`DaemonWireFrame::Response`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientResponsePayload {
    Ack {
        message: String,
    },
    Health(DaemonHealthDto),
    ClusterStatus(ClusterStatus),
    ClusterDoctor(crate::ClusterDoctorReport),
    MeshPeers {
        peers: Vec<DiscoveredMeshPeer>,
    },
    MessageAccepted {
        message_id: String,
        history_seq: u64,
        cursor: EventCursor,
        deduplicated: bool,
    },
    ChatTimeline(ChatTimelinePage),
    Chats {
        chats: Vec<ChatStackSummaryDto>,
    },
    ChatCreated(ChatStackSummaryDto),
    ChatArchiveSearch {
        query: String,
        hits: Vec<ChatArchiveSearchHitDto>,
    },
    PendingReplies {
        items: Vec<PendingReplyItem>,
    },
    QuestionPrompt(QuestionPromptDto),
    QuestionPrompts {
        prompts: Vec<QuestionPromptDto>,
    },
    Projects {
        projects: Vec<ProjectOverviewDto>,
    },
    GlobalContext {
        global_context: Value,
        global_context_prompt: String,
    },
    Project(ProjectOverviewDto),
    Json(Value),
    PairingCode(PairingCodeDto),
    ClaimedDevice(ClaimedDeviceTokenDto),
    Devices {
        devices: Vec<PairedDeviceDto>,
    },
    Device(PairedDeviceDto),
    ActiveSessions {
        sessions: Vec<ActiveSessionDto>,
    },
    EventsPage {
        events: Vec<DaemonEventEnvelope>,
        next_after_seq: u64,
        has_more: bool,
        head_cursor: EventCursor,
        state_epoch: u64,
    },
    WorkspaceSyncConflicts {
        conflicts: Vec<WorkspaceSyncConflictDto>,
    },
    ReconciliationStatus {
        pending: Option<ReconciliationSummaryDto>,
    },
    NotificationHook(NotificationHookDto),
    NotificationHooks {
        hooks: Vec<NotificationHookDto>,
    },
    PushRegistration(DevicePushRegistrationDto),
    PushStatus {
        apns: ApnsStatusDto,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_device: Option<DevicePushRegistrationDto>,
    },
    PushDevices {
        devices: Vec<DevicePushRegistrationDto>,
    },
    PushTestResult(PushTestResultDto),
    OpsCodeResult(OpsCodeBatchResult),
    OpsPolicy(OpsPolicySummary),
    BrowserHandoffs {
        sessions: Vec<BrowserHandoffSessionDto>,
    },
    BrowserHandoff(BrowserHandoffSessionDto),
    BrowserHandoffFrame(BrowserHandoffFrameDto),
    ProfileCatalog(ProfileCatalogDto),
    RuntimeProfile(RuntimeProfileDto),
    RuntimeSnapshot(RuntimeSnapshotDto),
    WorkspaceFsTree(PeerFsTreeResponse),
    WorkspaceFileDiff(PeerFsDiffResponse),
    SubscriptionQuotas(SubscriptionQuotasSnapshot),
    NodeResources(ClusterResourcesSnapshot),
    GoalDirectorOverview(GoalDirectorOverviewDto),
    GlobalGoal {
        goal: GlobalGoalDto,
    },
    GoalDirectorConfig(GoalDirectorConfigDto),
    GoalDispatch(GoalDispatchDto),
    DailyUsageAnalytics(DailyUsageAnalyticsDto),
    ModelExpertiseKb(ModelExpertiseKbDto),
    QuotaDrains {
        drains: Vec<QuotaDrainCampaignDto>,
    },
    QuotaDrain {
        drain: QuotaDrainCampaignDto,
    },
    BuildingDebugSnapshot(BuildingDebugSnapshotDto),
    ContextComposition(ContextCompositionReportDto),
    SystemPromptCatalog(SystemPromptCatalogDto),
    MessageTrace(MessageTraceDto),
    MessageTraces {
        traces: Vec<MessageTraceSummaryDto>,
    },
    ExecutionInbox(ExecutionInboxDto),
    InboxStewardConfig(InboxStewardConfigDto),
    WorkItemDetail(WorkItemDetailDto),
    ExecutionCheckpoint(ExecutionCheckpointDto),
    ExecutionCheckpoints {
        checkpoints: Vec<ExecutionCheckpointDto>,
    },
    CheckpointRecoveryAssessment(CheckpointRecoveryAssessmentDto),
    CheckpointResumeResult(CheckpointResumeResultDto),
    Intervention(InterventionRecordDto),
    Interventions {
        interventions: Vec<InterventionRecordDto>,
    },
    ClusterCapacityReport(ClusterCapacityReportDto),
    HistoricalBranch(HistoricalBranchResultDto),
    ClusterUpdateStatus(ClusterUpdateStatusDto),
    ClusterUpdatePolicy(ClusterUpdatePolicy),
    ClusterUpdateRollout(ClusterUpdateRolloutResponse),
    ClusterUpdateRollback(ClusterUpdateRollbackResponse),
    AgentDirectory(AgentDirectoryDto),
    PromptOverrides {
        overrides: Vec<PromptOverrideDto>,
    },
    SkillContent(SkillContentDto),
    RuntimePolicies(RuntimePoliciesDto),
    VoiceConfig(VoiceConfigDto),
    VoiceAgenda(VoiceBriefingAgendaDto),
    VoiceSession(VoiceSessionBootstrapDto),
    VoiceToolResult(VoiceToolExecResponseDto),
    VoiceCall(VoiceCallRecordDto),
    VoiceCalls {
        calls: Vec<VoiceCallRecordDto>,
    },
}

/// Server-to-client wire frame streamed over UDS (JSONL) and WebSocket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum DaemonWireFrame {
    HelloAck {
        protocol_version: u32,
        node: NodeIdentity,
        role: NodeRole,
        head_cursor: EventCursor,
        llm_configured: bool,
        llm_model: String,
    },
    Response {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<ClientResponsePayload>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<WireError>,
    },
    Event {
        envelope: DaemonEventEnvelope,
    },
    ReplayProgress {
        replayed_count: u64,
        total_to_replay: u64,
        last_replayed_seq: u64,
        head_cursor: EventCursor,
    },
    ReplayComplete {
        subscribed_topics: Vec<SubscriptionTopic>,
        head_cursor: EventCursor,
        #[serde(default)]
        replayed_count: u64,
        #[serde(default)]
        last_replayed_seq: u64,
        #[serde(default = "default_true")]
        complete: bool,
    },
    Pong {
        server_time: DateTime<Utc>,
        head_cursor: EventCursor,
    },
}

impl DaemonWireFrame {
    pub fn ok(request_id: impl Into<String>, payload: ClientResponsePayload) -> Self {
        Self::Response {
            request_id: request_id.into(),
            ok: true,
            payload: Some(payload),
            error: None,
        }
    }

    pub fn err(request_id: impl Into<String>, error: WireError) -> Self {
        Self::Response {
            request_id: request_id.into(),
            ok: false,
            payload: None,
            error: Some(error),
        }
    }
}

#[cfg(test)]
mod entity_wire_roundtrip_tests {
    use super::*;

    #[test]
    fn entity_and_prompt_wire_frames_serialize_cleanly_under_internal_tag() {
        let frames = vec![
            DaemonWireFrame::ok(
                "r1",
                ClientResponsePayload::AgentDirectory(AgentDirectoryDto {
                    entities: Vec::new(),
                    builtin_attachable_tools: Vec::new(),
                    generated_at: Utc::now(),
                }),
            ),
            DaemonWireFrame::ok(
                "r2",
                ClientResponsePayload::PromptOverrides {
                    overrides: Vec::new(),
                },
            ),
            DaemonWireFrame::ok(
                "r3",
                ClientResponsePayload::Json(serde_json::json!({ "history": [] })),
            ),
            DaemonWireFrame::ok(
                "r4",
                ClientResponsePayload::Json(serde_json::json!({ "messages": [] })),
            ),
            DaemonWireFrame::ok(
                "r5",
                ClientResponsePayload::SkillContent(SkillContentDto {
                    name: "lean4-spec".into(),
                    description: "Verify proofs".into(),
                    source: "agents".into(),
                    path: "/home/user/.agents/skills/lean4-spec/SKILL.md".into(),
                    content_md: "# Lean 4 Spec\nNo sorry.".into(),
                    chars: 23,
                    estimated_tokens: 6,
                    truncated: false,
                }),
            ),
        ];
        for frame in frames {
            let raw = serde_json::to_string(&frame).expect("wire frame must serialize cleanly");
            let back: DaemonWireFrame =
                serde_json::from_str(&raw).expect("wire frame must deserialize cleanly");
            assert_eq!(back, frame);
        }

        let reqs = vec![
            ClientRequestFrame {
                request_id: "q1".into(),
                idempotency_key: None,
                request: ClientRequest::GetSkillContent {
                    skill_name: "lean4-spec".into(),
                    project_id: Some("anvil-agents".into()),
                    source: Some("agents".into()),
                },
            },
            ClientRequestFrame {
                request_id: "q2".into(),
                idempotency_key: None,
                request: ClientRequest::GetRuntimePolicies {
                    project_id: Some("anvil-agents".into()),
                },
            },
        ];
        for req in reqs {
            let raw = serde_json::to_string(&req).expect("request frame must serialize cleanly");
            let back: ClientRequestFrame =
                serde_json::from_str(&raw).expect("request frame must deserialize cleanly");
            assert_eq!(back, req);
        }

        assert_eq!(ClientRequest::Ping.op_name(), "ping");
        assert_eq!(ClientRequest::ListProjects.op_name(), "list_projects");
        assert_eq!(
            ClientRequest::ProbePeer {
                target: "arch".into()
            }
            .op_name(),
            "probe_peer"
        );
    }
}

impl ClientRequest {
    /// Return the stable snake_case wire `"op"` discriminator for this request without serializing
    /// any payload fields.
    #[must_use]
    pub fn op_name(&self) -> String {
        struct FoundOp(String);
        impl std::fmt::Display for FoundOp {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl std::fmt::Debug for FoundOp {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl std::error::Error for FoundOp {}
        impl serde::ser::Error for FoundOp {
            fn custom<T: std::fmt::Display>(_msg: T) -> Self {
                FoundOp("unknown".to_string())
            }
        }

        struct OpExtractor;
        struct MapOpExtractor {
            expecting_op_value: bool,
        }

        impl serde::ser::SerializeMap for MapOpExtractor {
            type Ok = ();
            type Error = FoundOp;

            fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), FoundOp> {
                struct IsOpKey;
                impl serde::Serializer for IsOpKey {
                    type Ok = bool;
                    type Error = FoundOp;
                    type SerializeSeq = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeTuple = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeTupleStruct = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeTupleVariant = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeMap = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeStruct = serde::ser::Impossible<bool, FoundOp>;
                    type SerializeStructVariant = serde::ser::Impossible<bool, FoundOp>;
                    fn serialize_str(self, v: &str) -> Result<bool, FoundOp> {
                        Ok(v == "op")
                    }
                    fn serialize_bool(self, _: bool) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_i8(self, _: i8) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_i16(self, _: i16) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_i32(self, _: i32) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_i64(self, _: i64) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_u8(self, _: u8) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_u16(self, _: u16) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_u32(self, _: u32) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_u64(self, _: u64) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_f32(self, _: f32) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_f64(self, _: f64) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_char(self, _: char) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_bytes(self, _: &[u8]) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_none(self) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_unit(self) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_unit_struct(self, _: &'static str) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, _: &T) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_newtype_variant<T: ?Sized + Serialize>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> Result<bool, FoundOp> { Ok(false) }
                    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeTupleStruct, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeTupleVariant, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, FoundOp> { Err(FoundOp("unknown".to_string())) }
                    fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Self::SerializeStructVariant, FoundOp> { Err(FoundOp("unknown".to_string())) }
                }
                self.expecting_op_value = key.serialize(IsOpKey)?;
                Ok(())
            }

            fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), FoundOp> {
                if self.expecting_op_value {
                    value.serialize(OpExtractor)?;
                }
                Ok(())
            }

            fn end(self) -> Result<(), FoundOp> {
                Err(FoundOp("unknown".to_string()))
            }
        }

        impl serde::ser::SerializeStruct for MapOpExtractor {
            type Ok = ();
            type Error = FoundOp;

            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> Result<(), FoundOp> {
                if key == "op" {
                    value.serialize(OpExtractor)?;
                }
                Ok(())
            }

            fn end(self) -> Result<(), FoundOp> {
                Err(FoundOp("unknown".to_string()))
            }
        }

        impl serde::Serializer for OpExtractor {
            type Ok = ();
            type Error = FoundOp;
            type SerializeSeq = serde::ser::Impossible<(), FoundOp>;
            type SerializeTuple = serde::ser::Impossible<(), FoundOp>;
            type SerializeTupleStruct = serde::ser::Impossible<(), FoundOp>;
            type SerializeTupleVariant = serde::ser::Impossible<(), FoundOp>;
            type SerializeMap = MapOpExtractor;
            type SerializeStruct = MapOpExtractor;
            type SerializeStructVariant = serde::ser::Impossible<(), FoundOp>;

            fn serialize_str(self, v: &str) -> Result<(), FoundOp> {
                Err(FoundOp(v.to_string()))
            }
            fn serialize_bool(self, _: bool) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_i8(self, _: i8) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_i16(self, _: i16) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_i32(self, _: i32) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_i64(self, _: i64) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_u8(self, _: u8) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_u16(self, _: u16) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_u32(self, _: u32) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_u64(self, _: u64) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_f32(self, _: f32) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_f64(self, _: f64) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_char(self, _: char) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_bytes(self, _: &[u8]) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_none(self) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_unit(self) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_unit_struct(self, _: &'static str) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<(), FoundOp> {
                Err(FoundOp(variant.to_string()))
            }
            fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, _: &T) -> Result<(), FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_newtype_variant<T: ?Sized + Serialize>(self, _: &'static str, _: u32, variant: &'static str, _: &T) -> Result<(), FoundOp> {
                Err(FoundOp(variant.to_string()))
            }
            fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeTupleStruct, FoundOp> { Err(FoundOp("unknown".to_string())) }
            fn serialize_tuple_variant(self, _: &'static str, _: u32, variant: &'static str, _: usize) -> Result<Self::SerializeTupleVariant, FoundOp> { Err(FoundOp(variant.to_string())) }
            fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, FoundOp> {
                Ok(MapOpExtractor { expecting_op_value: false })
            }
            fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, FoundOp> {
                Ok(MapOpExtractor { expecting_op_value: false })
            }
            fn serialize_struct_variant(self, _: &'static str, _: u32, variant: &'static str, _: usize) -> Result<Self::SerializeStructVariant, FoundOp> { Err(FoundOp(variant.to_string())) }
        }

        match self.serialize(OpExtractor) {
            Err(FoundOp(op)) => op,
            Ok(()) => "unknown".to_string(),
        }
    }
}
