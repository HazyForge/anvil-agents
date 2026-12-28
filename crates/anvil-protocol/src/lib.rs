//! Pure, zero-runtime wire protocol for `anvil-agentd`.
//!
//! Shared across the headless daemon, CLI/TUI clients, Studio adapter, mobile/desktop clients
//! (via JSON/WebSocket), and peer-to-peer daemon replication & leader election.

pub mod auth;
pub mod autonomy;
pub mod browser;
pub mod chat;
pub mod cursor;
pub mod doctor;
pub mod entities;
pub mod events;
pub mod fs_atomic;
pub mod goals;
pub mod model_spec;
pub mod node;
pub mod ops;
pub mod peer;
pub mod profiles;
pub mod security;
pub mod update;
pub mod voice;
pub mod wire;
pub mod workbench;

pub use fs_atomic::{
    atomic_write_file, atomic_write_secret_file, atomic_write_with, sync_parent_dir,
};
pub use security::{
    ParsedOrigin, constant_time_eq, constant_time_eq_str, is_allowed_origin, is_loopback_http_url,
    is_loopback_ip, parse_origin, parse_origin_from_url, url_matches_origin_and_path,
};

pub use auth::{
    ActiveSessionDto, ApnsConfigInputDto, ApnsEnvironment, ApnsStatusDto, AuthScope,
    ClaimedDeviceTokenDto, DEFAULT_IOS_BUNDLE_ID, DevicePushRegistrationDto, NotificationHookDto,
    NotificationHookTarget, PairedDeviceDto, PairingCodeDto, PushPlatform, PushPreferencesDto,
    PushTestResultDto,
};
pub use autonomy::{
    ApprovalGrantDto, AuthorshipOrigin, AutonomyCooldownDto, AutonomyTier, BoundedNumeric,
    ChangeEvidence, ProtectiveDirection, SettingActor, SettingAddress, SettingChangeRecordDto,
    SettingScope, canonical_patch_hash,
};
pub use browser::{
    BrowserBackendKind, BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto,
    BrowserHandoffStatus, BrowserNodeStatusDto, BrowserStackInstallBatchResult,
    BrowserStackInstallRequest, BrowserStackNodeResult, HarnessLoginVerifyResult,
    PeerBrowserRpcRequest, PeerBrowserRpcResponse, RemoteMcpToolSpec, SUPPORTED_AUTH_HARNESSES,
    StartHarnessLoginRequest, auth_pools_for_harness, harness_login_target_for_quota_pool,
    normalize_auth_harness, normalize_pi_auth_provider, redact_auth_secrets,
    redact_sensitive_url, sanitize_oauth_initiation_url,
};
pub use chat::{
    ArtifactGalleryDto, ArtifactGalleryItemDto, ChatActivityState, ChatArchiveSearchHitDto,
    ChatAsideAnchorDto, ChatAsideThreadDto, ChatAsideTurnDto, ChatDeliveryItemDto,
    ChatProcessingStage, ChatReceiptDto, ChatReceiptItemDto, ChatStackSummaryDto,
    ChatTimelineEntry, ChatTimelinePage, ChatWidgetDto, PendingReplyItem, ProductSpecApplyMode,
    ProductSpecChangeCardDto, ProductSpecChangeKind, ProductSpecChangeResolutionAction,
    ProductSpecPendingWrite, ProductSpecSectionDto, QuestionAnswerDto, QuestionOptionDto,
    QuestionPromptDto, QuestionPromptSource, QuestionPromptStatus, ReplyContextDto,
    ResolveProductSpecChangeRequestDto, StageProductSpecChangeRequestDto, StructuredQuestionDto,
};
pub use cursor::{ClientIdentity, ClientSurface, EventCursor, SubscriptionTopic};
pub use doctor::{ClusterDoctorReport, DoctorCheckDto, DoctorOverallStatus, DoctorSeverity};
pub use entities::{
    AgentDirectoryDto, AgentEntityDescriptorDto, AgentPrivilege,
    BuiltinAttachedToolCatalogEntryDto, CreateCustomEntityRequestDto, EntityAttachedToolDto,
    EntityAttachedToolKind, InterAgentMessageDto, InterAgentRouteRequestDto,
    PromptMutationOutcomeDto, PromptOverrideDto, PromptOverrideRevisionDto,
    UpsertEntityAttachedToolRequestDto,
};
pub use events::{DaemonEvent, DaemonEventEnvelope, PmInboxItemDto, WorkspaceHostStatus};
pub use goals::{
    DailyModelUsageDto, DailyProviderUsageDto, DailyUsageAnalyticsDto, GlobalGoalDto,
    GlobalGoalKind, GlobalGoalStatus, GlobalGoalTrigger, GoalAutonomyMode, GoalDirectorConfigDto,
    GoalDirectorOverviewDto, GoalDispatchDto, GoalDispatchNoticeDto, GoalDispatchOrigin,
    GoalDispatchStatus, GoalProgressNoteDto, ModelExpertiseChangeRecordDto,
    ModelExpertiseEntryDto, ModelExpertiseKbDto, ModelIntelligenceTier, ModelProofKind,
    ModelProofRecordDto, ParsedQuotaResetNotice, ProjectQuotaAbsorption,
    ProjectQuotaAllocationInput, ProjectQuotaAllocationInsightDto, ProjectQuotaProfileDto,
    ProviderPaceInsightDto, QuotaDispatchMode, QuotaDrainCampaignDto, QuotaDrainMode,
    QuotaDrainSource, QuotaDrainStatus, QuotaEntropyPosture, QuotaPacingMode,
    QuotaResetNoticeIngestRequestDto, SlotIntelligencePolicyDto, WeeklyLandingVelocityAssessment,
    WeeklyPacingAssessment, canonical_proof_model_key, compute_project_quota_allocations,
    compute_project_quota_allocations_with_profiles, default_model_expertise_kb,
    detect_provider_in_notice_text, effective_weekly_reserve_floor,
    evaluate_weekly_landing_velocity, evaluate_weekly_window_pacing,
    infer_model_intelligence_tier, normalize_proof_role, parse_quota_reset_notice_text,
    parse_reset_timestamp_loose, sanitize_project_quota_profiles, sanitize_project_quota_shares,
};
pub use model_spec::{
    CANONICAL_BUILDING_SLOTS, CANONICAL_SUBSCRIPTION_QUOTA_POOLS, DEFAULT_AGY_MODEL,
    DEFAULT_CODEX_MODEL, is_antigravity_3p_model, is_lightweight_model_spec,
    is_valid_reasoning_effort, normalize_building_slot, normalize_subscription_quota_pool,
    qualify_response_model, quota_pool_for_harness_and_model, quota_pool_for_model_spec,
    resolve_effective_coding_min_tier, split_model_and_effort_spec,
    validate_coding_model_against_min_tier, validate_revert_on_pool_reset,
    validate_temporary_override_request,
};
pub use node::{
    ClusterHealthState, ClusterStatus, DiscoveredMeshPeer, FailoverPolicy, LOCAL_NODE_ALIAS,
    MeshLocalEndpoint, MeshPeerTrust, MeshProviderKind, NodeId, NodeIdentity, NodePlatform,
    NodeRole, PROTOCOL_VERSION, PeerInfo, ReconciliationStrategy, ReconciliationSummaryDto,
    ToolchainInfo,
};
pub use ops::{
    OpsCallerPrincipal, OpsCodeBatchResult, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeMode,
    OpsCodeNodeResult, OpsPolicySummary, OpsStreamKind, PeerOpsWsClientFrame, PeerOpsWsServerFrame,
};
pub use peer::{
    ClusterResourcesSnapshot, DiskSpaceStats, NodeActiveBuilderDto, NodeResourceSnapshot,
    OperationalProjectDigest, OperationalStateSummaryDto, PeerAnnounceRequest,
    PeerAnnounceResponse, PeerChatActivity, PeerEventsResponse,
    PeerFileVisualDiff, PeerForwardRequest, PeerForwardResponse, PeerFsApplyRequest,
    PeerFsApplyResponse, PeerFsDiffRequest, PeerFsDiffResponse, PeerFsExportRequest,
    PeerFsExportResponse, PeerFsTreeEntry, PeerFsTreeRequest, PeerFsTreeResponse,
    PeerHeartbeatRequest, PeerHeartbeatResponse, PeerRepoBundleApplyRequest,
    PeerRepoBundleApplyResponse, PeerRepoBundleExportRequest, PeerRepoBundleExportResponse,
    PeerRepoStateRequest, PeerRepoStateResponse, PeerRuntimeSnapshot, PeerTelemetryRequest,
    PeerTelemetryResponse, PeerVoteRequest, PeerVoteResponse, PeerWorkspaceCheckpointRequest,
    PeerWorkspaceCheckpointResponse, PeerWorkspaceFingerprintRequest,
    PeerWorkspaceFingerprintResponse, PeerWorktreeInfo, ProviderBackoffDto, QuotaWindowDto,
    ReplicatedKbDoc, SharedHostPoolDto, SubscriptionQuotaDto, SubscriptionQuotasSnapshot,
    TelemetryThresholdBreach, TelemetryWatchConfig, WorkspaceDirtyFile, WorkspaceSyncConflictDto,
    WorkspaceSyncConflictFileDto, WorkspaceSyncResolution, compute_disk_space_stats,
    is_short_burst_quota_window_id, is_short_burst_quota_window_kind, is_weekly_quota_window_kind,
};
pub use profiles::{
    BurstConfigSnapshot, DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME, ProfileCatalogDto,
    ProfileSeedMode, ProfileStateSummary, RuntimeProfileDto, RuntimeSnapshotDto,
};
pub use update::{
    ClusterReleaseManifest, ClusterUpdatePolicy, ClusterUpdatePolicyPatch,
    ClusterUpdateRollbackRequest, ClusterUpdateRollbackResponse, ClusterUpdateRolloutRequest,
    ClusterUpdateRolloutResponse, ClusterUpdateStatusDto, NodeBuildInfo, PeerUpdateApplyRequest,
    PeerUpdateApplyResponse, PeerUpdateNodeStatus, PeerUpdateRollbackRequest,
    PeerUpdateRollbackResponse, PeerUpdateStateKind, PeerUpdateSummaryDto, StagedReleaseDescriptor,
};
pub use voice::{
    VoiceAgendaItemDto, VoiceAutoCallPolicyDto, VoiceBriefingAgendaDto, VoiceCallChannel,
    VoiceCallRecordDto, VoiceCallStatus, VoiceConfigDto, VoiceConfigUpdateDto, VoiceProviderKind,
    VoiceRoutedActionDto, VoiceSessionBootstrapDto, VoiceSuppressedFyiGroupDto,
    VoiceToolExecResponseDto, VoiceTranscriptTurnDto, default_gemini_live_model,
    default_gemini_voice, default_openai_realtime_model, default_openai_voice,
};
pub use wire::{
    ClientRequest, ClientRequestFrame, ClientResponsePayload, DaemonHealthDto, DaemonWireFrame,
    GlobalPauseActionResultDto, GlobalPauseStateDto, ProjectOverviewDto,
    ReplicaRecoveryAssessmentDto, ReplicaRecoveryCandidateDto, WireError, WireErrorCode,
    WorkspaceReplicaDto,
};
pub use workbench::{
    BuildingDebugSnapshotDto, CheckpointRecoveryAssessmentDto, CheckpointResumeResultDto,
    ClusterCapacityReportDto, ContextCompositionReportDto, ContextExclusionItemDto,
    ContextSelectionItemDto, ContextTokenBreakdownDto, DbChangeRecordDto,
    ExecutionCheckpointDto, ExecutionInboxDto, ExecutionSpanDto, ExecutionToolCallDto,
    HistoricalBranchResultDto, InboxActionDto, InboxAttentionLevel, InboxCategory,
    InboxCurationDecisionKind, InboxCurationRecordDto, InboxEntryDto, InboxOperatorBriefDto,
    InboxSeverity, InboxStewardConfigDto,
    InboxStewardStatusDto, InterventionAckStatus, InterventionActionDto, InterventionRecordDto,
    MachineActiveAgentDto,
    MachineCapacityDto, MachinePressureLevel, MessageTraceDto, MessageTraceSummaryDto,
    PlacementCandidateScoreDto, PlacementDecisionRecordDto, ProjectPolicySummaryDto,
    RuntimePoliciesDto, SkillContentDto, SystemPromptCatalogDto,
    SystemPromptCatalogEntryDto, TraceAgentDispatchDto, TraceBurstDto,
    TraceClauseDto, TraceFileChangeDto, TraceMessageDto, TraceProjectDto, TraceResponseDto,
    TraceRouteDto, TraceVerificationDto, TraceWorkItemDto, WorkDependencyStatusDto,
    WorkItemDetailDto, WorkLatencyMetricsDto, WorkLifecycleEntryDto, WorkSteeringEntryDto,
    WorkVerificationEvidenceDto,
};
