//! Pure, zero-runtime wire protocol for `anvil-agentd`.
//!
//! Shared across the headless daemon, CLI/TUI clients, Studio adapter, mobile/desktop clients
//! (via JSON/WebSocket), and peer-to-peer daemon replication & leader election.

pub mod auth;
pub mod browser;
pub mod chat;
pub mod cursor;
pub mod doctor;
pub mod events;
pub mod goals;
pub mod node;
pub mod ops;
pub mod peer;
pub mod profiles;
pub mod wire;

pub use auth::{
    ClaimedDeviceTokenDto, NotificationHookDto, NotificationHookTarget, PairedDeviceDto,
    PairingCodeDto,
};
pub use browser::{
    BrowserBackendKind, BrowserHandoffFrameDto, BrowserHandoffInput, BrowserHandoffSessionDto,
    BrowserHandoffStatus, BrowserNodeStatusDto, BrowserStackInstallBatchResult,
    BrowserStackInstallRequest, BrowserStackNodeResult, PeerBrowserRpcRequest,
    PeerBrowserRpcResponse, RemoteMcpToolSpec,
};
pub use chat::{
    ChatActivityState, ChatArchiveSearchHitDto, ChatDeliveryItemDto, ChatReceiptDto,
    ChatReceiptItemDto, ChatStackSummaryDto, ChatTimelineEntry, ChatTimelinePage, ChatWidgetDto,
    PendingReplyItem, QuestionAnswerDto, QuestionOptionDto, QuestionPromptDto,
    QuestionPromptSource, QuestionPromptStatus, StructuredQuestionDto,
};
pub use cursor::{ClientIdentity, ClientSurface, EventCursor, SubscriptionTopic};
pub use doctor::{ClusterDoctorReport, DoctorCheckDto, DoctorOverallStatus, DoctorSeverity};
pub use events::{DaemonEvent, DaemonEventEnvelope, PmInboxItemDto, WorkspaceHostStatus};
pub use goals::{
    DailyModelUsageDto, DailyProviderUsageDto, DailyUsageAnalyticsDto, GlobalGoalDto,
    GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDirectorConfigDto,
    GoalDirectorOverviewDto, GoalDispatchDto, GoalDispatchNoticeDto, GoalDispatchStatus,
    GoalProgressNoteDto, ProviderPaceInsightDto,
};
pub use node::{
    ClusterStatus, DiscoveredMeshPeer, FailoverPolicy, LOCAL_NODE_ALIAS, MeshLocalEndpoint,
    MeshPeerTrust, MeshProviderKind, NodeId, NodeIdentity, NodePlatform, NodeRole, PROTOCOL_VERSION,
    PeerInfo,
};
pub use ops::{
    OpsCallerPrincipal, OpsCodeBatchResult, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeMode,
    OpsCodeNodeResult, OpsPolicySummary, OpsStreamKind, PeerOpsWsClientFrame, PeerOpsWsServerFrame,
};
pub use peer::{
    ClusterResourcesSnapshot, NodeResourceSnapshot, PeerChatActivity, PeerEventsResponse,
    PeerFileVisualDiff, PeerForwardRequest, PeerForwardResponse, PeerFsApplyRequest,
    PeerFsApplyResponse, PeerFsDiffRequest, PeerFsDiffResponse, PeerFsExportRequest,
    PeerFsExportResponse, PeerFsTreeEntry, PeerFsTreeRequest, PeerFsTreeResponse,
    PeerHeartbeatRequest, PeerHeartbeatResponse, PeerRepoBundleApplyRequest,
    PeerRepoBundleApplyResponse, PeerRepoBundleExportRequest, PeerRepoBundleExportResponse,
    PeerRepoStateRequest, PeerRepoStateResponse, PeerRuntimeSnapshot, PeerTelemetryRequest,
    PeerTelemetryResponse, PeerVoteRequest, PeerVoteResponse, PeerWorktreeInfo, QuotaWindowDto,
    ReplicatedKbDoc, SubscriptionQuotaDto, SubscriptionQuotasSnapshot, TelemetryThresholdBreach,
    TelemetryWatchConfig,
};
pub use profiles::{
    BurstConfigSnapshot, DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME, ProfileCatalogDto,
    ProfileSeedMode, ProfileStateSummary, RuntimeProfileDto, RuntimeSnapshotDto,
};
pub use wire::{
    ClientRequest, ClientRequestFrame, ClientResponsePayload, DaemonHealthDto, DaemonWireFrame,
    ProjectOverviewDto, WireError, WireErrorCode, WorkspaceReplicaDto,
};
