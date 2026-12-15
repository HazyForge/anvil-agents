//! Canonical headless `AnvilRuntime` engine extracted cleanly from UI/HTTP/simulation layers.
//!
//! Coordinates:
//! - Durable `HistoryStore` (`messages.db`), `ProjectStore` (`projects.db`), `MarkdownKb`, and `DaemonStore` (`daemon.db`)
//! - `MessageIngress` -> `BurstPipeline` -> `ProjectRegistry` -> `OutboundChatBus` -> `WorkerRegistry`
//! - `LeadershipController` (single-node leader by default; symmetric peer election + replication in cluster mode)
//! - `MeshNetworkAdapter` (NetBird / Tailscale / Static / Auto)
//! - Host-aware workspace availability (`Online` vs `HostOffline`) so surviving peers keep running cleanly

#[path = "cluster_doctor.rs"]
mod cluster_doctor;
#[path = "replica_recovery.rs"]
mod replica_recovery;
#[path = "workbench.rs"]
mod workbench;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anvil_categorizer::{
    AdoptedRepoReport, AgentWakeRequest, BuildingModelRegistry, BurstCategorizer, BurstPipeline,
    CategorizerEvent, ChatWidget, ClusterContextProvider, GoalDirectorAgent,
    GoalDispatchNoticeWidget, HarnessCategorizer, HarnessOutboundComposer,
    HarnessProjectDiscoverer, HarnessResponder, HumanTrierAgent, HumanTrierRequest,
    InitializedScratchReport, LlmProviderStatus,
    LocalHomeDiscoverySource, OutboundBatchConfig, OutboundBusEvent, OutboundChatBus,
    OutboundComposer, OutboundDelivery, OutboundDestination, OutboundFacts, OutboundItem,
    OutboundKind, OutboundPublisher, ProjectDiscoverer, ProjectDiscoverySource,
    ProjectFloorTrigger, ProjectStackOrganizer, QuestionAnswerWidget, QuestionOptionWidget,
    QuestionPromptWidget, ResponseSpeaker, RouteAction, StackReceiptVerifier,
    StructuredQuestionWidget, SystemOpsAgent, SystemOpsRequest, WorkspaceAdopter,
    build_live_openai_model, build_outbound_instant_model, normalize_building_model_slot,
};
use anvil_messages::{
    BurstConfig, ChatStackSummary, HistoryStore, InMemoryHistoryStore, InboundMessage,
    IngressEvent, MessageIngress, Sender, SqliteHistoryStore, StoredMessage,
};
use anvil_project_manager::{
    AgentQuestionAdmission, HarnessProjectOrganizer, ProjectArtifactFeedbackRequest,
    ProjectArtifactIngestRequest, ProjectArtifactPort, ProjectArtifactProducerPort,
    ProjectArtifactProducerRequest, ProjectBuilderQuestionAction, ProjectBuilderQuestionPort,
    ProjectHumanTrierPort, ProjectSystemOpsPort, ProjectSystemOpsReport, ProjectSystemOpsRequest,
    compose_project_contexts_for_agent, sync_all_projects_stack_contracts,
};
use anvil_projects::{
    AgentProfile, AgentTrigger, ArtifactPurgeSummary, ArtifactRetentionPolicy, ArtifactSourceKind,
    BUILTIN_MASTER_PAIR_PRESETS, ClusterNodeSummary, ComposableContext, ContextPolicy,
    GLOBAL_AGENT_SCOPE, HarnessEventRecord, HarnessKind, InMemoryKnowledgeBase,
    InMemoryProjectStore, KnowledgeBase, LeaseAccess, LeaseState, LocalGitLogReader, MarkdownKb,
    MasterHarnessSpec, NewHarnessEvent, NewWorkItem, Project, ProjectArtifact, ProjectEvent,
    ProjectId, ProjectRegistry, ProjectSignalPacket, ProjectSignalSourceKind, ProjectStore,
    ProviderBackoffState, SYSTEM_OPS_SCHEDULE_SCOPE, ScheduleKind, ScheduleTarget, ScheduledTask,
    SqliteProjectStore, StackLease, ThreadStatus, TrackedThread, WorkItem, WorkItemId,
    WorkItemStatus, WorkerId, WorkspaceBinding, WorkspaceReplica, sanitize_profile_id,
};
use anvil_protocol::{
    ActiveSessionDto, ArtifactGalleryDto, ArtifactGalleryItemDto, AuthScope, BrowserBackendKind,
    BrowserHandoffFrameDto, BrowserHandoffInput,
    BrowserHandoffSessionDto, BrowserHandoffStatus, BrowserStackInstallBatchResult,
    BrowserStackInstallRequest, BrowserStackNodeResult, BurstConfigSnapshot, ChatActivityState,
    ChatArchiveSearchHitDto, ChatDeliveryItemDto, ChatReceiptDto,
    ChatReceiptItemDto, ChatStackSummaryDto, ChatWidgetDto, ClientRequest, ClientRequestFrame,
    ClientResponsePayload, ClusterResourcesSnapshot, ClusterStatus,
    DEFAULT_PROFILE_ID, DaemonEvent, DaemonEventEnvelope, DaemonHealthDto, DaemonWireFrame,
    DailyUsageAnalyticsDto, DiscoveredMeshPeer, EventCursor, ExecutionSpanDto, FailoverPolicy, GlobalGoalDto,
    GlobalGoalStatus, GoalAutonomyMode, GoalDirectorConfigDto, GoalDirectorOverviewDto,
    GoalDispatchDto, GoalDispatchNoticeDto, GoalDispatchStatus, GoalProgressNoteDto,
    InboxStewardConfigDto, MeshProviderKind, NodeActiveBuilderDto, NodeId, NodeIdentity,
    NodePlatform,
    NodeResourceSnapshot, OperationalProjectDigest, OperationalStateSummaryDto, OpsCallerPrincipal,
    OpsCodeBatchResult, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeNodeResult, OpsPolicySummary,
    PROTOCOL_VERSION, PeerBrowserRpcRequest, PeerBrowserRpcResponse, PeerChatActivity,
    PeerFsDiffRequest, PeerFsDiffResponse, PeerFsTreeRequest, PeerFsTreeResponse,
    PeerOpsWsServerFrame, PeerRuntimeSnapshot, PeerTelemetryRequest, PeerTelemetryResponse,
    PmInboxItemDto, ProfileCatalogDto, ProfileSeedMode, ProfileStateSummary, ProjectOverviewDto,
    ProjectQuotaAllocationInput, ProjectQuotaAllocationInsightDto, ProviderBackoffDto,
    QuestionAnswerDto, QuestionOptionDto, QuestionPromptDto, QuestionPromptSource,
    QuestionPromptStatus, ReconciliationStrategy, ReconciliationSummaryDto, ReplicatedKbDoc,
    ReplyContextDto, RuntimeProfileDto, RuntimeSnapshotDto, StructuredQuestionDto,
    SubscriptionQuotasSnapshot,
    TelemetryThresholdBreach, TelemetryWatchConfig, WireError, WireErrorCode, WorkspaceHostStatus,
    WorkspaceReplicaDto, WorkspaceSyncConflictDto, WorkspaceSyncResolution,
    compute_project_quota_allocations,
};
use anvil_workers::{
    BuilderQuestionAnswer, BuilderQuestionItem, BuilderUserInputResolution, CanonicalThreadEvent,
    REMOTE_SCRATCH_PREFIX, WorkerRegistry, WorkspaceReplicationReport, describe_harness_isolation,
    discover_available_skills, normalize_agy_model, normalize_claude_model, normalize_codex_model,
    normalize_pi_model, read_project_root_instructions,
};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::artifact_producer::RuntimeProjectArtifactProducerBridge;
use crate::browser::{
    BrowserRuntimeManager, build_browser_stack_install_script, parse_install_summary_json,
    sanitize_profile_slug,
};
use crate::capabilities::{apply_capability_updates, normalize_capability_tag, probe_local_platform};
use crate::error::{Result, RuntimeError};
use crate::event_log::{
    DaemonStore, GoalDispatchClaimOutcome, StoredIdempotencyRow, StoredQuestionPromptRow,
};
use crate::goal_director::HarnessGoalDirectorAgent;
use crate::human_trier::{HarnessHumanTrierAgent, RuntimeProjectHumanTrierBridge};
use crate::identity::load_or_create_node_identity;
use crate::leadership::LeadershipController;
use crate::mesh::{MeshNetworkAdapter, build_mesh_adapter};
use crate::notifications::dispatch_notification_hooks;
use crate::ops_code::{
    MAX_OPS_AUDIT_CODE_BYTES, OpsCodeAuthorizer, OpsCodePolicy, OpsCodeRunner,
    capture_ops_code_for_audit, preview_code_snippet,
};
use crate::profiles::{
    ProfileCatalogStore, build_empty_snapshot, build_seeded_fixtures_snapshot,
    verify_snapshot_completeness,
};
use crate::system_ops::{
    HarnessSystemOpsAgent, MeshDiscoveryProbe, PeerConnectResult, PeerOpsPort, PeerProbeReport,
    RuntimeClusterContextProvider,
};

/// Configuration for launching a headless [`AnvilRuntime`].
#[derive(Debug, Clone)]
pub struct AnvilRuntimeConfig {
    pub data_dir: Option<PathBuf>,
    pub node_id: Option<String>,
    pub node_label: Option<String>,
    pub advertise_addr: Option<String>,
    pub default_peer_port: u16,
    pub burst_config: BurstConfig,
    pub outbound_batch_config: OutboundBatchConfig,
    pub checkpoint_interval_secs: u64,
    pub failover_policy: FailoverPolicy,
    pub mesh_provider: MeshProviderKind,
    pub mesh_tag_or_group: Option<String>,
    pub static_peers: Vec<String>,
    /// Extra operator capability tags advertised by this node (merged with auto-probed OS/toolchain capabilities).
    pub extra_capabilities: Vec<String>,
    /// Node-local security & resource policy for `run_ops_code` streaming execution.
    pub ops_code_policy: OpsCodePolicy,
    /// When `true`, launches this daemon as an isolated Sandbox Node (non-voting cluster observer,
    /// explicit-only workload placement, jailed strictly inside `sandbox_root`).
    pub sandbox: bool,
    /// Optional host root directory confining workspaces, path syncs, and ops commands when
    /// `sandbox == true` (defaults to `<data_dir>/sandbox-root`).
    pub sandbox_root: Option<PathBuf>,
    /// When `false`, skips auto-probing OpenAI/Codex credentials (useful for deterministic unit tests).
    pub enable_live_llm: bool,
}

impl Default for AnvilRuntimeConfig {
    fn default() -> Self {
        Self {
            data_dir: None,
            node_id: None,
            node_label: None,
            advertise_addr: None,
            default_peer_port: 4180,
            burst_config: BurstConfig {
                quiet_window: Duration::from_millis(1800),
                max_window: Duration::from_millis(6000),
                max_messages: 4,
            },
            outbound_batch_config: OutboundBatchConfig {
                quiet_window_ms: 1500,
                max_window_ms: 4000,
                max_items: 16,
                compose_timeout_ms: 20_000,
            },
            checkpoint_interval_secs: 90,
            failover_policy: FailoverPolicy::Auto,
            mesh_provider: MeshProviderKind::Auto,
            mesh_tag_or_group: None,
            static_peers: Vec::new(),
            extra_capabilities: Vec::new(),
            ops_code_policy: OpsCodePolicy::default(),
            sandbox: false,
            sandbox_root: None,
            enable_live_llm: true,
        }
    }
}

/// Optional test/custom adapter overrides injected into [`AnvilRuntime::start_with_overrides`].
#[derive(Default)]
pub struct AnvilRuntimeOverrides {
    pub categorizer: Option<Arc<dyn BurstCategorizer>>,
    pub responder: Option<Arc<dyn ResponseSpeaker>>,
    pub organizer: Option<Arc<dyn ProjectStackOrganizer>>,
    pub composer: Option<Arc<dyn OutboundComposer>>,
    pub discoverer: Option<Arc<dyn ProjectDiscoverer>>,
    pub system_ops: Option<Arc<dyn SystemOpsAgent>>,
    pub goal_director: Option<Arc<dyn GoalDirectorAgent>>,
    pub human_trier: Option<Arc<dyn HumanTrierAgent>>,
    pub mesh_adapter: Option<Arc<dyn MeshNetworkAdapter>>,
    pub ops_authorizer: Option<Arc<dyn OpsCodeAuthorizer>>,
}

struct RuntimeCore {
    history: Arc<dyn HistoryStore>,
    registry: ProjectRegistry,
    workers: WorkerRegistry,
    ingress: MessageIngress,
    outbound_bus: OutboundChatBus,
    floor_tx: mpsc::UnboundedSender<ProjectFloorTrigger>,
    agent_wake_tx: mpsc::UnboundedSender<AgentWakeRequest>,
    burst_config: BurstConfig,
    checkpoint_interval_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuilderQuestionState {
    TriagingByPm,
    ProxiedToUser,
    Resolved,
}

#[derive(Debug, Clone)]
struct PendingBuilderQuestion {
    request_id: String,
    project_id: ProjectId,
    thread_id: String,
    worker_id: WorkerId,
    harness_kind: HarnessKind,
    title: String,
    questions: Vec<StructuredQuestionDto>,
    destination: String,
    state: BuilderQuestionState,
    created_at: chrono::DateTime<Utc>,
}

struct TrackedActiveSession {
    dto: ActiveSessionDto,
    disconnect_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Canonical headless Anvil Agents runtime engine.
#[derive(Clone)]
pub struct AnvilRuntime {
    identity: NodeIdentity,
    data_dir: Option<PathBuf>,
    default_peer_port: u16,
    enable_live_llm: bool,
    extra_capabilities: Vec<String>,
    sandbox: bool,
    sandbox_root: Option<PathBuf>,
    outbound_batch_config: OutboundBatchConfig,
    ai_components: ResolvedAiComponents,
    daemon_store: Arc<DaemonStore>,
    profiles: Arc<ProfileCatalogStore>,
    core: Arc<std::sync::RwLock<RuntimeCore>>,
    lifecycle_lock: Arc<Mutex<()>>,
    leadership: Arc<LeadershipController>,
    mesh: Arc<dyn MeshNetworkAdapter>,
    peer_ops: Arc<std::sync::RwLock<Option<Arc<dyn PeerOpsPort>>>>,
    ops_runner: OpsCodeRunner,
    browser: BrowserRuntimeManager,
    artifact_store: crate::artifacts::ProjectArtifactStore,
    events_tx: broadcast::Sender<DaemonEventEnvelope>,
    llm_status: LlmProviderStatus,
    building_models_fallback: Arc<std::sync::RwLock<BTreeMap<String, String>>>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
    host_status_cache: Arc<Mutex<HashMap<ProjectId, WorkspaceHostStatus>>>,
    stack_drained_watermarks: Arc<Mutex<HashMap<(ProjectId, String), String>>>,
    timer_last_fired: Arc<Mutex<HashMap<(ProjectId, String), std::time::Instant>>>,
    in_flight_schedules: Arc<Mutex<HashSet<String>>>,
    chat_activity_cache: Arc<std::sync::RwLock<HashMap<String, PeerChatActivity>>>,
    quota_cache: Arc<tokio::sync::RwLock<Option<(std::time::Instant, SubscriptionQuotasSnapshot)>>>,
    per_node_quota_cache: Arc<
        tokio::sync::RwLock<
            Option<(
                std::time::Instant,
                HashMap<String, Vec<anvil_protocol::SubscriptionQuotaDto>>,
            )>,
        >,
    >,
    local_quota_cache: Arc<
        tokio::sync::RwLock<Option<(std::time::Instant, Vec<anvil_protocol::SubscriptionQuotaDto>)>>,
    >,
    quota_refresh_lock: Arc<Mutex<()>>,
    resource_cache: Arc<tokio::sync::RwLock<Option<(std::time::Instant, ClusterResourcesSnapshot)>>>,
    resource_refresh_lock: Arc<Mutex<()>>,
    telemetry_watch_config: Arc<std::sync::RwLock<TelemetryWatchConfig>>,
    goal_director_config: Arc<std::sync::RwLock<GoalDirectorConfigDto>>,
    inbox_steward: crate::inbox_steward::InboxStewardCoordinator,
    last_user_activity_at: Arc<std::sync::RwLock<chrono::DateTime<Utc>>>,
    goal_sweep_lock: Arc<Mutex<()>>,
    pending_builder_questions: Arc<Mutex<HashMap<String, PendingBuilderQuestion>>>,
    active_sessions: Arc<std::sync::RwLock<HashMap<String, TrackedActiveSession>>>,
    workspace_sync_conflicts: Arc<std::sync::RwLock<HashMap<String, WorkspaceSyncConflictDto>>>,
    burst_destinations: Arc<std::sync::RwLock<HashMap<String, (String, Vec<String>)>>>,
    active_spans: Arc<std::sync::RwLock<HashMap<String, ExecutionSpanDto>>>,
}

impl AnvilRuntime {
    pub async fn start(config: AnvilRuntimeConfig) -> Result<Self> {
        Self::start_with_overrides(config, AnvilRuntimeOverrides::default()).await
    }

    pub async fn start_with_overrides(
        config: AnvilRuntimeConfig,
        overrides: AnvilRuntimeOverrides,
    ) -> Result<Self> {
        let identity = load_or_create_node_identity(
            config.data_dir.as_deref(),
            config.node_id.as_deref(),
            config.node_label.as_deref(),
        )?;

        let daemon_store = Arc::new(match &config.data_dir {
            Some(dir) => DaemonStore::open(dir.join("daemon.db"))?,
            None => DaemonStore::open_in_memory()?,
        });
        let profiles = Arc::new(ProfileCatalogStore::open(config.data_dir.as_deref())?);

        let history: Arc<dyn HistoryStore> = match &config.data_dir {
            Some(dir) => Arc::new(
                SqliteHistoryStore::open(dir.join("messages.db"))
                    .map_err(|e| RuntimeError::Storage(format!("open messages.db: {e}")))?,
            ),
            None => Arc::new(InMemoryHistoryStore::new()),
        };

        let project_store: Arc<dyn ProjectStore> = match &config.data_dir {
            Some(dir) => Arc::new(
                SqliteProjectStore::open(dir.join("projects.db"))
                    .map_err(|e| RuntimeError::Storage(format!("open projects.db: {e}")))?,
            ),
            None => Arc::new(InMemoryProjectStore::new()),
        };

        let kb: Arc<dyn KnowledgeBase> = match &config.data_dir {
            Some(dir) => Arc::new(MarkdownKb::new(dir)),
            None => Arc::new(InMemoryKnowledgeBase::new()),
        };

        // Resolve isolated Sandbox Node confinement root when `--sandbox` is enabled.
        let sandbox_enabled = config.sandbox || config.sandbox_root.is_some();
        let resolved_sandbox_root: Option<PathBuf> = if sandbox_enabled {
            let raw_root = config.sandbox_root.clone().unwrap_or_else(|| {
                config
                    .data_dir
                    .as_ref()
                    .map(|d| d.join("sandbox-root"))
                    .unwrap_or_else(|| {
                        std::env::temp_dir().join(format!("anvil-sandbox-{}", identity.node_id))
                    })
            });
            let _ = std::fs::create_dir_all(&raw_root);
            let canon = std::fs::canonicalize(&raw_root).unwrap_or(raw_root);
            Some(canon)
        } else {
            None
        };

        // Auto-probe local host OS/environment/capabilities off the Tokio executor thread and merge persisted overrides.
        let extra_caps = config.extra_capabilities.clone();
        let mut self_platform = tokio::task::spawn_blocking(move || probe_local_platform(&extra_caps))
            .await
            .unwrap_or_else(|_| probe_local_platform(&config.extra_capabilities));
        let persisted_add = load_meta_string_list(&daemon_store, "node:capabilities_add");
        let persisted_remove = load_meta_string_list(&daemon_store, "node:capabilities_remove");
        if !persisted_add.is_empty() || !persisted_remove.is_empty() {
            self_platform =
                apply_capability_updates(self_platform, &persisted_add, &persisted_remove);
        }
        if sandbox_enabled {
            self_platform.sandbox = true;
            self_platform.sandbox_root = resolved_sandbox_root
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            if !self_platform
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case("sandbox"))
            {
                self_platform.capabilities.push("sandbox".to_string());
            }
        }

        let worker_runtime_dir = resolved_sandbox_root.clone().unwrap_or_else(|| {
            config.data_dir.clone().unwrap_or_else(|| {
                std::env::temp_dir().join(format!("anvil-agentd-{}", identity.node_id))
            })
        });
        let workers = WorkerRegistry::with_local_defaults_for_node(
            worker_runtime_dir,
            WorkerId::new(identity.node_id.as_str()),
        )
        .await;
        workers
            .register_worker_host_with_platform(
                WorkerId::new(identity.node_id.as_str()),
                identity.label.clone(),
                true,
                true,
                self_platform.os.clone(),
                self_platform.environment.clone(),
                self_platform.arch.clone(),
                self_platform.capabilities.clone(),
            )
            .await;
        if !identity.label.trim().is_empty()
            && !identity.label.eq_ignore_ascii_case("local")
            && identity.label != identity.node_id.as_str()
        {
            workers
                .alias_local_node(WorkerId::new(identity.label.trim().to_string()))
                .await;
        }

        // Restore persisted Codex external session visibility preference (default: true).
        if let Ok(Some(saved)) = daemon_store.get_meta("harness:codex:persist_external_sessions")
            && saved.eq_ignore_ascii_case("false")
        {
            let _ = workers
                .set_persist_external_sessions(&WorkerId::local(), HarnessKind::Codex, false)
                .await;
        }

        let local_harnesses: Vec<String> = workers
            .list_capabilities(&WorkerId::local())
            .await
            .into_iter()
            .map(|c| c.harness_kind.to_string())
            .collect();

        let git = Arc::new(LocalGitLogReader::new());
        let registry = ProjectRegistry::new(project_store, kb, git);
        let (ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history), config.burst_config.clone())
                .map_err(|e| RuntimeError::Internal(format!("spawn ingress: {e}")))?;

        // Merge any peers previously connected via System Ops / ConnectPeer so they survive restarts.
        let mut merged_peers = config.static_peers.clone();
        for saved_peer in load_meta_string_list(&daemon_store, "cluster:connected_peers") {
            if !merged_peers
                .iter()
                .any(|p| p.trim().trim_end_matches('/') == saved_peer.trim().trim_end_matches('/'))
            {
                merged_peers.push(saved_peer);
            }
        }

        let advertise_ip = config.advertise_addr.as_deref().and_then(extract_host_ip);
        let mesh = overrides.mesh_adapter.unwrap_or_else(|| {
            build_mesh_adapter(
                config.mesh_provider,
                advertise_ip,
                merged_peers.clone(),
                config.mesh_tag_or_group.clone(),
            )
        });

        let leadership = Arc::new(LeadershipController::new(
            identity.clone(),
            config.advertise_addr.clone(),
            config.failover_policy,
            merged_peers,
            local_harnesses,
            self_platform,
            Arc::clone(&daemon_store),
        ));

        let persisted_building_models = load_meta_string_map(&daemon_store, "building_models_json");
        let persisted_telemetry_watch = daemon_store
            .get_meta("runtime:telemetry_watch_json")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<TelemetryWatchConfig>(&raw).ok())
            .map(TelemetryWatchConfig::clamped)
            .unwrap_or_default();
        let persisted_goal_director = daemon_store
            .get_meta("runtime:goal_director_config_json")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<GoalDirectorConfigDto>(&raw).ok())
            .map(GoalDirectorConfigDto::clamped)
            .unwrap_or_default();
        let persisted_inbox_steward = daemon_store
            .get_meta("runtime:inbox_steward_config_json")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<InboxStewardConfigDto>(&raw).ok())
            .map(InboxStewardConfigDto::clamped)
            .unwrap_or_default();

        // Resolve live LLM components or injected test overrides once (reused across fast resets).
        let ai_components = resolve_ai_components(
            config.enable_live_llm,
            overrides.categorizer,
            overrides.responder,
            overrides.organizer,
            overrides.composer,
            overrides.discoverer,
            overrides.system_ops,
            overrides.goal_director,
            overrides.human_trier,
            Arc::clone(&history),
            workers.clone(),
            persisted_building_models.clone(),
        );
        let llm_status = ai_components.llm_status.clone();
        let building_models_fallback = Arc::new(std::sync::RwLock::new(persisted_building_models));

        let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(registry.clone());
        let outbound_bus = OutboundChatBus::spawn_with_verifier(
            Arc::clone(&history),
            ai_components.composer.clone(),
            Some(verifier),
            config.outbound_batch_config,
        )
        .map_err(|e| RuntimeError::Internal(format!("spawn outbound bus: {e}")))?;

        let (events_tx, _) = broadcast::channel(4096);
        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let (agent_wake_tx, agent_wake_rx) = mpsc::unbounded_channel();

        let core = RuntimeCore {
            history: Arc::clone(&history),
            registry: registry.clone(),
            workers: workers.clone(),
            ingress,
            outbound_bus: outbound_bus.clone(),
            floor_tx,
            agent_wake_tx,
            burst_config: config.burst_config,
            checkpoint_interval_secs: config.checkpoint_interval_secs,
        };

        let mut ops_policy = config.ops_code_policy;
        if ops_policy.sandbox_root.is_none() {
            ops_policy.sandbox_root = resolved_sandbox_root.clone();
        }
        let ops_runner = OpsCodeRunner::new(
            identity.node_id.clone(),
            identity.label.clone(),
            ops_policy,
        );
        if let Some(auth) = overrides.ops_authorizer {
            ops_runner.attach_authorizer(auth);
        }
        let browser_data_dir = config
            .data_dir
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("anvil-agentd-browser"));
        let browser = BrowserRuntimeManager::new(
            identity.node_id.clone(),
            identity.label.clone(),
            browser_data_dir,
        );
        let artifact_root = config
            .data_dir
            .as_ref()
            .map(|d| d.join("artifacts"))
            .unwrap_or_else(|| std::env::temp_dir().join("anvil-agentd").join("artifacts"));
        let artifact_store = crate::artifacts::ProjectArtifactStore::new(
            artifact_root,
            anvil_projects::ProjectArtifactRetentionConfig::default(),
        );

        let persisted_sync_conflicts: HashMap<String, WorkspaceSyncConflictDto> = {
            let mut list = daemon_store
                .list_workspace_sync_conflicts(None)
                .unwrap_or_default();
            if list.is_empty()
                && let Ok(rebuilt) = daemon_store.rebuild_open_workspace_sync_conflicts_from_events()
                && !rebuilt.is_empty()
            {
                let _ = daemon_store.replace_workspace_sync_conflicts(&rebuilt);
                list = rebuilt;
            }
            list.into_iter()
                .map(|c| (c.conflict_id.clone(), c))
                .collect()
        };

        let runtime = Self {
            identity: identity.clone(),
            data_dir: config.data_dir,
            default_peer_port: config.default_peer_port,
            enable_live_llm: config.enable_live_llm,
            extra_capabilities: config.extra_capabilities,
            sandbox: sandbox_enabled,
            sandbox_root: resolved_sandbox_root,
            outbound_batch_config: config.outbound_batch_config,
            ai_components: ai_components.clone(),
            daemon_store,
            profiles,
            core: Arc::new(std::sync::RwLock::new(core)),
            lifecycle_lock: Arc::new(Mutex::new(())),
            leadership,
            mesh,
            peer_ops: Arc::new(std::sync::RwLock::new(None)),
            ops_runner,
            browser,
            artifact_store,
            events_tx,
            llm_status: llm_status.clone(),
            building_models_fallback,
            tasks: Arc::new(Mutex::new(Vec::new())),
            host_status_cache: Arc::new(Mutex::new(HashMap::new())),
            stack_drained_watermarks: Arc::new(Mutex::new(HashMap::new())),
            timer_last_fired: Arc::new(Mutex::new(HashMap::new())),
            in_flight_schedules: Arc::new(Mutex::new(HashSet::new())),
            chat_activity_cache: Arc::new(std::sync::RwLock::new(HashMap::new())),
            quota_cache: Arc::new(tokio::sync::RwLock::new(None)),
            per_node_quota_cache: Arc::new(tokio::sync::RwLock::new(None)),
            local_quota_cache: Arc::new(tokio::sync::RwLock::new(None)),
            quota_refresh_lock: Arc::new(Mutex::new(())),
            resource_cache: Arc::new(tokio::sync::RwLock::new(None)),
            resource_refresh_lock: Arc::new(Mutex::new(())),
            telemetry_watch_config: Arc::new(std::sync::RwLock::new(persisted_telemetry_watch)),
            goal_director_config: Arc::new(std::sync::RwLock::new(persisted_goal_director)),
            inbox_steward: crate::inbox_steward::InboxStewardCoordinator::new(
                persisted_inbox_steward,
                if config.enable_live_llm {
                    Some(
                        ai_components
                            .building_models
                            .as_ref()
                            .map(|bm| bm.effective_model_name(anvil_categorizer::SLOT_INBOX_STEWARD))
                            .unwrap_or_else(|| llm_status.model.clone()),
                    )
                } else {
                    None
                },
            ),
            last_user_activity_at: Arc::new(std::sync::RwLock::new(Utc::now())),
            goal_sweep_lock: Arc::new(Mutex::new(())),
            pending_builder_questions: Arc::new(Mutex::new(HashMap::new())),
            active_sessions: Arc::new(std::sync::RwLock::new(HashMap::new())),
            workspace_sync_conflicts: Arc::new(std::sync::RwLock::new(persisted_sync_conflicts)),
            burst_destinations: Arc::new(std::sync::RwLock::new(HashMap::new())),
            active_spans: Arc::new(std::sync::RwLock::new(HashMap::new())),
        };

        let (pipeline, final_organizer) = build_pipeline_on_existing_bus(
            &runtime,
            &identity.node_id,
            config.enable_live_llm,
            &ai_components,
            history,
            registry,
            workers,
            outbound_bus,
        );

        runtime.reconcile_stale_local_busy_threads_on_startup().await;
        if config.static_peers.is_empty()
            && runtime.leadership.is_leader_for_takeover_reconciliation()
        {
            runtime.reconcile_workers_on_leadership_takeover().await;
            runtime.reconcile_stale_pending_replies_and_emit();
        }

        // Idempotently seed built-in Shared Agent Hall profiles (`human-trier`, `videographer`)
        // before background event forwarders start so fresh daemons keep a clean 0-event log while
        // built-in profiles are immediately live in SQLite & `ProjectRegistry` (and hydrated into
        // Iso Studio via `ListAgentProfiles` on attach).
        if let Err(err) = runtime.registry().ensure_builtin_agent_profiles().await {
            tracing::warn!("failed seeding built-in Agent Hall profiles on startup: {err}");
        }
        if let Err(err) = runtime
            .registry()
            .ensure_builtin_backing_steward_contexts()
            .await
        {
            tracing::warn!(
                "failed seeding built-in backing suite steward context on startup: {err}"
            );
        }

        runtime
            .spawn_background_loops(
                burst_rx,
                floor_rx,
                agent_wake_rx,
                pipeline,
                final_organizer,
                config.checkpoint_interval_secs,
            )
            .await;

        if config.static_peers.is_empty() && runtime.leadership.is_writable_leader() {
            let _ = runtime.resume_failover_requeued_projects().await;
        }

        Ok(runtime)
    }

    pub fn identity(&self) -> &NodeIdentity {
        &self.identity
    }

    pub fn data_dir(&self) -> Option<&PathBuf> {
        self.data_dir.as_ref()
    }

    pub fn default_peer_port(&self) -> u16 {
        self.default_peer_port
    }

    pub fn store(&self) -> &Arc<DaemonStore> {
        &self.daemon_store
    }

    pub fn history(&self) -> Arc<dyn HistoryStore> {
        Arc::clone(&self.core.read().expect("runtime core lock").history)
    }

    pub fn registry(&self) -> ProjectRegistry {
        self.core.read().expect("runtime core lock").registry.clone()
    }

    pub fn workers(&self) -> WorkerRegistry {
        self.core.read().expect("runtime core lock").workers.clone()
    }

    pub fn artifact_store(&self) -> &crate::artifacts::ProjectArtifactStore {
        &self.artifact_store
    }

    pub fn building_models_snapshot(&self) -> BTreeMap<String, String> {
        if let Some(ref bm) = self.ai_components.building_models {
            bm.snapshot()
        } else {
            self.building_models_fallback
                .read()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }

    pub fn building_models_registry(&self) -> Option<BuildingModelRegistry> {
        self.ai_components.building_models.clone()
    }

    pub fn effective_building_model_name(&self, slot: &str) -> Option<String> {
        if let Some(ref bm) = self.ai_components.building_models {
            let name = bm.effective_model_name(slot);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        let fallback = self.building_models_snapshot();
        if let Some(ov) = fallback.get(slot)
            && !ov.trim().is_empty()
        {
            return Some(ov.clone());
        }
        if !self.llm_status.model.trim().is_empty() {
            Some(self.llm_status.model.clone())
        } else {
            None
        }
    }

    pub fn inbox_steward(&self) -> &crate::inbox_steward::InboxStewardCoordinator {
        &self.inbox_steward
    }

    pub fn inbox_steward_config(&self) -> InboxStewardConfigDto {
        self.inbox_steward.config()
    }

    pub fn update_inbox_steward_config(
        &self,
        config: InboxStewardConfigDto,
    ) -> InboxStewardConfigDto {
        let saved = self.inbox_steward.set_config(config);
        if let Ok(raw) = serde_json::to_string(&saved) {
            let _ = self
                .daemon_store
                .set_meta("runtime:inbox_steward_config_json", &raw);
        }
        let _ = self.emit_event(DaemonEvent::InboxStewardConfigUpdated {
            config: saved.clone(),
        });
        saved
    }

    /// Resolve a chat `pending_reply` AND atomically transition any linked open `question_prompts`
    /// rows so `/v1/chat/pending` and `question_prompts` never drift apart.
    pub(crate) fn resolve_pending_reply_with_linked_prompts(
        &self,
        message_id: &str,
        prompt_status: QuestionPromptStatus,
        resolved_by_actor: &str,
    ) -> Option<String> {
        let now = Utc::now();
        let dest = self
            .daemon_store
            .resolve_pending_reply(message_id)
            .ok()
            .flatten();
        if let Ok(linked) = self.daemon_store.resolve_question_prompts_for_message(
            message_id,
            prompt_status,
            resolved_by_actor,
            now,
        ) {
            for qp in linked {
                let d = qp
                    .destination
                    .clone()
                    .or_else(|| dest.clone())
                    .unwrap_or_else(|| "local_chat".to_string());
                let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                    destination: d,
                    prompt: qp,
                });
            }
        }
        dest
    }

    pub fn set_building_model(
        &self,
        slot: &str,
        model: Option<&str>,
    ) -> Result<BTreeMap<String, String>> {
        let Some(key) = normalize_building_model_slot(slot) else {
            return Err(RuntimeError::InvalidArgument(
                "building model slot must not be empty".to_string(),
            ));
        };
        let clean_model = model.map(str::trim).filter(|m| !m.is_empty());
        let updated = if let Some(ref bm) = self.ai_components.building_models {
            bm.set_override(&key, clean_model)
        } else {
            let mut guard = self
                .building_models_fallback
                .write()
                .unwrap_or_else(|e| e.into_inner());
            match clean_model {
                Some(m) => {
                    guard.insert(key, m.to_string());
                }
                None => {
                    guard.remove(&key);
                }
            }
            guard.clone()
        };
        if let Ok(mut guard) = self.building_models_fallback.write() {
            *guard = updated.clone();
        }
        save_meta_string_map(&self.daemon_store, "building_models_json", &updated);
        let _ = self.emit_event(DaemonEvent::BuildingModelsUpdated {
            models: updated.clone(),
        });
        Ok(updated)
    }

    pub fn outbound_bus(&self) -> OutboundChatBus {
        self.core
            .read()
            .expect("runtime core lock")
            .outbound_bus
            .clone()
    }

    fn ingress(&self) -> MessageIngress {
        self.core.read().expect("runtime core lock").ingress.clone()
    }

    pub(crate) fn floor_tx(&self) -> mpsc::UnboundedSender<ProjectFloorTrigger> {
        self.core.read().expect("runtime core lock").floor_tx.clone()
    }

    fn agent_wake_tx(&self) -> mpsc::UnboundedSender<AgentWakeRequest> {
        self.core
            .read()
            .expect("runtime core lock")
            .agent_wake_tx
            .clone()
    }

    pub fn burst_config(&self) -> BurstConfig {
        self.core
            .read()
            .expect("runtime core lock")
            .burst_config
            .clone()
    }

    pub fn checkpoint_interval_secs(&self) -> u64 {
        self.core
            .read()
            .expect("runtime core lock")
            .checkpoint_interval_secs
    }

    pub fn state_epoch(&self) -> u64 {
        self.daemon_store
            .get_meta("runtime:state_epoch")
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
    }

    fn set_state_epoch(&self, epoch: u64) {
        let _ = self
            .daemon_store
            .set_meta("runtime:state_epoch", &epoch.to_string());
    }

    fn bump_state_epoch(&self) -> u64 {
        let next = self.state_epoch().saturating_add(1);
        self.set_state_epoch(next);
        next
    }

    pub fn active_profile_info(&self) -> (String, String) {
        self.profiles.active_profile_info()
    }

    fn current_burst_snapshot(&self) -> BurstConfigSnapshot {
        let g = self.core.read().expect("runtime core lock");
        BurstConfigSnapshot {
            quiet_window_ms: g.burst_config.quiet_window.as_millis() as u64,
            max_window_ms: g.burst_config.max_window.as_millis() as u64,
            max_messages: g.burst_config.max_messages,
            checkpoint_interval_secs: g.checkpoint_interval_secs,
        }
    }

    fn apply_building_models_state(&self, models: BTreeMap<String, String>) -> BTreeMap<String, String> {
        if let Some(ref bm) = self.ai_components.building_models {
            bm.replace_all(models.clone());
        }
        if let Ok(mut guard) = self.building_models_fallback.write() {
            *guard = models.clone();
        }
        save_meta_string_map(&self.daemon_store, "building_models_json", &models);
        models
    }

    /// Fast summary of the currently active profile directly from live stores.
    pub async fn live_profile_summary(&self) -> ProfileStateSummary {
        let projects = self.registry().list_projects().await.unwrap_or_default();
        let mut work_item_count = 0usize;
        let mut open_work_item_count = 0usize;
        let mut kb_doc_count = 0usize;
        let mut agent_profile_count = self
            .registry()
            .store()
            .list_agent_profiles(&ProjectId::new(GLOBAL_AGENT_SCOPE))
            .await
            .map(|v| v.len())
            .unwrap_or(0);

        for p in &projects {
            if let Ok(items) = self.registry().store().list_work_items(&p.id).await {
                work_item_count += items.len();
                open_work_item_count += items
                    .iter()
                    .filter(|w| matches!(w.status, WorkItemStatus::Active | WorkItemStatus::Queued))
                    .count();
            }
            if let Ok(docs) = self.registry().kb().list_docs(&p.id).await {
                kb_doc_count += docs.len();
            }
            if let Ok(profs) = self.registry().store().list_agent_profiles(&p.id).await {
                agent_profile_count += profs.len();
            }
        }

        let message_count = self.history().count().await.unwrap_or(0) as usize;
        let chat_stack_count = self
            .history()
            .list_chat_stacks(0)
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let context_count = self
            .registry()
            .list_composable_contexts()
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let schedule_count = self
            .registry()
            .list_scheduled_tasks(None)
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let event_count = self.daemon_store.count_events().unwrap_or(0);

        ProfileStateSummary {
            project_count: projects.len(),
            work_item_count,
            open_work_item_count,
            message_count,
            chat_stack_count,
            kb_doc_count,
            context_count,
            agent_profile_count,
            schedule_count,
            event_count,
        }
    }

    /// Cleanly reset all conversational/project runtime state (messages, projects, work items,
    /// Markdown KB, active builders, burst crate, outbound bus, and event log) while preserving
    /// this daemon's `NodeId`, paired devices, notification hooks, and cluster topology.
    ///
    /// Automatically captures a verified recovery snapshot before wiping non-empty state (`ANV-01`).
    pub async fn reset_runtime(&self) -> Result<()> {
        let _ = self.reset_runtime_with_recovery().await?;
        Ok(())
    }

    /// Cleanly reset runtime state, returning the ID of the automatically captured pre-reset
    /// recovery snapshot (when live state was non-empty).
    pub async fn reset_runtime_with_recovery(&self) -> Result<Option<String>> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.reset_runtime_locked(true).await
    }

    async fn reset_runtime_locked(&self, emit_reset_event: bool) -> Result<Option<String>> {
        // ANV-01: Capture an automatic verified recovery snapshot before destroying non-empty live state.
        let mut recovery_snapshot_id: Option<String> = None;
        if emit_reset_event {
            let live = self.live_profile_summary().await;
            let has_state = live.message_count > 0
                || live.event_count > 0
                || live.project_count > 0
                || live.work_item_count > 0
                || live.kb_doc_count > 0
                || live.context_count > 0
                || live.schedule_count > 0;
            if has_state {
                let (active_id, active_name) = self.profiles.active_profile_info();
                let pre_reset_state = self.export_snapshot_inner().await?;
                let saved = self.profiles.save_snapshot(
                    Some(format!(
                        "Pre-Reset Recovery ({active_name}) · {}",
                        Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
                    )),
                    Some(format!(
                        "Automatic recovery snapshot captured before resetting profile '{active_name}' ({} msgs, {} events, {} projects)",
                        live.message_count, live.event_count, live.project_count
                    )),
                    vec!["auto-backup".to_string(), "pre-reset".to_string(), "recovery".to_string()],
                    active_id,
                    active_name,
                    pre_reset_state,
                )?;
                recovery_snapshot_id = Some(saved.id);
            }
        }

        let (old_ingress, old_outbound, old_registry, old_workers, burst_cfg, checkpoint_secs) = {
            let g = self.core.read().expect("runtime core lock");
            (
                g.ingress.clone(),
                g.outbound_bus.clone(),
                g.registry.clone(),
                g.workers.clone(),
                g.burst_config.clone(),
                g.checkpoint_interval_secs,
            )
        };

        // 1. Stop any running builders, ingress/outbound workers, and wiring tasks.
        if let Ok(projects) = old_registry.list_projects().await {
            for p in projects {
                let wid = p
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.clone())
                    .unwrap_or_else(WorkerId::local);
                let _ = old_workers
                    .abort(&p.id, &wid, p.properties.preferred_harness)
                    .await;
            }
        }
        let _ = old_ingress.shutdown().await;
        let _ = old_outbound.shutdown().await;
        {
            let mut tasks = self.tasks.lock().await;
            for h in tasks.drain(..) {
                h.abort();
            }
        }
        self.host_status_cache.lock().await.clear();
        self.browser.clear_handoffs().await;
        if let Ok(mut cache) = self.chat_activity_cache.write() {
            cache.clear();
        }
        if let Ok(mut conflicts) = self.workspace_sync_conflicts.write() {
            conflicts.clear();
        }

        // 2. Clear conversational ledger tables while keeping identity, paired devices, and hooks.
        self.daemon_store.clear_runtime_tables()?;

        // 3. Remove durable runtime DBs & Markdown KB before reopening clean stores.
        //    (Never touches git repo files or workspaces/ on disk.)
        if let Some(ref dir) = self.data_dir {
            for rel in [
                "messages.db",
                "messages.db-wal",
                "messages.db-shm",
                "projects.db",
                "projects.db-wal",
                "projects.db-shm",
            ] {
                let p = dir.join(rel);
                if p.exists() {
                    let _ = std::fs::remove_file(&p);
                }
            }
            let kb_projects = dir.join("projects");
            if kb_projects.exists() {
                let _ = std::fs::remove_dir_all(&kb_projects);
            }
        }

        let history: Arc<dyn HistoryStore> = match &self.data_dir {
            Some(dir) => Arc::new(
                SqliteHistoryStore::open(dir.join("messages.db"))
                    .map_err(|e| RuntimeError::Storage(format!("reopen messages.db: {e}")))?,
            ),
            None => Arc::new(InMemoryHistoryStore::new()),
        };
        let project_store: Arc<dyn ProjectStore> = match &self.data_dir {
            Some(dir) => Arc::new(
                SqliteProjectStore::open(dir.join("projects.db"))
                    .map_err(|e| RuntimeError::Storage(format!("reopen projects.db: {e}")))?,
            ),
            None => Arc::new(InMemoryProjectStore::new()),
        };
        let kb: Arc<dyn KnowledgeBase> = match &self.data_dir {
            Some(dir) => Arc::new(MarkdownKb::new(dir)),
            None => Arc::new(InMemoryKnowledgeBase::new()),
        };
        let git = Arc::new(LocalGitLogReader::new());
        let registry = ProjectRegistry::new(project_store, kb, git);
        let (ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history), burst_cfg.clone())
                .map_err(|e| RuntimeError::Internal(format!("respawn ingress: {e}")))?;

        let BuiltPipelineStack {
            outbound_bus,
            pipeline,
            final_organizer,
        } = build_pipeline_stack(
            self,
            &self.identity.node_id,
            self.enable_live_llm,
            self.outbound_batch_config,
            &self.ai_components,
            Arc::clone(&history),
            registry.clone(),
            old_workers.clone(),
        )?;
        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let (agent_wake_tx, agent_wake_rx) = mpsc::unbounded_channel();

        {
            let mut g = self.core.write().expect("runtime core lock");
            g.history = history;
            g.registry = registry;
            g.ingress = ingress;
            g.outbound_bus = outbound_bus;
            g.floor_tx = floor_tx;
            g.agent_wake_tx = agent_wake_tx;
        }

        {
            self.stack_drained_watermarks.lock().await.clear();
            self.timer_last_fired.lock().await.clear();
            self.in_flight_schedules.lock().await.clear();
            self.pending_builder_questions.lock().await.clear();
        }
        self.spawn_background_loops(
            burst_rx,
            floor_rx,
            agent_wake_rx,
            pipeline,
            final_organizer,
            checkpoint_secs,
        )
        .await;

        if emit_reset_event {
            let epoch = self.bump_state_epoch();
            let (active_id, active_name) = self.profiles.active_profile_info();
            let empty_snap = build_empty_snapshot(
                &self.identity.node_id,
                self.leadership.current_term(),
                epoch,
                Some(active_id.clone()),
                Some(active_name),
                Some(self.current_burst_snapshot()),
            );
            let _ = self.profiles.save_profile_state(&active_id, &empty_snap);
            let _ = self.emit_event(DaemonEvent::RuntimeReset);
            let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        }
        Ok(recovery_snapshot_id)
    }

    /// Atomically replace 100% of live Anvil runtime state with `snapshot` while holding
    /// `self.lifecycle_lock`. Pre-validates all records, stages disk hydration, and automatically
    /// rolls back to previous live state if restoration fails (`ANV-03`).
    async fn replace_runtime_state_locked(
        &self,
        snapshot: PeerRuntimeSnapshot,
        target_epoch: u64,
        loaded_notice: Option<(String, String, Option<String>, String)>,
    ) -> Result<()> {
        // 0. Verify completeness and pre-parse EVERY record strictly BEFORE mutating live state.
        verify_snapshot_completeness(&snapshot)?;
        let expected_msgs = snapshot.messages_json.len();
        let expected_events = snapshot.events.len();

        let mut parsed_msgs = Vec::with_capacity(expected_msgs);
        for (idx, v) in snapshot.messages_json.into_iter().enumerate() {
            let msg = serde_json::from_value::<StoredMessage>(v).map_err(|e| {
                RuntimeError::Storage(format!(
                    "snapshot message #{idx} failed validation (restoration aborted before mutation): {e}"
                ))
            })?;
            parsed_msgs.push(msg);
        }
        parsed_msgs.sort_by_key(|m| m.seq);

        let mut parsed_chats = Vec::with_capacity(snapshot.chat_stacks_json.len());
        for (idx, v) in snapshot.chat_stacks_json.into_iter().enumerate() {
            let cs = serde_json::from_value::<ChatStackSummary>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot chat_stack #{idx} invalid: {e}"))
            })?;
            parsed_chats.push(cs);
        }
        let mut parsed_projects = Vec::with_capacity(snapshot.projects_json.len());
        for (idx, v) in snapshot.projects_json.into_iter().enumerate() {
            let proj = serde_json::from_value::<Project>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot project #{idx} invalid: {e}"))
            })?;
            parsed_projects.push(proj);
        }
        let mut parsed_work_items = Vec::with_capacity(snapshot.work_items_json.len());
        for (idx, v) in snapshot.work_items_json.into_iter().enumerate() {
            let wi = serde_json::from_value::<WorkItem>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot work_item #{idx} invalid: {e}"))
            })?;
            parsed_work_items.push(wi);
        }
        let mut parsed_leases = Vec::with_capacity(snapshot.leases_json.len());
        for (idx, v) in snapshot.leases_json.into_iter().enumerate() {
            let lease = serde_json::from_value::<StackLease>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot lease #{idx} invalid: {e}"))
            })?;
            parsed_leases.push(lease);
        }
        let mut parsed_threads = Vec::with_capacity(snapshot.threads_json.len());
        for (idx, v) in snapshot.threads_json.into_iter().enumerate() {
            let thread = serde_json::from_value::<TrackedThread>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot thread #{idx} invalid: {e}"))
            })?;
            parsed_threads.push(thread);
        }
        let mut parsed_harness_events = Vec::with_capacity(snapshot.harness_events_json.len());
        for (idx, v) in snapshot.harness_events_json.into_iter().enumerate() {
            let he = serde_json::from_value::<HarnessEventRecord>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot harness_event #{idx} invalid: {e}"))
            })?;
            parsed_harness_events.push(he);
        }
        let mut parsed_agent_profiles = Vec::with_capacity(snapshot.agent_profiles_json.len());
        for (idx, v) in snapshot.agent_profiles_json.into_iter().enumerate() {
            let ap = serde_json::from_value::<AgentProfile>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot agent_profile #{idx} invalid: {e}"))
            })?;
            parsed_agent_profiles.push(ap);
        }
        let mut parsed_schedules = Vec::with_capacity(snapshot.schedules_json.len());
        for (idx, v) in snapshot.schedules_json.into_iter().enumerate() {
            let st = serde_json::from_value::<ScheduledTask>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot schedule #{idx} invalid: {e}"))
            })?;
            parsed_schedules.push(st);
        }
        let mut parsed_contexts = Vec::with_capacity(snapshot.composable_contexts_json.len());
        for (idx, v) in snapshot.composable_contexts_json.into_iter().enumerate() {
            let ctx = serde_json::from_value::<ComposableContext>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot composable_context #{idx} invalid: {e}"))
            })?;
            parsed_contexts.push(ctx);
        }
        let mut parsed_goals = Vec::with_capacity(snapshot.global_goals_json.len());
        for (idx, v) in snapshot.global_goals_json.into_iter().enumerate() {
            let goal = serde_json::from_value::<GlobalGoalDto>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot global_goal #{idx} invalid: {e}"))
            })?;
            parsed_goals.push(goal);
        }
        let mut parsed_dispatches = Vec::with_capacity(snapshot.goal_dispatches_json.len());
        for (idx, v) in snapshot.goal_dispatches_json.into_iter().enumerate() {
            let d = serde_json::from_value::<GoalDispatchDto>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot goal_dispatch #{idx} invalid: {e}"))
            })?;
            parsed_dispatches.push(d);
        }
        let mut parsed_qprompts = Vec::with_capacity(snapshot.question_prompts_json.len());
        for (idx, v) in snapshot.question_prompts_json.into_iter().enumerate() {
            let qp = serde_json::from_value::<StoredQuestionPromptRow>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot question_prompt #{idx} invalid: {e}"))
            })?;
            parsed_qprompts.push(qp);
        }
        let mut parsed_idem_keys = Vec::with_capacity(snapshot.idempotency_keys_json.len());
        for (idx, v) in snapshot.idempotency_keys_json.into_iter().enumerate() {
            let row = serde_json::from_value::<StoredIdempotencyRow>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot idempotency_key #{idx} invalid: {e}"))
            })?;
            parsed_idem_keys.push(row);
        }
        let mut parsed_checkpoints = Vec::with_capacity(snapshot.execution_checkpoints_json.len());
        for (idx, v) in snapshot.execution_checkpoints_json.into_iter().enumerate() {
            let cp = serde_json::from_value::<anvil_protocol::ExecutionCheckpointDto>(v).map_err(|e| {
                RuntimeError::Storage(format!("snapshot execution_checkpoint #{idx} invalid: {e}"))
            })?;
            parsed_checkpoints.push(cp);
        }
        let mut parsed_spans = Vec::with_capacity(snapshot.execution_spans_json.len());
        for v in snapshot.execution_spans_json {
            if let Ok(sp) = serde_json::from_value::<anvil_protocol::ExecutionSpanDto>(v) {
                parsed_spans.push(sp);
            }
        }
        let mut parsed_interventions = Vec::with_capacity(snapshot.interventions_json.len());
        for v in snapshot.interventions_json {
            if let Ok(iv) = serde_json::from_value::<anvil_protocol::InterventionRecordDto>(v) {
                parsed_interventions.push(iv);
            }
        }
        let mut parsed_placements = Vec::with_capacity(snapshot.placement_decisions_json.len());
        for v in snapshot.placement_decisions_json {
            if let Ok(pd) = serde_json::from_value::<anvil_protocol::PlacementDecisionRecordDto>(v) {
                parsed_placements.push(pd);
            }
        }
        let parsed_completion_notifs = snapshot.completion_notifications_json;
        let parsed_conflicts = snapshot.workspace_sync_conflicts;

        // 1. Stage new SQLite/KB stores BEFORE stopping/deleting live stores so any hydration failure
        //    leaves the currently active runtime 100% untouched.
        let staging_dir = if let Some(ref dir) = self.data_dir {
            let sdir = dir.join(format!(".restore-staging-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&sdir)?;
            Some(sdir)
        } else {
            None
        };

        let staged_hydration: Result<(Arc<dyn HistoryStore>, ProjectRegistry)> = async {
            let history: Arc<dyn HistoryStore> = match &staging_dir {
                Some(sdir) => Arc::new(
                    SqliteHistoryStore::open(sdir.join("messages.db"))
                        .map_err(|e| RuntimeError::Storage(format!("stage messages.db: {e}")))?,
                ),
                None => Arc::new(InMemoryHistoryStore::new()),
            };
            let project_store: Arc<dyn ProjectStore> = match &staging_dir {
                Some(sdir) => Arc::new(
                    SqliteProjectStore::open(sdir.join("projects.db"))
                        .map_err(|e| RuntimeError::Storage(format!("stage projects.db: {e}")))?,
                ),
                None => Arc::new(InMemoryProjectStore::new()),
            };
            let kb: Arc<dyn KnowledgeBase> = match &staging_dir {
                Some(sdir) => Arc::new(MarkdownKb::new(sdir)),
                None => Arc::new(InMemoryKnowledgeBase::new()),
            };
            let git = Arc::new(LocalGitLogReader::new());
            let registry = ProjectRegistry::new(project_store, kb, git);

            // Bulk-restore messages in one atomic transaction preserving exact `seq`.
            history
                .bulk_restore(parsed_msgs)
                .await
                .map_err(|e| RuntimeError::Storage(format!("restore messages: {e}")))?;
            let restored_msg_count = history
                .count()
                .await
                .map_err(|e| RuntimeError::Storage(format!("verify restored messages: {e}")))?;
            if restored_msg_count as usize != expected_msgs {
                return Err(RuntimeError::Storage(format!(
                    "restored message count mismatch: expected {expected_msgs}, got {restored_msg_count}"
                )));
            }
            for chat in parsed_chats {
                let title = if chat.title.trim().is_empty() {
                    None
                } else {
                    Some(chat.title.as_str())
                };
                history
                    .register_chat_stack(&chat.destination, title)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore chat_stack: {e}")))?;
            }
            for proj in parsed_projects {
                registry
                    .store()
                    .upsert_project(&proj)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore project: {e}")))?;
                registry
                    .kb()
                    .ensure_project_kb(&proj)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore project kb: {e}")))?;
            }
            for wi in parsed_work_items {
                registry
                    .store()
                    .upsert_work_item(&wi)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore work_item: {e}")))?;
            }
            for lease in parsed_leases {
                registry
                    .store()
                    .upsert_lease_replicated(&lease)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore lease: {e}")))?;
            }
            for thread in parsed_threads {
                registry
                    .store()
                    .upsert_thread(&thread)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore thread: {e}")))?;
            }
            registry
                .store()
                .upsert_harness_events_batch(&parsed_harness_events)
                .await
                .map_err(|e| RuntimeError::Storage(format!("restore harness_events: {e}")))?;
            for profile in parsed_agent_profiles {
                registry
                    .store()
                    .upsert_agent_profile(&profile)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore agent_profile: {e}")))?;
            }
            for task in parsed_schedules {
                registry
                    .store()
                    .upsert_scheduled_task(&task)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore schedule: {e}")))?;
            }
            for ctx in parsed_contexts {
                registry
                    .store()
                    .upsert_composable_context(&ctx)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore context: {e}")))?;
            }
            for (pid, wid) in snapshot.watermarks {
                registry
                    .store()
                    .set_stack_drain_watermark(&ProjectId::new(pid), &wid)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore watermark: {e}")))?;
            }
            for doc in snapshot.kb_docs {
                let pid = ProjectId::new(doc.project_id);
                registry
                    .kb()
                    .write_doc(&pid, &doc.slug, &doc.title, &doc.content)
                    .await
                    .map_err(|e| RuntimeError::Storage(format!("restore kb doc: {e}")))?;
            }
            Ok((history, registry))
        }
        .await;

        let (staged_history, staged_registry) = match staged_hydration {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(ref sdir) = staging_dir {
                    let _ = std::fs::remove_dir_all(sdir);
                }
                return Err(err);
            }
        };

        // 2. Capture rollback state for daemon.db tables before stopping live tasks & swapping files.
        let prev_events = {
            let mut evs = Vec::new();
            let mut after = 0u64;
            loop {
                let batch = self.daemon_store.all_events_after(after, 10_000)?;
                if batch.is_empty() {
                    break;
                }
                after = batch.last().map(|e| e.cursor.seq).unwrap_or(after);
                let done = batch.len() < 10_000;
                evs.extend(batch);
                if done {
                    break;
                }
            }
            evs
        };
        let prev_pending_replies = self.daemon_store.list_all_pending_replies()?;
        let prev_qprompts = self.daemon_store.list_all_question_prompts()?;
        let prev_idem_keys = self.daemon_store.list_all_idempotency_keys()?;
        let prev_goals = self.daemon_store.list_global_goals()?;
        let prev_dispatches = self.daemon_store.list_all_goal_dispatches()?;
        let prev_checkpoints = self.daemon_store.list_all_execution_checkpoints()?;
        let prev_conflicts = self.daemon_store.list_workspace_sync_conflicts(None)?;

        let (old_ingress, old_outbound, old_registry, old_workers, default_burst, default_chk) = {
            let g = self.core.read().expect("runtime core lock");
            (
                g.ingress.clone(),
                g.outbound_bus.clone(),
                g.registry.clone(),
                g.workers.clone(),
                g.burst_config.clone(),
                g.checkpoint_interval_secs,
            )
        };

        // 3. Stop running builders, ingress/outbound buses, and background loops.
        if let Ok(projects) = old_registry.list_projects().await {
            for p in projects {
                let wid = p
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.clone())
                    .unwrap_or_else(WorkerId::local);
                let _ = old_workers
                    .abort(&p.id, &wid, p.properties.preferred_harness)
                    .await;
            }
        }
        let _ = old_ingress.shutdown().await;
        let _ = old_outbound.shutdown().await;
        {
            let mut tasks = self.tasks.lock().await;
            for h in tasks.drain(..) {
                h.abort();
            }
        }
        self.host_status_cache.lock().await.clear();
        self.browser.clear_handoffs().await;
        if let Ok(mut cache) = self.chat_activity_cache.write() {
            cache.clear();
        }
        if let Ok(mut conflicts) = self.workspace_sync_conflicts.write() {
            conflicts.clear();
        }

        // Drop staged handles before moving staged SQLite files on disk.
        let (history, registry, rollback_dir) = if let (Some(dir), Some(sdir)) =
            (&self.data_dir, &staging_dir)
        {
            drop(staged_history);
            drop(staged_registry);
            let rdir = dir.join(format!(".restore-rollback-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&rdir)?;
            let move_files = |src_root: &std::path::Path, dst_root: &std::path::Path| -> std::io::Result<()> {
                for rel in [
                    "messages.db",
                    "messages.db-wal",
                    "messages.db-shm",
                    "projects.db",
                    "projects.db-wal",
                    "projects.db-shm",
                    "projects",
                ] {
                    let src = src_root.join(rel);
                    let dst = dst_root.join(rel);
                    if src.exists() {
                        if dst.exists() {
                            if dst.is_dir() {
                                let _ = std::fs::remove_dir_all(&dst);
                            } else {
                                let _ = std::fs::remove_file(&dst);
                            }
                        }
                        std::fs::rename(&src, &dst)?;
                    }
                }
                Ok(())
            };
            move_files(dir, &rdir)?;
            if let Err(swap_err) = move_files(sdir, dir) {
                let _ = move_files(&rdir, dir);
                let _ = std::fs::remove_dir_all(&rdir);
                let _ = std::fs::remove_dir_all(sdir);
                return Err(RuntimeError::Storage(format!(
                    "atomic snapshot swap failed (previous state restored): {swap_err}"
                )));
            }
            let _ = std::fs::remove_dir_all(sdir);

            let open_res: Result<(Arc<dyn HistoryStore>, ProjectRegistry)> = (|| {
                let h: Arc<dyn HistoryStore> = Arc::new(
                    SqliteHistoryStore::open(dir.join("messages.db"))
                        .map_err(|e| RuntimeError::Storage(format!("reopen messages.db: {e}")))?,
                );
                let ps: Arc<dyn ProjectStore> = Arc::new(
                    SqliteProjectStore::open(dir.join("projects.db"))
                        .map_err(|e| RuntimeError::Storage(format!("reopen projects.db: {e}")))?,
                );
                let kb: Arc<dyn KnowledgeBase> = Arc::new(MarkdownKb::new(dir));
                let git = Arc::new(LocalGitLogReader::new());
                Ok((h, ProjectRegistry::new(ps, kb, git)))
            })();
            match open_res {
                Ok((h, reg)) => (h, reg, Some(rdir)),
                Err(open_err) => {
                    let _ = move_files(&rdir, dir);
                    let _ = std::fs::remove_dir_all(&rdir);
                    return Err(open_err);
                }
            }
        } else {
            (staged_history, staged_registry, None)
        };

        // 4. Hydrate daemon_store tables (rolling back everything cleanly if any error occurs).
        let daemon_restore_res: Result<()> = (|| {
            self.daemon_store.clear_runtime_tables()?;
            let _ = self.daemon_store.insert_replicated_events_batch(&snapshot.events)?;
            let restored_ev_count = self.daemon_store.count_events()?;
            if restored_ev_count != expected_events {
                return Err(RuntimeError::Storage(format!(
                    "restored event count mismatch: expected {expected_events}, got {restored_ev_count}"
                )));
            }
            for pending in snapshot.pending_replies {
                self.daemon_store.upsert_pending_reply(&pending)?;
            }
            for qp_row in parsed_qprompts {
                self.daemon_store
                    .upsert_question_prompt(&qp_row.prompt, qp_row.message_id.as_deref())?;
            }
            self.daemon_store.restore_idempotency_keys(&parsed_idem_keys)?;
            self.daemon_store.replace_global_goals(&parsed_goals)?;
            self.daemon_store.replace_goal_dispatches(&parsed_dispatches)?;
            for cp in &parsed_checkpoints {
                self.daemon_store.upsert_execution_checkpoint(cp)?;
            }
            for sp in &parsed_spans {
                self.daemon_store.upsert_execution_span(sp)?;
            }
            for iv in &parsed_interventions {
                self.daemon_store.upsert_intervention(iv)?;
            }
            for pd in &parsed_placements {
                self.daemon_store.insert_placement_decision(pd)?;
            }
            for notif in &parsed_completion_notifs {
                if let (Some(pid), Some(wid)) = (
                    notif.get("project_id").and_then(|v| v.as_str()),
                    notif.get("work_item_id").and_then(|v| v.as_str()),
                ) {
                    let mid = notif.get("message_id").and_then(|v| v.as_str());
                    let ts = notif
                        .get("delivered_at")
                        .and_then(|v| v.as_str())
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(Utc::now);
                    let _ = self
                        .daemon_store
                        .record_completion_notification(pid, wid, mid, ts);
                }
            }
            let effective_conflicts = if parsed_conflicts.is_empty() {
                self.daemon_store
                    .rebuild_open_workspace_sync_conflicts_from_events()
                    .unwrap_or_default()
            } else {
                parsed_conflicts.clone()
            };
            self.daemon_store
                .replace_workspace_sync_conflicts(&effective_conflicts)?;
            if let Ok(mut map) = self.workspace_sync_conflicts.write() {
                map.clear();
                for conflict in &effective_conflicts {
                    map.insert(conflict.conflict_id.clone(), conflict.clone());
                }
            }
            Ok(())
        })();

        if let Err(daemon_err) = daemon_restore_res {
            let _ = self.daemon_store.clear_runtime_tables();
            let _ = self.daemon_store.insert_replicated_events_batch(&prev_events);
            for p in prev_pending_replies {
                let _ = self.daemon_store.upsert_pending_reply(&p);
            }
            for qp in prev_qprompts {
                let _ = self
                    .daemon_store
                    .upsert_question_prompt(&qp.prompt, qp.message_id.as_deref());
            }
            let _ = self.daemon_store.restore_idempotency_keys(&prev_idem_keys);
            let _ = self.daemon_store.replace_global_goals(&prev_goals);
            let _ = self.daemon_store.replace_goal_dispatches(&prev_dispatches);
            for cp in &prev_checkpoints {
                let _ = self.daemon_store.upsert_execution_checkpoint(cp);
            }
            if let Ok(mut map) = self.workspace_sync_conflicts.write() {
                map.clear();
                for conflict in &prev_conflicts {
                    let _ = self.daemon_store.upsert_workspace_sync_conflict(conflict);
                    map.insert(conflict.conflict_id.clone(), conflict.clone());
                }
            }
            drop(history);
            drop(registry);
            if let (Some(dir), Some(rdir)) = (&self.data_dir, &rollback_dir) {
                for rel in [
                    "messages.db",
                    "messages.db-wal",
                    "messages.db-shm",
                    "projects.db",
                    "projects.db-wal",
                    "projects.db-shm",
                    "projects",
                ] {
                    let cur = dir.join(rel);
                    if cur.exists() {
                        if cur.is_dir() {
                            let _ = std::fs::remove_dir_all(&cur);
                        } else {
                            let _ = std::fs::remove_file(&cur);
                        }
                    }
                    let bak = rdir.join(rel);
                    if bak.exists() {
                        let _ = std::fs::rename(&bak, &cur);
                    }
                }
                let _ = std::fs::remove_dir_all(rdir);
            }
            let prev_history: Arc<dyn HistoryStore> = match &self.data_dir {
                Some(dir) => Arc::new(
                    SqliteHistoryStore::open(dir.join("messages.db")).unwrap_or_else(|_| {
                        SqliteHistoryStore::in_memory().expect("fallback history")
                    }),
                ),
                None => self.history(),
            };
            let prev_reg = match &self.data_dir {
                Some(dir) => {
                    let ps: Arc<dyn ProjectStore> = Arc::new(
                        SqliteProjectStore::open(dir.join("projects.db")).unwrap_or_else(|_| {
                            SqliteProjectStore::in_memory().expect("fallback projects")
                        }),
                    );
                    ProjectRegistry::new(
                        ps,
                        Arc::new(MarkdownKb::new(dir)),
                        Arc::new(LocalGitLogReader::new()),
                    )
                }
                None => old_registry.clone(),
            };
            if let Ok((rb_ingress, rb_burst_rx)) =
                MessageIngress::spawn(Arc::clone(&prev_history), default_burst.clone())
                && let Ok(rb_stack) = build_pipeline_stack(
                    self,
                    &self.identity.node_id,
                    self.enable_live_llm,
                    self.outbound_batch_config,
                    &self.ai_components,
                    Arc::clone(&prev_history),
                    prev_reg.clone(),
                    old_workers.clone(),
                )
            {
                let (ftx, frx) = mpsc::unbounded_channel();
                let (atx, arx) = mpsc::unbounded_channel();
                {
                    let mut g = self.core.write().expect("runtime core lock");
                    g.history = prev_history;
                    g.registry = prev_reg;
                    g.ingress = rb_ingress;
                    g.outbound_bus = rb_stack.outbound_bus;
                    g.floor_tx = ftx;
                    g.agent_wake_tx = atx;
                }
                self.spawn_background_loops(
                    rb_burst_rx,
                    frx,
                    arx,
                    rb_stack.pipeline,
                    rb_stack.final_organizer,
                    default_chk,
                )
                .await;
            }
            return Err(RuntimeError::Storage(format!(
                "snapshot restoration failed and rolled back cleanly to previous state: {daemon_err}"
            )));
        }

        if let Some(ref rdir) = rollback_dir {
            let _ = std::fs::remove_dir_all(rdir);
        }

        let next_gd_cfg = snapshot
            .goal_director_config
            .unwrap_or_default()
            .clamped();
        let _ = self.update_goal_director_config(next_gd_cfg);

        // 5. Restore building models & burst config.
        let restored_models = self.apply_building_models_state(snapshot.building_models);
        let (next_burst, next_chk) = match snapshot.burst_config {
            Some(bc) => {
                let candidate = BurstConfig {
                    quiet_window: Duration::from_millis(bc.quiet_window_ms),
                    max_window: Duration::from_millis(bc.max_window_ms),
                    max_messages: bc.max_messages,
                };
                if candidate.validate().is_ok() {
                    (candidate, bc.checkpoint_interval_secs)
                } else {
                    (default_burst, default_chk)
                }
            }
            None => (default_burst, default_chk),
        };

        let (ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history), next_burst.clone())
                .map_err(|e| RuntimeError::Internal(format!("respawn ingress: {e}")))?;

        let BuiltPipelineStack {
            outbound_bus,
            pipeline,
            final_organizer,
        } = build_pipeline_stack(
            self,
            &self.identity.node_id,
            self.enable_live_llm,
            self.outbound_batch_config,
            &self.ai_components,
            Arc::clone(&history),
            registry.clone(),
            old_workers.clone(),
        )?;
        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let (agent_wake_tx, agent_wake_rx) = mpsc::unbounded_channel();

        {
            let mut g = self.core.write().expect("runtime core lock");
            g.history = history;
            g.registry = registry;
            g.ingress = ingress;
            g.outbound_bus = outbound_bus;
            g.floor_tx = floor_tx;
            g.agent_wake_tx = agent_wake_tx;
            g.burst_config = next_burst.clone();
            g.checkpoint_interval_secs = next_chk;
        }

        self.stack_drained_watermarks.lock().await.clear();
        self.timer_last_fired.lock().await.clear();
        self.in_flight_schedules.lock().await.clear();
        self.pending_builder_questions.lock().await.clear();
        self.set_state_epoch(target_epoch);

        self.spawn_background_loops(
            burst_rx,
            floor_rx,
            agent_wake_rx,
            pipeline,
            final_organizer,
            next_chk,
        )
        .await;
        self.refresh_workspace_host_statuses().await;

        let _ = self.emit_event(DaemonEvent::BuildingModelsUpdated {
            models: restored_models,
        });
        let _ = self.emit_event(DaemonEvent::BurstConfigUpdated {
            quiet_window_ms: next_burst.quiet_window.as_millis() as u64,
            max_window_ms: next_burst.max_window.as_millis() as u64,
            max_messages: next_burst.max_messages,
            checkpoint_interval_secs: next_chk,
        });
        if let Some((active_profile_id, active_profile_name, restored_snapshot_id, reason)) =
            loaded_notice
        {
            let _ = self.emit_event(DaemonEvent::RuntimeStateLoaded {
                active_profile_id,
                active_profile_name,
                state_epoch: target_epoch,
                restored_snapshot_id,
                reason,
            });
        }
        Ok(())
    }

    // --- Runtime Profiles & Immutable Snapshots ---

    pub async fn list_profiles(&self) -> Result<ProfileCatalogDto> {
        let live_summary = self.live_profile_summary().await;
        Ok(self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary)))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_profile(
        &self,
        name: String,
        description: Option<String>,
        tags: Vec<String>,
        seed_mode: ProfileSeedMode,
        source_profile_id: Option<String>,
        source_snapshot_id: Option<String>,
        switch_immediately: bool,
    ) -> Result<(RuntimeProfileDto, ProfileCatalogDto)> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let term = self.leadership.current_term();
        let epoch = self.state_epoch();
        let burst_snap = Some(self.current_burst_snapshot());
        let (active_id, _active_name) = self.profiles.active_profile_info();

        let (initial_state, origin_snapshot_id, origin_profile_id) = match seed_mode {
            ProfileSeedMode::Blank => (
                build_empty_snapshot(
                    &self.identity.node_id,
                    term,
                    epoch,
                    None,
                    None,
                    burst_snap,
                ),
                None,
                None,
            ),
            ProfileSeedMode::SeededFixtures => (
                build_seeded_fixtures_snapshot(
                    &self.identity.node_id,
                    term,
                    epoch,
                    None,
                    None,
                    burst_snap,
                ),
                None,
                None,
            ),
            ProfileSeedMode::CloneCurrent => {
                let live = self.export_snapshot_inner().await?;
                (live, None, Some(active_id.clone()))
            }
            ProfileSeedMode::CloneProfile => {
                let src_id = source_profile_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(active_id.as_str())
                    .to_string();
                let state = if src_id == active_id {
                    self.export_snapshot_inner().await?
                } else {
                    if self.profiles.get_profile(&src_id).is_none() {
                        return Err(RuntimeError::NotFound(format!(
                            "source profile '{src_id}' not found"
                        )));
                    }
                    self.profiles
                        .load_profile_state(&src_id)?
                        .unwrap_or_else(|| {
                            build_empty_snapshot(
                                &self.identity.node_id,
                                term,
                                epoch,
                                Some(src_id.clone()),
                                None,
                                burst_snap,
                            )
                        })
                };
                (state, None, Some(src_id))
            }
            ProfileSeedMode::FromSnapshot => {
                let snap_id = source_snapshot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RuntimeError::InvalidArgument(
                            "source_snapshot_id is required for seed_mode='from_snapshot'"
                                .to_string(),
                        )
                    })?
                    .to_string();
                let stored = self.profiles.load_snapshot(&snap_id)?;
                (stored.state, Some(snap_id), Some(stored.meta.source_profile_id))
            }
        };

        let created = self.profiles.create_profile(
            name,
            description.unwrap_or_default(),
            tags,
            origin_snapshot_id,
            origin_profile_id,
            initial_state,
        )?;

        if switch_immediately {
            self.switch_profile_locked(&created.id).await?;
        } else {
            let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        }

        let live_summary = self.live_profile_summary().await;
        let catalog = self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary));
        let refreshed = catalog
            .profiles
            .iter()
            .find(|p| p.id == created.id)
            .cloned()
            .unwrap_or(created);
        Ok((refreshed, catalog))
    }

    pub async fn switch_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.switch_profile_locked(profile_id).await?;
        let live_summary = self.live_profile_summary().await;
        Ok(self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary)))
    }

    async fn switch_profile_locked(&self, target_profile_id: &str) -> Result<()> {
        let (current_id, _current_name) = self.profiles.active_profile_info();
        if current_id == target_profile_id {
            return Ok(());
        }
        let target_meta = self.profiles.get_profile(target_profile_id).ok_or_else(|| {
            RuntimeError::NotFound(format!("profile '{target_profile_id}' not found"))
        })?;

        // 1. Auto-checkpoint the outgoing active profile and verify completeness BEFORE switching (`ANV-03`).
        let outgoing_snapshot = self.export_snapshot_inner().await?;
        verify_snapshot_completeness(&outgoing_snapshot)?;
        self.profiles
            .save_profile_state(&current_id, &outgoing_snapshot)?;

        // 2. Load and verify the target profile's saved runtime state (or clean empty snapshot if brand-new).
        let target_epoch = self.state_epoch().saturating_add(1);
        let mut target_state = self
            .profiles
            .load_profile_state(&target_meta.id)?
            .unwrap_or_else(|| {
                build_empty_snapshot(
                    &self.identity.node_id,
                    self.leadership.current_term(),
                    target_epoch,
                    Some(target_meta.id.clone()),
                    Some(target_meta.name.clone()),
                    Some(self.current_burst_snapshot()),
                )
            });
        verify_snapshot_completeness(&target_state)?;
        target_state.state_epoch = target_epoch;
        target_state.active_profile_id = Some(target_meta.id.clone());
        target_state.active_profile_name = Some(target_meta.name.clone());

        // 3. Atomically swap runtime state FIRST, and only update `index.json` active profile AFTER
        //    swap succeeds so failed switches never leave `index.json` pointing to a broken profile.
        self.replace_runtime_state_locked(
            target_state,
            target_epoch,
            Some((
                target_meta.id.clone(),
                target_meta.name.clone(),
                None,
                "profile_switched".to_string(),
            )),
        )
        .await?;
        self.profiles.set_active_profile(&target_meta.id)?;
        Ok(())
    }

    pub async fn update_profile(
        &self,
        profile_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeProfileDto> {
        let mut updated = self
            .profiles
            .update_profile(profile_id, name, description, tags)?;
        if updated.is_active {
            updated.summary = self.live_profile_summary().await;
        }
        let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        Ok(updated)
    }

    pub async fn delete_profile(&self, profile_id: &str) -> Result<ProfileCatalogDto> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let removed = self.profiles.delete_profile(profile_id)?;
        if !removed {
            return Err(RuntimeError::NotFound(format!(
                "profile '{profile_id}' not found"
            )));
        }
        let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        let live_summary = self.live_profile_summary().await;
        Ok(self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary)))
    }

    /// Capture an immutable, reusable snapshot (full or incremental delta) of the currently active
    /// profile's complete Anvil runtime state without interrupting running state (`ANV-03`).
    pub async fn capture_snapshot(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
    ) -> Result<RuntimeSnapshotDto> {
        self.capture_snapshot_with_options(name, description, tags, false, None)
            .await
    }

    pub async fn capture_snapshot_with_options(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
        incremental: bool,
        base_snapshot_id: Option<String>,
    ) -> Result<RuntimeSnapshotDto> {
        let (active_id, active_name) = self.profiles.active_profile_info();
        let state = self.export_snapshot().await?;
        let _ = self.profiles.save_profile_state(&active_id, &state);
        let meta = self.profiles.save_snapshot_with_options(
            name,
            description,
            tags,
            active_id,
            active_name,
            state,
            incremental,
            base_snapshot_id,
        )?;
        let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        Ok(meta)
    }

    /// Revisit (restore) an immutable saved snapshot into the currently active profile.
    /// Verifies integrity, captures mandatory recovery backup when requested, swaps atomically,
    /// and updates the active profile checkpoint only AFTER restoration succeeds (`ANV-03`).
    pub async fn restore_snapshot(
        &self,
        snapshot_id: &str,
        backup_current: bool,
    ) -> Result<ProfileCatalogDto> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let stored = self.profiles.load_snapshot(snapshot_id)?;
        verify_snapshot_completeness(&stored.state)?;
        let (active_id, active_name) = self.profiles.active_profile_info();

        if backup_current {
            let current_state = self.export_snapshot_inner().await?;
            self.profiles.save_snapshot(
                Some(format!("Auto-backup ({active_name}) before {}", stored.meta.name)),
                Some(format!(
                    "Automatic safety backup captured before revisiting snapshot '{}'",
                    stored.meta.id
                )),
                vec!["auto-backup".to_string(), "recovery".to_string()],
                active_id.clone(),
                active_name.clone(),
                current_state,
            )?;
        }

        let target_epoch = self.state_epoch().saturating_add(1);
        let mut next_state = stored.state;
        next_state.state_epoch = target_epoch;
        next_state.active_profile_id = Some(active_id.clone());
        next_state.active_profile_name = Some(active_name.clone());

        let checkpoint_copy = next_state.clone();
        self.replace_runtime_state_locked(
            next_state,
            target_epoch,
            Some((
                active_id.clone(),
                active_name,
                Some(stored.meta.id.clone()),
                "snapshot_restored".to_string(),
            )),
        )
        .await?;
        self.profiles
            .save_profile_state(&active_id, &checkpoint_copy)?;

        let live_summary = self.live_profile_summary().await;
        Ok(self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary)))
    }

    pub async fn update_snapshot(
        &self,
        snapshot_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeSnapshotDto> {
        let updated = self
            .profiles
            .update_snapshot(snapshot_id, name, description, tags)?;
        let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        Ok(updated)
    }

    pub async fn delete_snapshot(&self, snapshot_id: &str) -> Result<ProfileCatalogDto> {
        let removed = self.profiles.delete_snapshot(snapshot_id)?;
        if !removed {
            return Err(RuntimeError::NotFound(format!(
                "snapshot '{snapshot_id}' not found"
            )));
        }
        let _ = self.emit_event(DaemonEvent::ProfilesCatalogChanged);
        let live_summary = self.live_profile_summary().await;
        Ok(self
            .profiles
            .list_catalog(self.state_epoch(), Some(live_summary)))
    }

    /// Live-update the daemon's `MessageIngress` burst window and periodic checkpoint interval
    /// without losing messages, projects, or paired clients.
    pub async fn update_burst_config(
        &self,
        burst_config: BurstConfig,
        checkpoint_interval_secs: Option<u64>,
    ) -> Result<(BurstConfig, u64)> {
        burst_config
            .validate()
            .map_err(|e| RuntimeError::InvalidArgument(e.to_string()))?;
        let _lifecycle = self.lifecycle_lock.lock().await;

        let (old_ingress, history, registry, workers, outbound_bus, prev_chk) = {
            let g = self.core.read().expect("runtime core lock");
            (
                g.ingress.clone(),
                Arc::clone(&g.history),
                g.registry.clone(),
                g.workers.clone(),
                g.outbound_bus.clone(),
                g.checkpoint_interval_secs,
            )
        };
        let next_chk = checkpoint_interval_secs.unwrap_or(prev_chk);

        let _ = old_ingress.shutdown().await;
        {
            let mut tasks = self.tasks.lock().await;
            for h in tasks.drain(..) {
                h.abort();
            }
        }

        let (new_ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history), burst_config.clone())
                .map_err(|e| RuntimeError::Internal(format!("respawn ingress: {e}")))?;

        let (pipeline, final_organizer) = build_pipeline_on_existing_bus(
            self,
            &self.identity.node_id,
            self.enable_live_llm,
            &self.ai_components,
            Arc::clone(&history),
            registry.clone(),
            workers.clone(),
            outbound_bus.clone(),
        );
        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let (agent_wake_tx, agent_wake_rx) = mpsc::unbounded_channel();

        {
            let mut g = self.core.write().expect("runtime core lock");
            g.ingress = new_ingress;
            g.floor_tx = floor_tx;
            g.agent_wake_tx = agent_wake_tx;
            g.burst_config = burst_config.clone();
            g.checkpoint_interval_secs = next_chk;
        }

        self.spawn_background_loops(
            burst_rx,
            floor_rx,
            agent_wake_rx,
            pipeline,
            final_organizer,
            next_chk,
        )
        .await;

        let _ = self.emit_event(DaemonEvent::BurstConfigUpdated {
            quiet_window_ms: burst_config.quiet_window.as_millis() as u64,
            max_window_ms: burst_config.max_window.as_millis() as u64,
            max_messages: burst_config.max_messages,
            checkpoint_interval_secs: next_chk,
        });
        Ok((burst_config, next_chk))
    }

    pub fn leadership(&self) -> &Arc<LeadershipController> {
        &self.leadership
    }

    pub fn mesh(&self) -> &Arc<dyn MeshNetworkAdapter> {
        &self.mesh
    }

    /// Attach the live peer networking implementation (`PeerMeshManager` in `anvil-agentd`) so
    /// the System Ops primitive gate and RPC handlers can actively probe, discover, and connect peers.
    pub fn attach_peer_ops(&self, ops: Arc<dyn PeerOpsPort>) {
        if let Ok(mut guard) = self.peer_ops.write() {
            *guard = Some(ops);
        }
    }

    pub fn peer_ops(&self) -> Option<Arc<dyn PeerOpsPort>> {
        self.peer_ops.read().ok().and_then(|g| g.clone())
    }

    /// Build the canonical [`ProjectSystemOpsPort`] bridge connecting a Project Manager
    /// directly to `ops_agent` (`lane_ops`) for autonomous sync or async return-packet delegation.
    pub fn project_system_ops_bridge(
        &self,
        ops_agent: Arc<dyn SystemOpsAgent>,
    ) -> Arc<dyn ProjectSystemOpsPort> {
        Arc::new(RuntimeProjectSystemOpsBridge {
            runtime: self.clone(),
            ops_agent,
            recent_async_packets: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }

    /// Build the canonical [`ProjectHumanTrierPort`] bridge connecting a Project Manager
    /// directly to `trier_agent` (`human_trier`) for async Feedback Packet or sync QA testing.
    pub fn project_human_trier_bridge(
        &self,
        trier_agent: Arc<dyn HumanTrierAgent>,
    ) -> Arc<dyn ProjectHumanTrierPort> {
        Arc::new(RuntimeProjectHumanTrierBridge::new(
            self.clone(),
            trier_agent,
        ))
    }

    pub fn ops_runner(&self) -> &OpsCodeRunner {
        &self.ops_runner
    }

    pub fn is_sandbox(&self) -> bool {
        self.sandbox
    }

    pub fn sandbox_root(&self) -> Option<&std::path::Path> {
        self.sandbox_root.as_deref()
    }

    /// Enforce this node's Sandbox Root confinement boundary whenever running in Sandbox mode.
    /// On regular (non-sandbox) nodes, returns `raw` unchanged.
    pub fn enforce_sandbox_path_if_enabled(&self, raw: &str) -> std::result::Result<String, String> {
        let Some(root) = self.sandbox_root.as_deref() else {
            return Ok(raw.to_string());
        };
        crate::ops_code::enforce_sandbox_path(root, raw).map(|p| p.to_string_lossy().to_string())
    }

    pub fn browser(&self) -> &BrowserRuntimeManager {
        &self.browser
    }

    /// Resolve a target node selector (`None`/`"local"`, node_id, or peer label) into
    /// `(node_id, label, is_local)`.
    pub async fn resolve_browser_target_node(
        &self,
        target_node: Option<&str>,
    ) -> std::result::Result<(NodeId, String, bool), String> {
        let sel = target_node.map(str::trim).filter(|s| !s.is_empty());
        let Some(token) = sel else {
            return Ok((
                self.identity.node_id.clone(),
                self.identity.label.clone(),
                true,
            ));
        };
        if token.eq_ignore_ascii_case("local")
            || token.eq_ignore_ascii_case(self.identity.node_id.as_str())
            || token.eq_ignore_ascii_case(&self.identity.label)
        {
            return Ok((
                self.identity.node_id.clone(),
                self.identity.label.clone(),
                true,
            ));
        }
        let cluster = self.cluster_status().await;
        if let Some(peer) = cluster.peers.iter().find(|p| {
            p.label.eq_ignore_ascii_case(token)
                || p.node_id.as_str().eq_ignore_ascii_case(token)
                || p.advertise_addr.trim_end_matches('/') == token.trim_end_matches('/')
        }) {
            if !peer.online {
                return Err(format!(
                    "target peer '{}' ({}) is currently offline",
                    peer.label, peer.node_id
                ));
            }
            return Ok((peer.node_id.clone(), peer.label.clone(), false));
        }
        Err(format!(
            "unknown target node '{token}' (available: local '{}'{})",
            self.identity.label,
            if cluster.peers.is_empty() {
                String::new()
            } else {
                format!(
                    ", peers: {}",
                    cluster
                        .peers
                        .iter()
                        .map(|p| p.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        ))
    }

    /// Execute one [`PeerBrowserRpcRequest`] on either the local node or a targeted online peer.
    pub async fn call_browser_rpc_on_node(
        &self,
        target_node: Option<&str>,
        request: PeerBrowserRpcRequest,
    ) -> std::result::Result<(NodeId, String, PeerBrowserRpcResponse), String> {
        let (node_id, node_label, is_local) = self.resolve_browser_target_node(target_node).await?;
        let resp = if is_local {
            self.browser.handle_local_rpc(request).await
        } else if let Some(ops) = self.peer_ops() {
            ops.call_peer_browser_rpc(node_id.as_str(), &node_label, request)
                .await
        } else {
            PeerBrowserRpcResponse::Error {
                message: format!(
                    "PeerMeshManager browser RPC bridge is not attached on this standalone runtime (target '{node_label}')"
                ),
            }
        };
        Ok((node_id, node_label, resp))
    }

    /// Inspect a project's live filesystem tree + git worktrees on either the local node or a
    /// targeted online peer node (`POST /v1/peer/fs/tree`).
    pub async fn inspect_workspace_fs_tree(
        &self,
        project_id: &ProjectId,
        worker_id: Option<&str>,
        workspace_path: Option<&str>,
        worktree_path: Option<&str>,
        include_worktrees: bool,
    ) -> std::result::Result<PeerFsTreeResponse, WireError> {
        let (target_wid, target_label, is_local, resolved_ws_path) = self
            .resolve_workspace_inspect_target(project_id, worker_id, workspace_path)
            .await?;
        let req = PeerFsTreeRequest {
            path: resolved_ws_path,
            worktree_path: worktree_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            include_worktrees,
        };
        if is_local {
            tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_tree(&req))
                .await
                .map_err(|e| WireError::new(WireErrorCode::Internal, format!("fs tree task failed: {e}")))
        } else if let Some(ops) = self.peer_ops() {
            Ok(ops
                .inspect_peer_fs_tree(target_wid.as_str(), &target_label, req)
                .await)
        } else {
            Ok(PeerFsTreeResponse {
                ok: false,
                resolved_path: req.path.clone(),
                active_workspace_path: req.path,
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: BTreeMap::new(),
                error: Some(format!(
                    "peer mesh bridge unavailable for remote node '{target_label}'"
                )),
            })
        }
    }

    /// Inspect one file's read-only visual diff inside a project's workspace on either the local
    /// node or a targeted online peer node (`POST /v1/peer/fs/diff`).
    pub async fn inspect_workspace_file_diff(
        &self,
        project_id: &ProjectId,
        worker_id: Option<&str>,
        workspace_path: Option<&str>,
        worktree_path: Option<&str>,
        rel_path: &str,
    ) -> std::result::Result<PeerFsDiffResponse, WireError> {
        let (target_wid, target_label, is_local, resolved_ws_path) = self
            .resolve_workspace_inspect_target(project_id, worker_id, workspace_path)
            .await?;
        let req = PeerFsDiffRequest {
            project_id: project_id.to_string(),
            workspace_path: resolved_ws_path,
            worktree_path: worktree_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            path: rel_path.to_string(),
        };
        if is_local {
            tokio::task::spawn_blocking(move || anvil_workers::inspect_local_fs_diff(&req))
                .await
                .map_err(|e| WireError::new(WireErrorCode::Internal, format!("fs diff task failed: {e}")))
        } else if let Some(ops) = self.peer_ops() {
            Ok(ops
                .inspect_peer_fs_diff(target_wid.as_str(), &target_label, req)
                .await)
        } else {
            Ok(PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(format!(
                    "peer mesh bridge unavailable for remote node '{target_label}'"
                )),
            })
        }
    }

    /// On daemon startup, no local builder child processes are alive yet; clear any stale
    /// `Busy` `TrackedThread` rows belonging to this node from a prior crash/restart (AA-004).
    async fn reconcile_stale_local_busy_threads_on_startup(&self) {
        let projects = self.registry().list_projects().await.unwrap_or_default();
        let self_id = self.identity.node_id.as_str();
        let self_label = self.identity.label.as_str();
        let live_snaps = self.workers().list_local_active_snapshots().await;
        let live_busy: HashSet<(String, HarnessKind)> = live_snaps
            .into_iter()
            .filter(|s| s.is_busy)
            .map(|s| (s.project_id.as_str().to_lowercase(), s.harness_kind))
            .collect();
        for p in projects {
            if let Ok(threads) = self.registry().store().list_threads(&p.id).await {
                for mut t in threads {
                    if !t.status.is_active_turn() {
                        continue;
                    }
                    let tw = t.worker_id.as_str();
                    let matches_self = tw.eq_ignore_ascii_case(self_id)
                        || tw.eq_ignore_ascii_case(self_label)
                        || t.worker_id.is_local();
                    if !matches_self {
                        continue;
                    }
                    if live_busy.contains(&(p.id.as_str().to_lowercase(), t.harness_kind)) {
                        continue;
                    }
                    t.status = ThreadStatus::Idle;
                    t.active_tool = None;
                    t.active_turn_id = None;
                    t.provider_backoff = None;
                    t.updated_at = Utc::now();
                    if let Err(err) = self.registry().store().upsert_thread(&t).await {
                        tracing::warn!(
                            project_id = %p.id,
                            thread_id = %t.thread_id,
                            error = %err,
                            "startup failed to clear stale local Busy thread"
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn provider_backoff_to_dto(
        b: &ProviderBackoffState,
    ) -> ProviderBackoffDto {
        ProviderBackoffDto {
            reason: b.reason.clone(),
            attempt: b.attempt,
            max_attempts: b.max_attempts,
            retry_delay_ms: b.retry_delay_ms,
            next_retry_at: b.next_retry_at,
            updated_at: b.updated_at,
        }
    }

    pub(crate) fn provider_backoff_from_dto(
        b: &ProviderBackoffDto,
    ) -> ProviderBackoffState {
        ProviderBackoffState {
            reason: b.reason.clone(),
            attempt: b.attempt,
            max_attempts: b.max_attempts,
            retry_delay_ms: b.retry_delay_ms,
            next_retry_at: b.next_retry_at,
            updated_at: b.updated_at,
        }
    }

    /// Single authoritative active-builder collector for one node (ANV-30 / Cross-Node #4 / ANV-33).
    ///
    /// Returns `(count, harnesses, entries)` combining live executing subprocess snapshots on
    /// `self` with reconciled `TrackedThread` rows (`Busy` or `Waiting` provider backoff).
    pub(crate) async fn collect_active_builders_for_node(
        &self,
        node_id: &str,
        node_label: &str,
    ) -> (usize, Vec<String>, Vec<NodeActiveBuilderDto>) {
        let projects = self.registry().list_projects().await.unwrap_or_default();
        let project_names: HashMap<String, String> = projects
            .iter()
            .map(|p| (p.id.as_str().to_lowercase(), p.name.clone()))
            .collect();
        let mut entries: BTreeMap<(String, String), NodeActiveBuilderDto> = BTreeMap::new();
        let mut harnesses = Vec::new();
        let is_self = node_id.eq_ignore_ascii_case(self.identity.node_id.as_str())
            || node_label.eq_ignore_ascii_case(&self.identity.label);

        let mut live_by_key: HashMap<(String, HarnessKind), anvil_workers::ThreadSnapshot> =
            HashMap::new();
        if is_self {
            let live_snaps = self.workers().list_local_active_snapshots().await;
            for snap in live_snaps {
                let key = (snap.project_id.as_str().to_lowercase(), snap.harness_kind);
                if snap.is_busy {
                    let h = snap.harness_kind.to_string();
                    let h_lower = h.to_lowercase();
                    if !harnesses.contains(&h) {
                        harnesses.push(h.clone());
                    }
                    let status_str = if snap.provider_backoff.is_some() {
                        "waiting".to_string()
                    } else {
                        "busy".to_string()
                    };
                    entries.insert(
                        (key.0.clone(), h_lower),
                        NodeActiveBuilderDto {
                            project_id: snap.project_id.to_string(),
                            harness: h,
                            thread_id: snap.thread_id.clone(),
                            turn_id: snap.active_turn_id.clone(),
                            model: snap.model.clone(),
                            status: status_str,
                            work_item_id: None,
                            provider_backoff: snap
                                .provider_backoff
                                .as_ref()
                                .map(Self::provider_backoff_to_dto),
                        },
                    );
                    // AA-004 / ANV-30: Ensure active status + backoff is persisted on the
                    // executing node whenever the project row exists locally, even if remote RPC
                    // or replication lagged.
                    if project_names.contains_key(&key.0) {
                        let desired_status = if snap.provider_backoff.is_some() {
                            ThreadStatus::Waiting
                        } else {
                            ThreadStatus::Busy
                        };
                        let existing = self
                            .registry()
                            .store()
                            .list_threads(&snap.project_id)
                            .await
                            .unwrap_or_default();
                        let already_synced = existing.iter().any(|t| {
                            t.harness_kind == snap.harness_kind
                                && t.status == desired_status
                                && t.provider_backoff == snap.provider_backoff
                                && t.active_turn_id == snap.active_turn_id
                                && (t.worker_id.is_local()
                                    || t.worker_id
                                        .as_str()
                                        .eq_ignore_ascii_case(self.identity.node_id.as_str())
                                    || t.worker_id
                                        .as_str()
                                        .eq_ignore_ascii_case(&self.identity.label))
                        });
                        if !already_synced {
                            let mut tracked = existing
                                .into_iter()
                                .find(|t| {
                                    t.harness_kind == snap.harness_kind
                                        && (t.worker_id.is_local()
                                            || t.worker_id
                                                .as_str()
                                                .eq_ignore_ascii_case(self.identity.node_id.as_str())
                                            || t.worker_id
                                                .as_str()
                                                .eq_ignore_ascii_case(&self.identity.label))
                                })
                                .unwrap_or_else(|| {
                                    TrackedThread::new_managed(
                                        snap.thread_id.clone(),
                                        snap.project_id.clone(),
                                        WorkerId::new(self.identity.node_id.as_str()),
                                        snap.harness_kind,
                                        String::new(),
                                        snap.model.clone(),
                                    )
                                });
                            tracked.worker_id = WorkerId::new(self.identity.node_id.as_str());
                            if !snap.thread_id.is_empty() {
                                tracked.thread_id = snap.thread_id.clone();
                            }
                            tracked.status = desired_status;
                            tracked.active_tool = snap.active_tool.clone();
                            tracked.active_turn_id = snap.active_turn_id.clone();
                            tracked.provider_backoff = snap.provider_backoff.clone();
                            tracked.paired_state = snap.paired_state.clone();
                            tracked.updated_at = Utc::now();
                            let _ = self.registry().store().upsert_thread(&tracked).await;
                        }
                    }
                }
                live_by_key.insert(key, snap);
            }
        }

        for p in projects {
            if let Ok(threads) = self.registry().store().list_threads(&p.id).await {
                for mut t in threads {
                    if !t.status.is_active_turn() {
                        continue;
                    }
                    let tw = t.worker_id.as_str();
                    let matches_node = tw.eq_ignore_ascii_case(node_id)
                        || tw.eq_ignore_ascii_case(node_label)
                        || (is_self && t.worker_id.is_local());
                    if !matches_node {
                        continue;
                    }
                    let pid_key = p.id.as_str().to_lowercase();
                    if is_self {
                        if let Some(snap) = live_by_key.get(&(pid_key.clone(), t.harness_kind)) {
                            if !snap.is_busy {
                                // Live harness is no longer busy — reconcile stale DB status immediately.
                                t.status = ThreadStatus::Idle;
                                t.active_tool = None;
                                t.active_turn_id = None;
                                t.provider_backoff = None;
                                t.updated_at = Utc::now();
                                if self.leadership.is_writable_leader() {
                                    let _ = self.registry().upsert_thread(t).await;
                                } else {
                                    let _ = self.registry().store().upsert_thread(&t).await;
                                }
                                continue;
                            }
                        } else {
                            // Not in live_local_active_snapshots — probe thread_snapshot directly
                            // to distinguish dead/settled process vs brand-new dispatch startup.
                            match self
                                .workers()
                                .thread_snapshot(&p.id, &WorkerId::local(), t.harness_kind)
                                .await
                            {
                                Ok(Some(snap)) if snap.is_busy => {}
                                Ok(Some(_snap)) => {
                                    t.status = ThreadStatus::Idle;
                                    t.active_tool = None;
                                    t.active_turn_id = None;
                                    t.provider_backoff = None;
                                    t.updated_at = Utc::now();
                                    if self.leadership.is_writable_leader() {
                                        let _ = self.registry().upsert_thread(t).await;
                                    } else {
                                        let _ = self.registry().store().upsert_thread(&t).await;
                                    }
                                    continue;
                                }
                                Ok(None) => {
                                    // No process in local adapter: allow a brief 3s startup grace
                                    // only if an open lease exists for this project/harness;
                                    // otherwise reconcile stale Busy/Waiting -> Idle.
                                    let age_secs =
                                        (Utc::now() - t.updated_at).num_seconds().max(0);
                                    let has_open_lease = self
                                        .registry()
                                        .store()
                                        .list_active_leases(&p.id)
                                        .await
                                        .unwrap_or_default()
                                        .into_iter()
                                        .any(|l| {
                                            l.harness_kind == t.harness_kind
                                                && (l.worker_id.is_local()
                                                    || l.worker_id.as_str().eq_ignore_ascii_case(
                                                        self.identity.node_id.as_str(),
                                                    )
                                                    || l.worker_id
                                                        .as_str()
                                                        .eq_ignore_ascii_case(&self.identity.label))
                                        });
                                    if !(age_secs < 3 && has_open_lease) {
                                        t.status = ThreadStatus::Idle;
                                        t.active_tool = None;
                                        t.active_turn_id = None;
                                        t.provider_backoff = None;
                                        t.updated_at = Utc::now();
                                        if self.leadership.is_writable_leader() {
                                            let _ = self.registry().upsert_thread(t).await;
                                        } else {
                                            let _ = self.registry().store().upsert_thread(&t).await;
                                        }
                                        continue;
                                    }
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    let h = t.harness_kind.to_string();
                    let h_lower = h.to_lowercase();
                    if !harnesses.contains(&h) {
                        harnesses.push(h.clone());
                    }
                    let status_str = if t.status == ThreadStatus::Waiting || t.provider_backoff.is_some() {
                        "waiting".to_string()
                    } else {
                        "busy".to_string()
                    };
                    entries
                        .entry((pid_key, h_lower))
                        .and_modify(|e| {
                            if e.work_item_id.is_none() {
                                e.work_item_id = t.active_work_ids.first().map(|id| id.to_string());
                            }
                            if e.model.is_empty() && !t.model.is_empty() {
                                e.model = t.model.clone();
                            }
                            if e.turn_id.is_none() {
                                e.turn_id = t.active_turn_id.clone();
                            }
                        })
                        .or_insert_with(|| NodeActiveBuilderDto {
                            project_id: p.id.to_string(),
                            harness: h,
                            thread_id: t.thread_id.clone(),
                            turn_id: t.active_turn_id.clone(),
                            model: t.model.clone(),
                            status: status_str,
                            work_item_id: t.active_work_ids.first().map(|id| id.to_string()),
                            provider_backoff: t
                                .provider_backoff
                                .as_ref()
                                .map(Self::provider_backoff_to_dto),
                        });
                }
            }
        }
        let active_entries: Vec<NodeActiveBuilderDto> = entries.into_values().collect();
        (active_entries.len(), harnesses, active_entries)
    }

    /// Build a canonical operational state digest across projects, queues, threads, leases,
    /// and workspace replicas paired with this node's exact `head_cursor` (AA-006).
    pub async fn build_operational_state_summary(&self) -> OperationalStateSummaryDto {
        let self_id = self.identity.node_id.as_str();
        let self_label = self.identity.label.as_str();
        let canon_worker = |wid: &WorkerId| -> String {
            if wid.is_local() || wid.as_str().eq_ignore_ascii_case(self_label) {
                self_id.to_string()
            } else {
                wid.as_str().to_string()
            }
        };

        let mut projects_map = BTreeMap::new();
        let projects = self.registry().list_projects().await.unwrap_or_default();
        for p in projects {
            let pid_str = p.id.to_string();
            let primary_worker_id = p
                .properties
                .git_repo
                .as_acquired()
                .map(|b| canon_worker(&b.worker_id));
            let primary_path = p.properties.git_repo.as_acquired().map(|b| b.path.clone());
            let stack_revision = p.stack_revision;

            let mut work_items = BTreeMap::new();
            for w in self
                .registry()
                .store()
                .list_work_items(&p.id)
                .await
                .unwrap_or_default()
            {
                let machine = w
                    .assigned_machine
                    .as_deref()
                    .map(|m| {
                        if m.eq_ignore_ascii_case("local") || m.eq_ignore_ascii_case(self_label) {
                            self_id
                        } else {
                            m
                        }
                    })
                    .unwrap_or("-");
                let thread = w.assigned_thread_id.as_deref().unwrap_or("-");
                let mut ev_ids: Vec<&str> = w
                    .verification_evidence
                    .iter()
                    .map(|e| e.id.as_str())
                    .collect();
                ev_ids.sort_unstable();
                let mut files_sorted = w.files_modified.clone();
                files_sorted.sort();
                let summary_tag = w
                    .result_summary
                    .as_deref()
                    .map(|s| {
                        let mut h: u64 = 0xcbf29ce484222325;
                        for b in s.as_bytes() {
                            h ^= *b as u64;
                            h = h.wrapping_mul(0x100000001b3);
                        }
                        format!("{h:016x}")
                    })
                    .unwrap_or_else(|| "-".to_string());
                work_items.insert(
                    w.id.to_string(),
                    format!(
                        "status={:?}|prio={:?}|machine={machine}|thread={thread}|review={}|ev={}({})|life={}|files={}|sum={summary_tag}",
                        w.status,
                        w.priority,
                        w.review_status.as_str(),
                        w.verification_evidence.len(),
                        ev_ids.join(","),
                        w.lifecycle_history.len(),
                        files_sorted.len(),
                    ),
                );
            }

            let mut threads = BTreeMap::new();
            for t in self
                .registry()
                .store()
                .list_threads(&p.id)
                .await
                .unwrap_or_default()
            {
                let key = format!("{}:{}", canon_worker(&t.worker_id), t.harness_kind);
                threads.insert(
                    key,
                    format!("status={:?}|thread={}", t.status, t.thread_id),
                );
            }

            let mut leases = BTreeMap::new();
            for l in self
                .registry()
                .store()
                .list_leases(&p.id, 500)
                .await
                .unwrap_or_default()
            {
                let mut claimed: Vec<&str> =
                    l.claimed_work_ids.iter().map(|id| id.as_str()).collect();
                claimed.sort_unstable();
                leases.insert(
                    l.lease_id.clone(),
                    format!(
                        "state={:?}|worker={}|harness={}|thread={}|work={}",
                        l.state,
                        canon_worker(&l.worker_id),
                        l.harness_kind,
                        l.thread_id,
                        claimed.join(","),
                    ),
                );
            }

            let mut replicas = BTreeMap::new();
            for r in &p.properties.workspace_replicas {
                replicas.insert(
                    canon_worker(&r.worker_id),
                    format!(
                        "path={}|branch={}|head={}|sync={}|tree={}|dirty={}|gen={}",
                        r.path,
                        r.branch.as_deref().unwrap_or("-"),
                        r.head_commit.as_deref().unwrap_or("-"),
                        r.sync_commit.as_deref().unwrap_or("-"),
                        r.working_tree_oid.as_deref().unwrap_or("-"),
                        r.has_dirty_snapshot,
                        r.sync_generation,
                    ),
                );
            }

            let execution_spans_count = self
                .daemon_store
                .count_execution_spans_for_project(&pid_str)
                .unwrap_or(0);
            let mut checkpoints = BTreeMap::new();
            for cp in self
                .daemon_store
                .list_execution_checkpoints(Some(&pid_str))
                .unwrap_or_default()
            {
                checkpoints.insert(
                    cp.checkpoint_id,
                    format!(
                        "status={}|worker={}|head={}|avail={}",
                        cp.status,
                        cp.worker_id,
                        cp.git_head.as_deref().unwrap_or("-"),
                        cp.workspace_available
                    ),
                );
            }

            projects_map.insert(
                pid_str.clone(),
                OperationalProjectDigest {
                    project_id: pid_str,
                    name: p.name,
                    primary_worker_id,
                    primary_path,
                    stack_revision,
                    builder_paused: p.properties.builder_paused,
                    preferred_harness: p.properties.preferred_harness.to_string(),
                    work_items,
                    threads,
                    leases,
                    replicas,
                    execution_spans_count,
                    checkpoints,
                },
            );
        }

        let mut open_conflict_ids: Vec<String> = self
            .list_workspace_sync_conflicts(None)
            .into_iter()
            .map(|c| c.conflict_id)
            .collect();
        open_conflict_ids.sort();

        OperationalStateSummaryDto {
            node_id: self.identity.node_id.to_string(),
            node_label: self.identity.label.clone(),
            head_cursor: self.head_cursor(),
            active_profile_id: self.active_profile_info().0,
            state_epoch: self.state_epoch(),
            projects: projects_map,
            open_conflict_ids,
        }
    }

    /// Handle a read-only `POST /v1/peer/telemetry` probe locally on this node.
    pub async fn handle_peer_telemetry(&self, req: PeerTelemetryRequest) -> PeerTelemetryResponse {
        let role_str = self.leadership.role().as_str().to_string();
        let disk_root = self
            .data_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));

        let resources = if req.include_resources {
            let (active_count, active_harnesses, active_entries) = self
                .collect_active_builders_for_node(self.identity.node_id.as_str(), &self.identity.label)
                .await;
            Some(
                crate::telemetry::sample_local_node_resources(
                    self.identity.node_id.as_str(),
                    &self.identity.label,
                    &role_str,
                    &disk_root,
                    active_count,
                    active_harnesses,
                    active_entries,
                )
                .await,
            )
        } else {
            None
        };

        let subscriptions = if req.include_quotas {
            const LOCAL_QUOTA_CACHE_TTL: Duration = Duration::from_secs(25);
            let cached = if !req.refresh_quotas {
                let guard = self.local_quota_cache.read().await;
                guard
                    .as_ref()
                    .filter(|(at, _)| at.elapsed() < LOCAL_QUOTA_CACHE_TTL)
                    .map(|(_, subs)| subs.clone())
            } else {
                None
            };
            if let Some(subs) = cached {
                subs
            } else {
                let subs =
                    crate::telemetry::probe_local_subscription_quotas(&self.identity.label).await;
                *self.local_quota_cache.write().await =
                    Some((std::time::Instant::now(), subs.clone()));
                subs
            }
        } else {
            Vec::new()
        };

        let operational_state = if req.include_operational_state {
            Some(self.build_operational_state_summary().await)
        } else {
            None
        };

        PeerTelemetryResponse {
            ok: true,
            active_profile_id: Some(self.active_profile_info().0),
            state_epoch: Some(self.state_epoch()),
            resources,
            subscriptions,
            operational_state,
            error: None,
        }
    }

    /// Inspect live read-only remaining quota percentages across all configured AI subscriptions
    /// on this node and all online cluster peers, returning BOTH the cluster-merged summary AND
    /// truthful per-node subscription probe results (`ANV-22`).
    ///
    /// Honors the 25s TTL cache and single-flights concurrent refreshes unless `refresh == true`.
    pub async fn inspect_subscription_quotas_with_per_node(
        &self,
        refresh: bool,
    ) -> (
        SubscriptionQuotasSnapshot,
        std::collections::HashMap<String, Vec<anvil_protocol::SubscriptionQuotaDto>>,
    ) {
        const QUOTA_CACHE_TTL: Duration = Duration::from_secs(25);
        if !refresh {
            let q_guard = self.quota_cache.read().await;
            let p_guard = self.per_node_quota_cache.read().await;
            if let (Some((q_at, snap)), Some((p_at, per_node))) =
                (q_guard.as_ref(), p_guard.as_ref())
                && q_at.elapsed() < QUOTA_CACHE_TTL
                && p_at.elapsed() < QUOTA_CACHE_TTL
            {
                let mut cached = snap.clone();
                cached.cached = true;
                return (cached, per_node.clone());
            }
        }

        let _refresh_guard = self.quota_refresh_lock.lock().await;
        if !refresh {
            let q_guard = self.quota_cache.read().await;
            let p_guard = self.per_node_quota_cache.read().await;
            if let (Some((q_at, snap)), Some((p_at, per_node))) =
                (q_guard.as_ref(), p_guard.as_ref())
                && q_at.elapsed() < QUOTA_CACHE_TTL
                && p_at.elapsed() < QUOTA_CACHE_TTL
            {
                let mut cached = snap.clone();
                cached.cached = true;
                return (cached, per_node.clone());
            }
        }

        let mut per_node: std::collections::HashMap<
            String,
            Vec<anvil_protocol::SubscriptionQuotaDto>,
        > = std::collections::HashMap::new();
        let local_subs =
            crate::telemetry::probe_local_subscription_quotas(&self.identity.label).await;
        *self.local_quota_cache.write().await =
            Some((std::time::Instant::now(), local_subs.clone()));
        per_node.insert(
            self.identity.node_id.as_str().to_ascii_lowercase(),
            local_subs.clone(),
        );
        per_node.insert(
            self.identity.label.to_ascii_lowercase(),
            local_subs.clone(),
        );
        let mut all_subs = local_subs;

        if let Some(ops) = self.peer_ops() {
            let cluster = self.cluster_status().await;
            let mut peer_futs = Vec::new();
            for peer in cluster.peers.into_iter().filter(|p| p.online) {
                let ops_c = Arc::clone(&ops);
                let nid = peer.node_id.to_string();
                let label = peer.label.clone();
                peer_futs.push(async move {
                    let resp = ops_c
                        .inspect_peer_telemetry(
                            &nid,
                            &label,
                            PeerTelemetryRequest {
                                include_resources: false,
                                include_quotas: true,
                                refresh_quotas: refresh,
                                include_operational_state: false,
                            },
                        )
                        .await;
                    (nid, label, resp)
                });
            }
            for (nid, label, resp) in futures_util::future::join_all(peer_futs).await {
                if resp.ok {
                    per_node.insert(nid.to_ascii_lowercase(), resp.subscriptions.clone());
                    per_node.insert(label.to_ascii_lowercase(), resp.subscriptions.clone());
                    all_subs.extend(resp.subscriptions);
                }
            }
        }

        let merged = crate::telemetry::merge_cluster_subscription_quotas(all_subs);
        let snap = SubscriptionQuotasSnapshot {
            fetched_at: Utc::now().to_rfc3339(),
            cached: false,
            subscriptions: merged,
        };
        let retention = self.goal_director_config().daily_usage_retention_days;
        let _ = self.daemon_store.record_quota_snapshot(&snap, retention);
        let now_inst = std::time::Instant::now();
        *self.quota_cache.write().await = Some((now_inst, snap.clone()));
        *self.per_node_quota_cache.write().await = Some((now_inst, per_node.clone()));
        (snap, per_node)
    }

    /// Non-blocking stale-while-revalidate quota read for latency-sensitive UI paths
    /// (`GET /api/inbox`, `GET /api/goals`, cached `GET /api/capacity`). Returns cached data in
    /// `<1ms` and spawns at most one background refresh when stale.
    pub async fn inspect_subscription_quotas_nonblocking(&self) -> SubscriptionQuotasSnapshot {
        const QUOTA_CACHE_TTL: Duration = Duration::from_secs(25);
        let (cached_snap, needs_bg_refresh) = {
            let guard = self.quota_cache.read().await;
            match guard.as_ref() {
                Some((at, snap)) if at.elapsed() < QUOTA_CACHE_TTL => {
                    let mut c = snap.clone();
                    c.cached = true;
                    (c, false)
                }
                Some((_, snap)) => {
                    let mut c = snap.clone();
                    c.cached = true;
                    (c, true)
                }
                None => (
                    SubscriptionQuotasSnapshot {
                        fetched_at: Utc::now().to_rfc3339(),
                        cached: true,
                        subscriptions: Vec::new(),
                    },
                    true,
                ),
            }
        };
        if needs_bg_refresh && self.enable_live_llm && self.quota_refresh_lock.try_lock().is_ok() {
            let rt_bg = self.clone();
            tokio::spawn(async move {
                let _ = rt_bg.inspect_subscription_quotas_with_per_node(false).await;
            });
        }
        cached_snap
    }

    /// Non-blocking stale-while-revalidate per-node quota read for `get_cluster_capacity_report(false)`.
    pub async fn inspect_subscription_quotas_with_per_node_nonblocking(
        &self,
    ) -> (
        SubscriptionQuotasSnapshot,
        std::collections::HashMap<String, Vec<anvil_protocol::SubscriptionQuotaDto>>,
    ) {
        const QUOTA_CACHE_TTL: Duration = Duration::from_secs(25);
        let cached = {
            let q_guard = self.quota_cache.read().await;
            let p_guard = self.per_node_quota_cache.read().await;
            match (q_guard.as_ref(), p_guard.as_ref()) {
                (Some((q_at, snap)), Some((p_at, per_node))) => {
                    let mut c = snap.clone();
                    c.cached = true;
                    let stale = q_at.elapsed() >= QUOTA_CACHE_TTL || p_at.elapsed() >= QUOTA_CACHE_TTL;
                    Some((c, per_node.clone(), stale))
                }
                _ => None,
            }
        };
        if let Some((snap, per_node, stale)) = cached {
            if stale && self.enable_live_llm && self.quota_refresh_lock.try_lock().is_ok() {
                let rt_bg = self.clone();
                tokio::spawn(async move {
                    let _ = rt_bg.inspect_subscription_quotas_with_per_node(false).await;
                });
            }
            return (snap, per_node);
        }
        self.inspect_subscription_quotas_with_per_node(false).await
    }

    /// Cached & single-flight cluster node resource read for high-frequency `GET /api/capacity`
    /// polling (uses stale-while-revalidate when a prior snapshot exists).
    pub async fn inspect_node_resources_cached(
        &self,
        max_age: Duration,
    ) -> ClusterResourcesSnapshot {
        let cached = {
            let guard = self.resource_cache.read().await;
            guard
                .as_ref()
                .map(|(at, snap)| (snap.clone(), at.elapsed() >= max_age))
        };
        if let Some((snap, stale)) = cached {
            if stale && self.resource_refresh_lock.try_lock().is_ok() {
                let rt_bg = self.clone();
                tokio::spawn(async move {
                    let _guard = rt_bg.resource_refresh_lock.lock().await;
                    if let Some((at, _)) = rt_bg.resource_cache.read().await.as_ref()
                        && at.elapsed() < max_age
                    {
                        return;
                    }
                    let _ = rt_bg.inspect_node_resources(None).await;
                });
            }
            return snap;
        }
        let _guard = self.resource_refresh_lock.lock().await;
        if let Some((at, snap)) = self.resource_cache.read().await.as_ref()
            && at.elapsed() < max_age
        {
            return snap.clone();
        }
        self.inspect_node_resources(None).await
    }

    /// Inspect live read-only remaining quota percentages across all configured AI subscriptions
    /// on this node and all online cluster peers (short 25s TTL cache unless `refresh=true`).
    pub async fn inspect_subscription_quotas(&self, refresh: bool) -> SubscriptionQuotasSnapshot {
        const QUOTA_CACHE_TTL: Duration = Duration::from_secs(25);
        if !refresh {
            let guard = self.quota_cache.read().await;
            if let Some((at, snap)) = guard.as_ref()
                && at.elapsed() < QUOTA_CACHE_TTL
            {
                let mut cached = snap.clone();
                cached.cached = true;
                return cached;
            }
        }
        self.inspect_subscription_quotas_with_per_node(refresh)
            .await
            .0
    }

    /// Non-blocking 1-line summary of the most recently cached subscription quota pools so
    /// Project Managers and cluster agents can distribute read-only research and work across
    /// distinct pools (Antigravity Gemini, Antigravity Claude & GPT, Google AI Ultra External
    /// Harnesses, OpenAI Codex, Anthropic Claude) without extra network latency.
    ///
    /// Reports weekly / long-horizon resetting windows by default and surfaces short-burst (`5h`)
    /// windows ONLY when they are running low (signaling agents to switch to another pool).
    pub async fn cached_quota_summary_line(&self) -> Option<String> {
        let guard = self.quota_cache.read().await;
        let (_, snap) = guard.as_ref()?;
        let low_guard = self
            .goal_director_config()
            .reserve_floor_percent
            .max(self.telemetry_watch_config().quota_remaining_warn_percent);
        let mut parts = Vec::new();
        for sub in &snap.subscriptions {
            if sub.status != "ok" {
                continue;
            }
            let route_hint = match sub.provider.as_str() {
                "google-ai-ultra" => "agy: gemini-4-neon/hydrogen",
                "antigravity-3p" => "agy: claude-sonnet-5-5-low / claude-opus-5-5-high",
                "google-ai-ultra-external" => "pi: google-ai-ultra/gemini-3.5-flash-lite or gemini-4-hydrogen (separate monthly pool)",
                "openai-codex" => "codex / pi: openai-codex/*",
                "anthropic-claude" => "claude: claude-haiku-5-5 / sonnet / opus",
                _ => sub.harnesses.first().map(String::as_str).unwrap_or("auto"),
            };
            let long_windows: Vec<String> = sub
                .windows
                .iter()
                .filter(|w| w.metered && !w.is_short_burst_window())
                .map(|w| format!("{} {:.0}%", w.window, w.remaining_percent))
                .collect();
            let low_burst_windows: Vec<String> = sub
                .windows
                .iter()
                .filter(|w| {
                    w.metered && w.is_short_burst_window() && w.remaining_percent < low_guard
                })
                .map(|w| format!("{} {:.0}% LOW - switch pool", w.window, w.remaining_percent))
                .collect();

            let mut metered_windows = long_windows;
            metered_windows.extend(low_burst_windows);
            if metered_windows.is_empty() {
                // Only fall back to non-low short-burst windows if the provider has zero long-horizon windows.
                metered_windows = sub
                    .windows
                    .iter()
                    .filter(|w| w.metered)
                    .map(|w| format!("{} {:.0}%", w.window, w.remaining_percent))
                    .collect();
            }

            if !metered_windows.is_empty() {
                parts.push(format!(
                    "{} [{}] ({})",
                    sub.display_name,
                    route_hint,
                    metered_windows.join(", ")
                ));
            } else if sub.windows.iter().any(|w| !w.metered) {
                parts.push(format!(
                    "{} [{}] (active monthly pool)",
                    sub.display_name, route_hint
                ));
            }
        }
        (!parts.is_empty()).then(|| parts.join(" | "))
    }

    /// Inspect live read-only CPU, load average, RAM, disk, and active builder counts across the
    /// local node and online cluster peers (optionally filtered to one `target_node`).
    pub async fn inspect_node_resources(
        &self,
        target_node: Option<&str>,
    ) -> ClusterResourcesSnapshot {
        let filter = target_node
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        let cluster = self.cluster_status().await;
        let role_str = self.leadership.role().as_str().to_string();
        let disk_root = self
            .data_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));

        let matches_self = filter.is_none_or(|f| {
            f.eq_ignore_ascii_case("local")
                || f.eq_ignore_ascii_case(self.identity.node_id.as_str())
                || f.eq_ignore_ascii_case(&self.identity.label)
        });

        let mut nodes: Vec<NodeResourceSnapshot> = Vec::new();
        let mut peer_futs = Vec::new();
        let ops_opt = self.peer_ops();

        for peer in cluster.peers {
            let matches_peer = filter.is_none_or(|f| {
                f.eq_ignore_ascii_case(peer.node_id.as_str())
                    || f.eq_ignore_ascii_case(&peer.label)
            });
            if !matches_peer {
                continue;
            }
            if !peer.online {
                nodes.push(NodeResourceSnapshot {
                    node_id: peer.node_id.to_string(),
                    node_label: peer.label,
                    role: peer.role,
                    online: false,
                    logical_cpus: 0,
                    cpu_usage_percent: None,
                    load_avg_1m: None,
                    load_avg_5m: None,
                    load_avg_15m: None,
                    mem_total_mib: 0,
                    mem_used_mib: 0,
                    mem_available_mib: 0,
                    mem_used_percent: 0.0,
                    swap_total_mib: 0,
                    swap_used_mib: 0,
                    disk_path: String::new(),
                    disk_total_gib: 0.0,
                    disk_used_gib: 0.0,
                    disk_available_gib: 0.0,
                    disk_used_percent: 0.0,
                    disk_total_bytes: 0,
                    disk_used_bytes: 0,
                    disk_available_bytes: 0,
                    disk_reserved_bytes: 0,
                    disk_available_percent: 0.0,
                    disk_actual_used_percent: None,
                    active_builders: 0,
                    active_builders_known: false,
                    active_harnesses: Vec::new(),
                    active_builder_entries: Vec::new(),
                    physical_host_id: peer.platform.physical_host_id.clone(),
                    physical_host_label: peer.platform.physical_host_label.clone(),
                    shared_hardware_peers: Vec::new(),
                    sampled_at: Utc::now().to_rfc3339(),
                    error: Some("peer is currently offline".to_string()),
                });
                continue;
            }
            if let Some(ref ops) = ops_opt {
                let ops_c = Arc::clone(ops);
                let nid = peer.node_id.to_string();
                let label = peer.label.clone();
                let prole = peer.role.clone();
                peer_futs.push(async move {
                    let resp = ops_c
                        .inspect_peer_telemetry(
                            &nid,
                            &label,
                            PeerTelemetryRequest {
                                include_resources: true,
                                include_quotas: false,
                                refresh_quotas: false,
                                include_operational_state: false,
                            },
                        )
                        .await;
                    if let Some(res) = resp.resources {
                        res
                    } else {
                        NodeResourceSnapshot {
                            node_id: nid,
                            node_label: label,
                            role: prole,
                            online: true,
                            logical_cpus: 0,
                            cpu_usage_percent: None,
                            load_avg_1m: None,
                            load_avg_5m: None,
                            load_avg_15m: None,
                            mem_total_mib: 0,
                            mem_used_mib: 0,
                            mem_available_mib: 0,
                            mem_used_percent: 0.0,
                            swap_total_mib: 0,
                            swap_used_mib: 0,
                            disk_path: String::new(),
                            disk_total_gib: 0.0,
                            disk_used_gib: 0.0,
                            disk_available_gib: 0.0,
                            disk_used_percent: 0.0,
                            disk_total_bytes: 0,
                            disk_used_bytes: 0,
                            disk_available_bytes: 0,
                            disk_reserved_bytes: 0,
                            disk_available_percent: 0.0,
                            disk_actual_used_percent: None,
                            active_builders: 0,
                            active_builders_known: false,
                            active_harnesses: Vec::new(),
                            active_builder_entries: Vec::new(),
                            physical_host_id: None,
                            physical_host_label: None,
                            shared_hardware_peers: Vec::new(),
                            sampled_at: Utc::now().to_rfc3339(),
                            error: resp.error.or_else(|| {
                                Some("peer returned no resource telemetry".to_string())
                            }),
                        }
                    }
                });
            }
        }

        let local_fut = async {
            if matches_self {
                let (active_count, active_harnesses, active_entries) = self
                    .collect_active_builders_for_node(
                        self.identity.node_id.as_str(),
                        &self.identity.label,
                    )
                    .await;
                Some(
                    crate::telemetry::sample_local_node_resources(
                        self.identity.node_id.as_str(),
                        &self.identity.label,
                        &role_str,
                        &disk_root,
                        active_count,
                        active_harnesses,
                        active_entries,
                    )
                    .await,
                )
            } else {
                None
            }
        };

        let (local_res, peer_results) = tokio::join!(local_fut, futures_util::future::join_all(peer_futs));
        if let Some(local_snap) = local_res {
            nodes.insert(0, local_snap);
        }
        // Reconcile stale leader-side Busy/Waiting DB threads for online peers whose live
        // authoritative telemetry returned `active_builders_known == true` (ANV-30 reconnect/cancel).
        if self.leadership.is_writable_leader() && !peer_results.is_empty() {
            let projects_for_reconcile = self.registry().list_projects().await.unwrap_or_default();
            for res in &peer_results {
                if !res.online || res.canonical_active_builders().is_none() {
                    continue;
                }
                let live_keys: HashSet<(String, String)> = res
                    .active_builder_entries
                    .iter()
                    .map(|e| (e.project_id.to_lowercase(), e.harness.to_lowercase()))
                    .collect();
                for p in &projects_for_reconcile {
                    if let Ok(threads) = self.registry().store().list_threads(&p.id).await {
                        for mut t in threads {
                            if !t.status.is_active_turn() {
                                continue;
                            }
                            let matches_peer = t.worker_id.as_str().eq_ignore_ascii_case(&res.node_id)
                                || t.worker_id.as_str().eq_ignore_ascii_case(&res.node_label);
                            if !matches_peer {
                                continue;
                            }
                            let key = (p.id.as_str().to_lowercase(), t.harness_kind.to_string().to_lowercase());
                            let age_secs = (Utc::now() - t.updated_at).num_seconds().max(0);
                            if !live_keys.contains(&key) && age_secs >= 4 {
                                t.status = ThreadStatus::Idle;
                                t.active_tool = None;
                                t.active_turn_id = None;
                                t.provider_backoff = None;
                                t.updated_at = Utc::now();
                                let _ = self.registry().upsert_thread(t).await;
                            }
                        }
                    }
                }
            }
        }
        nodes.extend(peer_results);
        // Stable deterministic ordering: local node first, then alphabetical by label.
        let self_nid = self.identity.node_id.as_str();
        nodes.sort_by(|a, b| {
            let a_self = a.node_id.eq_ignore_ascii_case(self_nid);
            let b_self = b.node_id.eq_ignore_ascii_case(self_nid);
            b_self
                .cmp(&a_self)
                .then_with(|| a.node_label.cmp(&b.node_label))
        });

        let shared_host_pools = crate::telemetry::compute_shared_host_pools(&mut nodes);
        let snap = ClusterResourcesSnapshot {
            sampled_at: Utc::now().to_rfc3339(),
            nodes,
            shared_host_pools,
        };
        if filter.is_none() {
            *self.resource_cache.write().await = Some((std::time::Instant::now(), snap.clone()));
        }
        snap
    }

    /// Return the most recently sampled cluster node resources snapshot without blocking.
    pub(crate) async fn cached_node_resources_snapshot(&self) -> Option<ClusterResourcesSnapshot> {
        self.resource_cache
            .read()
            .await
            .as_ref()
            .map(|(_, s)| s.clone())
    }

    /// Return the current deterministic resource/quota threshold watcher config.
    pub fn telemetry_watch_config(&self) -> TelemetryWatchConfig {
        self.telemetry_watch_config
            .read()
            .expect("telemetry_watch_config lock")
            .clone()
    }

    /// Clamp, apply in-memory, and persist an updated deterministic threshold watcher config.
    pub fn update_telemetry_watch_config(
        &self,
        cfg: TelemetryWatchConfig,
    ) -> TelemetryWatchConfig {
        let clamped = cfg.clamped();
        *self
            .telemetry_watch_config
            .write()
            .expect("telemetry_watch_config lock") = clamped.clone();
        if let Ok(raw) = serde_json::to_string(&clamped) {
            let _ = self
                .daemon_store
                .set_meta("runtime:telemetry_watch_json", &raw);
        }
        clamped
    }

    /// Canonical `SystemOpsAgent` resolver shared by the chat pipeline, PM ops bridge,
    /// and the deterministic telemetry threshold watcher.
    fn resolve_system_ops_agent(&self) -> Option<Arc<dyn SystemOpsAgent>> {
        self.ai_components.system_ops.clone().or_else(|| {
            if self.enable_live_llm {
                self.ai_components
                    .shared_model
                    .clone()
                    .or_else(|| build_live_openai_model().ok().map(|(m, _)| m))
                    .map(|model| {
                        let mut agent = HarnessSystemOpsAgent::new(model, self.clone());
                        if let Some(ref bm) = self.ai_components.building_models {
                            agent = agent.with_building_models(bm.clone());
                        }
                        Arc::new(agent) as Arc<dyn SystemOpsAgent>
                    })
            } else {
                None
            }
        })
    }

    // -------------------------------------------------------------------------
    // Global Goals, Daily Usage Analytics & Goal Director Autopilot
    // -------------------------------------------------------------------------

    pub fn goal_director_config(&self) -> GoalDirectorConfigDto {
        self.goal_director_config
            .read()
            .expect("goal_director_config lock")
            .clone()
    }

    pub fn update_goal_director_config(
        &self,
        cfg: GoalDirectorConfigDto,
    ) -> GoalDirectorConfigDto {
        let clamped = cfg.clamped();
        *self
            .goal_director_config
            .write()
            .expect("goal_director_config lock") = clamped.clone();
        if let Ok(raw) = serde_json::to_string(&clamped) {
            let _ = self
                .daemon_store
                .set_meta("runtime:goal_director_config_json", &raw);
        }
        let _ = self.emit_event(DaemonEvent::GoalDirectorConfigUpdated {
            config: clamped.clone(),
        });
        clamped
    }

    pub fn mark_user_activity(&self) {
        if let Ok(mut guard) = self.last_user_activity_at.write() {
            *guard = Utc::now();
        }
    }

    pub fn list_global_goals(&self) -> Result<Vec<GlobalGoalDto>> {
        self.daemon_store.list_global_goals()
    }

    pub fn get_global_goal(&self, goal_id: &str) -> Result<Option<GlobalGoalDto>> {
        self.daemon_store.get_global_goal(goal_id)
    }

    pub fn upsert_global_goal(&self, mut goal: GlobalGoalDto) -> Result<GlobalGoalDto> {
        if goal.title.trim().is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "Global Goal title cannot be empty".to_string(),
            ));
        }
        goal.title = goal.title.trim().to_string();
        goal.description = goal.description.trim().to_string();
        let saved = self.daemon_store.upsert_global_goal(goal)?;
        // ANV-06: If a Global Goal is paused, achieved, or archived, atomically cancel any pending dispatches.
        if saved.status != GlobalGoalStatus::Active {
            let reason = format!(
                "Parent Global Goal `{}` transitioned to `{}`",
                saved.title,
                saved.status.as_str()
            );
            if let Ok(cancelled) =
                self.daemon_store
                    .cancel_pending_dispatches_for_goal(&saved.id, &reason, Utc::now())
            {
                for d in cancelled {
                    let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated { dispatch: d });
                }
            }
        }
        let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated {
            goal: saved.clone(),
        });
        Ok(saved)
    }

    pub fn delete_global_goal(&self, goal_id: &str) -> Result<bool> {
        // ANV-06: Atomically delete the goal AND cancel all pending dispatches in one transaction.
        let (removed, cancelled) = self
            .daemon_store
            .delete_global_goal_and_cancel_dispatches(
                goal_id,
                "Parent Global Goal was deleted",
                Utc::now(),
            )?;
        for d in cancelled {
            let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated { dispatch: d });
        }
        if removed {
            let mut cfg = self.goal_director_config();
            let has_pending = self
                .daemon_store
                .list_goal_dispatches(100)
                .map(|v| v.iter().any(|d| d.status.is_pending()))
                .unwrap_or(false);
            if !has_pending {
                cfg.last_decision_summary = Some(format!(
                    "Goal `{goal_id}` deleted; no pending dispatches active."
                ));
                let _ = self.update_goal_director_config(cfg);
            }
            let _ = self.emit_event(DaemonEvent::GlobalGoalDeleted {
                goal_id: goal_id.to_string(),
            });
        }
        Ok(removed)
    }

    pub fn list_goal_dispatches(&self, limit: usize) -> Result<Vec<GoalDispatchDto>> {
        self.daemon_store.list_goal_dispatches(limit)
    }

    /// Snapshot of whether the cluster is currently idle (`cluster_idle`, `idle_secs`, `active_builders_count`).
    pub async fn cluster_idle_snapshot(&self) -> (bool, u64, usize) {
        let projects = self.list_project_overviews().await.unwrap_or_default();
        let active_work = projects
            .iter()
            .filter(|p| p.active_work_title.is_some())
            .count();
        let (local_builders, _, _) = self
            .collect_active_builders_for_node(self.identity.node_id.as_str(), &self.identity.label)
            .await;
        // ANV-30 / AA-004: Prefer live authoritative peer telemetry when available so idle
        // checks always match executing nodes' real builder counts.
        let mut remote_builders = 0usize;
        let cluster = self.cluster_status().await;
        let cached_res = {
            let guard = self.resource_cache.read().await;
            guard
                .as_ref()
                .filter(|(at, _)| at.elapsed() < Duration::from_secs(10))
                .map(|(_, s)| s.clone())
        };
        for peer in &cluster.peers {
            if !peer.online {
                continue;
            }
            let live_cnt = cached_res
                .as_ref()
                .and_then(|snap| {
                    snap.nodes.iter().find(|n| {
                        n.node_id.eq_ignore_ascii_case(peer.node_id.as_str())
                            || n.node_label.eq_ignore_ascii_case(&peer.label)
                    })
                })
                .and_then(|n| n.canonical_active_builders());
            let cnt = match live_cnt {
                Some(v) => v,
                None => {
                    self.collect_active_builders_for_node(peer.node_id.as_str(), &peer.label)
                        .await
                        .0
                }
            };
            remote_builders += cnt;
        }
        let active_builders = (local_builders + remote_builders).max(active_work);
        let last_user = self
            .last_user_activity_at
            .read()
            .map(|g| *g)
            .unwrap_or_else(|_| Utc::now());
        let idle_secs = Utc::now()
            .signed_duration_since(last_user)
            .num_seconds()
            .max(0) as u64;
        let cfg = self.goal_director_config();
        let cluster_idle = active_builders == 0 && idle_secs >= cfg.idle_grace_secs;
        (cluster_idle, idle_secs, active_builders)
    }

    pub async fn daily_usage_analytics(
        &self,
        days: u32,
        live_quotas: Option<&SubscriptionQuotasSnapshot>,
    ) -> DailyUsageAnalyticsDto {
        let owned;
        let quotas = match live_quotas {
            Some(q) => q,
            None => {
                owned = self.inspect_subscription_quotas_nonblocking().await;
                &owned
            }
        };
        let floor = self.goal_director_config().reserve_floor_percent;
        self.daemon_store
            .build_daily_usage_analytics(quotas, floor, days)
            .unwrap_or_else(|_| DailyUsageAnalyticsDto {
                generated_at: Utc::now(),
                days: days.clamp(1, 90),
                pace_insights: Vec::new(),
                provider_daily: Vec::new(),
                model_daily: Vec::new(),
            })
    }

    pub async fn project_quota_allocations(
        &self,
        days: u32,
    ) -> Vec<ProjectQuotaAllocationInsightDto> {
        let cfg = self.goal_director_config();
        let projects = self.list_project_overviews().await.unwrap_or_default();
        let usage = self
            .daemon_store
            .query_project_usage_summary(days)
            .unwrap_or_default();
        let dispatches = self
            .daemon_store
            .query_project_goal_dispatch_summary(days)
            .unwrap_or_default();
        let inputs: Vec<ProjectQuotaAllocationInput> = projects
            .into_iter()
            .map(|p| {
                let key = p.project_id.trim().to_ascii_lowercase();
                let (runs, tokens) = usage.get(&key).copied().unwrap_or((0, 0));
                let (goal_runs, last_dispatch_at) = dispatches.get(&key).copied().unwrap_or((0, None));
                ProjectQuotaAllocationInput {
                    project_id: p.project_id,
                    project_name: p.name,
                    recent_goal_dispatches: goal_runs,
                    recent_project_runs: runs,
                    recent_project_tokens: tokens,
                    last_goal_dispatch_at: last_dispatch_at,
                }
            })
            .collect();
        compute_project_quota_allocations(&inputs, &cfg.project_quota_shares, Utc::now())
    }

    pub async fn goal_director_overview(&self, days: u32) -> GoalDirectorOverviewDto {
        let config = self.goal_director_config();
        let goals = self.daemon_store.list_global_goals().unwrap_or_default();
        let dispatches = self.daemon_store.list_goal_dispatches(50).unwrap_or_default();
        let analytics = self.daily_usage_analytics(days, None).await;
        let project_allocations = self.project_quota_allocations(days).await;
        let (cluster_idle, idle_secs, active_builders_count) = self.cluster_idle_snapshot().await;
        GoalDirectorOverviewDto {
            config,
            goals,
            dispatches,
            analytics,
            project_allocations,
            cluster_idle,
            idle_secs,
            active_builders_count,
        }
    }

    /// Canonical `GoalDirectorAgent` resolver shared by the chat pipeline and autonomous sweep loop.
    fn resolve_goal_director_agent(&self) -> Option<Arc<dyn GoalDirectorAgent>> {
        self.ai_components.goal_director.clone().or_else(|| {
            self.resolve_live_goal_director_harness()
                .map(|a| a as Arc<dyn GoalDirectorAgent>)
        })
    }

    fn resolve_live_goal_director_harness(
        &self,
    ) -> Option<Arc<HarnessGoalDirectorAgent<harness::prelude::FallbackModel>>> {
        if !self.enable_live_llm {
            return None;
        }
        self.ai_components
            .shared_model
            .clone()
            .or_else(|| build_live_openai_model().ok().map(|(m, _)| m))
            .map(|model| {
                let mut agent = HarnessGoalDirectorAgent::new(model, self.clone());
                if let Some(ref bm) = self.ai_components.building_models {
                    agent = agent.with_building_models(bm.clone());
                }
                Arc::new(agent)
            })
    }

    /// Canonical `HumanTrierAgent` resolver shared by Chat, Project Manager dispatch, and Scheduler.
    pub fn resolve_human_trier_agent(&self) -> Option<Arc<dyn HumanTrierAgent>> {
        self.ai_components.human_trier.clone().or_else(|| {
            if !self.enable_live_llm {
                return None;
            }
            self.ai_components
                .shared_model
                .clone()
                .or_else(|| build_live_openai_model().ok().map(|(m, _)| m))
                .map(|model| {
                    let mut agent = HarnessHumanTrierAgent::new(model, self.clone());
                    if let Some(ref bm) = self.ai_components.building_models {
                        agent = agent.with_building_models(bm.clone());
                    }
                    Arc::new(agent) as Arc<dyn HumanTrierAgent>
                })
        })
    }

    /// Stage a concrete Global Goal dispatch (with pre-flight veto countdown, proposal wait, or immediate run).
    #[allow(clippy::too_many_arguments)]
    pub async fn stage_goal_dispatch(
        &self,
        goal_id: String,
        project_id: String,
        title: String,
        prompt: String,
        provider: String,
        window_id: Option<String>,
        required_harness: String,
        required_model: Option<String>,
        rationale: String,
        veto_window_secs_override: Option<u64>,
    ) -> Result<GoalDispatchDto> {
        let mut goal = self
            .daemon_store
            .get_global_goal(&goal_id)?
            .ok_or_else(|| RuntimeError::NotFound(format!("Global Goal `{goal_id}` not found")))?;
        if goal.status != GlobalGoalStatus::Active {
            return Err(RuntimeError::InvalidArgument(format!(
                "Global Goal `{}` is `{}` (must be active)",
                goal.title,
                goal.status.as_str()
            )));
        }
        let pid = ProjectId::new(project_id.trim());
        if !goal.applies_to_project(pid.as_str()) {
            return Err(RuntimeError::InvalidArgument(format!(
                "Global Goal `{}` does not apply to project `{pid}`",
                goal.title
            )));
        }
        let proj = self
            .registry()
            .store()
            .get_project(&pid)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| RuntimeError::NotFound(format!("project `{pid}` not found")))?;

        // Never auto-dispatch wildcard Global Goals onto a project whose workspace lives on an
        // isolated Sandbox Node unless the goal explicitly names that project_id.
        if let Some(ws) = proj.properties.git_repo.as_acquired() {
            let nodes = self.cluster_node_summaries().await;
            if let Some(sandbox_node) = nodes.iter().find(|n| {
                n.is_sandbox()
                    && (n.node_id.eq_ignore_ascii_case(ws.worker_id.as_str())
                        || n.label.eq_ignore_ascii_case(ws.worker_id.as_str()))
            }) {
                let explicitly_named = goal
                    .target_projects
                    .iter()
                    .any(|tp| tp.trim().eq_ignore_ascii_case(proj.id.as_str()));
                if !explicitly_named {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "project `{}` is hosted on isolated Sandbox Node `{}` — excluded from wildcard Global Goal dispatches (explicitly list `{}` in goal.target_projects to target it)",
                        proj.id, sandbox_node.label, proj.id
                    )));
                }
            }
        }

        let cfg = self.goal_director_config();
        // ANV-06: Deduplicate pending/active dispatches for the same (goal, project) and honor concurrency cap.
        let active_or_pending = self.daemon_store.active_or_pending_goal_dispatches()?;
        if let Some(existing) = active_or_pending
            .iter()
            .find(|d| d.goal_id == goal.id && d.project_id == proj.id.as_str())
        {
            return Err(RuntimeError::Conflict(format!(
                "Goal `{}` already has a `{}` dispatch (`{}`) for project `{}`",
                goal.title,
                existing.status.as_str(),
                existing.id,
                proj.id
            )));
        }
        let in_flight_count = active_or_pending
            .iter()
            .filter(|d| matches!(d.status, GoalDispatchStatus::Dispatched))
            .count();
        if in_flight_count >= cfg.max_concurrent_goal_runs.max(1) as usize {
            return Err(RuntimeError::Conflict(format!(
                "max concurrent goal runs ({}) already active",
                cfg.max_concurrent_goal_runs.max(1)
            )));
        }
        let quotas = self.inspect_subscription_quotas(false).await;
        let matching_sub = quotas
            .subscriptions
            .iter()
            .find(|s| s.status == "ok" && s.provider.eq_ignore_ascii_case(&provider));
        if let Some(ref wid) = window_id {
            let explicit_burst = matching_sub
                .and_then(|s| s.windows.iter().find(|w| w.id == *wid))
                .map(|w| w.is_short_burst_window())
                .unwrap_or_else(|| anvil_protocol::is_short_burst_quota_window_id(wid));
            if explicit_burst {
                return Err(RuntimeError::InvalidArgument(format!(
                    "window `{wid}` on provider `{provider}` is a short-burst (5h) rate-limit guardrail, not a weekly resetting quota to consume — target a weekly window instead"
                )));
            }
        }
        let matching_window = matching_sub.and_then(|s| {
            if let Some(ref wid) = window_id {
                s.windows.iter().find(|w| w.id == *wid).or_else(|| {
                    s.windows
                        .iter()
                        .find(|w| w.is_weekly_reset_window())
                        .or_else(|| s.windows.iter().find(|w| !w.is_short_burst_window()))
                })
            } else {
                s.windows
                    .iter()
                    .find(|w| w.is_weekly_reset_window())
                    .or_else(|| s.windows.iter().find(|w| !w.is_short_burst_window()))
            }
        });
        if let Some(sub) = matching_sub
            && !sub.windows.is_empty()
            && matching_window.is_none()
        {
            return Err(RuntimeError::InvalidArgument(format!(
                "provider `{provider}` only reports short-burst (5h) rate-limit windows and has no weekly resetting quota to consume"
            )));
        }
        if let Some(sub) = matching_sub
            && let Some(depleted) = sub.lowest_window_below_reserve_floor(cfg.reserve_floor_percent)
        {
            if depleted.is_short_burst_window() {
                return Err(RuntimeError::InvalidArgument(format!(
                    "provider `{provider}` short-window rate limit `{}` is running low at {:.1}% remaining (below reserve floor {:.1}%) — switch to another provider",
                    depleted.id, depleted.remaining_percent, cfg.reserve_floor_percent
                )));
            }
            return Err(RuntimeError::InvalidArgument(format!(
                "provider `{provider}` window `{}` is at {:.1}% remaining (below reserve floor {:.1}%)",
                depleted.id, depleted.remaining_percent, cfg.reserve_floor_percent
            )));
        }

        let norm_provider = provider.trim().to_ascii_lowercase();
        let mut norm_harness = required_harness.trim().to_ascii_lowercase();
        let mut norm_model = required_model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        // Ensure pool-specific dispatches actually hit the intended quota pool even when the
        // model argument was omitted!
        if norm_provider == "antigravity-3p" {
            if norm_harness.is_empty() || norm_harness == "claude" || norm_harness == "codex" {
                norm_harness = "agy".to_string();
            }
            if norm_model.is_none() {
                norm_model = Some("claude-sonnet-5-5-high".to_string());
            }
        } else if norm_provider == "google-ai-ultra-external" {
            if norm_harness.is_empty() || norm_harness == "agy" {
                norm_harness = "pi".to_string();
            }
            if norm_model.is_none() {
                norm_model = Some("google-ai-ultra/gemini-4-hydrogen".to_string());
            }
        }

        let now = Utc::now();
        let veto_secs = veto_window_secs_override
            .unwrap_or(cfg.veto_window_secs)
            .clamp(15, 3600);
        let (status, execute_at, immediate_mode) = match goal.autonomy {
            GoalAutonomyMode::PreFlightVeto => (
                GoalDispatchStatus::PendingVeto,
                Some(now + chrono::Duration::seconds(veto_secs as i64)),
                false,
            ),
            GoalAutonomyMode::ProposeOnly => (GoalDispatchStatus::AwaitingApproval, None, false),
            // ANV-06: Leave `execute_at = None` for Immediate mode so the 5s countdown ticker can
            // never race and double-dispatch it before `dispatch_goal_to_project` runs below.
            GoalAutonomyMode::Immediate => (GoalDispatchStatus::PendingVeto, None, true),
        };

        let dispatch = GoalDispatchDto {
            id: format!("gd-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
            goal_id: goal.id.clone(),
            goal_title: goal.title.clone(),
            project_id: proj.id.to_string(),
            title: title.trim().to_string(),
            prompt: prompt.trim().to_string(),
            provider: provider.trim().to_string(),
            window_id: window_id.or_else(|| matching_window.map(|w| w.id.clone())),
            required_harness: norm_harness,
            required_model: norm_model,
            rationale: rationale.trim().to_string(),
            status,
            created_at: now,
            execute_at,
            dispatched_at: None,
            resolved_at: None,
            resolution_note: None,
            signal_id: None,
            work_item_id: None,
            remaining_percent_at_plan: matching_window.filter(|w| w.metered).map(|w| w.remaining_percent),
            reset_after_secs_at_plan: matching_window.and_then(|w| w.reset_after_secs),
        };

        self.daemon_store.upsert_goal_dispatch(&dispatch)?;
        goal.push_note(GoalProgressNoteDto {
            id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
            timestamp: now,
            kind: "planned".to_string(),
            project_id: Some(dispatch.project_id.clone()),
            provider: Some(dispatch.provider.clone()),
            harness: Some(dispatch.required_harness.clone()),
            model: dispatch.required_model.clone(),
            summary: format!("Staged `{}` on `{}` ({})", dispatch.title, dispatch.project_id, dispatch.rationale),
        });
        let saved_goal = self.daemon_store.upsert_global_goal(goal)?;
        let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved_goal });
        let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
            dispatch: dispatch.clone(),
        });

        if !immediate_mode {
            self.publish_goal_dispatch_notice(&dispatch, veto_secs).await;
            return Ok(dispatch);
        }

        // Immediate autonomy mode: dispatch straight away (atomically claimed inside `dispatch_goal_to_project`).
        self.dispatch_goal_to_project(dispatch, true).await
    }

    async fn publish_goal_dispatch_notice(&self, dispatch: &GoalDispatchDto, veto_secs: u64) {
        let rem_label = dispatch
            .remaining_percent_at_plan
            .map(|r| format!("{:.0}% left", r));
        let reset_label = dispatch
            .reset_after_secs_at_plan
            .map(format_short_duration_secs);
        let quota_clause = match (&rem_label, &reset_label) {
            (Some(r), Some(t)) => format!("{} ({r}, resets in {t})", dispatch.provider),
            (Some(r), None) => format!("{} ({r})", dispatch.provider),
            _ => dispatch.provider.clone(),
        };
        let countdown_str = format_short_duration_secs(veto_secs);
        let headline = match dispatch.status {
            GoalDispatchStatus::PendingVeto => format!(
                "Goal Director is about to run **{}** on `{}` in **{}** using `{}` ({}) for Global Goal **{}**. Reason: {} — Reply \"stop\" or click Stop to cancel, or Run Now to start immediately.",
                dispatch.title,
                dispatch.project_id,
                countdown_str,
                dispatch.required_harness,
                quota_clause,
                dispatch.goal_title,
                dispatch.rationale,
            ),
            _ => format!(
                "Goal Director proposes running **{}** on `{}` using `{}` ({}) for Global Goal **{}**. Reason: {} — Click Run Now or reply \"run it\" to approve, or \"stop\" to dismiss.",
                dispatch.title,
                dispatch.project_id,
                dispatch.required_harness,
                quota_clause,
                dispatch.goal_title,
                dispatch.rationale,
            ),
        };

        let widget = ChatWidget::GoalDispatchNotice(GoalDispatchNoticeWidget {
            dispatch_id: dispatch.id.clone(),
            goal_id: dispatch.goal_id.clone(),
            goal_title: dispatch.goal_title.clone(),
            project_id: dispatch.project_id.clone(),
            title: dispatch.title.clone(),
            provider: dispatch.provider.clone(),
            required_harness: dispatch.required_harness.clone(),
            required_model: dispatch.required_model.clone(),
            rationale: dispatch.rationale.clone(),
            status: dispatch.status.as_str().to_string(),
            execute_at: dispatch.execute_at,
            remaining_percent_label: rem_label,
            reset_countdown_label: reset_label,
        });

        let facts = OutboundFacts::default()
            .with_subject(format!("Goal Director Pre-Flight: {}", dispatch.title))
            .with_fact(headline.clone());
        let item = OutboundItem::progress_report("goal_director:pre_flight", headline)
            .with_lane("goal_director")
            .with_project(dispatch.project_id.clone())
            .with_title(format!("Goal Director: {}", dispatch.title))
            .with_facts(facts)
            .with_widget(widget)
            .with_batchable(false);
        let _ = self.outbound_bus().publish(item).await;
    }

    /// Atomically veto / cancel a staged pre-flight or awaiting-approval Goal Director dispatch (`ANV-06`).
    pub async fn veto_goal_dispatch(
        &self,
        dispatch_id: &str,
        reason: Option<String>,
    ) -> Result<GoalDispatchDto> {
        let now = Utc::now();
        let note = reason
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Stopped by user before dispatch".to_string());
        let dispatch = self
            .daemon_store
            .atomic_veto_goal_dispatch(dispatch_id, &note, now)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("Goal dispatch `{dispatch_id}` not found"))
            })?;
        let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
            dispatch: dispatch.clone(),
        });

        let mut cfg = self.goal_director_config();
        cfg.last_decision_summary = Some(format!(
            "Vetoed `{}` ({}) on `{}`: {note}",
            dispatch.title, dispatch.id, dispatch.project_id
        ));
        let _ = self.update_goal_director_config(cfg);

        if let Ok(Some(mut goal)) = self.daemon_store.get_global_goal(&dispatch.goal_id) {
            goal.vetoed_count = goal.vetoed_count.saturating_add(1);
            goal.push_note(GoalProgressNoteDto {
                id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                timestamp: now,
                kind: "vetoed".to_string(),
                project_id: Some(dispatch.project_id.clone()),
                provider: Some(dispatch.provider.clone()),
                harness: Some(dispatch.required_harness.clone()),
                model: dispatch.required_model.clone(),
                summary: format!("Vetoed `{}` on `{}`: {note}", dispatch.title, dispatch.project_id),
            });
            if let Ok(saved) = self.daemon_store.upsert_global_goal(goal) {
                let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved });
            }
        }
        Ok(dispatch)
    }

    /// Execute a staged pre-flight, awaiting-approval, or failed Goal Director dispatch immediately.
    pub async fn execute_goal_dispatch_now(&self, dispatch_id: &str) -> Result<GoalDispatchDto> {
        let mut dispatch = self
            .daemon_store
            .get_goal_dispatch(dispatch_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("Goal dispatch `{dispatch_id}` not found"))
            })?;
        let is_retry_failed = dispatch.status == GoalDispatchStatus::Failed;
        if !dispatch.status.is_pending() && !is_retry_failed {
            return Err(RuntimeError::InvalidArgument(format!(
                "Goal dispatch `{dispatch_id}` is already `{}`",
                dispatch.status.as_str()
            )));
        }
        let parent_goal = self.daemon_store.get_global_goal(&dispatch.goal_id)?;
        if !parent_goal.is_some_and(|g| g.status == GlobalGoalStatus::Active) {
            return Err(RuntimeError::InvalidArgument(format!(
                "Parent Global Goal `{}` was deleted or is no longer active",
                dispatch.goal_id
            )));
        }
        if is_retry_failed {
            dispatch.status = GoalDispatchStatus::PendingVeto;
            dispatch.execute_at = None;
            dispatch.resolved_at = None;
            dispatch.resolution_note = None;
            self.daemon_store.upsert_goal_dispatch(&dispatch)?;
            let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
                dispatch: dispatch.clone(),
            });
        }
        self.dispatch_goal_to_project(dispatch, true).await
    }

    /// Execute any `PendingVeto` Goal Director dispatches whose countdown has expired
    /// (`execute_at <= now`), re-checking project idle state and all applicable provider
    /// quota reserve windows immediately before dispatching.
    pub async fn process_due_pending_veto_dispatches(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> Vec<GoalDispatchDto> {
        let due = self
            .daemon_store
            .due_pending_veto_dispatches(now)
            .unwrap_or_default();
        let mut results = Vec::with_capacity(due.len());
        for dispatch in due {
            if let Ok(updated) = self.dispatch_goal_to_project(dispatch, false).await {
                results.push(updated);
            }
        }
        results
    }

    /// Final pre-execution safety check + atomic authorization CAS + delivery of a Goal Director
    /// packet to the project's Docking Pad (`ANV-06`).
    pub async fn dispatch_goal_to_project(
        &self,
        dispatch: GoalDispatchDto,
        manual_override: bool,
    ) -> Result<GoalDispatchDto> {
        // 1. Pre-flight check against authoritative SQLite state BEFORE any async I/O.
        let latest = self
            .daemon_store
            .get_goal_dispatch(&dispatch.id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("Goal dispatch `{}` not found", dispatch.id))
            })?;
        if !latest.status.is_pending() {
            return Err(RuntimeError::Conflict(format!(
                "Goal dispatch `{}` cannot execute: current status is `{}`",
                latest.id,
                latest.status.as_str()
            )));
        }
        let parent_active = self
            .daemon_store
            .get_global_goal(&latest.goal_id)?
            .is_some_and(|g| g.status == GlobalGoalStatus::Active);
        if !parent_active {
            let cancelled = self.daemon_store.cancel_pending_dispatches_for_goal(
                &latest.goal_id,
                "Parent Global Goal was deleted or is no longer active",
                Utc::now(),
            )?;
            for d in &cancelled {
                let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated { dispatch: d.clone() });
            }
            return Err(RuntimeError::Conflict(format!(
                "Goal dispatch `{}` cancelled: parent Global Goal `{}` was deleted or deactivated",
                latest.id, latest.goal_id
            )));
        }

        let cfg = self.goal_director_config();
        let pid = ProjectId::new(latest.project_id.clone());

        if !manual_override {
            // Re-verify project is still idle unless allow_busy_projects is enabled.
            if let Ok(Some(snap)) = self.registry().project_snapshot(&pid).await {
                if snap.project.properties.builder_paused {
                    return self
                        .mark_goal_dispatch_skipped(
                            latest,
                            "Target project builder is paused".to_string(),
                        )
                        .await;
                }
                if !cfg.allow_busy_projects && snap.stack.active.is_some() {
                    return self
                        .mark_goal_dispatch_skipped(
                            latest,
                            "Target project became busy with active work before dispatch"
                                .to_string(),
                        )
                        .await;
                }
            }
            // Re-verify ALL metered windows on this provider remain above the reserve floor
            // (so a healthy 5h window never bypasses a depleted weekly window).
            let quotas = self.inspect_subscription_quotas(false).await;
            if let Some(sub) = quotas
                .subscriptions
                .iter()
                .find(|s| s.status == "ok" && s.provider.eq_ignore_ascii_case(&latest.provider))
                && let Some(depleted) =
                    sub.lowest_window_below_reserve_floor(cfg.reserve_floor_percent)
            {
                let skip_msg = if depleted.is_short_burst_window() {
                    format!(
                        "Provider `{}` short-window rate limit `{}` dropped to {:.1}% remaining (below {:.1}% reserve floor) — switch to another provider",
                        latest.provider, depleted.id, depleted.remaining_percent, cfg.reserve_floor_percent
                    )
                } else {
                    format!(
                        "Provider `{}` window `{}` dropped to {:.1}% remaining (below {:.1}% reserve floor)",
                        latest.provider, depleted.id, depleted.remaining_percent, cfg.reserve_floor_percent
                    )
                };
                return self.mark_goal_dispatch_skipped(latest, skip_msg).await;
            }
        }

        // 2. IMMEDIATELY BEFORE execution, perform an atomic SQLite CAS that:
        //    - verifies the dispatch is still pending (not vetoed or already dispatched during awaits),
        //    - revalidates parent Global Goal still exists & is Active,
        //    - prevents duplicate concurrent dispatches for the same (goal_id, project_id),
        //    - atomically transitions status -> Dispatched.
        let now = Utc::now();
        let signal_id = format!("sig-gd-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let dispatch = match self
            .daemon_store
            .claim_goal_dispatch_for_execution(&latest.id, now, &signal_id)?
        {
            GoalDispatchClaimOutcome::Claimed(claimed) => claimed,
            GoalDispatchClaimOutcome::NotFound => {
                return Err(RuntimeError::NotFound(format!(
                    "Goal dispatch `{}` no longer exists",
                    latest.id
                )));
            }
            GoalDispatchClaimOutcome::AlreadyResolved(existing) => {
                return Err(RuntimeError::Conflict(format!(
                    "Goal dispatch `{}` was already `{}` before execution",
                    existing.id,
                    existing.status.as_str()
                )));
            }
            GoalDispatchClaimOutcome::ParentGoalInactive(vetoed) => {
                let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
                    dispatch: vetoed.clone(),
                });
                return Err(RuntimeError::Conflict(format!(
                    "Goal dispatch `{}` aborted: parent Global Goal `{}` was deleted or deactivated",
                    vetoed.id, vetoed.goal_id
                )));
            }
            GoalDispatchClaimOutcome::DuplicateInFlight(skipped) => {
                let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
                    dispatch: skipped.clone(),
                });
                return Err(RuntimeError::Conflict(format!(
                    "Goal dispatch `{}` skipped: duplicate dispatch already in flight",
                    skipped.id
                )));
            }
        };

        let packet_summary = format!(
            "[Global Goal: {} ({}) | Dispatch: {}]\n\
             Task: {}\n\
             Quota context: {} -> harness `{}`{}\n\
             Rationale: {}\n\n\
             Directive:\n{}\n\n\
             Include `[goal_dispatch:{}]` in the work item prompt so completion automatically updates the Global Goal ledger.",
            dispatch.goal_title,
            dispatch.goal_id,
            dispatch.id,
            dispatch.title,
            dispatch.provider,
            dispatch.required_harness,
            dispatch
                .required_model
                .as_deref()
                .map(|m| format!(" (model `{m}`)"))
                .unwrap_or_default(),
            dispatch.rationale,
            dispatch.prompt,
            dispatch.id,
        );
        let mut packet = ProjectSignalPacket::new(
            signal_id.clone(),
            pid.clone(),
            ProjectSignalSourceKind::GoalDirector,
            dispatch.goal_id.clone(),
            format!("Goal Director: {}", dispatch.goal_title),
            "goal_director_quota_dispatch",
            packet_summary,
        );
        packet.required_harness = Some(dispatch.required_harness.clone());
        packet.required_model = dispatch.required_model.clone();

        let _ = self.emit_event(DaemonEvent::ProjectSignalEmitted {
            signal_id: signal_id.clone(),
            project_id: dispatch.project_id.clone(),
            source_kind: ProjectSignalSourceKind::GoalDirector.as_str().to_string(),
            source_id: dispatch.goal_id.clone(),
            source_label: format!("Goal Director: {}", dispatch.goal_title),
            trigger_reason: "goal_director_quota_dispatch".to_string(),
            summary: format!("{} ({})", dispatch.title, dispatch.required_harness),
            completed_work_ids: Vec::new(),
            proposed_work_titles: vec![dispatch.title.clone()],
        });
        let _ = self.floor_tx().send(ProjectFloorTrigger::InternalSignal {
            project_id: pid,
            signal: Box::new(packet),
        });
        let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
            dispatch: dispatch.clone(),
        });

        if let Ok(Some(mut goal)) = self.daemon_store.get_global_goal(&dispatch.goal_id) {
            goal.dispatch_count = goal.dispatch_count.saturating_add(1);
            goal.last_dispatched_at = Some(now);
            goal.push_note(GoalProgressNoteDto {
                id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                timestamp: now,
                kind: "dispatched".to_string(),
                project_id: Some(dispatch.project_id.clone()),
                provider: Some(dispatch.provider.clone()),
                harness: Some(dispatch.required_harness.clone()),
                model: dispatch.required_model.clone(),
                summary: format!(
                    "Dispatched `{}` to `{}` via `{}`",
                    dispatch.title, dispatch.project_id, dispatch.required_harness
                ),
            });
            if let Ok(saved) = self.daemon_store.upsert_global_goal(goal) {
                let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved });
            }
        }

        Ok(dispatch)
    }

    async fn mark_goal_dispatch_skipped(
        &self,
        mut dispatch: GoalDispatchDto,
        reason: String,
    ) -> Result<GoalDispatchDto> {
        let now = Utc::now();
        dispatch.status = GoalDispatchStatus::Skipped;
        dispatch.execute_at = None;
        dispatch.resolved_at = Some(now);
        dispatch.resolution_note = Some(reason.clone());
        self.daemon_store.upsert_goal_dispatch(&dispatch)?;
        let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
            dispatch: dispatch.clone(),
        });
        if let Ok(Some(mut goal)) = self.daemon_store.get_global_goal(&dispatch.goal_id) {
            goal.push_note(GoalProgressNoteDto {
                id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                timestamp: now,
                kind: "skipped".to_string(),
                project_id: Some(dispatch.project_id.clone()),
                provider: Some(dispatch.provider.clone()),
                harness: Some(dispatch.required_harness.clone()),
                model: dispatch.required_model.clone(),
                summary: format!("Skipped `{}`: {reason}", dispatch.title),
            });
            if let Ok(saved) = self.daemon_store.upsert_global_goal(goal) {
                let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved });
            }
        }
        Ok(dispatch)
    }

    /// Reconcile a terminal project work item back into any matching `Dispatched` GoalDispatch + GlobalGoal progress log.
    async fn reconcile_goal_dispatch_from_work_event(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
        title: &str,
        prompt: &str,
        succeeded: bool,
        summary: &str,
    ) {
        let Ok(dispatches) = self.daemon_store.list_goal_dispatches(100) else {
            return;
        };
        let pid_str = project_id.as_str();
        let project_dispatched: Vec<GoalDispatchDto> = dispatches
            .into_iter()
            .filter(|d| d.status == GoalDispatchStatus::Dispatched && d.project_id == pid_str)
            .collect();
        let matched = project_dispatched
            .iter()
            .find(|d| {
                let tag = format!("[goal_dispatch:{}]", d.id);
                let alt_tag = format!("Dispatch: {}", d.id);
                prompt.contains(&tag)
                    || prompt.contains(&alt_tag)
                    || prompt.contains(&d.id)
                    || title.eq_ignore_ascii_case(&d.title)
                    || d.work_item_id.as_deref() == Some(work_item_id)
            })
            .cloned()
            .or_else(|| {
                // If the PM rephrased the work item title without copying the dispatch tag and
                // this project only has one active Goal Director dispatch, reconcile it cleanly.
                if project_dispatched.len() == 1 {
                    project_dispatched.into_iter().next()
                } else {
                    None
                }
            });
        let Some(mut dispatch) = matched else {
            return;
        };
        let now = Utc::now();
        dispatch.work_item_id = Some(work_item_id.to_string());
        dispatch.status = if succeeded {
            GoalDispatchStatus::Completed
        } else {
            GoalDispatchStatus::Failed
        };
        dispatch.resolved_at = Some(now);
        let clipped_summary: String = summary.trim().chars().take(280).collect();
        dispatch.resolution_note = Some(if clipped_summary.is_empty() {
            if succeeded {
                format!("Completed `{title}`")
            } else {
                format!("Ended without completion (`{title}`)")
            }
        } else {
            clipped_summary.clone()
        });
        let _ = self.daemon_store.upsert_goal_dispatch(&dispatch);
        let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
            dispatch: dispatch.clone(),
        });

        if let Ok(Some(mut goal)) = self.daemon_store.get_global_goal(&dispatch.goal_id) {
            if succeeded {
                goal.completed_count = goal.completed_count.saturating_add(1);
            }
            goal.push_note(GoalProgressNoteDto {
                id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                timestamp: now,
                kind: if succeeded { "completed" } else { "failed" }.to_string(),
                project_id: Some(dispatch.project_id.clone()),
                provider: Some(dispatch.provider.clone()),
                harness: Some(dispatch.required_harness.clone()),
                model: dispatch.required_model.clone(),
                summary: format!(
                    "{} `{}` on `{}`{}",
                    if succeeded { "Completed" } else { "Failed" },
                    dispatch.title,
                    dispatch.project_id,
                    if clipped_summary.is_empty() {
                        String::new()
                    } else {
                        format!(": {clipped_summary}")
                    }
                ),
            });
            if let Ok(saved) = self.daemon_store.upsert_global_goal(goal) {
                let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved });
            }
        }
    }

    /// Reconcile any `Dispatched` Goal Director runs whose work item already finished or that have
    /// been stalled/blocked with no active builder on the target project (e.g. login/auth blocker
    /// rolled the lease back to `Queued`), so a blocked dispatch never deadlocks the autopilot.
    pub async fn reconcile_stale_or_blocked_goal_dispatches(&self) -> usize {
        let Ok(in_flight) = self.daemon_store.active_or_pending_goal_dispatches() else {
            return 0;
        };
        let now = Utc::now();
        let active_handoffs = self.browser.list_handoffs().await;
        let mut resolved = 0usize;

        for mut dispatch in in_flight {
            if dispatch.status != GoalDispatchStatus::Dispatched {
                continue;
            }
            let terminal = self.goal_dispatch_resolution(&dispatch, now, &active_handoffs).await;
            let Some((new_status, work_id, note)) = terminal else {
                continue;
            };

            let succeeded = new_status == GoalDispatchStatus::Completed;
            dispatch.status = new_status;
            dispatch.work_item_id = work_id;
            dispatch.resolved_at = Some(now);
            let clipped: String = note.trim().chars().take(280).collect();
            dispatch.resolution_note = Some(clipped.clone());
            let _ = self.daemon_store.upsert_goal_dispatch(&dispatch);
            let _ = self.emit_event(DaemonEvent::GoalDispatchUpdated {
                dispatch: dispatch.clone(),
            });

            if let Ok(Some(mut goal)) = self.daemon_store.get_global_goal(&dispatch.goal_id) {
                if succeeded {
                    goal.completed_count = goal.completed_count.saturating_add(1);
                }
                goal.push_note(GoalProgressNoteDto {
                    id: format!("gn-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                    timestamp: now,
                    kind: if succeeded { "completed" } else { "failed" }.to_string(),
                    project_id: Some(dispatch.project_id.clone()),
                    provider: Some(dispatch.provider.clone()),
                    harness: Some(dispatch.required_harness.clone()),
                    model: dispatch.required_model.clone(),
                    summary: format!(
                        "{} `{}` on `{}`: {}",
                        if succeeded { "Completed" } else { "Released stalled/blocked" },
                        dispatch.title,
                        dispatch.project_id,
                        clipped
                    ),
                });
                if let Ok(saved) = self.daemon_store.upsert_global_goal(goal) {
                    let _ = self.emit_event(DaemonEvent::GlobalGoalUpdated { goal: saved });
                }
            }
            resolved += 1;
        }
        resolved
    }

    async fn goal_dispatch_resolution(
        &self,
        dispatch: &GoalDispatchDto,
        now: chrono::DateTime<Utc>,
        active_handoffs: &[anvil_protocol::BrowserHandoffSessionDto],
    ) -> Option<(GoalDispatchStatus, Option<String>, String)> {
        const STALLED_NO_BUILDER_GRACE_SECS: i64 = 300;
        const HARD_MAX_DISPATCH_SECS: i64 = 7200;

        let started_at = dispatch.dispatched_at.unwrap_or(dispatch.created_at);
        let elapsed_secs = now.signed_duration_since(started_at).num_seconds().max(0);
        let pid = ProjectId::new(dispatch.project_id.clone());
        let snap = self.registry().project_snapshot(&pid).await.ok().flatten();

        let match_item = |wi: &WorkItem| -> bool {
            let tag = format!("[goal_dispatch:{}]", dispatch.id);
            let alt_tag = format!("Dispatch: {}", dispatch.id);
            wi.prompt.contains(&tag)
                || wi.prompt.contains(&alt_tag)
                || wi.prompt.contains(&dispatch.id)
                || wi.title.eq_ignore_ascii_case(&dispatch.title)
                || dispatch.work_item_id.as_deref() == Some(wi.id.as_str())
        };

        let mut terminal: Option<(GoalDispatchStatus, Option<String>, String)> = None;

        if let Some(ref snap) = snap {
            if let Some(done) = snap
                .stack
                .recent_terminal
                .iter()
                .find(|wi| match_item(wi) && wi.updated_at >= started_at)
            {
                let is_ok = done.status == anvil_projects::WorkItemStatus::Completed;
                let summary = done
                    .result_summary
                    .clone()
                    .unwrap_or_else(|| {
                        if is_ok {
                            format!("Completed `{}`", done.title)
                        } else {
                            format!("Ended ({}) `{}`", done.status.as_str(), done.title)
                        }
                    });
                terminal = Some((
                    if is_ok {
                        GoalDispatchStatus::Completed
                    } else {
                        GoalDispatchStatus::Failed
                    },
                    Some(done.id.to_string()),
                    summary,
                ));
            } else if snap.stack.active.is_none()
                && elapsed_secs >= STALLED_NO_BUILDER_GRACE_SECS
            {
                let waiting_handoff = active_handoffs.iter().find(|h| {
                    h.status == anvil_protocol::BrowserHandoffStatus::WaitingForUser
                });
                let reason = if let Some(h) = waiting_handoff {
                    format!(
                        "Blocked awaiting manual browser handoff (`{}`) with no active builder after {}m",
                        h.title,
                        elapsed_secs / 60
                    )
                } else if snap.project.properties.builder_paused {
                    "Target project builder is paused with no active run".to_string()
                } else if !snap.stack.queued.is_empty() {
                    format!(
                        "Blocked or rolled back to queued ({} queued, no active builder after {}m)",
                        snap.stack.queued.len(),
                        elapsed_secs / 60
                    )
                } else {
                    format!(
                        "No active builder or work item after {}m; releasing Goal Director slot",
                        elapsed_secs / 60
                    )
                };
                terminal = Some((GoalDispatchStatus::Failed, dispatch.work_item_id.clone(), reason));
            } else if elapsed_secs >= HARD_MAX_DISPATCH_SECS {
                terminal = Some((
                    GoalDispatchStatus::Failed,
                    dispatch.work_item_id.clone(),
                    format!(
                        "Timed out after {}m without completing",
                        elapsed_secs / 60
                    ),
                ));
            }
        } else if elapsed_secs >= STALLED_NO_BUILDER_GRACE_SECS {
            terminal = Some((
                GoalDispatchStatus::Failed,
                dispatch.work_item_id.clone(),
                format!("Target project `{}` is no longer tracked", dispatch.project_id),
            ));
        }
        terminal
    }

    /// Run one Goal Director evaluation sweep (zero-LLM pre-gate unless `force=true`, then live Goal Director AI).
    pub async fn trigger_goal_director_sweep(
        &self,
        reason: &str,
        force: bool,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<serde_json::Value> {
        let Ok(_guard) = self.goal_sweep_lock.try_lock() else {
            return Ok(json!({
                "ran": false,
                "reason": "Goal Director sweep already in progress",
            }));
        };

        let cfg = self.goal_director_config();
        let goals = self.daemon_store.list_global_goals()?;
        let active_goals: Vec<&GlobalGoalDto> = goals
            .iter()
            .filter(|g| g.status == GlobalGoalStatus::Active)
            .collect();
        if active_goals.is_empty() {
            return Ok(json!({
                "ran": false,
                "reason": "No active Global Goals configured yet",
            }));
        }

        let _ = self.reconcile_stale_or_blocked_goal_dispatches().await;

        let in_flight = self.daemon_store.active_or_pending_goal_dispatches()?;
        if !force && in_flight.len() >= cfg.max_concurrent_goal_runs as usize {
            return Ok(json!({
                "ran": false,
                "reason": format!(
                    "Already at max_concurrent_goal_runs ({}/{})",
                    in_flight.len(),
                    cfg.max_concurrent_goal_runs
                ),
            }));
        }

        let (cluster_idle, idle_secs, active_builders) = self.cluster_idle_snapshot().await;
        if !force && !cluster_idle && !cfg.allow_busy_projects {
            return Ok(json!({
                "ran": false,
                "reason": format!(
                    "Cluster is not idle yet (active_builders={active_builders}, idle_secs={idle_secs}s < {}s)",
                    cfg.idle_grace_secs
                ),
            }));
        }

        // Refresh quotas so daily usage history & live reset countdowns are fresh.
        let quotas = self.inspect_subscription_quotas(true).await;
        // A provider has usable Goal Director headroom ONLY when ALL its metered windows (weekly
        // AND 5h burst guards) remain at or above the reserve floor AND it has a consumable
        // weekly resetting window or active unmetered external pool (a healthy 5h window alone
        // never triggers consumption sweeps).
        let has_headroom = quotas
            .subscriptions
            .iter()
            .any(|sub| sub.has_consumable_headroom(cfg.reserve_floor_percent));
        if !force && !has_headroom {
            let mut next_cfg = self.goal_director_config();
            next_cfg.last_evaluation_at = Some(Utc::now());
            next_cfg.next_evaluation_at = Some(
                Utc::now() + chrono::Duration::seconds(next_cfg.evaluation_interval_secs as i64),
            );
            next_cfg.last_decision_summary = Some(format!(
                "No subscription provider currently has consumable weekly/pool headroom above {:.0}% reserve floor (with healthy 5h guard)",
                cfg.reserve_floor_percent
            ));
            let _ = self.update_goal_director_config(next_cfg);
            return Ok(json!({
                "ran": false,
                "reason": "No provider currently has consumable weekly/pool headroom above reserve floor",
            }));
        }

        let Some(gd_harness) = self.resolve_live_goal_director_harness() else {
            return Err(RuntimeError::Internal(
                "Goal Director live LLM is not configured on this runtime".to_string(),
            ));
        };

        let run_id = format!("gd-sweep-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let _ = self.emit_event(DaemonEvent::GoalDirectorRunStatus {
            run_id: run_id.clone(),
            status: "started".to_string(),
            summary: format!("Evaluating daily quota pace & Global Goals ({reason})"),
            provider: None,
            model: gd_harness.resolved_model_name(),
            input_tokens: 0,
            output_tokens: 0,
        });

        let started_before = self.daemon_store.list_goal_dispatches(5)?.first().map(|d| d.id.clone());
        let res = gd_harness
            .run_autonomous_sweep(run_id.clone(), reason, force, events)
            .await;

        let now = Utc::now();
        match res {
            Ok(out) => {
                if out.input_tokens > 0 || out.output_tokens > 0 {
                    let _ = self.emit_event(DaemonEvent::LlmUsageRecorded {
                        call_id: run_id.clone(),
                        lane: "goal_director".to_string(),
                        project_id: None,
                        source_label: "Goal Director".to_string(),
                        model: out.model.clone(),
                        input_tokens: out.input_tokens,
                        output_tokens: out.output_tokens,
                        cached_input_tokens: 0,
                    });
                }
                let mut updated_cfg = self.goal_director_config();
                updated_cfg.last_evaluation_at = Some(now);
                if updated_cfg.next_evaluation_at.is_none_or(|t| t <= now) {
                    updated_cfg.next_evaluation_at = Some(
                        now + chrono::Duration::seconds(updated_cfg.evaluation_interval_secs as i64),
                    );
                }
                if !out.content.trim().is_empty() {
                    updated_cfg.last_decision_summary =
                        Some(truncate_summary_clean(out.content.trim(), 600));
                }
                let _ = self.update_goal_director_config(updated_cfg);

                let staged_dispatch = self
                    .daemon_store
                    .list_goal_dispatches(5)
                    .ok()
                    .and_then(|list| list.into_iter().next())
                    .filter(|d| Some(&d.id) != started_before.as_ref());

                let _ = self.emit_event(DaemonEvent::GoalDirectorRunStatus {
                    run_id: run_id.clone(),
                    status: "completed".to_string(),
                    summary: out.content.clone(),
                    provider: staged_dispatch.as_ref().map(|d| d.provider.clone()),
                    model: out.model.clone(),
                    input_tokens: out.input_tokens,
                    output_tokens: out.output_tokens,
                });

                Ok(json!({
                    "ran": true,
                    "run_id": run_id,
                    "summary": out.content,
                    "staged_dispatch": staged_dispatch,
                    "model": out.model,
                    "input_tokens": out.input_tokens,
                    "output_tokens": out.output_tokens,
                    "tool_calls_executed": out.tool_calls_executed,
                }))
            }
            Err(err) => {
                let mut updated_cfg = self.goal_director_config();
                updated_cfg.last_evaluation_at = Some(now);
                updated_cfg.next_evaluation_at = Some(
                    now + chrono::Duration::seconds(updated_cfg.evaluation_interval_secs as i64),
                );
                updated_cfg.last_decision_summary = Some(format!("Sweep failed: {err}"));
                let _ = self.update_goal_director_config(updated_cfg);
                let _ = self.emit_event(DaemonEvent::GoalDirectorRunStatus {
                    run_id: run_id.clone(),
                    status: "failed".to_string(),
                    summary: err.to_string(),
                    provider: None,
                    model: gd_harness.resolved_model_name(),
                    input_tokens: 0,
                    output_tokens: 0,
                });
                Err(RuntimeError::Internal(format!(
                    "Goal Director sweep failed: {err}"
                )))
            }
        }
    }

    /// Wake `System Ops` (`lane_ops`) in **strictly advisory mode** after the zero-LLM
    /// [`crate::telemetry::TelemetryThresholdWatcher`] confirms one or more sustained
    /// resource or subscription quota threshold breaches.
    ///
    /// Guarantees:
    /// - Zero silent model downgrading, harness switching, or process killing.
    /// - Publishes one concise heads-up onto `OutboundChatBus` (Chat/Studio/Mobile).
    /// - Optionally drops a lightweight advisory `OPS` packet onto a Project Manager's
    ///   Docking Pad **only** for projects that currently have an actively `Busy` builder
    ///   thread running on the constrained node or constrained subscription's harness.
    pub async fn trigger_telemetry_threshold_ops(
        &self,
        breaches: Vec<TelemetryThresholdBreach>,
        resources: Option<ClusterResourcesSnapshot>,
        quotas: Option<SubscriptionQuotasSnapshot>,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<String> {
        if breaches.is_empty() {
            return Ok(String::new());
        }

        // Identify all currently Busy threads across projects so System Ops has live context
        // AND we only notify PMs that are actively building on a constrained node/harness.
        let projects = self.registry().list_projects().await.unwrap_or_default();
        let mut busy_threads: Vec<(ProjectId, TrackedThread)> = Vec::new();
        for proj in &projects {
            if proj.properties.builder_paused {
                continue;
            }
            if let Ok(threads) = self.registry().list_threads(&proj.id).await {
                for t in threads {
                    if t.status.is_active_turn() {
                        busy_threads.push((proj.id.clone(), t));
                    }
                }
            }
        }

        // Format compact deterministic telemetry summary & fallback advisory message.
        let breach_lines: Vec<String> = breaches
            .iter()
            .map(|b| format!("- [{}] {}", b.kind, b.detail))
            .collect();

        let mut telemetry_lines: Vec<String> = Vec::new();
        if let Some(ref res) = resources {
            for n in &res.nodes {
                if !n.online {
                    telemetry_lines.push(format!("- Node `{}`: offline", n.node_label));
                    continue;
                }
                let cpu_s = n
                    .cpu_usage_percent
                    .map(|c| format!("{c:.1}%"))
                    .unwrap_or_else(|| "n/a".into());
                let disk_part = match n.canonical_disk_available_percent() {
                    Some(pct) => format!(
                        "Disk {pct:.1}% free ({:.1}/{:.1} GiB avail)",
                        n.disk_available_gib, n.disk_total_gib
                    ),
                    None => "Disk n/a".to_string(),
                };
                let builders_part = match n.canonical_active_builders() {
                    Some(cnt) => format!("active builders={cnt}"),
                    None => "active builders=unavailable".to_string(),
                };
                telemetry_lines.push(format!(
                    "- Node `{}` ({}): CPU {cpu_s} ({} vCPU), RAM {:.1}% ({:.1}/{:.1} GiB), {disk_part}, {builders_part}",
                    n.node_label,
                    n.role,
                    n.logical_cpus,
                    n.mem_used_percent,
                    n.mem_used_mib as f64 / 1024.0,
                    n.mem_total_mib as f64 / 1024.0,
                ));
            }
        }
        if let Some(ref qs) = quotas {
            let low_guard = self
                .goal_director_config()
                .reserve_floor_percent
                .max(self.telemetry_watch_config().quota_remaining_warn_percent);
            for s in &qs.subscriptions {
                if s.status != "ok" {
                    continue;
                }
                let mut wins: Vec<String> = s
                    .windows
                    .iter()
                    .filter(|w| !w.metered || !w.is_short_burst_window() || w.remaining_percent < low_guard)
                    .map(|w| {
                        if !w.metered {
                            format!("{}=active pool", w.label)
                        } else if w.is_short_burst_window() {
                            format!("{}={:.1}% left (LOW 5h guard)", w.label, w.remaining_percent)
                        } else {
                            format!("{}={:.1}% left", w.label, w.remaining_percent)
                        }
                    })
                    .collect();
                if wins.is_empty() {
                    wins = s
                        .windows
                        .iter()
                        .map(|w| format!("{}={:.1}% left", w.label, w.remaining_percent))
                        .collect();
                }
                telemetry_lines.push(format!(
                    "- Subscription `{}` ({}): {}",
                    s.display_name,
                    s.harnesses.join("/"),
                    wins.join(", ")
                ));
            }
        }

        let busy_summary = if busy_threads.is_empty() {
            "none".to_string()
        } else {
            busy_threads
                .iter()
                .map(|(pid, t)| {
                    format!(
                        "- `{pid}`: harness=`{}`, worker=`{}`, model=`{}`",
                        t.harness_kind,
                        t.worker_id.as_str(),
                        t.model
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let watch_cfg = self.telemetry_watch_config();
        let disk_low_nodes: Vec<String> = breaches
            .iter()
            .filter(|b| b.kind == "disk_low")
            .map(|b| b.subject.clone())
            .collect();
        let auto_disk_cleanup = watch_cfg.disk_cleanup_on_low_disk && !disk_low_nodes.is_empty();

        let fallback_advisory = format!(
            "Heads up ({}):\n{}\n\nCurrent cluster headroom:\n{}",
            if auto_disk_cleanup {
                "low-disk cleanup guard enabled"
            } else {
                "advisory only — no models or builders were changed"
            },
            breach_lines.join("\n"),
            if telemetry_lines.is_empty() {
                "- (no additional telemetry snapshot attached)".to_string()
            } else {
                telemetry_lines.join("\n")
            }
        );

        // Run System Ops (`lane_ops`) if available; gracefully fall back to deterministic text.
        let advisory_text = if let Some(ops_agent) = self.resolve_system_ops_agent() {
            let mut global_context = self
                .registry()
                .global_context()
                .await
                .unwrap_or_default();
            global_context.nodes = self.cluster_node_summaries().await;
            global_context.quota_summary = self.cached_quota_summary_line().await;
            let history_tail = self.history().recent(6).await.unwrap_or_default();

            let burst_id = anvil_messages::BurstId::generate();
            let call_id = format!(
                "ops-watch-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..10]
            );
            let (ops_topic, directive) = if auto_disk_cleanup {
                (
                    "telemetry_disk_cleanup".to_string(),
                    format!(
                        "[Deterministic Threshold Watcher -> System Ops | LOW-DISK SAFE AUTO-CLEANUP]\n\
                         One or more sustained thresholds crossed their warning limits (disk_cleanup_on_low_disk=true for node(s): {}):\n{}\n\n\
                         Live Telemetry Snapshot:\n{}\n\n\
                         Currently Busy Projects:\n{}\n\n\
                         Instructions (SAFE REGENERABLE CLEANUP ONLY):\n\
                         - NEVER downgrade models, switch harnesses, kill active builds, or edit project source code.\n\
                         - NEVER delete persisted Anvil data (`~/.local/share/anvil-agentd`, `~/.local/share/anvil-viz/recordings`, `/var/lib/anvil-agentd`), credentials, dirty git work, or non-regenerable state/archive directories (`~/.local/state/*`, `_checkout-archive`, `_worktrees`) without asking the operator first.\n\
                         - Run 1-2 batched `run_ops_code` scripts on the low-disk node(s) ({}) to: (1) record `df -h` before, (2) safely prune regenerable caches (`uv cache prune`, `pnpm store prune`, `npm`/`pip` caches, stale `/tmp` files not in use) and stale Rust `target/` directories ONLY for untouched repos with no active build/builder process, (3) measure `df -h` after, and (4) identify any remaining large non-regenerable space hogs.\n\
                         - Report concisely: before/after free GiB & %, exact items cleaned + GiB reclaimed, and any large non-regenerable directories that need operator approval before deletion.",
                        disk_low_nodes.join(", "),
                        breach_lines.join("\n"),
                        if telemetry_lines.is_empty() {
                            "(none)".to_string()
                        } else {
                            telemetry_lines.join("\n")
                        },
                        busy_summary,
                        disk_low_nodes.join(", "),
                    ),
                )
            } else {
                (
                    "telemetry_threshold_alert".to_string(),
                    format!(
                        "[Deterministic Threshold Watcher -> System Ops | ADVISORY ONLY]\n\
                         One or more sustained cluster resource or subscription quota thresholds crossed their warning limits (verified across consecutive samples with hysteresis):\n{}\n\n\
                         Live Telemetry Snapshot:\n{}\n\n\
                         Currently Busy Projects:\n{}\n\n\
                         Instructions (STRICTLY ADVISORY):\n\
                         - NEVER silently downgrade models, switch harnesses, kill builds, or mutate project state.\n\
                         - Synthesize a brief, calm, actionable heads-up (3-6 lines max) for the operator stating: (1) exactly what crossed its threshold, (2) which other node or subscription currently has headroom, and (3) one optional next step the operator can choose if they want.",
                        breach_lines.join("\n"),
                        if telemetry_lines.is_empty() {
                            "(none)".to_string()
                        } else {
                            telemetry_lines.join("\n")
                        },
                        busy_summary
                    ),
                )
            };

            let configured_model = ops_agent.resolved_model_name();
            if let Some(ev_tx) = events {
                let _ = ev_tx.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "system_ops".to_string(),
                    project_id: None,
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!(
                        "[Threshold Watcher -> OPS] {}",
                        breaches
                            .iter()
                            .map(|b| format!("{}:{}", b.kind, b.subject))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    context_preview: global_context.render_for_prompt(),
                });
            }

            let ops_req = SystemOpsRequest {
                call_id: call_id.clone(),
                burst_id: burst_id.clone(),
                project_id: None,
                topic: ops_topic,
                directive,
                history_tail,
                global_context,
            };

            match ops_agent.handle(ops_req, events).await {
                Ok(out) => {
                    let model = out.model.clone().or(configured_model);
                    if let Some(ev_tx) = events {
                        let _ = ev_tx.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id,
                            lane: "system_ops".to_string(),
                            project_id: None,
                            model,
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.content.clone(),
                        });
                    }
                    let trimmed = out.content.trim();
                    if trimmed.is_empty() {
                        fallback_advisory
                    } else {
                        trimmed.to_string()
                    }
                }
                Err(err) => {
                    if let Some(ev_tx) = events {
                        let _ = ev_tx.send(CategorizerEvent::ResponderFailed {
                            call_id,
                            burst_id,
                            lane: "system_ops".to_string(),
                            project_id: None,
                            model: configured_model,
                            error: err.to_string(),
                            destination: None,
                            message_ids: Vec::new(),
                        });
                    }
                    fallback_advisory
                }
            }
        } else {
            fallback_advisory
        };

        // 1. Publish one calm, non-blocking update to Chat/Studio/Mobile.
        let report_title = if auto_disk_cleanup {
            "System Ops Low-Disk Hygiene Report"
        } else {
            "System Ops Resource & Quota Advisory"
        };
        let report_subject = if auto_disk_cleanup {
            "System Ops Low-Disk Hygiene & Resource Watch"
        } else {
            "System Ops Resource & Quota Advisory (advisory only)"
        };
        let mut outbound_facts = OutboundFacts::default()
            .with_subject(report_subject)
            .with_scope_completed(auto_disk_cleanup)
            .with_facts(breaches.iter().map(|b| b.detail.clone()));
        if auto_disk_cleanup {
            outbound_facts = outbound_facts.with_facts(
                advisory_text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(12)
                    .map(ToString::to_string),
            );
        } else if let Some(first_line) = advisory_text.lines().find(|l| !l.trim().is_empty()) {
            outbound_facts = outbound_facts.with_fact(first_line.trim().to_string());
        }
        let item = if auto_disk_cleanup {
            OutboundItem::result("system_ops:telemetry_watch", advisory_text.clone())
        } else {
            OutboundItem::progress_report("system_ops:telemetry_watch", advisory_text.clone())
        };
        let _ = self
            .outbound_bus()
            .publish(
                item.with_lane("system_ops")
                    .with_title(report_title)
                    .with_facts(outbound_facts)
                    .with_requires_reply(false)
                    .with_batchable(false),
            )
            .await;

        // 2. Optionally dock a lightweight advisory packet ONLY onto projects with an actively
        //    Busy builder running on a breached node or breached subscription's harness.
        let mut affected_projects: HashSet<ProjectId> = HashSet::new();
        for (pid, thread) in &busy_threads {
            let tw = thread.worker_id.as_str();
            let th = thread.harness_kind.to_string();
            let hit = breaches.iter().any(|b| match b.kind.as_str() {
                "disk_low" | "memory_high" | "cpu_high" => {
                    let breach_node_id = b
                        .alert_key
                        .split_once(':')
                        .map(|(_, nid)| nid)
                        .unwrap_or("");
                    let is_self_node = breach_node_id
                        .eq_ignore_ascii_case(self.identity.node_id.as_str())
                        || b.subject.eq_ignore_ascii_case(&self.identity.label);
                    tw.eq_ignore_ascii_case(breach_node_id)
                        || tw.eq_ignore_ascii_case(&b.subject)
                        || (is_self_node && thread.worker_id.is_local())
                }
                "quota_low" => {
                    let provider = b.subject.split('/').next().unwrap_or("");
                    let matching_harnesses: Vec<&str> = quotas
                        .as_ref()
                        .and_then(|q| q.subscriptions.iter().find(|s| s.provider == provider))
                        .map(|s| s.harnesses.iter().map(String::as_str).collect())
                        .unwrap_or_else(|| match provider {
                            "anthropic-claude" => vec!["claude"],
                            "openai-codex" => vec!["codex", "pi"],
                            "google-ai-ultra" | "antigravity-3p" => vec!["agy"],
                            "google-ai-ultra-external" => vec!["pi"],
                            _ => vec![],
                        });
                    matching_harnesses
                        .iter()
                        .any(|h| h.eq_ignore_ascii_case(&th))
                }
                _ => false,
            });
            if hit {
                affected_projects.insert(pid.clone());
            }
        }

        for pid in affected_projects {
            let pkt_id = format!(
                "ops-adv-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..10]
            );
            let signal = ProjectSignalPacket::new(
                pkt_id.clone(),
                pid.clone(),
                ProjectSignalSourceKind::SystemOps,
                pkt_id,
                "System Ops (Telemetry Watch)".to_string(),
                "telemetry_advisory".to_string(),
                format!(
                    "[ADVISORY ONLY — DO NOT ABORT, DOWNGRADE, OR SWITCH HARNESS WITHOUT USER APPROVAL]\n\
                     System Ops detected a sustained resource/quota threshold crossing relevant to an active build on `{pid}`:\n{advisory_text}\n\n\
                     Leave the running builder undisturbed unless it fails; keep this context in mind if the user asks to rebalance."
                ),
            );
            let _ = self.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                project_id: pid,
                signal: Box::new(signal),
            });
        }

        Ok(advisory_text)
    }

    async fn resolve_workspace_inspect_target(
        &self,
        project_id: &ProjectId,
        worker_id: Option<&str>,
        workspace_path: Option<&str>,
    ) -> std::result::Result<(WorkerId, String, bool, String), WireError> {
        let proj = self.registry().get_project(project_id).await.ok().flatten();
        let requested_wid = worker_id.map(str::trim).filter(|s| !s.is_empty());

        let resolved_wid = if let Some(raw) = requested_wid {
            self.leadership.resolve_worker_id(Some(raw))
        } else if let Some(ref p) = proj
            && let Some(b) = p.properties.git_repo.as_acquired()
        {
            self.leadership.resolve_worker_id(Some(b.worker_id.as_str()))
        } else {
            WorkerId::new(self.identity.node_id.as_str())
        };

        let is_local = self.workers().is_local_worker(&resolved_wid).await
            || resolved_wid.is_local()
            || resolved_wid.as_str().eq_ignore_ascii_case(self.identity.node_id.as_str())
            || resolved_wid.as_str().eq_ignore_ascii_case(&self.identity.label);

        let target_label = if is_local {
            self.identity.label.clone()
        } else {
            let status = self.cluster_status().await;
            status
                .peers
                .iter()
                .find(|p| {
                    p.node_id.as_str().eq_ignore_ascii_case(resolved_wid.as_str())
                        || p.label.eq_ignore_ascii_case(resolved_wid.as_str())
                })
                .map(|p| p.label.clone())
                .unwrap_or_else(|| resolved_wid.as_str().to_string())
        };

        let resolved_path = if let Some(explicit) = workspace_path.map(str::trim).filter(|s| !s.is_empty()) {
            explicit.to_string()
        } else if let Some(ref p) = proj {
            let from_replica = p.properties.workspace_replicas.iter().find_map(|r| {
                let matches = r.worker_id.as_str().eq_ignore_ascii_case(resolved_wid.as_str())
                    || (!r.worker_label.is_empty() && r.worker_label.eq_ignore_ascii_case(&target_label))
                    || (is_local && r.worker_id.is_local())
                    || requested_wid.is_some_and(|raw| {
                        r.worker_id.as_str().eq_ignore_ascii_case(raw)
                            || r.worker_label.eq_ignore_ascii_case(raw)
                    });
                matches.then(|| r.path.clone())
            });
            if let Some(rp) = from_replica {
                rp
            } else if let Some(b) = p.properties.git_repo.as_acquired()
                && (b.worker_id.as_str().eq_ignore_ascii_case(resolved_wid.as_str())
                    || (is_local && b.worker_id.is_local())
                    || requested_wid.is_none())
            {
                b.path.clone()
            } else {
                return Err(WireError::new(
                    WireErrorCode::NotFound,
                    format!(
                        "project '{project_id}' has no workspace path recorded on node '{target_label}'"
                    ),
                ));
            }
        } else {
            return Err(WireError::new(
                WireErrorCode::NotFound,
                format!("project '{project_id}' not found and no workspace_path supplied"),
            ));
        };

        Ok((resolved_wid, target_label, is_local, resolved_path))
    }

    /// Idempotently install Chromium, Linux virtual display/AT-SPI (`Xvfb`), and `trycua/cua`
    /// (`cua-driver`) across one or more cluster nodes, streaming live install output over the
    /// standard Ops stream and refreshing live node capabilities immediately.
    pub async fn install_browser_stack(
        &self,
        req: BrowserStackInstallRequest,
    ) -> BrowserStackInstallBatchResult {
        let script = build_browser_stack_install_script(&req);
        let timeout_secs = req.timeout_secs.unwrap_or(300).clamp(30, 600);
        let ops_req = OpsCodeExecRequest {
            exec_id: format!("brw-{}", uuid::Uuid::new_v4().simple()),
            language: OpsCodeLanguage::Bash,
            code: script,
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(timeout_secs),
            target_node: req.target_node.clone(),
            principal: OpsCallerPrincipal::system_ops_agent(Some(self.identity.node_id.clone())),
        };
        let batch = self.execute_ops_code(ops_req).await;

        let mut results = Vec::with_capacity(batch.results.len());
        for node_res in batch.results {
            let parsed = parse_install_summary_json(&node_res.stdout);
            let mut browser_path = parsed.browser_path;
            let mut browser_version = parsed.browser_version;
            let mut cua_driver_path = parsed.cua_driver_path;
            let mut cua_driver_version = parsed.cua_driver_version;
            let mut xvfb_path = parsed.xvfb_path;
            let mut browseros_available = false;
            let mut capabilities_after = Vec::new();

            if let Ok((_, _, PeerBrowserRpcResponse::Status(status))) = self
                .call_browser_rpc_on_node(
                    Some(node_res.node_id.as_str()),
                    PeerBrowserRpcRequest::InspectStatus,
                )
                .await
            {
                if browser_path.is_none() {
                    browser_path = status.browser_path;
                }
                if browser_version.is_none() {
                    browser_version = status.browser_version;
                }
                if cua_driver_path.is_none() {
                    cua_driver_path = status.cua_driver_path;
                }
                if cua_driver_version.is_none() {
                    cua_driver_version = status.cua_driver_version;
                }
                if xvfb_path.is_none() {
                    xvfb_path = status.xvfb_path;
                }
                browseros_available = status.browseros_available;
                capabilities_after = status.capabilities;
            }

            let stdout_excerpt: String = node_res.stdout.chars().take(1600).collect();
            let stderr_excerpt: String = node_res.stderr.chars().take(800).collect();
            results.push(BrowserStackNodeResult {
                node_id: node_res.node_id,
                node_label: node_res.node_label,
                ok: node_res.ok,
                exit_code: node_res.exit_code,
                duration_ms: node_res.duration_ms,
                browser_path,
                browser_version,
                cua_driver_path,
                cua_driver_version,
                xvfb_path,
                browseros_available,
                doctor_summary: parsed.doctor_summary,
                capabilities_after,
                stdout_excerpt,
                stderr_excerpt,
                error: node_res.error,
            });
        }

        let all_ok = !results.is_empty() && results.iter().all(|r| r.ok);
        BrowserStackInstallBatchResult {
            exec_id: batch.exec_id,
            all_ok,
            results,
        }
    }

    /// Open a Live Browser Handoff session on `target_node` (starting managed Chromium + CDP when
    /// available so Studio & Mobile get a live interactive screenshot + click/type view, plus
    /// optional clickable OAuth link & loopback callback relay).
    #[allow(clippy::too_many_arguments)]
    pub async fn open_browser_handoff(
        &self,
        target_node: Option<&str>,
        project_id: Option<&str>,
        backend: BrowserBackendKind,
        title: &str,
        reason: &str,
        target_url: Option<&str>,
        oauth_url: Option<&str>,
        callback_port: Option<u16>,
        profile: &str,
    ) -> std::result::Result<BrowserHandoffSessionDto, String> {
        let (node_id, node_label, _is_local) = self.resolve_browser_target_node(target_node).await?;
        let slug = sanitize_profile_slug(profile);
        let normalized_project_id = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*" && *s != "system_ops")
            .map(ToString::to_string);
        let launch_url = target_url.or(oauth_url);

        // Deduplicate concurrent active handoffs for the same (node, profile, title) so repeated
        // auth/takeover triggers update the existing card instead of spawning duplicate cards.
        let normalized_title = title.trim();
        let existing_active = self.browser.list_handoffs().await.into_iter().find(|s| {
            s.status == BrowserHandoffStatus::WaitingForUser
                && s.node_id == node_id
                && s.profile == slug
                && s.title.eq_ignore_ascii_case(normalized_title)
        });
        if let Some(mut existing) = existing_active {
            existing.reason = reason.trim().to_string();
            if existing.project_id.is_none() && normalized_project_id.is_some() {
                existing.project_id = normalized_project_id;
            }
            if let Some(url) = target_url {
                existing.target_url = Some(url.to_string());
                existing.current_url = Some(url.to_string());
            }
            if let Some(url) = oauth_url {
                existing.oauth_url = Some(url.to_string());
            }
            if callback_port.is_some() {
                existing.callback_port = callback_port;
            }
            existing.updated_at = Utc::now();
            self.browser.upsert_handoff(existing.clone()).await;
            let _ = self.emit_event(DaemonEvent::BrowserHandoffUpdated {
                session: existing.clone(),
            });
            return Ok(existing);
        }

        let mut cdp_port = None;
        let mut current_url = launch_url.map(ToString::to_string);
        let mut page_title = None;
        let mut interactive_stream = false;
        let mut resolved_backend = backend;

        if backend != BrowserBackendKind::BrowserOsNeo {
            if let Ok((_, _, PeerBrowserRpcResponse::ManagedBrowserReady {
                cdp_port: port,
                current_url: url,
                page_title: ptitle,
                ..
            })) = self
                .call_browser_rpc_on_node(
                    Some(node_id.as_str()),
                    PeerBrowserRpcRequest::EnsureManagedBrowser {
                        profile: slug.clone(),
                        start_url: launch_url.map(ToString::to_string),
                        viewport_width: 1280,
                        viewport_height: 800,
                    },
                )
                .await
            {
                cdp_port = Some(port);
                if url.is_some() {
                    current_url = url;
                }
                page_title = ptitle;
                interactive_stream = true;
                if resolved_backend == BrowserBackendKind::Auto {
                    resolved_backend = BrowserBackendKind::CuaDriver;
                }
            }
        }

        let now = Utc::now();
        let session = BrowserHandoffSessionDto {
            session_id: format!("brw-handoff-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            node_id,
            node_label,
            project_id: normalized_project_id,
            backend: resolved_backend,
            title: title.trim().to_string(),
            reason: reason.trim().to_string(),
            target_url: target_url.map(ToString::to_string),
            current_url,
            page_title,
            oauth_url: oauth_url.map(ToString::to_string),
            callback_port,
            profile: slug,
            cdp_port,
            interactive_stream,
            status: BrowserHandoffStatus::WaitingForUser,
            completion_note: None,
            created_at: now,
            updated_at: now,
        };

        self.browser.upsert_handoff(session.clone()).await;
        let _ = self.emit_event(DaemonEvent::BrowserHandoffUpdated {
            session: session.clone(),
        });
        Ok(session)
    }

    pub async fn list_browser_handoffs(&self) -> Vec<BrowserHandoffSessionDto> {
        self.browser.list_handoffs().await
    }

    pub async fn capture_browser_handoff_frame(
        &self,
        session_id: &str,
    ) -> std::result::Result<BrowserHandoffFrameDto, String> {
        let session = self
            .browser
            .get_handoff(session_id)
            .await
            .ok_or_else(|| format!("unknown browser handoff session '{session_id}'"))?;
        if session.status == BrowserHandoffStatus::Closed {
            return Err(format!(
                "browser handoff session '{session_id}' is closed and no longer serves frames"
            ));
        }
        let (_, _, resp) = self
            .call_browser_rpc_on_node(
                Some(session.node_id.as_str()),
                PeerBrowserRpcRequest::CaptureCdpFrame {
                    profile: session.profile.clone(),
                    session_id: session.session_id.clone(),
                },
            )
            .await?;
        match resp {
            PeerBrowserRpcResponse::Frame(mut frame) => {
                frame.status = session.status;
                if frame.current_url != session.current_url || frame.page_title != session.page_title
                {
                    let mut updated = session;
                    updated.current_url = frame.current_url.clone();
                    updated.page_title = frame.page_title.clone();
                    updated.interactive_stream = true;
                    updated.updated_at = Utc::now();
                    self.browser.upsert_handoff(updated).await;
                }
                Ok(frame)
            }
            PeerBrowserRpcResponse::Error { message } => Err(message),
            other => Err(format!("unexpected capture frame response: {other:?}")),
        }
    }

    pub async fn dispatch_browser_handoff_input(
        &self,
        session_id: &str,
        input: BrowserHandoffInput,
    ) -> std::result::Result<BrowserHandoffFrameDto, String> {
        let session = self
            .browser
            .get_handoff(session_id)
            .await
            .ok_or_else(|| format!("unknown browser handoff session '{session_id}'"))?;
        if session.status == BrowserHandoffStatus::Closed {
            return Err(format!(
                "browser handoff session '{session_id}' is closed and does not accept input"
            ));
        }
        let (_, _, resp) = self
            .call_browser_rpc_on_node(
                Some(session.node_id.as_str()),
                PeerBrowserRpcRequest::DispatchCdpInput {
                    profile: session.profile.clone(),
                    session_id: session.session_id.clone(),
                    input,
                },
            )
            .await?;
        match resp {
            PeerBrowserRpcResponse::Frame(mut frame) => {
                frame.status = session.status;
                let mut updated = session;
                updated.current_url = frame.current_url.clone();
                updated.page_title = frame.page_title.clone();
                updated.interactive_stream = true;
                updated.updated_at = Utc::now();
                self.browser.upsert_handoff(updated).await;
                Ok(frame)
            }
            PeerBrowserRpcResponse::Error { message } => Err(message),
            other => Err(format!("unexpected dispatch input response: {other:?}")),
        }
    }

    pub async fn relay_browser_oauth_callback(
        &self,
        session_id: &str,
        callback_url: &str,
    ) -> std::result::Result<String, String> {
        let session = self
            .browser
            .get_handoff(session_id)
            .await
            .ok_or_else(|| format!("unknown browser handoff session '{session_id}'"))?;
        if session.status == BrowserHandoffStatus::Closed {
            return Err(format!(
                "browser handoff session '{session_id}' is closed and cannot relay OAuth callbacks"
            ));
        }
        let normalized_url = crate::browser::resolve_oauth_callback_input(
            callback_url,
            session.oauth_url.as_deref(),
            session.callback_port,
        )?;
        let msg = self
            .relay_direct_oauth_callback(
                Some(session.node_id.as_str()),
                &normalized_url,
                session.callback_port,
            )
            .await?;
        Ok(msg)
    }

    pub async fn relay_direct_oauth_callback(
        &self,
        target_node: Option<&str>,
        callback_url: &str,
        expected_port: Option<u16>,
    ) -> std::result::Result<String, String> {
        let (_, node_label, resp) = self
            .call_browser_rpc_on_node(
                target_node,
                PeerBrowserRpcRequest::RelayOAuthCallback {
                    callback_url: callback_url.to_string(),
                    expected_port,
                },
            )
            .await?;
        match resp {
            PeerBrowserRpcResponse::OAuthCallbackRelayed {
                status_code,
                target_url,
                body_excerpt,
            } => Ok(format!(
                "Relayed OAuth callback to '{node_label}' ({target_url}) -> HTTP {status_code}: {}",
                if body_excerpt.trim().is_empty() {
                    "(empty body)".to_string()
                } else {
                    body_excerpt.trim().to_string()
                }
            )),
            PeerBrowserRpcResponse::Error { message } => Err(message),
            other => Err(format!("unexpected OAuth relay response: {other:?}")),
        }
    }

    fn resolve_pending_replies_for_handoff(&self, session: &BrowserHandoffSessionDto) {
        let Ok(open_pending) = self.daemon_store.list_pending_replies(None) else {
            return;
        };
        for pr in open_pending {
            if pr.kind != "blocker" || !pr.choices.is_empty() || pr.question_prompt.is_some() {
                continue;
            }
            let mentions_session = pr.content.contains(&session.session_id);
            let same_project = matches!(
                (session.project_id.as_deref(), pr.project_id.as_deref()),
                (Some(sp), Some(pp)) if sp.eq_ignore_ascii_case(pp)
            );
            if (mentions_session || same_project)
                && let Ok(Some(dest)) = self.daemon_store.resolve_pending_reply(&pr.message_id)
            {
                let resolved_by = self.head_cursor().seq + 1;
                let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                    message_id: pr.message_id,
                    destination: dest,
                    resolved_by_seq: resolved_by,
                });
            }
        }
    }

    pub async fn complete_browser_handoff(
        &self,
        session_id: &str,
        note: Option<String>,
    ) -> std::result::Result<BrowserHandoffSessionDto, String> {
        let mut session = self
            .browser
            .get_handoff(session_id)
            .await
            .ok_or_else(|| format!("unknown browser handoff session '{session_id}'"))?;
        session.status = BrowserHandoffStatus::Completed;
        session.completion_note = note;
        session.updated_at = Utc::now();
        self.browser.upsert_handoff(session.clone()).await;
        let _ = self.emit_event(DaemonEvent::BrowserHandoffUpdated {
            session: session.clone(),
        });
        self.resolve_pending_replies_for_handoff(&session);
        Ok(session)
    }

    pub async fn close_browser_handoff(
        &self,
        session_id: &str,
    ) -> std::result::Result<BrowserHandoffSessionDto, String> {
        let mut session = self
            .browser
            .get_handoff(session_id)
            .await
            .ok_or_else(|| format!("unknown browser handoff session '{session_id}'"))?;
        session.status = BrowserHandoffStatus::Closed;
        session.updated_at = Utc::now();
        self.browser.upsert_handoff(session.clone()).await;
        let _ = self.emit_event(DaemonEvent::BrowserHandoffUpdated {
            session: session.clone(),
        });
        self.resolve_pending_replies_for_handoff(&session);
        Ok(session)
    }

    /// Attach a custom [`OpsCodeAuthorizer`] (e.g., ZITADEL OIDC/RBAC verifier) onto this node.
    pub fn attach_ops_authorizer(&self, authorizer: Arc<dyn OpsCodeAuthorizer>) {
        self.ops_runner.attach_authorizer(authorizer);
    }

    pub fn ops_policy_summary(&self) -> OpsPolicySummary {
        self.ops_runner.policy_summary()
    }

    /// Cancel an active local or remote-peer `run_ops_code` execution by `exec_id`.
    pub fn cancel_ops_code(&self, exec_id: &str) -> bool {
        self.ops_runner.cancel(exec_id)
    }

    /// Execute `request` on the local daemon, a specific cluster peer (e.g. `archlinux`),
    /// comma-separated targets, or `"all"` online nodes in parallel.
    ///
    /// Emits durable `OpsCodeStarted` / `OpsCodeFinished` audit events and real-time ephemeral
    /// `OpsCodeChunk` events so any connected CLI, Studio, or Follower client watches live output
    /// from one location.
    pub async fn execute_ops_code(&self, mut request: OpsCodeExecRequest) -> OpsCodeBatchResult {
        if request.exec_id.trim().is_empty() {
            request.exec_id = format!("ops-{}", uuid::Uuid::new_v4().simple());
        }
        if request.principal.subject.trim().is_empty() {
            request.principal = OpsCallerPrincipal::system_ops_agent(Some(self.identity.node_id.clone()));
        } else if request.principal.origin_node.is_none() {
            request.principal.origin_node = Some(self.identity.node_id.clone());
        }

        let batch_exec_id = request.exec_id.clone();
        let language = request.language;
        let cluster = self.cluster_status().await;

        #[derive(Clone)]
        enum ResolvedTarget {
            Local,
            Peer { node_id: NodeId, label: String },
            Error { label: String, message: String },
        }

        let mut targets: Vec<ResolvedTarget> = Vec::new();
        let raw_target = request
            .target_node
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match raw_target {
            None => targets.push(ResolvedTarget::Local),
            Some(sel) if sel.eq_ignore_ascii_case("all") || sel == "*" => {
                targets.push(ResolvedTarget::Local);
                for peer in &cluster.peers {
                    if peer.online && !peer.platform.is_sandbox() {
                        targets.push(ResolvedTarget::Peer {
                            node_id: peer.node_id.clone(),
                            label: peer.label.clone(),
                        });
                    }
                }
            }
            Some(sel) => {
                let mut seen: HashSet<String> = HashSet::new();
                for token in sel.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if token.eq_ignore_ascii_case("local")
                        || token.eq_ignore_ascii_case(self.identity.node_id.as_str())
                        || token.eq_ignore_ascii_case(&self.identity.label)
                    {
                        if seen.insert(self.identity.node_id.to_string()) {
                            targets.push(ResolvedTarget::Local);
                        }
                        continue;
                    }
                    if let Some(peer) = cluster.peers.iter().find(|p| {
                        p.label.eq_ignore_ascii_case(token)
                            || p.node_id.as_str().eq_ignore_ascii_case(token)
                            || p.advertise_addr.trim_end_matches('/')
                                == token.trim_end_matches('/')
                    }) {
                        if seen.insert(peer.node_id.to_string()) {
                            if peer.online {
                                targets.push(ResolvedTarget::Peer {
                                    node_id: peer.node_id.clone(),
                                    label: peer.label.clone(),
                                });
                            } else {
                                targets.push(ResolvedTarget::Error {
                                    label: peer.label.clone(),
                                    message: format!(
                                        "target peer '{}' ({}) is currently offline",
                                        peer.label, peer.node_id
                                    ),
                                });
                            }
                        }
                    } else {
                        targets.push(ResolvedTarget::Error {
                            label: token.to_string(),
                            message: format!(
                                "unknown target node '{token}' (available: local '{}'{})",
                                self.identity.label,
                                if cluster.peers.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        ", peers: {}",
                                        cluster
                                            .peers
                                            .iter()
                                            .map(|p| format!(
                                                "{} [{}]",
                                                p.label,
                                                if p.online { "online" } else { "offline" }
                                            ))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    )
                                }
                            ),
                        });
                    }
                }
                if targets.is_empty() {
                    targets.push(ResolvedTarget::Local);
                }
            }
        }

        let cancel_rx = self.ops_runner.register_cancel_handle(&batch_exec_id);
        let code_preview = preview_code_snippet(&request.code, 140);
        let captured_code = capture_ops_code_for_audit(&request.code, MAX_OPS_AUDIT_CODE_BYTES);
        let mut join_set = tokio::task::JoinSet::new();

        for (idx, target) in targets.into_iter().enumerate() {
            let rt = self.clone();
            let req = request.clone();
            let batch_id = batch_exec_id.clone();
            let preview = code_preview.clone();
            let full_code = captured_code.clone();
            let c_rx = cancel_rx.clone();

            join_set.spawn(async move {
                match target {
                    ResolvedTarget::Error { label, message } => {
                        let res = OpsCodeNodeResult {
                            exec_id: batch_id,
                            node_id: NodeId::new(label.clone()),
                            node_label: label,
                            language: req.language,
                            ok: false,
                            exit_code: -1,
                            timed_out: false,
                            cancelled: false,
                            truncated: false,
                            duration_ms: 0,
                            stdout: String::new(),
                            stderr: String::new(),
                            error: Some(message),
                        };
                        (idx, res)
                    }
                    ResolvedTarget::Local => {
                        let node_id = rt.identity.node_id.clone();
                        let node_label = rt.identity.label.clone();
                        let _ = rt.emit_event(DaemonEvent::OpsCodeStarted {
                            exec_id: batch_id.clone(),
                            target_node_id: node_id.clone(),
                            target_node_label: node_label.clone(),
                            language: req.language,
                            caller: req.principal.subject.clone(),
                            code_preview: preview,
                            code: Some(full_code),
                            cwd: req.cwd.clone(),
                        });

                        let (frame_tx, mut frame_rx) = mpsc::unbounded_channel();
                        let rt_ev = rt.clone();
                        let pump = tokio::spawn(async move {
                            while let Some(frame) = frame_rx.recv().await {
                                if let PeerOpsWsServerFrame::Chunk {
                                    exec_id,
                                    node_id,
                                    node_label,
                                    stream,
                                    seq,
                                    data,
                                } = frame
                                {
                                    let _ = rt_ev.emit_event(DaemonEvent::OpsCodeChunk {
                                        exec_id,
                                        target_node_id: node_id,
                                        target_node_label: node_label,
                                        stream,
                                        seq,
                                        data,
                                    });
                                }
                            }
                        });

                        let res = rt
                            .ops_runner
                            .execute_local_streaming(
                                req,
                                false,
                                rt.has_cluster_token(),
                                Some(frame_tx),
                                Some(c_rx),
                            )
                            .await;
                        let _ = pump.await;
                        let excerpt = build_ops_output_excerpt(&res);
                        let _ = rt.emit_event(DaemonEvent::OpsCodeFinished {
                            exec_id: res.exec_id.clone(),
                            target_node_id: res.node_id.clone(),
                            target_node_label: res.node_label.clone(),
                            language: res.language,
                            ok: res.ok,
                            exit_code: res.exit_code,
                            timed_out: res.timed_out,
                            cancelled: res.cancelled,
                            truncated: res.truncated,
                            duration_ms: res.duration_ms,
                            output_excerpt: excerpt,
                            error: res.error.clone(),
                        });
                        if res.ok {
                            rt.refresh_local_platform_capabilities().await;
                        }
                        (idx, res)
                    }
                    ResolvedTarget::Peer { node_id, label } => {
                        let _ = rt.emit_event(DaemonEvent::OpsCodeStarted {
                            exec_id: batch_id.clone(),
                            target_node_id: node_id.clone(),
                            target_node_label: label.clone(),
                            language: req.language,
                            caller: req.principal.subject.clone(),
                            code_preview: preview,
                            code: Some(full_code),
                            cwd: req.cwd.clone(),
                        });

                        let (frame_tx, mut frame_rx) = mpsc::unbounded_channel();
                        let rt_ev = rt.clone();
                        let pump = tokio::spawn(async move {
                            while let Some(frame) = frame_rx.recv().await {
                                if let PeerOpsWsServerFrame::Chunk {
                                    exec_id,
                                    node_id,
                                    node_label,
                                    stream,
                                    seq,
                                    data,
                                } = frame
                                {
                                    let _ = rt_ev.emit_event(DaemonEvent::OpsCodeChunk {
                                        exec_id,
                                        target_node_id: node_id,
                                        target_node_label: node_label,
                                        stream,
                                        seq,
                                        data,
                                    });
                                }
                            }
                        });

                        // AA-014: Pre-check required interpreter capability on the target peer before
                        // dispatching doomed scripts (e.g. Python onto an Arch node lacking python).
                        let required_interp_cap = match req.language {
                            OpsCodeLanguage::Python => Some("python"),
                            OpsCodeLanguage::Node => Some("node"),
                            _ => None,
                        };
                        let peer_missing_interp = if let Some(cap) = required_interp_cap {
                            let peer_opt = rt
                                .cluster_status()
                                .await
                                .peers
                                .into_iter()
                                .find(|p| p.node_id == node_id);
                            peer_opt.and_then(|peer| {
                                if !peer.platform.is_empty() && !peer.platform.has_capability(cap) {
                                    Some((cap, peer.platform))
                                } else {
                                    None
                                }
                            })
                        } else {
                            None
                        };

                        let res = if let Some((missing_cap, peer_platform)) = peer_missing_interp {
                            drop(frame_tx);
                            let hint = crate::readiness::remediation_for_missing_tool(
                                missing_cap,
                                &peer_platform,
                            );
                            OpsCodeNodeResult {
                                exec_id: batch_id.clone(),
                                node_id: node_id.clone(),
                                node_label: label.clone(),
                                language: req.language,
                                ok: false,
                                exit_code: 127,
                                timed_out: false,
                                cancelled: false,
                                truncated: false,
                                duration_ms: 0,
                                stdout: String::new(),
                                stderr: format!(
                                    "Pre-flight readiness check failed on '{label}': missing required interpreter `{missing_cap}`. {hint}"
                                ),
                                error: Some(format!(
                                    "missing required interpreter `{missing_cap}` on '{label}'. {hint}"
                                )),
                            }
                        } else if let Some(ops) = rt.peer_ops() {
                            ops.stream_ops_code_on_peer(
                                node_id.as_str(),
                                &label,
                                req,
                                frame_tx,
                                c_rx,
                            )
                            .await
                        } else {
                            drop(frame_tx);
                            OpsCodeNodeResult {
                                exec_id: batch_id.clone(),
                                node_id: node_id.clone(),
                                node_label: label.clone(),
                                language: req.language,
                                ok: false,
                                exit_code: -1,
                                timed_out: false,
                                cancelled: false,
                                truncated: false,
                                duration_ms: 0,
                                stdout: String::new(),
                                stderr: String::new(),
                                error: Some(
                                    "PeerMeshManager ops bridge is not attached on this standalone runtime"
                                        .to_string(),
                                ),
                            }
                        };
                        let _ = pump.await;

                        let excerpt = build_ops_output_excerpt(&res);
                        let _ = rt.emit_event(DaemonEvent::OpsCodeFinished {
                            exec_id: res.exec_id.clone(),
                            target_node_id: res.node_id.clone(),
                            target_node_label: res.node_label.clone(),
                            language: res.language,
                            ok: res.ok,
                            exit_code: res.exit_code,
                            timed_out: res.timed_out,
                            cancelled: res.cancelled,
                            truncated: res.truncated,
                            duration_ms: res.duration_ms,
                            output_excerpt: excerpt,
                            error: res.error.clone(),
                        });
                        (idx, res)
                    }
                }
            });
        }

        let mut indexed: Vec<(usize, OpsCodeNodeResult)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            if let Ok(item) = joined {
                indexed.push(item);
            }
        }
        self.ops_runner.unregister_cancel_handle(&batch_exec_id);

        indexed.sort_by_key(|(idx, _)| *idx);
        let results: Vec<OpsCodeNodeResult> = indexed.into_iter().map(|(_, r)| r).collect();
        let all_ok = !results.is_empty() && results.iter().all(|r| r.ok);

        OpsCodeBatchResult {
            exec_id: batch_exec_id,
            language,
            all_ok,
            results,
        }
    }

    pub fn has_cluster_token(&self) -> bool {
        self.peer_ops()
            .map(|ops| ops.has_cluster_token())
            .unwrap_or(false)
    }

    /// Live cluster node summaries (local leader + peers with OS/capabilities/harnesses) for
    /// Categorizer, General Q, System Ops, and Project Manager context.
    pub async fn cluster_node_summaries(&self) -> Vec<ClusterNodeSummary> {
        let mut nodes = self.leadership.cluster_node_summaries();
        // AA-010 / AA-011 / AA-013: Enrich ClusterNodeSummary with non-blocking stale-while-revalidate
        // cached live disk/CPU/RAM, shared physical-host combined builder counts, and existing repo
        // hints so hot-path chat & PM calls incur 0ms blocking telemetry latency.
        const PLACEMENT_CACHE_TTL: Duration = Duration::from_secs(10);
        let (cached_snap, needs_bg_refresh) = {
            let guard = self.resource_cache.read().await;
            match guard.as_ref() {
                Some((at, s)) if at.elapsed() < PLACEMENT_CACHE_TTL => (Some(s.clone()), false),
                Some((_, s)) => (Some(s.clone()), true),
                None => (None, true),
            }
        };
        if needs_bg_refresh {
            let rt_bg = self.clone();
            tokio::spawn(async move {
                let _ = rt_bg.inspect_node_resources(None).await;
            });
        }
        if let Some(res_snap) = cached_snap {
            let projects = self.registry().list_projects().await.unwrap_or_default();
            self.apply_telemetry_to_node_summaries(&mut nodes, &res_snap, &projects);
        }
        nodes
    }

    pub(crate) fn apply_telemetry_to_node_summaries(
        &self,
        nodes: &mut [ClusterNodeSummary],
        res_snap: &ClusterResourcesSnapshot,
        projects: &[Project],
    ) {
        let self_id = self.identity.node_id.as_str();
        let self_label = self.identity.label.as_str();
        let mut combined_by_host: HashMap<String, usize> = HashMap::new();
        for pool in &res_snap.shared_host_pools {
            combined_by_host.insert(pool.physical_host_id.clone(), pool.combined_active_builders);
        }

        for node in nodes.iter_mut() {
            if let Some(m) = res_snap.nodes.iter().find(|r| {
                r.node_id.eq_ignore_ascii_case(&node.node_id)
                    || r.node_label.eq_ignore_ascii_case(&node.label)
            }) {
                let host_key = m
                    .physical_host_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&m.node_id);
                node.telemetry.physical_host_id = m.physical_host_id.clone();
                if m.disk_total_bytes > 0 || m.disk_total_gib > 0.0 {
                    node.telemetry.disk_available_mib =
                        Some((m.disk_available_gib * 1024.0).round().max(0.0) as u64);
                    node.telemetry.disk_total_mib =
                        Some((m.disk_total_gib * 1024.0).round().max(0.0) as u64);
                    node.telemetry.disk_available_bytes = if m.disk_total_bytes > 0 {
                        Some(m.disk_available_bytes)
                    } else {
                        None
                    };
                    node.telemetry.disk_total_bytes = if m.disk_total_bytes > 0 {
                        Some(m.disk_total_bytes)
                    } else {
                        None
                    };
                    node.telemetry.disk_available_tenths_pct = m
                        .canonical_disk_available_percent()
                        .map(|p| (p * 10.0).round().clamp(0.0, 1000.0) as u16);
                }
                node.telemetry.cpu_used_tenths_pct = m
                    .cpu_usage_percent
                    .map(|c| (c * 10.0).round().clamp(0.0, 1000.0) as u16);
                if m.mem_total_mib > 0 {
                    node.telemetry.mem_used_tenths_pct =
                        Some((m.mem_used_percent * 10.0).round().clamp(0.0, 1000.0) as u16);
                }
                match m.canonical_active_builders() {
                    Some(cnt) => {
                        node.telemetry.active_builders = cnt;
                        node.telemetry.active_builders_known = Some(true);
                        node.telemetry.combined_host_active_builders = combined_by_host
                            .get(host_key)
                            .copied()
                            .unwrap_or(cnt);
                    }
                    None => {
                        node.telemetry.active_builders = 0;
                        node.telemetry.active_builders_known = Some(false);
                        node.telemetry.combined_host_active_builders =
                            combined_by_host.get(host_key).copied().unwrap_or(0);
                    }
                }
            }

            // Record existing repo/replica presence & warm local build caches (AA-010 #3).
            let is_self_node = node.is_local || node.node_id.eq_ignore_ascii_case(self_id);
            for p in projects {
                let pid = p.id.to_string();
                let binding_path = p.properties.git_repo.as_acquired().and_then(|b| {
                    let matches = b.worker_id.as_str().eq_ignore_ascii_case(&node.node_id)
                        || b.worker_id.as_str().eq_ignore_ascii_case(&node.label)
                        || (is_self_node
                            && (b.worker_id.is_local()
                                || b.worker_id.as_str().eq_ignore_ascii_case(self_label)));
                    matches.then(|| b.path.as_str())
                });
                let replica_path = p
                    .properties
                    .workspace_replicas
                    .iter()
                    .find(|r| {
                        r.worker_id.as_str().eq_ignore_ascii_case(&node.node_id)
                            || r.worker_label.eq_ignore_ascii_case(&node.label)
                            || (is_self_node && r.worker_id.is_local())
                    })
                    .map(|r| r.path.as_str());

                if let Some(repo_path) = binding_path.or(replica_path) {
                    if !node.telemetry.existing_repo_projects.contains(&pid) {
                        node.telemetry.existing_repo_projects.push(pid.clone());
                    }
                    // On local node we can directly verify warm build cache dirs; on remote nodes,
                    // treat a synced replica with sync_generation > 0 as a warm repo target.
                    let warm = if is_self_node {
                        let rp = std::path::Path::new(repo_path);
                        rp.join("target").is_dir()
                            || rp.join("node_modules").is_dir()
                            || rp.join(".venv").is_dir()
                    } else {
                        p.properties.workspace_replicas.iter().any(|r| {
                            r.sync_generation > 0
                                && (r.worker_id.as_str().eq_ignore_ascii_case(&node.node_id)
                                    || r.worker_label.eq_ignore_ascii_case(&node.label))
                        })
                    };
                    if warm && !node.telemetry.warm_cache_projects.contains(&pid) {
                        node.telemetry.warm_cache_projects.push(pid);
                    }
                }
            }
        }
    }

    /// Re-probe local host capabilities (`cargo`, `node`, `python`, etc.), re-apply persisted
    /// operator overrides, and propagate immediately to `LeadershipController` + `WorkerRegistry`
    /// so newly installed toolchains appear live across heartbeats without restarting the daemon.
    pub async fn refresh_local_platform_capabilities(&self) -> NodePlatform {
        let extra = self.extra_capabilities.clone();
        let mut probed = tokio::task::spawn_blocking(move || probe_local_platform(&extra))
            .await
            .unwrap_or_else(|_| probe_local_platform(&self.extra_capabilities));
        let persisted_add = load_meta_string_list(&self.daemon_store, "node:capabilities_add");
        let persisted_remove =
            load_meta_string_list(&self.daemon_store, "node:capabilities_remove");
        if !persisted_add.is_empty() || !persisted_remove.is_empty() {
            probed = apply_capability_updates(probed, &persisted_add, &persisted_remove);
        }
        if self.sandbox {
            probed.sandbox = true;
            probed.sandbox_root = self
                .sandbox_root
                .as_ref()
                .map(|p| p.to_string_lossy().to_string());
            if !probed
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case("sandbox"))
            {
                probed.capabilities.push("sandbox".to_string());
            }
        }
        self.leadership.set_self_platform(probed.clone());
        self.workers()
            .register_worker_host_with_platform(
                WorkerId::new(self.identity.node_id.as_str()),
                self.identity.label.clone(),
                true,
                true,
                probed.os.clone(),
                probed.environment.clone(),
                probed.arch.clone(),
                probed.capabilities.clone(),
            )
            .await;
        probed
    }

    /// Add or remove custom capability tags on this daemon node (persisted in `daemon.db`) and
    /// immediately propagate to `LeadershipController` and `WorkerRegistry`.
    pub async fn update_node_capabilities(
        &self,
        add: Vec<String>,
        remove: Vec<String>,
    ) -> Result<NodePlatform> {
        let mut saved_add = load_meta_string_list(&self.daemon_store, "node:capabilities_add");
        let mut saved_remove = load_meta_string_list(&self.daemon_store, "node:capabilities_remove");
        for tag in &add {
            if let Some(norm) = normalize_capability_tag(tag) {
                saved_remove.retain(|x| x != &norm);
                if !saved_add.contains(&norm) {
                    saved_add.push(norm);
                }
            }
        }
        for tag in &remove {
            if let Some(norm) = normalize_capability_tag(tag) {
                saved_add.retain(|x| x != &norm);
                if !saved_remove.contains(&norm) {
                    saved_remove.push(norm);
                }
            }
        }
        save_meta_string_list(&self.daemon_store, "node:capabilities_add", &saved_add)?;
        save_meta_string_list(&self.daemon_store, "node:capabilities_remove", &saved_remove)?;

        let updated = apply_capability_updates(self.leadership.self_platform(), &add, &remove);
        self.leadership.set_self_platform(updated.clone());
        self.workers()
            .register_worker_host_with_platform(
                WorkerId::new(self.identity.node_id.as_str()),
                self.identity.label.clone(),
                true,
                true,
                updated.os.clone(),
                updated.environment.clone(),
                updated.arch.clone(),
                updated.capabilities.clone(),
            )
            .await;
        Ok(updated)
    }

    /// Actively probe a peer URL, IP, or known peer label to diagnose connection/auth/worker issues.
    pub async fn probe_peer(&self, target: &str) -> PeerProbeReport {
        if let Some(ops) = self.peer_ops() {
            return ops.probe_peer(target).await;
        }
        let cluster = self.cluster_status().await;
        let matched = cluster.peers.iter().find(|p| {
            p.label.eq_ignore_ascii_case(target)
                || p.node_id.as_str().eq_ignore_ascii_case(target)
                || p.advertise_addr.trim_end_matches('/') == target.trim().trim_end_matches('/')
        });
        let resolved_url = matched
            .map(|p| p.advertise_addr.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| normalize_peer_url_opt(target, self.default_peer_port));
        let wid_registered = match matched {
            Some(p) => self
                .workers()
                .list_worker_hosts()
                .await
                .iter()
                .any(|w| w.worker_id.as_str() == p.node_id.as_str()),
            None => false,
        };
        PeerProbeReport {
            target: target.to_string(),
            resolved_url,
            reachable: matched.is_some_and(|p| p.online),
            is_anvil_daemon: matched.is_some(),
            latency_ms: None,
            remote_node_id: matched.map(|p| p.node_id.to_string()),
            remote_label: matched.map(|p| p.label.clone()),
            remote_role: matched.map(|p| p.role.clone()),
            remote_platform: matched.map(|p| p.platform.clone()),
            cluster_auth_ok: None,
            in_cluster_peers: matched.is_some(),
            cluster_peer_online: matched.is_some_and(|p| p.online),
            remote_worker_registered: wid_registered,
            detail: if let Some(p) = matched {
                format!(
                    "Known cluster peer '{}' ({}) online={}",
                    p.label, p.advertise_addr, p.online
                )
            } else {
                "PeerMeshManager HTTP probe bridge is not attached on this standalone runtime."
                    .to_string()
            },
        }
    }

    /// Discover mesh peers and probe each for a live `anvil-agentd` `/v1/health` response.
    pub async fn discover_and_probe_mesh(&self) -> Vec<MeshDiscoveryProbe> {
        if let Some(ops) = self.peer_ops() {
            return ops.discover_and_probe_mesh().await;
        }
        let cluster = self.cluster_status().await;
        let peers = self.discover_mesh_peers().await;
        peers
            .into_iter()
            .map(|p| {
                let already = cluster.peers.iter().any(|cp| {
                    cp.advertise_addr.trim_end_matches('/') == p.endpoint_url.trim_end_matches('/')
                });
                MeshDiscoveryProbe {
                    provider: p.provider.to_string(),
                    label: p.label,
                    ip: p.ip,
                    dns_name: p.dns_name,
                    mesh_online: p.online,
                    endpoint_url: p.endpoint_url,
                    anvil_reachable: false,
                    remote_node_id: None,
                    remote_label: None,
                    remote_platform: None,
                    already_connected: already,
                }
            })
            .collect()
    }

    /// Connect and persist a peer daemon URL, immediately heartbeating and registering its worker adapters when live.
    pub async fn connect_peer(&self, addr: &str) -> PeerConnectResult {
        if let Some(ops) = self.peer_ops() {
            let res = ops.connect_peer(addr).await;
            if res.added_to_cluster {
                self.persist_connected_peer(&res.normalized_url);
            }
            return res;
        }
        let normalized = normalize_peer_url_opt(addr, self.default_peer_port)
            .unwrap_or_else(|| addr.trim().trim_end_matches('/').to_string());
        if normalized.is_empty() {
            return PeerConnectResult {
                normalized_url: String::new(),
                added_to_cluster: false,
                persisted: false,
                reachable: false,
                heartbeat_ok: false,
                remote_worker_registered: false,
                peer_node_id: None,
                peer_label: None,
                peer_platform: None,
                detail: "peer address cannot be empty".to_string(),
            };
        }
        self.leadership
            .merge_discovered_peer_addrs(vec![normalized.clone()]);
        let persisted = self.persist_connected_peer(&normalized);
        PeerConnectResult {
            normalized_url: normalized.clone(),
            added_to_cluster: true,
            persisted,
            reachable: false,
            heartbeat_ok: false,
            remote_worker_registered: false,
            peer_node_id: None,
            peer_label: None,
            peer_platform: None,
            detail: format!(
                "Added peer '{normalized}' to cluster config (standalone runtime without live HTTP mesh)."
            ),
        }
    }

    /// Remove a configured peer by URL, node ID, or label (and remove from persisted connected peers).
    /// Replicate a project's git repository (plus dirty working-tree edits via internal sync ref)
    /// Just-In-Time onto `target_worker` over Anvil's peer-to-peer git bundle protocol, recording
    /// per-node [`WorkspaceReplica`] entries and optionally promoting `target_worker` as primary.
    pub async fn sync_project_workspace(
        &self,
        project_id: &ProjectId,
        target_worker: &str,
        source_worker: Option<&str>,
        target_path: Option<&str>,
        promote_primary: bool,
    ) -> Result<WorkspaceReplicationReport> {
        self.sync_project_workspace_with_options(
            project_id,
            target_worker,
            source_worker,
            target_path,
            promote_primary,
            false,
            false,
        )
        .await
    }

    /// Replicate a project's git repository with explicit divergence/conflict handling options.
    #[allow(clippy::too_many_arguments)]
    pub async fn sync_project_workspace_with_options(
        &self,
        project_id: &ProjectId,
        target_worker: &str,
        source_worker: Option<&str>,
        target_path: Option<&str>,
        promote_primary: bool,
        force_overwrite: bool,
        create_backup_ref: bool,
    ) -> Result<WorkspaceReplicationReport> {
        let reg = self.registry();
        let workers = self.workers();
        let proj = reg
            .get_project(project_id)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
            .ok_or_else(|| {
                RuntimeError::InvalidArgument(format!("project '{project_id}' not found"))
            })?;

        let target_wid = self.leadership.resolve_worker_id(Some(target_worker));

        // Resolve source worker & source path: explicit -> current primary git_repo -> freshest replica.
        let (source_wid, source_path) = if let Some(explicit_src) = source_worker
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved_src = self.leadership.resolve_worker_id(Some(explicit_src));
            let path = if let Some(rep) = proj
                .properties
                .replica_for_worker(resolved_src.as_str())
                .or_else(|| proj.properties.replica_for_worker(explicit_src))
            {
                rep.path.clone()
            } else if let Some(b) = proj.properties.git_repo.as_acquired()
                && workers.is_same_worker(&b.worker_id, &resolved_src).await
            {
                b.path.clone()
            } else {
                return Err(RuntimeError::InvalidArgument(format!(
                    "project '{project_id}' has no workspace replica on source node '{explicit_src}'"
                )));
            };
            (resolved_src, path)
        } else if let Some(b) = proj.properties.git_repo.as_acquired() {
            let canonical = if b.worker_id.is_local() {
                WorkerId::new(self.identity.node_id.as_str())
            } else {
                b.worker_id.clone()
            };
            (canonical, b.path.clone())
        } else if let Some(rep) = proj.properties.freshest_replica() {
            (rep.worker_id.clone(), rep.path.clone())
        } else {
            return Err(RuntimeError::InvalidArgument(format!(
                "project '{project_id}' has no bound git workspace yet — bind or initialize one first"
            )));
        };

        // Reuse existing replica path & recorded sync baseline on target_worker so incremental
        // builds stay warm and destination-only changes are accurately distinguished from fast-forwards.
        let existing_target_replica = proj
            .properties
            .replica_for_worker(target_wid.as_str())
            .or_else(|| proj.properties.replica_for_worker(target_worker))
            .cloned();
        let existing_target_path = target_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| existing_target_replica.as_ref().map(|r| r.path.clone()));

        let repl_options = anvil_workers::WorkspaceReplicationOptions {
            baseline_head: existing_target_replica
                .as_ref()
                .and_then(|r| r.head_commit.clone()),
            baseline_tree_oid: existing_target_replica
                .as_ref()
                .and_then(|r| r.working_tree_oid.clone()),
            force_overwrite,
            create_backup_ref,
        };

        let report = workers
            .replicate_workspace_with_options(
                project_id,
                &source_wid,
                &source_path,
                &target_wid,
                existing_target_path.as_deref(),
                repl_options,
            )
            .await
            .map_err(|e| RuntimeError::Internal(e.to_string()))?;

        if let Some(conflict) = report.conflict.clone() {
            self.record_workspace_sync_conflict(conflict.clone());
            return Err(RuntimeError::Conflict(format!(
                "workspace sync conflict '{}' detected on `{}:{}`: {} ({} file(s), {} destination commit(s) ahead). Destination files were preserved; inspect and resolve the conflict before synchronizing.",
                conflict.conflict_id,
                conflict.target_label,
                conflict.target_path,
                conflict.reason,
                conflict.files.len(),
                conflict.destination_commits_ahead
            )));
        }

        // Clean sync succeeded with zero conflicts: auto-clear any stale unresolved sync conflict
        // records for this `(project_id, target_worker)` pair so resolved conflicts do not linger.
        let stale_conflict_ids: Vec<String> = self
            .list_workspace_sync_conflicts(Some(project_id.as_str()))
            .into_iter()
            .filter(|c| {
                c.target_worker
                    .eq_ignore_ascii_case(report.target_worker.as_str())
                    || c.target_label
                        .eq_ignore_ascii_case(report.target_worker.as_str())
            })
            .map(|c| c.conflict_id)
            .collect();
        for cid in stale_conflict_ids {
            if self.take_workspace_sync_conflict(&cid).is_some() {
                let _ = self.emit_event(DaemonEvent::WorkspaceSyncConflictResolved {
                    conflict_id: cid,
                    project_id: project_id.to_string(),
                    resolution: WorkspaceSyncResolution::KeepDestination,
                });
            }
        }

        // True unchanged no-op: avoid bumping sync_generation or emitting metadata churn when both
        // replicas already match exact commit/tree/dirty/branch state and no promotion was requested.
        let existing_src_replica = proj
            .properties
            .replica_for_worker(report.source_worker.as_str());
        let existing_dst_replica = proj
            .properties
            .replica_for_worker(report.target_worker.as_str());
        let replicas_already_identical = report.skipped_no_op
            && report.skipped_up_to_date
            && !promote_primary
            && matches!(
                (existing_src_replica, existing_dst_replica),
                (Some(s), Some(t))
                    if s.sync_generation > 0
                        && s.sync_generation == t.sync_generation
                        && s.path == report.source_path
                        && t.path == report.target_path
                        && s.branch == report.branch
                        && t.branch == report.branch
                        && s.head_commit == report.head_commit
                        && t.head_commit == report.head_commit
                        && s.sync_commit == report.sync_commit
                        && t.sync_commit == report.sync_commit
                        && s.working_tree_oid == report.working_tree_oid
                        && t.working_tree_oid == report.working_tree_oid
                        && s.has_dirty_snapshot == report.has_dirty_snapshot
                        && t.has_dirty_snapshot == report.has_dirty_snapshot
            );
        if replicas_already_identical {
            self.refresh_workspace_host_statuses().await;
            return Ok(report);
        }

        let sync_gen = proj.properties.next_sync_generation();
        let synced_at = Utc::now();
        let src_label = workers.worker_label_for(&report.source_worker).await;
        let source_replica = WorkspaceReplica {
            worker_id: report.source_worker.clone(),
            worker_label: src_label.clone(),
            path: report.source_path.clone(),
            branch: report.branch.clone(),
            head_commit: report.head_commit.clone(),
            sync_commit: report.sync_commit.clone(),
            has_dirty_snapshot: report.has_dirty_snapshot,
            sync_generation: sync_gen,
            working_tree_oid: report.working_tree_oid.clone(),
            last_synced_at: synced_at,
        };
        let target_replica = WorkspaceReplica {
            worker_id: report.target_worker.clone(),
            worker_label: report.target_label.clone(),
            path: report.target_path.clone(),
            branch: report.branch.clone(),
            head_commit: report.head_commit.clone(),
            sync_commit: report.sync_commit.clone(),
            has_dirty_snapshot: report.has_dirty_snapshot,
            sync_generation: sync_gen,
            working_tree_oid: report.working_tree_oid.clone(),
            last_synced_at: synced_at,
        };

        let _ = reg
            .record_workspace_sync_pair(
                project_id,
                Some(source_replica),
                target_replica,
                promote_primary,
            )
            .await;

        let _ = self.emit_event(DaemonEvent::WorkspaceReplicated {
            project_id: project_id.to_string(),
            source_worker: report.source_worker.to_string(),
            source_label: src_label,
            source_path: report.source_path.clone(),
            target_worker: report.target_worker.to_string(),
            target_label: report.target_label.clone(),
            target_path: report.target_path.clone(),
            branch: report.branch.clone(),
            head_commit: report.head_commit.clone(),
            sync_commit: report.sync_commit.clone(),
            working_tree_oid: report.working_tree_oid.clone(),
            sync_generation: sync_gen,
            last_synced_at: Some(synced_at),
            has_dirty_snapshot: report.has_dirty_snapshot,
            bytes_transferred: report.bytes_transferred,
            incremental: report.incremental,
            promoted_primary: promote_primary,
        });
        self.refresh_workspace_host_statuses().await;
        Ok(report)
    }

    pub async fn remove_peer(&self, addr_or_node: &str) -> std::result::Result<String, String> {
        let res = if let Some(ops) = self.peer_ops() {
            ops.remove_peer(addr_or_node).await
        } else {
            self.leadership
                .remove_peer(addr_or_node)
                .ok_or_else(|| format!("peer '{addr_or_node}' not found in cluster configuration"))
        };
        if res.is_ok() {
            let norm = addr_or_node.trim().trim_end_matches('/');
            let mut saved = load_meta_string_list(&self.daemon_store, "cluster:connected_peers");
            let before = saved.len();
            saved.retain(|p| p.trim().trim_end_matches('/') != norm && !p.contains(norm));
            if saved.len() != before {
                let _ = save_meta_string_list(&self.daemon_store, "cluster:connected_peers", &saved);
            }
        }
        res
    }

    pub fn persist_connected_peer(&self, normalized_url: &str) -> bool {
        let clean = normalized_url.trim().trim_end_matches('/').to_string();
        if clean.is_empty() {
            return false;
        }
        let mut saved = load_meta_string_list(&self.daemon_store, "cluster:connected_peers");
        if !saved
            .iter()
            .any(|p| p.trim().trim_end_matches('/') == clean.as_str())
        {
            saved.push(clean);
            return save_meta_string_list(&self.daemon_store, "cluster:connected_peers", &saved)
                .is_ok();
        }
        true
    }

    pub fn llm_status(&self) -> &LlmProviderStatus {
        &self.llm_status
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEventEnvelope> {
        self.events_tx.subscribe()
    }

    pub fn head_cursor(&self) -> EventCursor {
        self.daemon_store
            .head_cursor()
            .unwrap_or(EventCursor::ZERO)
    }

    pub async fn health(&self) -> DaemonHealthDto {
        let mesh = self.mesh.inspect_self().await;
        let (active_profile_id, active_profile_name) = self.profiles.active_profile_info();
        let cluster_st = self.leadership.cluster_status(self.head_cursor(), mesh.clone());
        DaemonHealthDto {
            ok: true,
            service: "anvil-agentd".to_string(),
            protocol_version: PROTOCOL_VERSION,
            node: self.identity.clone(),
            role: self.leadership.role(),
            head_cursor: self.head_cursor(),
            llm_configured: self.llm_status.configured,
            llm_provider: self.llm_status.provider.clone(),
            llm_model: self.llm_status.model.clone(),
            llm_fallback_tiers: self.llm_status.fallback_tiers.clone(),
            llm_error: self.llm_status.error.clone(),
            mesh_provider: mesh.provider.to_string(),
            mesh_online: mesh.online,
            mesh_ip: mesh.ip,
            platform: self.leadership.self_platform(),
            active_profile_id: Some(active_profile_id),
            active_profile_name: Some(active_profile_name),
            state_epoch: self.state_epoch(),
            writable: cluster_st.writable,
            cluster_health: cluster_st.cluster_health,
            auth_scopes: Vec::new(),
        }
    }

    // --- Active Remote Session Registry (ANV-04) ---

    pub fn register_active_session(
        &self,
        dto: ActiveSessionDto,
        disconnect_tx: Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        if let Ok(mut map) = self.active_sessions.write() {
            map.insert(dto.session_id.clone(), TrackedActiveSession { dto, disconnect_tx });
        }
    }

    pub fn touch_active_session(&self, session_id: &str) {
        if let Ok(mut map) = self.active_sessions.write()
            && let Some(entry) = map.get_mut(session_id)
        {
            entry.dto.last_seen_at = Utc::now();
        }
    }

    pub fn update_active_session_scopes(&self, device_id: &str, scopes: &[AuthScope]) {
        if let Ok(mut map) = self.active_sessions.write() {
            for entry in map.values_mut() {
                if entry.dto.device_id.as_deref() == Some(device_id) {
                    entry.dto.scopes = scopes.to_vec();
                }
            }
        }
    }

    pub fn unregister_active_session(&self, session_id: &str) {
        if let Ok(mut map) = self.active_sessions.write() {
            map.remove(session_id);
        }
    }

    pub fn list_active_sessions(&self) -> Vec<ActiveSessionDto> {
        let mut sessions: Vec<ActiveSessionDto> = self
            .active_sessions
            .read()
            .map(|m| m.values().map(|s| s.dto.clone()).collect())
            .unwrap_or_default();
        sessions.sort_by(|a, b| b.last_seen_at.cmp(&a.last_seen_at));
        sessions
    }

    pub fn disconnect_active_session(&self, session_id: &str) -> bool {
        if let Ok(mut map) = self.active_sessions.write()
            && let Some(mut entry) = map.remove(session_id)
        {
            if let Some(tx) = entry.disconnect_tx.take() {
                let _ = tx.send(());
            }
            return true;
        }
        false
    }

    pub fn disconnect_device_sessions(&self, device_id: &str) -> usize {
        let mut count = 0usize;
        if let Ok(mut map) = self.active_sessions.write() {
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, s)| s.dto.device_id.as_deref() == Some(device_id))
                .map(|(k, _)| k.clone())
                .collect();
            for id in ids {
                if let Some(mut entry) = map.remove(&id) {
                    if let Some(tx) = entry.disconnect_tx.take() {
                        let _ = tx.send(());
                    }
                    count += 1;
                }
            }
        }
        count
    }

    // --- Workspace Sync Conflict Registry (ANV-02) ---

    pub fn record_workspace_sync_conflict(&self, conflict: WorkspaceSyncConflictDto) {
        let already_present = self
            .workspace_sync_conflicts
            .read()
            .ok()
            .is_some_and(|m| m.contains_key(&conflict.conflict_id));
        let _ = self.daemon_store.upsert_workspace_sync_conflict(&conflict);
        if let Ok(mut map) = self.workspace_sync_conflicts.write() {
            map.insert(conflict.conflict_id.clone(), conflict.clone());
        }
        if !already_present {
            let _ = self.emit_event(DaemonEvent::WorkspaceSyncConflictDetected { conflict });
        }
    }

    pub fn list_workspace_sync_conflicts(
        &self,
        project_id: Option<&str>,
    ) -> Vec<WorkspaceSyncConflictDto> {
        let mut list: Vec<WorkspaceSyncConflictDto> = self
            .workspace_sync_conflicts
            .read()
            .map(|m| {
                m.values()
                    .filter(|c| project_id.is_none_or(|pid| c.project_id == pid))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        list.sort_by(|a, b| b.detected_at.cmp(&a.detected_at));
        list
    }

    pub fn get_workspace_sync_conflict(&self, conflict_id: &str) -> Option<WorkspaceSyncConflictDto> {
        self.workspace_sync_conflicts
            .read()
            .ok()
            .and_then(|m| m.get(conflict_id).cloned())
    }

    pub fn take_workspace_sync_conflict(&self, conflict_id: &str) -> Option<WorkspaceSyncConflictDto> {
        let _ = self.daemon_store.delete_workspace_sync_conflict(conflict_id);
        self.workspace_sync_conflicts
            .write()
            .ok()
            .and_then(|mut m| m.remove(conflict_id))
    }

    // --- Quorum Suspension & Reconciliation (ANV-07) ---

    /// Emit `ClusterQuorumChanged` whenever quorum health, writability, or reconciliation state updates.
    pub fn emit_cluster_quorum_changed(&self) {
        let st = self.leadership.cluster_status(
            self.head_cursor(),
            anvil_protocol::MeshLocalEndpoint::default(),
        );
        let _ = self.emit_event(DaemonEvent::ClusterQuorumChanged {
            cluster_health: st.cluster_health,
            has_quorum: st.has_quorum,
            writable: st.writable,
            reachable_voting_nodes: st.reachable_voting_nodes,
            total_voting_nodes: st.total_voting_nodes,
            reason: st.degraded_reason,
            pending_reconciliation: st.pending_reconciliation,
        });
    }

    /// Suspend conflicting local & remote builder execution whenever leadership is lost (AA-003 / ANV-07).
    pub async fn suspend_conflicting_execution(&self) {
        let mut aborted: HashSet<(ProjectId, WorkerId, HarnessKind)> = HashSet::new();
        if let Ok(projects) = self.registry().list_projects().await {
            for p in projects {
                if let Ok(active_leases) = self.registry().list_active_leases(&p.id).await {
                    for lease in active_leases {
                        let key = (p.id.clone(), lease.worker_id.clone(), lease.harness_kind);
                        if aborted.insert(key) {
                            let _ = self
                                .workers()
                                .abort(&p.id, &lease.worker_id, lease.harness_kind)
                                .await;
                        }
                    }
                }
                if let Ok(threads) = self.registry().list_threads(&p.id).await {
                    for mut t in threads {
                        if t.status == ThreadStatus::Busy {
                            let key = (p.id.clone(), t.worker_id.clone(), t.harness_kind);
                            if aborted.insert(key) {
                                let _ = self
                                    .workers()
                                    .abort(&p.id, &t.worker_id, t.harness_kind)
                                    .await;
                            }
                            if self.workers().is_local_worker(&t.worker_id).await {
                                t.status = ThreadStatus::Idle;
                                t.updated_at = Utc::now();
                                let _ = self.registry().store().upsert_thread(&t).await;
                            }
                        }
                    }
                }
                let wid = p
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.clone())
                    .unwrap_or_else(WorkerId::local);
                let key = (p.id.clone(), wid.clone(), p.properties.preferred_harness);
                if aborted.insert(key) {
                    let _ = self
                        .workers()
                        .abort(&p.id, &wid, p.properties.preferred_harness)
                        .await;
                }
            }
        }
        // Also abort any live local adapter processes not captured by project rows.
        for snap in self.workers().list_local_active_snapshots().await {
            if snap.is_busy {
                let _ = self
                    .workers()
                    .abort(&snap.project_id, &WorkerId::local(), snap.harness_kind)
                    .await;
            }
        }
        self.emit_cluster_quorum_changed();
    }

    /// Capture a recovery snapshot of diverged local state and flag explicit reconciliation (`ANV-07`).
    pub async fn flag_partition_divergence(
        &self,
        local_term: u64,
        local_seq: u64,
        leader_id: NodeId,
        leader_term: u64,
        leader_seq: u64,
        reason: String,
    ) -> ReconciliationSummaryDto {
        let (active_id, active_name) = self.profiles.active_profile_info();
        let recovery_snapshot_id = match self.export_snapshot().await {
            Ok(snap) => self
                .profiles
                .save_snapshot(
                    Some(format!(
                        "Partition Diverged Backup ({}) · term {local_term} seq {local_seq}",
                        self.identity.label
                    )),
                    Some(reason.clone()),
                    vec![
                        "auto-backup".to_string(),
                        "partition-diverged".to_string(),
                        "recovery".to_string(),
                    ],
                    active_id,
                    active_name,
                    snap,
                )
                .ok()
                .map(|m| m.id),
            Err(_) => None,
        };
        let summary = ReconciliationSummaryDto {
            detected_at: Utc::now(),
            local_term,
            local_seq,
            leader_id,
            leader_term,
            leader_seq,
            reason,
            recovery_snapshot_id,
        };
        self.leadership.set_pending_reconciliation(summary.clone());
        self.emit_cluster_quorum_changed();
        summary
    }

    /// Explicitly reconcile diverged state after connectivity returns (`ANV-07`).
    pub async fn reconcile_cluster(
        &self,
        strategy: ReconciliationStrategy,
    ) -> Result<String> {
        let pending = self.leadership.pending_reconciliation();
        match strategy {
            ReconciliationStrategy::BackupAndAdoptLeader => {
                let (active_id, active_name) = self.profiles.active_profile_info();
                let backup_id = if pending
                    .as_ref()
                    .and_then(|p| p.recovery_snapshot_id.as_ref())
                    .is_some()
                {
                    pending.as_ref().and_then(|p| p.recovery_snapshot_id.clone())
                } else {
                    let snap = self.export_snapshot().await?;
                    let saved = self.profiles.save_snapshot(
                        Some(format!(
                            "Pre-Reconcile Backup ({}) · {}",
                            self.identity.label,
                            Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
                        )),
                        Some("Manual backup captured before adopting leader state".to_string()),
                        vec!["auto-backup".to_string(), "reconciliation".to_string()],
                        active_id,
                        active_name,
                        snap,
                    )?;
                    Some(saved.id)
                };
                self.leadership.clear_pending_reconciliation();
                self.emit_cluster_quorum_changed();
                Ok(match backup_id {
                    Some(id) => format!(
                        "Reconciliation approved (backup snapshot '{id}' preserved); adopting authoritative leader state"
                    ),
                    None => "Reconciliation approved; adopting authoritative leader state".to_string(),
                })
            }
            ReconciliationStrategy::AdoptLeader => {
                self.leadership.clear_pending_reconciliation();
                self.emit_cluster_quorum_changed();
                Ok("Reconciliation approved; adopting authoritative leader state".to_string())
            }
            ReconciliationStrategy::Acknowledge => {
                self.leadership.clear_pending_reconciliation();
                self.emit_cluster_quorum_changed();
                Ok("Cluster reconciliation state cleared".to_string())
            }
        }
    }

    pub async fn cluster_status(&self) -> ClusterStatus {
        let mesh = self.mesh.inspect_self().await;
        self.leadership.cluster_status(self.head_cursor(), mesh)
    }

    pub async fn discover_mesh_peers(&self) -> Vec<DiscoveredMeshPeer> {
        self.mesh.discover_peers(self.default_peer_port).await
    }

    /// Persist a durable event (strictly when Leader) or broadcast a local/ephemeral event onto the stream.
    pub fn emit_event(&self, mut event: DaemonEvent) -> Result<DaemonEventEnvelope> {
        // Canonicalize ambiguous `"local"` / empty `worker_id` fields to this node's persistent
        // `NodeId` BEFORE persisting or streaming across the cluster, so Followers and Studio never
        // misattribute a Leader-local builder thread to a Follower node.
        let self_nid = self.identity.node_id.as_str();
        let norm_wid = |wid: &mut String| {
            let t = wid.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("local") {
                *wid = self_nid.to_string();
            }
        };
        match &mut event {
            DaemonEvent::BuilderThreadChanged { worker_id, .. }
            | DaemonEvent::LeaseChanged { worker_id, .. }
            | DaemonEvent::BuilderTokenUsage { worker_id, .. } => norm_wid(worker_id),
            DaemonEvent::WorkspaceReplicated {
                source_worker,
                target_worker,
                ..
            } => {
                norm_wid(source_worker);
                norm_wid(target_worker);
            }
            DaemonEvent::ProjectUpserted {
                workspace_host: Some(host),
                ..
            } if host.is_local_alias() => {
                *host = self.identity.node_id.clone();
            }
            _ => {}
        }
        if let DaemonEvent::ChatActivityChanged {
            ref destination,
            ref project_id,
            ref activity,
        } = event
            && let Ok(mut cache) = self.chat_activity_cache.write()
        {
            if matches!(activity, ChatActivityState::Idle) {
                cache.remove(destination);
            } else {
                cache.insert(
                    destination.clone(),
                    PeerChatActivity {
                        destination: destination.clone(),
                        project_id: project_id.clone(),
                        activity: activity.clone(),
                    },
                );
            }
        }
        let term = self.leadership.current_term().max(1);
        let env = if event.is_durable() && self.leadership.is_writable_leader() {
            self.daemon_store
                .append_event(term, &self.identity.node_id, event)?
        } else {
            let head = self.head_cursor();
            DaemonEventEnvelope {
                cursor: EventCursor::new(term, head.seq),
                origin_node: self.identity.node_id.clone(),
                timestamp: Utc::now(),
                topic: event.topic(),
                destination: event.destination().map(ToString::to_string),
                event,
            }
        };
        let _ = self.events_tx.send(env.clone());
        // Notify the coalescing Inbox Steward on inbox-mutating events (Leader only; 0-LLM pre-gate
        // skips trivially unchanged or single-item inboxes).
        if self.leadership.is_writable_leader() {
            match &env.event {
                DaemonEvent::QuestionPromptUpdated { prompt, .. } => {
                    let urgent = !prompt.status.is_open();
                    self.inbox_steward.notify_event(
                        if urgent {
                            "question_prompt_resolved"
                        } else {
                            "question_prompt_opened"
                        },
                        urgent,
                    );
                }
                DaemonEvent::OutboundDelivered {
                    requires_reply: true,
                    ..
                } => {
                    self.inbox_steward.notify_event("outbound_requires_reply", false);
                }
                DaemonEvent::PendingReplyResolved { .. } => {
                    self.inbox_steward.notify_event("pending_reply_resolved", true);
                }
                DaemonEvent::WorkItemChanged { status, .. }
                    if matches!(status.as_str(), "completed" | "failed") =>
                {
                    self.inbox_steward.notify_event("work_item_terminal", false);
                }
                DaemonEvent::GoalDispatchUpdated { .. }
                | DaemonEvent::WorkspaceSyncConflictDetected { .. }
                | DaemonEvent::ComposableContextChanged { .. } => {
                    self.inbox_steward.notify_event("inbox_signal_changed", false);
                }
                _ => {}
            }
        }
        Ok(env)
    }

    /// Snapshot of currently non-idle chat activity states per destination (replicated from Leader
    /// to Followers over `/v1/peer/events` so mobile clients on a Follower see live typing/thinking).
    pub fn active_chat_activities(&self) -> Vec<PeerChatActivity> {
        self.chat_activity_cache
            .read()
            .map(|cache| cache.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Reconcile replicated chat activity states pulled from the Leader on a Follower peer,
    /// broadcasting `DaemonEvent::ChatActivityChanged` transitions to local WS subscribers.
    pub fn apply_replicated_chat_activities(&self, activities: Vec<PeerChatActivity>) {
        let mut incoming: HashMap<String, PeerChatActivity> = HashMap::new();
        for item in activities {
            if !matches!(item.activity, ChatActivityState::Idle) {
                incoming.insert(item.destination.clone(), item);
            }
        }

        let mut transitions: Vec<(String, Option<String>, ChatActivityState)> = Vec::new();
        if let Ok(mut cache) = self.chat_activity_cache.write() {
            let stale_dests: Vec<String> = cache
                .keys()
                .filter(|dest| !incoming.contains_key(*dest))
                .cloned()
                .collect();
            for dest in stale_dests {
                cache.remove(&dest);
                transitions.push((dest, None, ChatActivityState::Idle));
            }
            for (dest, item) in incoming {
                let changed = cache.get(&dest) != Some(&item);
                if changed {
                    transitions.push((dest.clone(), item.project_id.clone(), item.activity.clone()));
                    cache.insert(dest, item);
                }
            }
        }

        for (destination, project_id, activity) in transitions {
            let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                destination,
                project_id,
                activity,
            });
        }
    }

    /// Recompute `WorkspaceHostStatus` across all tracked projects and emit `WorkspaceHostStatusChanged`
    /// whenever a project's owning host transitions between `Online` and `HostOffline`.
    pub async fn refresh_workspace_host_statuses(&self) {
        let Ok(projects) = self.registry().list_projects().await else {
            return;
        };
        let mut cache = self.host_status_cache.lock().await;
        for proj in projects {
            let binding_wid = proj
                .properties
                .git_repo
                .as_acquired()
                .map(|b| &b.worker_id);
            let status = self.leadership.workspace_host_status(binding_wid);
            let changed = cache.get(&proj.id) != Some(&status);
            if changed {
                cache.insert(proj.id.clone(), status.clone());
                if let Some(wid) = binding_wid {
                    let host_id = if wid.is_local() {
                        self.identity.node_id.clone()
                    } else {
                        NodeId::new(wid.as_str())
                    };
                    let is_now_offline = status.is_offline();
                    let _ = self.emit_event(DaemonEvent::WorkspaceHostStatusChanged {
                        project_id: proj.id.to_string(),
                        host_id,
                        status,
                    });
                    // ANV-19: Automatically capture an execution checkpoint when an owning host
                    // transitions offline so progress & outstanding work can be resumed elsewhere.
                    if is_now_offline && self.leadership.is_writable_leader() {
                        let _ = self
                            .capture_execution_checkpoint(proj.id.as_str(), None, "host_offline")
                            .await;
                    }
                }
            }
        }
    }

    /// Emit `LeadershipChanged`, reconcile active worker processes on takeover (AA-003),
    /// and refresh project host statuses after an election or role step-down.
    pub async fn notify_leadership_changed(&self) {
        let role = self.leadership.role();
        let term = self.leadership.current_term();
        let leader_id = self.leadership.leader_id();
        let leader_addr = self.leadership.leader_addr();
        let _ = self.emit_event(DaemonEvent::LeadershipChanged {
            term,
            role,
            leader_id,
            leader_addr,
        });
        if self.leadership.is_leader_for_takeover_reconciliation() {
            self.reconcile_workers_on_leadership_takeover().await;
            self.reconcile_stale_pending_replies_and_emit();
        }
        self.refresh_workspace_host_statuses().await;
    }

    /// Heal any legacy/orphaned `pending_replies` rows still marked `resolved = 0` whose paired
    /// `question_prompts` row is already closed (`answered`, `superseded`, `dismissed`, `expired`).
    pub fn reconcile_stale_pending_replies_and_emit(&self) -> usize {
        if !self.leadership.is_leader_for_takeover_reconciliation() {
            return 0;
        }
        let Ok(healed) = self.daemon_store.reconcile_stale_pending_replies() else {
            return 0;
        };
        let count = healed.len();
        for (message_id, destination) in healed {
            let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                message_id,
                destination,
                resolved_by_seq: self.head_cursor().seq + 1,
            });
        }
        if count > 0 {
            tracing::info!(
                healed_count = count,
                "reconciled stale pending_replies linked to closed question_prompts"
            );
        }
        count
    }

    /// Identify non-paused projects with no active builders/leases and no unresolved workspace
    /// sync conflicts whose top queued work item was interrupted by a leader failover/restart
    /// (`requeued_failover`), so the new Leader can resume them automatically instead of leaving
    /// the cluster deadlocked idle.
    pub async fn collect_failover_resumable_projects(&self) -> Vec<ProjectId> {
        let Ok(projects) = self.registry().list_projects().await else {
            return Vec::new();
        };
        let conflict_projects: HashSet<String> = self
            .workspace_sync_conflicts
            .read()
            .map(|m| {
                m.values()
                    .map(|c| c.project_id.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let mut resumable = Vec::new();
        for proj in projects {
            if proj.properties.builder_paused {
                continue;
            }
            if conflict_projects.contains(&proj.id.as_str().to_ascii_lowercase()) {
                continue;
            }
            let Ok(stack) = self.registry().project_stack(&proj.id).await else {
                continue;
            };
            if !stack.active_items.is_empty() || stack.queued.is_empty() {
                continue;
            }
            let active_leases = self
                .registry()
                .list_active_leases(&proj.id)
                .await
                .unwrap_or_default();
            if !active_leases.is_empty() {
                continue;
            }
            let Some(top) = stack.queued.first() else {
                continue;
            };
            if !proj.properties.git_repo.is_acquired() && !top.is_human_trier_review() {
                continue;
            }
            let interrupted_by_failover = top
                .lifecycle_history
                .iter()
                .rev()
                .take(4)
                .any(|ev| ev.kind == "requeued_failover")
                || top
                    .progress_note
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("interrupted by leader failover"));
            if interrupted_by_failover {
                resumable.push(proj.id);
            }
        }
        resumable
    }

    /// Wake project feeders on the writable Leader for any eligible projects whose work was
    /// re-queued during a leadership failover/restart (`reconcile_workers_on_leadership_takeover`).
    /// Must be invoked *after* `set_takeover_reconciliation(false)` so the floor sees writable
    /// leadership.
    pub async fn resume_failover_requeued_projects(&self) -> usize {
        if !self.enable_live_llm || !self.leadership.is_writable_leader() {
            return 0;
        }
        let projects = self.collect_failover_resumable_projects().await;
        let count = projects.len();
        for pid in projects {
            tracing::info!(
                project_id = %pid,
                "resuming failover-interrupted queued work after leadership takeover"
            );
            let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid,
                reason: "resuming failover-interrupted queued work after leadership takeover"
                    .to_string(),
            });
        }
        count
    }

    /// Reconcile live worker processes across local and online peer nodes upon leadership takeover
    /// BEFORE dispatching replacements (AA-003 / ANV-27):
    /// 1. Adopt live busy workers on surviving online nodes that match an open `StackLease`.
    /// 2. If probing an online peer fails transiently, SUSPEND execution for that peer's open leases
    ///    (keep leases intact and do NOT re-queue work) until ownership is positively established.
    /// 3. Release stale open leases whose executing host is confirmed offline or whose worker process
    ///    is positively confirmed exited, capturing a recovery checkpoint and safely re-queuing
    ///    orphaned `Active` work items with lifecycle history & stack revision bump.
    /// 4. Abort any rogue busy worker process running with no matching open `StackLease`.
    pub async fn reconcile_workers_on_leadership_takeover(&self) {
        if !self.leadership.is_leader_for_takeover_reconciliation() {
            return;
        }
        let self_nid = self.identity.node_id.as_str().to_string();
        let cluster = self.cluster_status().await;
        let mut online_node_ids: HashSet<String> = HashSet::new();
        online_node_ids.insert(self_nid.clone());
        for p in &cluster.peers {
            if p.online {
                online_node_ids.insert(p.node_id.as_str().to_string());
            }
        }

        // Gather live running worker snapshots locally and from all online peers.
        let mut live_busy: HashMap<(ProjectId, String, HarnessKind), anvil_workers::ThreadSnapshot> =
            HashMap::new();
        let mut probe_failed_nodes: HashSet<String> = HashSet::new();
        for mut snap in self.workers().list_local_active_snapshots().await {
            if snap.worker_id.is_local() {
                snap.worker_id = WorkerId::new(&self_nid);
            }
            if snap.is_busy {
                live_busy.insert(
                    (
                        snap.project_id.clone(),
                        snap.worker_id.as_str().to_string(),
                        snap.harness_kind,
                    ),
                    snap,
                );
            }
        }
        if let Some(peer_ops) = self.peer_ops() {
            for p in &cluster.peers {
                if !p.online {
                    continue;
                }
                match peer_ops
                    .list_peer_running_processes(p.node_id.as_str())
                    .await
                {
                    Ok(remote_snaps) => {
                        for mut snap in remote_snaps {
                            if snap.worker_id.is_local() || snap.worker_id.as_str().is_empty() {
                                snap.worker_id = WorkerId::new(p.node_id.as_str());
                            }
                            if snap.is_busy {
                                live_busy.insert(
                                    (
                                        snap.project_id.clone(),
                                        snap.worker_id.as_str().to_string(),
                                        snap.harness_kind,
                                    ),
                                    snap,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            peer = %p.node_id,
                            error = %err,
                            "ANV-27: peer worker probe failed during takeover; suspending replacement dispatch for peer's open leases"
                        );
                        probe_failed_nodes.insert(p.node_id.as_str().to_string());
                    }
                }
            }
        }

        let mut adopted_keys: HashSet<(ProjectId, String, HarnessKind)> = HashSet::new();
        let mut adopted_work_ids: HashSet<(ProjectId, WorkItemId)> = HashSet::new();

        if let Ok(projects) = self.registry().list_projects().await {
            for proj in projects {
                let active_leases = self
                    .registry()
                    .list_active_leases(&proj.id)
                    .await
                    .unwrap_or_default();
                let mut released_work_ids: Vec<WorkItemId> = Vec::new();
                for mut lease in active_leases {
                    let owner_wid = if lease.worker_id.is_local() {
                        self_nid.clone()
                    } else {
                        lease.worker_id.as_str().to_string()
                    };
                    let key = (proj.id.clone(), owner_wid.clone(), lease.harness_kind);
                    let owner_online = online_node_ids.contains(&owner_wid);
                    if owner_online && probe_failed_nodes.contains(&owner_wid) {
                        // ANV-27: Peer is online but transient probe failed — DO NOT release lease
                        // or dispatch duplicate work! Keep ownership suspended until verified.
                        adopted_keys.insert(key);
                        for wid in &lease.claimed_work_ids {
                            adopted_work_ids.insert((proj.id.clone(), wid.clone()));
                        }
                        lease.note = Some(format!(
                            "Ownership reconciliation suspended during takeover (transient probe error for '{owner_wid}'); awaiting positive worker confirmation"
                        ));
                        lease.updated_at = Utc::now();
                        let _ = self.registry().upsert_lease(lease).await;
                    } else if owner_online && let Some(live_snap) = live_busy.get(&key) {
                        // Adopt the still-running builder without dispatching any duplicate!
                        adopted_keys.insert(key);
                        for wid in &lease.claimed_work_ids {
                            adopted_work_ids.insert((proj.id.clone(), wid.clone()));
                        }
                        let mut t = TrackedThread::new_managed(
                            live_snap.thread_id.clone(),
                            proj.id.clone(),
                            WorkerId::new(&owner_wid),
                            live_snap.harness_kind,
                            live_snap.session_ref.clone(),
                            live_snap.model.clone(),
                        );
                        t.requested_model = live_snap.requested_model.clone();
                        t.effective_permissions = live_snap.effective_permissions.clone();
                        t.status = ThreadStatus::Busy;
                        t.active_work_ids = lease.claimed_work_ids.clone();
                        t.rolling_summary = live_snap.rolling_summary.clone();
                        let _ = self.registry().upsert_thread(t).await;
                    } else {
                        // Previous owner is offline or process exited: release lease and preserve progress.
                        let reason = if !owner_online {
                            format!(
                                "Released during leadership takeover reconciliation (owner '{}' offline)",
                                owner_wid
                            )
                        } else {
                            format!(
                                "Released during leadership takeover reconciliation (builder {}@{} no longer running)",
                                lease.harness_kind, owner_wid
                            )
                        };
                        released_work_ids.extend(lease.claimed_work_ids.iter().cloned());
                        let thread_id_for_cp = if lease.thread_id.is_empty() {
                            None
                        } else {
                            Some(lease.thread_id.clone())
                        };
                        lease.state = anvil_projects::LeaseState::Released;
                        lease.note = Some(reason.clone());
                        lease.updated_at = Utc::now();
                        let _ = self.registry().upsert_lease(lease.clone()).await;

                        // Clear stale Busy thread status for this dead lease
                        if let Ok(threads) = self.registry().list_threads(&proj.id).await {
                            for mut t in threads {
                                let t_wid = if t.worker_id.is_local() {
                                    self_nid.clone()
                                } else {
                                    t.worker_id.as_str().to_string()
                                };
                                if t.status == ThreadStatus::Busy
                                    && t_wid == owner_wid
                                    && t.harness_kind == lease.harness_kind
                                {
                                    t.status = ThreadStatus::Idle;
                                    t.updated_at = Utc::now();
                                    let _ = self.registry().upsert_thread(t).await;
                                }
                            }
                        }

                        // Capture checkpoint so interrupted progress & git baseline are preserved.
                        let _ = self
                            .capture_execution_checkpoint(
                                proj.id.as_str(),
                                thread_id_for_cp.as_deref(),
                                "leader_failover_interrupted",
                            )
                            .await;
                    }
                }

                // Safely re-queue ALL interrupted/orphaned Active work items that have no surviving
                // adopted open lease while preserving their existing progress notes (AA-003).
                let mut candidate_work_ids: HashSet<WorkItemId> =
                    released_work_ids.into_iter().collect();
                if let Ok(all_items) = self.registry().store().list_work_items(&proj.id).await {
                    for wi in all_items {
                        if wi.status == anvil_projects::WorkItemStatus::Active {
                            candidate_work_ids.insert(wi.id);
                        }
                    }
                }
                for wid in candidate_work_ids {
                    if adopted_work_ids.contains(&(proj.id.clone(), wid.clone())) {
                        continue;
                    }
                    if let Ok(Some(mut wi)) = self.registry().get_work_item(&proj.id, &wid).await
                        && wi.status == anvil_projects::WorkItemStatus::Active
                    {
                        wi.status = anvil_projects::WorkItemStatus::Queued;
                        wi.assigned_machine = None;
                        wi.assigned_thread_id = None;
                        wi.updated_at = Utc::now();
                        let note = match wi.progress_note.take() {
                            Some(prev) if !prev.trim().is_empty() => format!(
                                "{prev} [interrupted by leader failover; re-queued for safe recovery]"
                            ),
                            _ => "Interrupted by leader failover; re-queued for safe recovery"
                                .to_string(),
                        };
                        wi.progress_note = Some(note.clone());
                        wi.push_lifecycle(
                            "requeued_failover",
                            "leadership_takeover",
                            note,
                            None,
                        );
                        let _ = self.registry().store().upsert_work_item(&wi).await;
                        let mut rev = self.project_revision(&proj.id).await;
                        if let Ok(Some(mut p_ref)) = self.registry().store().get_project(&proj.id).await {
                            p_ref.stack_revision = p_ref.stack_revision.saturating_add(1);
                            p_ref.updated_at = Utc::now();
                            rev = p_ref.stack_revision;
                            let _ = self.registry().store().upsert_project(&p_ref).await;
                        }
                        let wi_json = serde_json::to_value(&wi).ok();
                        let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                            project_id: proj.id.to_string(),
                            work_item_id: wi.id.to_string(),
                            title: wi.title,
                            status: wi.status.as_str().to_string(),
                            priority: wi.priority,
                            summary: wi.progress_note.unwrap_or_default(),
                            stack_revision: rev,
                            prompt: Some(wi.prompt),
                            agent_name: wi.agent_name,
                            origin: wi.origin,
                            work_item_json: wi_json,
                        });
                    }
                }

                // Also reconcile any stale Busy thread rows that have no live busy process.
                if let Ok(threads) = self.registry().list_threads(&proj.id).await {
                    for mut t in threads {
                        let t_wid = if t.worker_id.is_local() {
                            self_nid.clone()
                        } else {
                            t.worker_id.as_str().to_string()
                        };
                        if t.status == ThreadStatus::Busy
                            && !live_busy.contains_key(&(proj.id.clone(), t_wid, t.harness_kind))
                        {
                            t.status = ThreadStatus::Idle;
                            t.updated_at = Utc::now();
                            let _ = self.registry().upsert_thread(t).await;
                        }
                    }
                }
            }
        }

        // Abort any orphaned live busy processes that have NO matching adopted open lease!
        for ((pid, wid, hk), _) in live_busy {
            if !adopted_keys.contains(&(pid.clone(), wid.clone(), hk)) {
                let target_wid = if wid == self_nid {
                    WorkerId::local()
                } else {
                    WorkerId::new(&wid)
                };
                let _ = self.workers().abort(&pid, &target_wid, hk).await;
            }
        }
    }

    /// Probe workspaces on a newly reconnected peer for conflicting local edits made while
    /// disconnected (AA-007), immediately recording actionable `WorkspaceSyncConflictDto` entries.
    pub async fn check_reconnected_peer_workspace_conflicts(&self, peer_node_id: &str) {
        if !self.leadership.is_writable_leader() {
            return;
        }
        let Some(peer_ops) = self.peer_ops() else {
            return;
        };
        let Ok(projects) = self.registry().list_projects().await else {
            return;
        };
        for proj in projects {
            let Some(peer_rep) = proj.properties.replica_for_worker(peer_node_id) else {
                continue;
            };
            let Ok(live_state) = peer_ops
                .fetch_peer_repo_state(peer_node_id, proj.id.as_str(), Some(&peer_rep.path))
                .await
            else {
                continue;
            };
            if !live_state.exists || !live_state.is_git_repo {
                continue;
            }
            let head_changed =
                peer_rep.head_commit.is_some() && live_state.head_commit != peer_rep.head_commit;
            let tree_changed = live_state.has_staged_changes
                || (live_state.is_dirty
                    && peer_rep.working_tree_oid.is_some()
                    && live_state.working_tree_oid != peer_rep.working_tree_oid);
            if !head_changed && !tree_changed {
                continue;
            }

            // Compare against primary / freshest other replica to detect true divergence.
            let other_rep = proj
                .properties
                .workspace_replicas
                .iter()
                .filter(|r| r.worker_id.as_str() != peer_node_id)
                .max_by_key(|r| r.sync_generation);
            let other_diverged = other_rep.is_some_and(|o| {
                o.sync_generation > peer_rep.sync_generation
                    || o.head_commit != live_state.head_commit
                    || o.working_tree_oid != live_state.working_tree_oid
            });
            if !other_diverged {
                continue;
            }
            let other = other_rep.unwrap();

            // Avoid creating duplicate unresolved conflicts for the same (project, peer, head, tree).
            let already_flagged = self
                .list_workspace_sync_conflicts(Some(proj.id.as_str()))
                .into_iter()
                .any(|c| {
                    c.target_worker == peer_node_id
                        && c.target_head == live_state.head_commit
                        && c.target_tree_oid == live_state.working_tree_oid
                });
            if already_flagged {
                continue;
            }

            let files: Vec<anvil_protocol::WorkspaceSyncConflictFileDto> = live_state
                .dirty_files
                .iter()
                .map(|df| anvil_protocol::WorkspaceSyncConflictFileDto {
                    path: df.path.clone(),
                    conflict_kind: match df.status.as_str() {
                        "untracked" => "destination_untracked".to_string(),
                        "deleted" => "destination_deleted".to_string(),
                        _ => "destination_modified".to_string(),
                    },
                    source_status: None,
                    target_status: Some(df.status.clone()),
                })
                .collect();
            let mut reasons = Vec::new();
            if head_changed {
                reasons.push("returning peer HEAD commit diverged while offline".to_string());
            }
            if live_state.has_staged_changes {
                reasons.push("returning peer has staged local changes".to_string());
            } else if tree_changed {
                reasons.push(format!(
                    "returning peer has {} local uncommitted file change(s) made while offline",
                    live_state.dirty_files.len().max(1)
                ));
            }
            let conflict = WorkspaceSyncConflictDto {
                conflict_id: format!("sync-conflict-{}", uuid::Uuid::new_v4().simple()),
                project_id: proj.id.to_string(),
                source_worker: other.worker_id.to_string(),
                source_label: if other.worker_label.is_empty() {
                    other.worker_id.to_string()
                } else {
                    other.worker_label.clone()
                },
                source_path: other.path.clone(),
                target_worker: peer_node_id.to_string(),
                target_label: if peer_rep.worker_label.is_empty() {
                    peer_node_id.to_string()
                } else {
                    peer_rep.worker_label.clone()
                },
                target_path: live_state.resolved_path,
                source_branch: other.branch.clone(),
                target_branch: live_state.branch,
                source_head: other.head_commit.clone(),
                target_head: live_state.head_commit,
                baseline_head: peer_rep.head_commit.clone(),
                baseline_tree_oid: peer_rep.working_tree_oid.clone(),
                source_tree_oid: other.working_tree_oid.clone(),
                target_tree_oid: live_state.working_tree_oid,
                reason: reasons.join("; "),
                destination_commits_ahead: usize::from(head_changed),
                files,
                detected_at: Utc::now(),
            };
            self.record_workspace_sync_conflict(conflict);
        }
    }

    /// Canonical scratch git workspace initializer shared by `ClientRequest::InitScratchWorkspace`
    /// and `NewProject` explicit-host initialization (`RuntimeLocalWorkspaceAdopter`).
    pub async fn init_scratch_workspace(
        &self,
        pid: &ProjectId,
        path: Option<String>,
        worker_id: Option<&str>,
    ) -> std::result::Result<(Project, WorkspaceBinding, String), WireError> {
        let reg = self.registry();
        let workers = self.workers();
        let Some(proj) = reg.get_project(pid).await.ok().flatten() else {
            return Err(WireError::new(
                WireErrorCode::NotFound,
                format!("project '{pid}' not found"),
            ));
        };
        let resolved_wid = self.leadership.resolve_worker_id(worker_id);
        let is_local = workers.is_local_worker(&resolved_wid).await;
        let host_label = if is_local {
            self.identity.label.clone()
        } else {
            let status = self.cluster_status().await;
            let matched_peer = status.peers.iter().find(|p| {
                p.node_id.as_str().eq_ignore_ascii_case(resolved_wid.as_str())
                    || p.label.eq_ignore_ascii_case(resolved_wid.as_str())
            });
            if let Some(peer) = matched_peer {
                if !peer.online {
                    return Err(WireError::new(
                        WireErrorCode::InvalidRequest,
                        format!("target node `{}` is currently offline", peer.label),
                    ));
                }
                peer.label.clone()
            } else {
                worker_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(resolved_wid.as_str())
                    .to_string()
            }
        };
        let explicit_path = path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let target_path = match explicit_path {
            Some(p) => p,
            None if is_local => workers.scratch_workspace_path(pid),
            None => format!("{REMOTE_SCRATCH_PREFIX}{}", pid.as_str()),
        };
        let mut binding = workers
            .init_git_workspace(&resolved_wid, proj.properties.preferred_harness, &target_path)
            .await
            .map_err(|err| WireError::new(WireErrorCode::Internal, err.to_string()))?;
        if binding.worker_id.is_local() {
            binding.worker_id = resolved_wid.clone();
        }
        let bound_path_display = binding.path.clone();
        let saved = reg
            .bind_workspace(pid, binding.clone())
            .await
            .map_err(|err| WireError::new(WireErrorCode::InvalidRequest, err.to_string()))?;
        let mut props = saved.properties.clone();
        if let Some(rep) = props
            .workspace_replicas
            .iter_mut()
            .find(|r| r.worker_id == binding.worker_id)
            && rep.worker_label.is_empty()
        {
            rep.worker_label = host_label.clone();
            let _ = reg.update_properties(pid, props).await;
        }
        let _ = reg.set_builder_paused(pid, false).await;
        self.refresh_workspace_host_statuses().await;
        let _ = self
            .floor_tx()
            .send(ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid.clone(),
                reason: format!(
                    "initialized scratch git workspace on {host_label} ({bound_path_display})"
                ),
            });
        let latest = reg.get_project(pid).await.ok().flatten().unwrap_or(saved);
        Ok((latest, binding, host_label))
    }

    /// Execute one canonical [`ClientRequestFrame`].
    ///
    /// - Read operations run directly against local (or replicated) state on any peer.
    /// - Mutating operations require continuing writable `Leader` authority (`ANV-07`).
    /// - `trusted_local`: true on local UDS / Admin connections (`[View, Execute, Admin]`),
    ///   false for standard paired devices (`[View, Execute]`).
    pub async fn execute_request(
        &self,
        frame: ClientRequestFrame,
        trusted_local: bool,
    ) -> DaemonWireFrame {
        let scopes = if trusted_local {
            AuthScope::full_admin()
        } else {
            AuthScope::default_paired()
        };
        Box::pin(self.execute_request_with_scopes(frame, &scopes, None)).await
    }

    /// Execute a client RPC enforcing explicit [`AuthScope`] permissions (`ANV-04`) and
    /// continuing quorum write authority (`ANV-07`).
    pub async fn execute_request_with_scopes(
        &self,
        frame: ClientRequestFrame,
        caller_scopes: &[AuthScope],
        caller_device_id: Option<&str>,
    ) -> DaemonWireFrame {
        let req_id = frame.request_id.clone();

        // ANV-04: Enforce fine-grained View / Execute / Admin permission separation.
        if !matches!(
            frame.request,
            ClientRequest::Hello { .. }
                | ClientRequest::Ping
                | ClientRequest::GetHealth
                | ClientRequest::ClaimPairingCode { .. }
        ) {
            let needed = required_scope_for_request(&frame.request);
            if !AuthScope::set_allows(caller_scopes, needed) {
                return DaemonWireFrame::err(
                    req_id,
                    WireError::new(
                        WireErrorCode::Unauthorized,
                        format!(
                            "insufficient permissions: operation requires '{}' scope (caller has {:?})",
                            needed.as_str(),
                            caller_scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>()
                        ),
                    ),
                );
            }
        }

        // Check idempotency cache before performing any mutating work.
        if let Some(idem) = frame
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(Some(cached)) = self.daemon_store.get_idempotency(idem)
        {
            return retag_cached_response(cached, req_id);
        }

        // ANV-07: Enforce continuing quorum lease authority before executing any leader-routed write.
        if self.leadership.enforce_leader_lease() {
            self.suspend_conflicting_execution().await;
            self.notify_leadership_changed().await;
        }
        if request_requires_leader(&frame.request) && !self.leadership.is_writable_leader() {
            let health = self.leadership.cluster_health();
            let detail = if health.is_degraded() {
                format!(
                    "node '{}' is in degraded '{}' state (no continuing quorum); writes are suspended",
                    self.identity.node_id,
                    health.as_str()
                )
            } else {
                format!(
                    "node '{}' is currently {} (not writable leader)",
                    self.identity.node_id,
                    self.leadership.role().as_str()
                )
            };
            return DaemonWireFrame::err(
                req_id,
                WireError::not_leader(self.leadership.leader_addr(), detail),
            );
        }

        let is_admin = AuthScope::set_allows(caller_scopes, AuthScope::Admin);
        let response = self
            .dispatch_request_inner(
                &req_id,
                frame.idempotency_key.clone(),
                frame.request,
                is_admin,
                caller_device_id,
            )
            .await;

        if let Some(idem) = frame
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && matches!(&response, DaemonWireFrame::Response { ok: true, .. })
        {
            let _ = self.daemon_store.put_idempotency(idem, &response);
        }

        response
    }

    async fn dispatch_request_inner(
        &self,
        req_id: &str,
        idempotency_key: Option<String>,
        request: ClientRequest,
        trusted_local: bool,
        caller_device_id: Option<&str>,
    ) -> DaemonWireFrame {
        match request {
            ClientRequest::Hello { .. } => DaemonWireFrame::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                node: self.identity.clone(),
                role: self.leadership.role(),
                head_cursor: self.head_cursor(),
                llm_configured: self.llm_status.configured,
                llm_model: self.llm_status.model.clone(),
            },
            ClientRequest::Ping => DaemonWireFrame::Pong {
                server_time: Utc::now(),
                head_cursor: self.head_cursor(),
            },
            ClientRequest::GetHealth => {
                DaemonWireFrame::ok(req_id, ClientResponsePayload::Health(self.health().await))
            }
            ClientRequest::GetClusterDoctor => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::ClusterDoctor(self.build_cluster_doctor_report().await),
            ),
            ClientRequest::GetClusterStatus => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::ClusterStatus(self.cluster_status().await),
            ),
            ClientRequest::GetReconciliationStatus => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::ReconciliationStatus {
                    pending: self.leadership.pending_reconciliation(),
                },
            ),
            ClientRequest::ReconcileCluster { strategy } => {
                match self.reconcile_cluster(strategy).await {
                    Ok(message) => DaemonWireFrame::ok(req_id, ClientResponsePayload::Ack { message }),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::DiscoverMeshPeers => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::MeshPeers {
                    peers: self.discover_mesh_peers().await,
                },
            ),
            ClientRequest::ConnectPeer { addr } => {
                let res = self.connect_peer(&addr).await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(
                        serde_json::to_value(res).unwrap_or_else(|_| json!({})),
                    ),
                )
            }
            ClientRequest::RemovePeer { addr_or_node } => {
                match self.remove_peer(&addr_or_node).await {
                    Ok(removed) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("removed peer {removed}"),
                        },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::NotFound, err),
                    ),
                }
            }
            ClientRequest::ProbePeer { target } => {
                let report = self.probe_peer(&target).await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(
                        serde_json::to_value(report).unwrap_or_else(|_| json!({})),
                    ),
                )
            }
            ClientRequest::SetNodeCapabilities { add, remove } => {
                match self.update_node_capabilities(add, remove).await {
                    Ok(platform) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(platform).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RunOpsCode { mut request } => {
                // ANV-04: Never let remote callers spoof principal identity; always derive from
                // authenticated caller when remote, while allowing trusted local callers (e.g.,
                // UDS / ZITADEL-authenticated gateways) to supply an explicit principal.
                if trusted_local && caller_device_id.is_none() {
                    if request.principal.subject.trim().is_empty() {
                        request.principal = OpsCallerPrincipal::local_admin(
                            request.principal.surface.clone(),
                            Some(self.identity.node_id.clone()),
                        );
                    } else if request.principal.origin_node.is_none() {
                        request.principal.origin_node = Some(self.identity.node_id.clone());
                    }
                } else {
                    request.principal = OpsCallerPrincipal::paired_device(
                        caller_device_id.unwrap_or("remote-admin"),
                        request.principal.surface.clone(),
                        Some(self.identity.node_id.clone()),
                    );
                }
                let batch = self.execute_ops_code(request).await;
                DaemonWireFrame::ok(req_id, ClientResponsePayload::OpsCodeResult(batch))
            }
            ClientRequest::CancelOpsCode { exec_id } => {
                let cancelled = self.cancel_ops_code(&exec_id);
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Ack {
                        message: if cancelled {
                            format!("cancelled ops execution {exec_id}")
                        } else {
                            format!("no active ops execution matched {exec_id}")
                        },
                    },
                )
            }
            ClientRequest::GetOpsPolicy => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::OpsPolicy(self.ops_policy_summary()),
            ),
            ClientRequest::ListBrowserHandoffs => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::BrowserHandoffs {
                    sessions: self.list_browser_handoffs().await,
                },
            ),
            ClientRequest::CaptureBrowserHandoffFrame { session_id } => {
                match self.capture_browser_handoff_frame(&session_id).await {
                    Ok(frame) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::BrowserHandoffFrame(frame),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err),
                    ),
                }
            }
            ClientRequest::DispatchBrowserHandoffInput { session_id, input } => {
                match self.dispatch_browser_handoff_input(&session_id, input).await {
                    Ok(frame) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::BrowserHandoffFrame(frame),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err),
                    ),
                }
            }
            ClientRequest::RelayBrowserOAuthCallback {
                session_id,
                callback_url,
            } => match self
                .relay_browser_oauth_callback(&session_id, &callback_url)
                .await
            {
                Ok(message) => DaemonWireFrame::ok(req_id, ClientResponsePayload::Ack { message }),
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err),
                ),
            },
            ClientRequest::CompleteBrowserHandoff { session_id, note } => {
                match self.complete_browser_handoff(&session_id, note).await {
                    Ok(session) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::BrowserHandoff(session),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::NotFound, err),
                    ),
                }
            }
            ClientRequest::CloseBrowserHandoff { session_id } => {
                match self.close_browser_handoff(&session_id).await {
                    Ok(session) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::BrowserHandoff(session),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::NotFound, err),
                    ),
                }
            }
            ClientRequest::SendMessage {
                content,
                sender,
                destination,
                source_surface,
                target_worker,
                reply_context,
            } => {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, "message content cannot be empty"),
                    );
                }
                let sender_enum = match sender.as_deref().map(str::trim) {
                    Some("assistant") => Sender::Assistant,
                    Some("system") => Sender::System,
                    _ => Sender::User,
                };
                let dest_key = destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("local_chat")
                    .to_string();

                let enriched_reply_ctx = self.enrich_reply_context(reply_context, &dest_key);
                let is_user_msg = sender_enum == Sender::User;
                let mut inbound = InboundMessage::new(sender_enum, trimmed)
                    .with_metadata("destination", json!(&dest_key))
                    .with_metadata("origin_node", json!(self.identity.node_id.as_str()));
                if let Some(ref idem) = idempotency_key {
                    inbound = inbound.with_metadata("idempotency_key", json!(idem));
                }
                if let Some(ref surface) = source_surface {
                    inbound = inbound.with_metadata("source_surface", json!(surface));
                }
                if let Some(host) = target_worker
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    inbound = inbound.with_metadata("target_worker", json!(host));
                }
                if let Some(ref rc) = enriched_reply_ctx {
                    inbound = attach_reply_context_metadata(inbound, rc);
                }

                if is_user_msg {
                    self.mark_user_activity();
                }

                match self.ingress().ingest(inbound).await {
                    Ok(stored) => {
                        let stored_msg_id = stored.id.to_string();
                        let stored_content_for_place = stored.content.clone();
                        let env = self.emit_event(DaemonEvent::UserMessageAccepted {
                            message_id: stored_msg_id.clone(),
                            history_seq: stored.seq,
                            sender: stored.sender.to_string(),
                            destination: dest_key.clone(),
                            content: stored.content,
                            idempotency_key,
                            source_surface,
                            bypasses_burst_crate: false,
                            reply_context: enriched_reply_ctx.clone(),
                        });
                        // Automatically mark the targeted pending reply AND any linked open
                        // question_prompt resolved so every client clears the prompt atomically.
                        if let Some(target_mid) = enriched_reply_ctx
                            .as_ref()
                            .and_then(|rc| rc.reply_to_message_id.as_deref())
                            && let Some(pending_dest) = self
                                .resolve_pending_reply_with_linked_prompts(
                                    target_mid,
                                    QuestionPromptStatus::Answered,
                                    "user_chat_reply",
                                )
                        {
                            let resolved_by = self.head_cursor().seq + 1;
                            let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                                message_id: target_mid.to_string(),
                                destination: pending_dest,
                                resolved_by_seq: resolved_by,
                            });
                        }
                        // Only record a placement decision on SendMessage when the caller explicitly
                        // targeted a specific worker machine (real task/builder dispatches record
                        // project- and work-item-linked placements in `FeederDispatched` / `ReassignMachine`).
                        if is_user_msg && target_worker.is_some() {
                            let rt_place = self.clone();
                            let target_w = target_worker.clone();
                            tokio::spawn(async move {
                                let _ = rt_place
                                    .evaluate_and_record_placement(
                                        None,
                                        None,
                                        Some(&stored_msg_id),
                                        target_w.as_deref(),
                                        &stored_content_for_place,
                                    )
                                    .await;
                            });
                        }
                        match env {
                            Ok(envelope) => DaemonWireFrame::ok(
                                req_id,
                                ClientResponsePayload::MessageAccepted {
                                    message_id: stored.id.to_string(),
                                    history_seq: stored.seq,
                                    cursor: envelope.cursor,
                                    deduplicated: false,
                                },
                            ),
                            Err(err) => DaemonWireFrame::err(
                                req_id,
                                WireError::new(WireErrorCode::Internal, err.to_string()),
                            ),
                        }
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::RetryMessageProcessing {
                message_id,
                destination,
            } => {
                let mid = anvil_messages::MessageId::new(message_id.trim());
                match self.history().get(&mid).await {
                    Ok(Some(stored)) => {
                        let dest = destination
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| stored.destination())
                            .to_string();
                        let _ = self.emit_event(DaemonEvent::MessageProcessingRetrying {
                            message_id: stored.id.to_string(),
                            destination: dest.clone(),
                        });
                        let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                            destination: dest.clone(),
                            project_id: None,
                            activity: ChatActivityState::Buffering { count: 1 },
                        });
                        // Re-enqueue existing StoredMessage into the burst queue WITHOUT duplicating it in HistoryStore!
                        if let Err(err) = self.ingress().requeue_stored(stored).await {
                            let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                                destination: dest.clone(),
                                project_id: None,
                                activity: ChatActivityState::Idle,
                            });
                            return DaemonWireFrame::err(
                                req_id,
                                WireError::new(WireErrorCode::Internal, err.to_string()),
                            );
                        }
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Ack {
                                message: format!("re-queued message '{mid}' without duplication"),
                            },
                        )
                    }
                    Ok(None) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("message '{mid}' not found in history"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::FlushBurst => {
                let flushed = self.ingress().flush_now().await.is_some();
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Ack {
                        message: if flushed {
                            "burst flushed".to_string()
                        } else {
                            "no buffered messages to flush".to_string()
                        },
                    },
                )
            }
            ClientRequest::UpdateBurstConfig {
                quiet_window_ms,
                max_window_ms,
                max_messages,
                checkpoint_interval_secs,
            } => {
                let cfg = BurstConfig {
                    quiet_window: Duration::from_millis(quiet_window_ms),
                    max_window: Duration::from_millis(max_window_ms),
                    max_messages,
                };
                match self.update_burst_config(cfg, checkpoint_interval_secs).await {
                    Ok((_, chk)) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!(
                                "burst config updated (quiet={quiet_window_ms}ms max={max_window_ms}ms cap={max_messages} chk={chk}s)"
                            ),
                        },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::ResetRuntime => match self.reset_runtime_with_recovery().await {
                Ok(recovery_id) => {
                    let message = match recovery_id {
                        Some(id) => format!(
                            "runtime reset to clean slate (recovery snapshot saved: {id})"
                        ),
                        None => "runtime reset to clean slate".to_string(),
                    };
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::Ack { message })
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::ListProfiles => match self.list_profiles().await {
                Ok(catalog) => DaemonWireFrame::ok(req_id, ClientResponsePayload::ProfileCatalog(catalog)),
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::CreateProfile {
                name,
                description,
                tags,
                seed_mode,
                source_profile_id,
                source_snapshot_id,
                switch_immediately,
            } => match self
                .create_profile(
                    name,
                    description,
                    tags,
                    seed_mode,
                    source_profile_id,
                    source_snapshot_id,
                    switch_immediately,
                )
                .await
            {
                Ok((_profile, catalog)) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::ProfileCatalog(catalog))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::SwitchProfile { profile_id } => {
                match self.switch_profile(&profile_id).await {
                    Ok(catalog) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ProfileCatalog(catalog),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::UpdateProfile {
                profile_id,
                name,
                description,
                tags,
            } => match self.update_profile(&profile_id, name, description, tags).await {
                Ok(profile) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::RuntimeProfile(profile))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::DeleteProfile { profile_id } => {
                match self.delete_profile(&profile_id).await {
                    Ok(catalog) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ProfileCatalog(catalog),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::CaptureSnapshot {
                name,
                description,
                tags,
                incremental,
                base_snapshot_id,
            } => match self
                .capture_snapshot_with_options(
                    name,
                    description,
                    tags,
                    incremental,
                    base_snapshot_id,
                )
                .await
            {
                Ok(snap) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::RuntimeSnapshot(snap))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::RestoreSnapshot {
                snapshot_id,
                backup_current,
            } => match self.restore_snapshot(&snapshot_id, backup_current).await {
                Ok(catalog) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::ProfileCatalog(catalog))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::UpdateSnapshot {
                snapshot_id,
                name,
                description,
                tags,
            } => match self
                .update_snapshot(&snapshot_id, name, description, tags)
                .await
            {
                Ok(snap) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::RuntimeSnapshot(snap))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::DeleteSnapshot { snapshot_id } => {
                match self.delete_snapshot(&snapshot_id).await {
                    Ok(catalog) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ProfileCatalog(catalog),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::PublishOutbound {
                source,
                kind,
                content,
                title,
                project_id,
                lane,
                destination,
                requires_reply,
                question,
                choices,
            } => {
                let ob_kind = match kind.trim().to_ascii_lowercase().as_str() {
                    "blocker" => OutboundKind::Blocker,
                    "question" => OutboundKind::Question,
                    "progress_report" | "progress" => OutboundKind::ProgressReport,
                    _ => OutboundKind::Result,
                };
                let mut facts = OutboundFacts::default().with_fact(content.clone());
                if ob_kind == OutboundKind::Blocker {
                    facts.blocker = Some(content.clone());
                }
                if let Some(q) = question.filter(|s| !s.trim().is_empty()) {
                    facts.question = Some(q);
                } else if ob_kind == OutboundKind::Question || requires_reply {
                    facts.question = Some(content.clone());
                }
                facts.choices = choices;
                let mut item = OutboundItem::new(source, ob_kind, content)
                    .with_facts(facts)
                    .with_requires_reply(requires_reply || ob_kind == OutboundKind::Question);
                if let Some(t) = title {
                    item = item.with_title(t);
                }
                if let Some(pid) = project_id {
                    item = item.with_project(pid);
                }
                if let Some(l) = lane {
                    item = item.with_lane(l);
                }
                if let Some(dest) = destination.filter(|s| !s.trim().is_empty() && s != "local_chat") {
                    item = item.with_destination(OutboundDestination::Chat(
                        dest.trim_start_matches("chat:").to_string(),
                    ));
                }
                match self.outbound_bus().publish(item).await {
                    Ok(item_id) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("outbound item queued ({item_id})"),
                        },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::FlushOutbound => {
                let count = self.outbound_bus().flush_now().await.len();
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Ack {
                        message: format!("flushed {count} outbound batch(es)"),
                    },
                )
            }
            ClientRequest::GetChatTimeline {
                destination,
                before_seq,
                after_seq,
                limit,
            } => {
                let dest = destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("local_chat");
                match self
                    .daemon_store
                    .chat_timeline(dest, before_seq, after_seq, limit)
                {
                    Ok(page) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::ChatTimeline(page))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetPendingReplies { destination } => {
                match self
                    .daemon_store
                    .list_pending_replies(destination.as_deref())
                {
                    Ok(items) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::PendingReplies { items })
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ResolvePendingReply { message_id } => {
                match self.resolve_pending_reply_with_linked_prompts(
                    &message_id,
                    QuestionPromptStatus::Dismissed,
                    "user_resolve_pending",
                ) {
                    Some(dest) => {
                        let resolved_by = self.head_cursor().seq + 1;
                        let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                            message_id: message_id.clone(),
                            destination: dest,
                            resolved_by_seq: resolved_by,
                        });
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Ack {
                                message: format!("resolved pending reply {message_id}"),
                            },
                        )
                    }
                    None => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("pending reply '{message_id}' not found or already resolved"),
                        ),
                    ),
                }
            }
            ClientRequest::AnswerQuestion {
                prompt_id,
                answers,
                destination,
            } => match self
                .answer_question_prompt(&prompt_id, answers, destination.as_deref())
                .await
            {
                Ok(prompt) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::QuestionPrompt(prompt))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::DismissQuestion { prompt_id, reason } => {
                match self
                    .dismiss_question_prompt(&prompt_id, reason.as_deref())
                    .await
                {
                    Ok(prompt) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::QuestionPrompt(prompt))
                    }
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::ListQuestionPrompts {
                destination,
                include_resolved,
            } => match self
                .daemon_store
                .list_question_prompts(destination.as_deref(), include_resolved)
            {
                Ok(prompts) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::QuestionPrompts { prompts })
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::ListChats { limit } => {
                match self.history().list_chat_stacks(limit.clamp(1, 200)).await {
                    Ok(stacks) => {
                        let chats = stacks
                            .into_iter()
                            .map(|s| ChatStackSummaryDto {
                                destination: s.destination,
                                title: s.title,
                                message_count: s.message_count,
                                first_seq: s.first_seq,
                                last_seq: s.last_seq,
                                last_preview: s.last_preview,
                                created_at: s.created_at,
                                updated_at: s.updated_at,
                            })
                            .collect();
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Chats { chats })
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::CreateChat { title } => {
                let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
                let dest = format!("chat:{short_id}");
                let clean_title = title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match self.history().register_chat_stack(&dest, clean_title).await {
                    Ok(s) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ChatCreated(ChatStackSummaryDto {
                            destination: s.destination,
                            title: s.title,
                            message_count: s.message_count,
                            first_seq: s.first_seq,
                            last_seq: s.last_seq,
                            last_preview: s.last_preview,
                            created_at: s.created_at,
                            updated_at: s.updated_at,
                        }),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::SearchChatArchive {
                query,
                destination,
                exclude_destination,
                limit,
            } => {
                let trimmed = query.trim().to_string();
                let dest_opt = destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let excl_opt = exclude_destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match self
                    .history()
                    .search_archive(&trimmed, dest_opt, excl_opt, limit.clamp(1, 50))
                    .await
                {
                    Ok(found) => {
                        let hits = found
                            .into_iter()
                            .map(|h| ChatArchiveSearchHitDto {
                                seq: h.seq,
                                message_id: h.id.to_string(),
                                destination: h.destination,
                                sender: h.sender.to_string(),
                                content: h.content,
                                snippet: h.snippet,
                                created_at: h.created_at,
                                score: h.score,
                            })
                            .collect();
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::ChatArchiveSearch {
                                query: trimmed,
                                hits,
                            },
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::Subscribe { .. } | ClientRequest::Unsubscribe => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::Ack {
                    message: "subscription control is handled by streaming transport".to_string(),
                },
            ),
            ClientRequest::FetchEventsPage {
                topics,
                after_seq,
                destination,
                limit,
            } => {
                let resolved_topics = if topics.is_empty() {
                    anvil_protocol::SubscriptionTopic::all()
                } else {
                    topics
                };
                match self.daemon_store.events_after_paginated(
                    after_seq,
                    &resolved_topics,
                    destination.as_deref(),
                    limit,
                ) {
                    Ok(page) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::EventsPage {
                            events: page.events,
                            next_after_seq: page.next_after_seq,
                            has_more: page.has_more,
                            head_cursor: page.head_cursor,
                            state_epoch: self.state_epoch(),
                        },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListProjects => match self.list_project_overviews().await {
                Ok(projects) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::Projects { projects })
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::GetGlobalContext => match self.registry().global_context().await {
                Ok(mut ctx) => {
                    ctx.nodes = self.cluster_node_summaries().await;
                    ctx.quota_summary = self.cached_quota_summary_line().await;
                    let prompt = ctx.render_for_prompt();
                    let val = serde_json::to_value(&ctx).unwrap_or_else(|_| json!({}));
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::GlobalContext {
                            global_context: val,
                            global_context_prompt: prompt,
                        },
                    )
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::RegisterProject {
                id,
                name,
                summary,
                aliases,
            } => {
                let display = name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&id)
                    .to_string();
                let mut project = Project::new(id, display).with_aliases(aliases);
                if let Some(sum) = summary {
                    project = project.with_summary(sum);
                }
                match self.registry().register_project(project).await {
                    Ok(saved) => {
                        let overview = self.project_overview(&saved).await;
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Project(overview))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::BindWorkspace {
                project_id,
                path,
                worker_id,
            } => {
                let pid = ProjectId::new(project_id);
                let resolved_wid = self.leadership.resolve_worker_id(worker_id.as_deref());
                let mut binding = WorkspaceBinding::on_worker(resolved_wid.clone(), path.clone());
                let check_harness = self
                    .registry()
                    .get_project(&pid)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.properties.preferred_harness)
                    .unwrap_or(HarnessKind::Pi);
                if let Ok(check) = self
                    .workers()
                    .verify_workspace(&resolved_wid, check_harness, &path)
                    .await
                {
                    binding = binding.with_git_verified(check.is_git_repo);
                    if let Some(b) = check.default_branch {
                        binding = binding.with_branch(b);
                    }
                    if let Some(r) = check.git_remote {
                        binding = binding.with_remote(r);
                    }
                }
                match self.registry().bind_workspace(&pid, binding).await {
                    Ok(saved) => {
                        self.refresh_workspace_host_statuses().await;
                        let overview = self.project_overview(&saved).await;
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Project(overview))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::InitScratchWorkspace {
                project_id,
                path,
                worker_id,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .init_scratch_workspace(&pid, path, worker_id.as_deref())
                    .await
                {
                    Ok((saved, _, _)) => {
                        let overview = self.project_overview(&saved).await;
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Project(overview))
                    }
                    Err(err) => DaemonWireFrame::err(req_id, err),
                }
            }
            ClientRequest::SyncProjectWorkspace {
                project_id,
                target_worker,
                source_worker,
                target_path,
                promote_primary,
                force_overwrite,
                create_backup_ref,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .sync_project_workspace_with_options(
                        &pid,
                        &target_worker,
                        source_worker.as_deref(),
                        target_path.as_deref(),
                        promote_primary,
                        force_overwrite,
                        create_backup_ref,
                    )
                    .await
                {
                    Ok(report) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(report).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::ListWorkspaceSyncConflicts { project_id } => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::WorkspaceSyncConflicts {
                    conflicts: self.list_workspace_sync_conflicts(project_id.as_deref()),
                },
            ),
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id,
                resolution,
            } => {
                // ANV-28: Peek first and only remove from SQLite + memory AFTER resolution succeeds
                // so a mid-resolution crash can never silently drop an unresolved conflict.
                let Some(conflict) = self.get_workspace_sync_conflict(&conflict_id) else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("workspace sync conflict '{conflict_id}' not found"),
                        ),
                    );
                };
                let pid = ProjectId::new(conflict.project_id.clone());
                let outcome: Result<String> = match resolution {
                    WorkspaceSyncResolution::KeepDestination => {
                        Ok(format!(
                            "Kept destination workspace on '{}' untouched",
                            conflict.target_label
                        ))
                    }
                    WorkspaceSyncResolution::BackupTargetAndApplySource => self
                        .sync_project_workspace_with_options(
                            &pid,
                            &conflict.target_worker,
                            Some(&conflict.source_worker),
                            Some(&conflict.target_path),
                            false,
                            true,
                            true,
                        )
                        .await
                        .map(|r| {
                            let backup_suffix = r
                                .backup_ref
                                .as_deref()
                                .map(|b| format!(" · backup_ref={b}"))
                                .unwrap_or_default();
                            format!(
                                "Backed up destination and synced '{}' -> '{}' ({} bytes){backup_suffix}",
                                r.source_worker, r.target_worker, r.bytes_transferred
                            )
                        }),
                    WorkspaceSyncResolution::OverwriteTargetWithSource => self
                        .sync_project_workspace_with_options(
                            &pid,
                            &conflict.target_worker,
                            Some(&conflict.source_worker),
                            Some(&conflict.target_path),
                            false,
                            true,
                            false,
                        )
                        .await
                        .map(|r| {
                            format!(
                                "Overwrote target '{}' from '{}' ({} bytes)",
                                r.target_worker, r.source_worker, r.bytes_transferred
                            )
                        }),
                    WorkspaceSyncResolution::SyncDestinationToSource => self
                        .sync_project_workspace_with_options(
                            &pid,
                            &conflict.source_worker,
                            Some(&conflict.target_worker),
                            Some(&conflict.source_path),
                            false,
                            true,
                            true,
                        )
                        .await
                        .map(|r| {
                            let backup_suffix = r
                                .backup_ref
                                .as_deref()
                                .map(|b| format!(" · backup_ref={b}"))
                                .unwrap_or_default();
                            format!(
                                "Synced destination changes '{}' -> '{}' ({} bytes){backup_suffix}",
                                r.source_worker, r.target_worker, r.bytes_transferred
                            )
                        }),
                };
                match outcome {
                    Ok(message) => {
                        let _ = self.take_workspace_sync_conflict(&conflict_id);
                        let _ = self.emit_event(DaemonEvent::WorkspaceSyncConflictResolved {
                            conflict_id,
                            project_id: conflict.project_id,
                            resolution,
                        });
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Ack { message })
                    }
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::InspectReplicaRecovery { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.assess_replica_recovery(&pid).await {
                    Ok(assessment) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(assessment).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::PromoteReplicaForRecovery {
                project_id,
                target_worker,
                force,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .promote_replica_for_recovery(&pid, target_worker.as_deref(), force)
                    .await
                {
                    Ok((promoted, assessment)) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "project_id": pid.to_string(),
                            "promoted_worker_id": promoted.worker_id.to_string(),
                            "promoted_worker_label": promoted.worker_label,
                            "promoted_path": promoted.path,
                            "sync_generation": promoted.sync_generation,
                            "assessment": assessment,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::InspectWorkspaceFsTree {
                project_id,
                worker_id,
                workspace_path,
                worktree_path,
                include_worktrees,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .inspect_workspace_fs_tree(
                        &pid,
                        worker_id.as_deref(),
                        workspace_path.as_deref(),
                        worktree_path.as_deref(),
                        include_worktrees,
                    )
                    .await
                {
                    Ok(resp) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkspaceFsTree(resp))
                    }
                    Err(err) => DaemonWireFrame::err(req_id, err),
                }
            }
            ClientRequest::InspectWorkspaceFileDiff {
                project_id,
                worker_id,
                workspace_path,
                worktree_path,
                path,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .inspect_workspace_file_diff(
                        &pid,
                        worker_id.as_deref(),
                        workspace_path.as_deref(),
                        worktree_path.as_deref(),
                        &path,
                    )
                    .await
                {
                    Ok(resp) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkspaceFileDiff(resp))
                    }
                    Err(err) => DaemonWireFrame::err(req_id, err),
                }
            }
            ClientRequest::InspectSubscriptionQuotas { refresh } => {
                let snap = self.inspect_subscription_quotas(refresh).await;
                DaemonWireFrame::ok(req_id, ClientResponsePayload::SubscriptionQuotas(snap))
            }
            ClientRequest::InspectNodeResources { target_node } => {
                let snap = self.inspect_node_resources(target_node.as_deref()).await;
                DaemonWireFrame::ok(req_id, ClientResponsePayload::NodeResources(snap))
            }
            ClientRequest::GetGoalDirectorOverview { days } => {
                let overview = self.goal_director_overview(days).await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::GoalDirectorOverview(overview),
                )
            }
            ClientRequest::UpsertGlobalGoal { goal } => match self.upsert_global_goal(goal) {
                Ok(saved) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::GlobalGoal { goal: saved })
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::DeleteGlobalGoal { goal_id } => {
                match self.delete_global_goal(&goal_id) {
                    Ok(true) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("deleted Global Goal `{goal_id}`"),
                        },
                    ),
                    Ok(false) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("Global Goal `{goal_id}` not found"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::UpdateGoalDirectorConfig { config } => {
                let saved = self.update_goal_director_config(config);
                DaemonWireFrame::ok(req_id, ClientResponsePayload::GoalDirectorConfig(saved))
            }
            ClientRequest::TriggerGoalDirectorSweep { reason, force } => {
                let why = reason.as_deref().unwrap_or("manual_trigger");
                match self.trigger_goal_director_sweep(why, force, None).await {
                    Ok(val) => DaemonWireFrame::ok(req_id, ClientResponsePayload::Json(val)),
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::VetoGoalDispatch {
                dispatch_id,
                reason,
            } => match self.veto_goal_dispatch(&dispatch_id, reason).await {
                Ok(updated) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::GoalDispatch(updated))
                }
                Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
            },
            ClientRequest::ExecuteGoalDispatchNow { dispatch_id } => {
                match self.execute_goal_dispatch_now(&dispatch_id).await {
                    Ok(updated) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::GoalDispatch(updated))
                    }
                    Err(err) => DaemonWireFrame::err(req_id, runtime_err_to_wire(err)),
                }
            }
            ClientRequest::GetDailyUsageAnalytics { days } => {
                let analytics = self.daily_usage_analytics(days, None).await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::DailyUsageAnalytics(analytics),
                )
            }
            ClientRequest::EnqueueWork {
                project_id,
                title,
                prompt,
                priority,
            } => {
                let pid = ProjectId::new(project_id);
                let orig = prompt.clone();
                match self
                    .registry()
                    .enqueue(
                        &pid,
                        NewWorkItem::new(title, prompt)
                            .with_priority(priority)
                            .with_original_request(orig)
                            .with_creation_reason("Enqueued directly by operator"),
                    )
                    .await
                {
                    Ok(wi) => {
                        let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                            project_id: pid,
                            reason: format!("enqueued {}", wi.id),
                        });
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(
                                serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                            ),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::ClaimNextWork { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.registry().agent_handle(pid.clone()).claim_next().await {
                    Ok(claimed) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "claimed_work_id": claimed.as_ref().map(|w| w.id.to_string()),
                            "work_item": claimed,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::UpdateWorkProgress {
                project_id,
                work_item_id,
                summary,
            } => {
                let pid = ProjectId::new(project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                let handle = self.registry().agent_handle(pid.clone());
                let res = match wid {
                    Some(w) => handle.update_progress(&w, summary).await,
                    None => match self.registry().project_stack(&pid).await {
                        Ok(st) => match st.active {
                            Some(active) => handle.update_progress(&active.id, summary).await,
                            None => Err(anvil_projects::ProjectError::WorkItemNotFound {
                                project_id: pid.to_string(),
                                work_item_id: "<active>".to_string(),
                            }),
                        },
                        Err(e) => Err(e),
                    },
                };
                match res {
                    Ok(wi) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::SteerWork {
                project_id,
                work_item_id,
                note,
            } => {
                let pid = ProjectId::new(project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                match self
                    .registry()
                    .steer(&pid, wid.as_ref(), note, Vec::new())
                    .await
                {
                    Ok(wi) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::CompleteWork {
                project_id,
                work_item_id,
                summary,
            } => {
                let pid = ProjectId::new(project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                let target_wid = match wid {
                    Some(w) => Some(w),
                    None => self
                        .registry()
                        .project_stack(&pid)
                        .await
                        .ok()
                        .and_then(|st| st.active.map(|a| a.id)),
                };
                // Cross-Node #7: Capture modified files on executing node if not already recorded.
                if let Some(ref w_id) = target_wid
                    && let Ok(Some(existing_wi)) = self.registry().get_work_item(&pid, w_id).await
                    && existing_wi.files_modified.is_empty()
                    && !existing_wi.is_human_trier_review()
                    && let Ok(Some(proj)) = self.registry().get_project(&pid).await
                    && let Some(binding) = proj.properties.git_repo.as_acquired()
                {
                    let leases = self.registry().list_leases(&pid, 12).await.unwrap_or_default();
                    let matched_lease = leases
                        .iter()
                        .find(|l| l.claimed_work_ids.contains(w_id))
                        .or_else(|| leases.iter().find(|l| l.state.is_open()));
                    let exec_worker = matched_lease
                        .map(|l| l.worker_id.clone())
                        .unwrap_or_else(|| binding.worker_id.clone());
                    let exec_harness = matched_lease
                        .map(|l| l.harness_kind)
                        .unwrap_or(proj.properties.preferred_harness);
                    let exec_path = matched_lease
                        .and_then(|l| l.worktree_path.as_deref())
                        .unwrap_or(binding.path.as_str());
                    let baseline = matched_lease.and_then(|l| l.baseline_git_head.as_deref());
                    let thread_id = matched_lease
                        .map(|l| l.thread_id.as_str())
                        .filter(|s| !s.is_empty());
                    let _ = anvil_project_manager::capture_settlement_workspace_evidence_with_baseline(
                        &self.registry(),
                        &self.workers(),
                        &pid,
                        &exec_worker,
                        exec_harness,
                        exec_path,
                        &[w_id.clone()],
                        thread_id,
                        baseline,
                    )
                    .await;
                }
                let handle = self.registry().agent_handle(pid.clone());
                let res = match target_wid {
                    Some(w) => handle.complete(&w, summary, None).await,
                    None => Err(anvil_projects::ProjectError::WorkItemNotFound {
                        project_id: pid.to_string(),
                        work_item_id: "<active>".to_string(),
                    }),
                };
                match res {
                    Ok(wi) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::FailWork {
                project_id,
                work_item_id,
                reason,
            } => {
                let pid = ProjectId::new(project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                let handle = self.registry().agent_handle(pid.clone());
                let res = match wid {
                    Some(w) => handle.fail(&w, reason).await,
                    None => match self.registry().project_stack(&pid).await {
                        Ok(st) => match st.active {
                            Some(active) => handle.fail(&active.id, reason).await,
                            None => Err(anvil_projects::ProjectError::WorkItemNotFound {
                                project_id: pid.to_string(),
                                work_item_id: "<active>".to_string(),
                            }),
                        },
                        Err(e) => Err(e),
                    },
                };
                match res {
                    Ok(wi) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(
                            serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::CancelWork {
                project_id,
                work_item_id,
                reason,
            } => {
                let pid = ProjectId::new(project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                let open_leases_before = self
                    .registry()
                    .store()
                    .list_active_leases(&pid)
                    .await
                    .unwrap_or_default();
                let stack_before = self.registry().project_stack(&pid).await.ok();
                match self.registry().cancel(&pid, wid.as_ref(), reason.clone()).await {
                    Ok(wi) => {
                        let cancelled_wid = wi.id.clone();
                        let was_active = stack_before
                            .as_ref()
                            .is_some_and(|st| st.all_active().iter().any(|a| a.id == cancelled_wid));
                        // Collect every active lease claiming this cancelled work item (or any open
                        // lease if this item was active), aborting the ACTUAL leased harness + worker
                        // rather than only `proj.properties.preferred_harness`, and releasing leases.
                        let mut abort_targets: Vec<(WorkerId, HarnessKind)> = Vec::new();
                        let mut matched_any_lease = false;
                        for lease in open_leases_before {
                            let matches_item = lease.claimed_work_ids.contains(&cancelled_wid)
                                || (was_active && lease.claimed_work_ids.is_empty());
                            if matches_item {
                                matched_any_lease = true;
                                let pair = (lease.worker_id.clone(), lease.harness_kind);
                                if !abort_targets.contains(&pair) {
                                    abort_targets.push(pair);
                                }
                            }
                        }
                        if (was_active || !abort_targets.is_empty())
                            && let Ok(Some(proj)) = self.registry().get_project(&pid).await
                        {
                            let fallback_wid = proj
                                .properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.worker_id.clone())
                                .unwrap_or_else(WorkerId::local);
                            let fallback_pair = (fallback_wid, proj.properties.preferred_harness);
                            if abort_targets.is_empty() {
                                abort_targets.push(fallback_pair);
                            }
                            for (worker_id, harness) in abort_targets {
                                let _ = self.workers().abort(&pid, &worker_id, harness).await;
                            }
                        }
                        if matched_any_lease || was_active {
                            let _ = self
                                .release_open_project_leases(
                                    &pid,
                                    None,
                                    Some(&cancelled_wid),
                                    &format!("Cancelled work item `{}`: {reason}", wi.id),
                                )
                                .await;
                        }
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(
                                serde_json::to_value(wi).unwrap_or_else(|_| json!({})),
                            ),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::RerouteWork {
                from_project_id,
                to_project_id,
                work_item_id,
                reason,
            } => {
                let from_pid = ProjectId::new(from_project_id);
                let to_pid = ProjectId::new(to_project_id);
                let wid = work_item_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(WorkItemId::new);
                let target_item = match wid {
                    Some(ref id) => self
                        .registry()
                        .store()
                        .get_work_item(&from_pid, id)
                        .await
                        .ok()
                        .flatten(),
                    None => self
                        .registry()
                        .project_stack(&from_pid)
                        .await
                        .ok()
                        .and_then(|st| st.active.or_else(|| st.queued.into_iter().next())),
                };
                let Some(item) = target_item else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("no open work item found on project '{from_pid}' to reroute"),
                        ),
                    );
                };
                let cancel_reason = reason
                    .unwrap_or_else(|| format!("Rerouted to project '{to_pid}'"));
                match self
                    .registry()
                    .enqueue(
                        &to_pid,
                        NewWorkItem::new(item.title.clone(), item.prompt.clone())
                            .with_priority(item.priority),
                    )
                    .await
                {
                    Ok(new_wi) => {
                        let _ = self
                            .registry()
                            .cancel(&from_pid, Some(&item.id), cancel_reason)
                            .await;
                        let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                            project_id: to_pid,
                            reason: format!("rerouted {}", new_wi.id),
                        });
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(
                                serde_json::to_value(new_wi).unwrap_or_else(|_| json!({})),
                            ),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::DismissGitRepo { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.registry().dismiss_git_repo_property(&pid).await {
                    Ok(saved) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Project(self.project_overview(&saved).await),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetProjectThreads { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.registry().store().list_threads(&pid).await {
                    Ok(threads) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "threads": threads })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetProjectHarnessEvents { project_id, limit } => {
                let pid = ProjectId::new(project_id);
                match self
                    .registry()
                    .store()
                    .list_recent_harness_events(&pid, limit.clamp(1, 2000))
                    .await
                {
                    Ok((events, total)) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "events": events, "total": total })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetProjectEvidence { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.registry().get_project(&pid).await {
                    Ok(Some(proj)) => {
                        let stack = self.registry().project_stack(&pid).await.ok();
                        let threads = self
                            .registry()
                            .store()
                            .list_threads(&pid)
                            .await
                            .unwrap_or_default();
                        let leases = self
                            .registry()
                            .list_leases(&pid, 20)
                            .await
                            .unwrap_or_default();
                        let (harness_events, total_harness_events) = self
                            .registry()
                            .store()
                            .list_recent_harness_events(&pid, 50)
                            .await
                            .unwrap_or_default();
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({
                                "project": proj,
                                "stack": stack,
                                "threads": threads,
                                "leases": leases,
                                "harness_events": harness_events,
                                "total_harness_events": total_harness_events,
                            })),
                        )
                    }
                    Ok(None) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("project '{pid}' not found"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetProjectLeases { project_id, limit } => {
                let pid = ProjectId::new(project_id);
                match self.registry().list_leases(&pid, limit).await {
                    Ok(leases) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "leases": leases })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::WriteKbDoc {
                project_id,
                slug,
                title,
                content,
            } => {
                let pid = ProjectId::new(project_id);
                match self.registry().write_kb(&pid, &slug, &title, &content).await {
                    Ok(doc) => {
                        // `ProjectRegistry::write_kb` broadcasts `ProjectEvent::KbUpdated`, which
                        // emits the single canonical `DaemonEvent::KbDocWritten` on the event log.
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(
                                serde_json::to_value(doc).unwrap_or_else(|_| json!({})),
                            ),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::SetBuilderPaused { project_id, paused } => {
                let pid = ProjectId::new(project_id);
                match self.registry().set_builder_paused(&pid, paused).await {
                    Ok(saved) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Project(self.project_overview(&saved).await),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::SetBuilderHarness {
                project_id,
                harness,
                model,
            } => {
                let pid = ProjectId::new(project_id);
                let Some(kind) = HarnessKind::parse_loose(&harness) else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            format!("unsupported harness '{harness}'"),
                        ),
                    );
                };
                let resolved_model = match model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                    Some(raw) => match kind {
                        HarnessKind::Pi => normalize_pi_model(raw),
                        HarnessKind::Codex => normalize_codex_model(raw),
                        HarnessKind::Claude => normalize_claude_model(raw),
                        HarnessKind::Agy => normalize_agy_model(raw),
                        HarnessKind::OpenCode => raw.to_string(),
                        HarnessKind::Master => match MasterHarnessSpec::parse(raw) {
                            Ok(spec) => spec.canonical_spec(),
                            Err(err) => {
                                return DaemonWireFrame::err(
                                    req_id,
                                    WireError::new(WireErrorCode::InvalidRequest, err),
                                );
                            }
                        },
                    },
                    None => kind.default_model().to_string(),
                };
                match self
                    .registry()
                    .set_preferred_builder(&pid, kind, Some(resolved_model))
                    .await
                {
                    Ok(saved) => {
                        // ANV-11: Shut down incompatible idle workers for this project so the next
                        // dispatch launches cleanly with the newly selected harness & model.
                        self.workers().shutdown_all_for_project(&pid).await;
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Project(self.project_overview(&saved).await),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListHarnesses => {
                let caps = self.workers().list_capabilities(&WorkerId::local()).await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(serde_json::json!({
                        "harnesses": caps,
                        "master_presets": BUILTIN_MASTER_PAIR_PRESETS,
                    })),
                )
            }
            ClientRequest::SetHarnessPersistSessions { harness, persist } => {
                let Some(kind) = HarnessKind::parse_loose(&harness) else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            format!("unsupported harness '{harness}'"),
                        ),
                    );
                };
                match self
                    .workers()
                    .set_persist_external_sessions(&WorkerId::local(), kind, persist)
                    .await
                {
                    Ok(true) => {
                        let key = format!("harness:{}:persist_external_sessions", kind.as_str());
                        let _ = self
                            .store()
                            .set_meta(&key, if persist { "true" } else { "false" });
                        let caps = self.workers().list_capabilities(&WorkerId::local()).await;
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(serde_json::json!({ "harnesses": caps })),
                        )
                    }
                    Ok(false) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            format!(
                                "harness '{}' does not support toggling external session persistence",
                                kind.as_str()
                            ),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetBuildingModels => {
                let models = self.building_models_snapshot();
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(serde_json::json!({
                        "models": models,
                        "default_model": self.llm_status.model,
                    })),
                )
            }
            ClientRequest::SetBuildingModel { slot, model } => {
                match self.set_building_model(&slot, model.as_deref()) {
                    Ok(models) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(serde_json::json!({
                            "models": models,
                            "default_model": self.llm_status.model,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::AbortBuilder { project_id } => {
                let pid = ProjectId::new(project_id);
                let Some(proj) = self.registry().get_project(&pid).await.ok().flatten() else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::NotFound, format!("project '{pid}' not found")),
                    );
                };
                // AA-004: Abort ALL open leases and Busy threads on this project (not just
                // `preferred_harness` on the primary worker), and clear DB Busy -> Idle.
                let mut targets: Vec<(WorkerId, HarnessKind)> = Vec::new();
                let open_leases = self
                    .registry()
                    .store()
                    .list_active_leases(&pid)
                    .await
                    .unwrap_or_default();
                for lease in &open_leases {
                    let pair = (lease.worker_id.clone(), lease.harness_kind);
                    if !targets.contains(&pair) {
                        targets.push(pair);
                    }
                }
                let busy_threads = self
                    .registry()
                    .store()
                    .list_threads(&pid)
                    .await
                    .unwrap_or_default();
                for t in &busy_threads {
                    if t.status.is_active_turn() {
                        let pair = (t.worker_id.clone(), t.harness_kind);
                        if !targets.contains(&pair) {
                            targets.push(pair);
                        }
                    }
                }
                if targets.is_empty() {
                    let wid = proj
                        .properties
                        .git_repo
                        .as_acquired()
                        .map(|b| b.worker_id.clone())
                        .unwrap_or_else(WorkerId::local);
                    targets.push((wid, proj.properties.preferred_harness));
                }

                let mut last_err: Option<String> = None;
                let mut aborted_any = false;
                for (wid, harness) in targets {
                    let host_status = self.leadership.workspace_host_status(Some(&wid));
                    if host_status.is_offline() {
                        last_err = Some(format!(
                            "workspace host '{}' for project '{}' is offline",
                            wid, pid
                        ));
                        continue;
                    }
                    match self.workers().abort(&pid, &wid, harness).await {
                        Ok(()) => aborted_any = true,
                        Err(err) => last_err = Some(err.to_string()),
                    }
                }
                for mut t in busy_threads {
                    if t.status.is_active_turn() {
                        t.status = ThreadStatus::Idle;
                        t.active_tool = None;
                        t.active_turn_id = None;
                        t.provider_backoff = None;
                        t.updated_at = Utc::now();
                        let _ = self.registry().upsert_thread(t).await;
                    }
                }
                for mut lease in open_leases {
                    lease.state = LeaseState::Released;
                    lease.note = Some("aborted by operator".to_string());
                    lease.updated_at = Utc::now();
                    let _ = self.registry().upsert_lease(lease).await;
                }
                if aborted_any || last_err.is_none() {
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("aborted builder for {pid}"),
                        },
                    )
                } else {
                    DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            last_err.unwrap_or_else(|| format!("abort failed for {pid}")),
                        ),
                    )
                }
            }
            ClientRequest::TriggerFeeder { project_id } => {
                let pid = ProjectId::new(project_id);
                let mut promoted_note = String::new();
                if let Ok(Some(proj)) = self.registry().get_project(&pid).await {
                    let wid = proj.properties.git_repo.as_acquired().map(|b| &b.worker_id);
                    if self.leadership.workspace_host_status(wid).is_offline() {
                        // AA-008: Attempt safe execution recovery from an available, verified
                        // replica before blocking dispatch; explain clearly why recovery is
                        // unavailable when safety gates cannot be satisfied.
                        match self.try_auto_promote_safe_replica(&pid).await {
                            Ok(Some(rep)) => {
                                promoted_note = format!(
                                    " (safely recovered from offline primary onto replica '{}' gen #{})",
                                    if rep.worker_label.is_empty() {
                                        rep.worker_id.as_str()
                                    } else {
                                        rep.worker_label.as_str()
                                    },
                                    rep.sync_generation
                                );
                            }
                            Ok(None) => {}
                            Err(reason) => {
                                return DaemonWireFrame::err(
                                    req_id,
                                    WireError::new(
                                        WireErrorCode::HostOffline,
                                        format!(
                                            "project '{pid}' workspace host is offline; builder dispatch paused. {reason}"
                                        ),
                                    ),
                                );
                            }
                        }
                    }
                }
                let _ = self.floor_tx().send(ProjectFloorTrigger::OutsideStackChanged {
                    project_id: pid.clone(),
                    reason: "manual_trigger".to_string(),
                });
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Ack {
                        message: format!("triggered feeder for {pid}{promoted_note}"),
                    },
                )
            }
            ClientRequest::ListAgentProfiles { project_id } => {
                let pid = ProjectId::new(project_id);
                match self.registry().list_agent_profiles(&pid).await {
                    Ok(profiles) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "profiles": profiles })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::UpsertAgentProfile { profile } => {
                let mut parsed: AgentProfile = match serde_json::from_value(profile) {
                    Ok(p) => p,
                    Err(err) => {
                        return DaemonWireFrame::err(
                            req_id,
                            WireError::new(
                                WireErrorCode::InvalidRequest,
                                format!("invalid agent profile JSON: {err}"),
                            ),
                        );
                    }
                };
                parsed.id = sanitize_profile_id(&parsed.id);
                // Shared read-only agents live on the Global Agent Hall (`project_id = "*"`).
                // Project-private agents are intentionally disabled for now so agents stay reusable
                // across projects while each execution stays strictly single-project read-only.
                if parsed.project_id.as_str().trim().is_empty()
                    || parsed.project_id.as_str() != GLOBAL_AGENT_SCOPE
                {
                    let orig = parsed.project_id.as_str().trim().to_string();
                    if !orig.is_empty()
                        && orig != GLOBAL_AGENT_SCOPE
                        && !parsed.bound_projects.iter().any(|p| p == &orig)
                    {
                        parsed.bound_projects.push(orig);
                    }
                    parsed.project_id = ProjectId::new(GLOBAL_AGENT_SCOPE);
                }
                parsed.access = LeaseAccess::ReadOnly;
                parsed.name = parsed.name.trim().to_string();
                parsed.description = parsed.description.trim().to_string();
                parsed.pm_context = parsed
                    .pm_context
                    .take()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                parsed.job_instructions = parsed.job_instructions.trim().to_string();
                if parsed.name.is_empty() || parsed.job_instructions.is_empty() {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            "agent profile requires non-empty `name` and `job_instructions`",
                        ),
                    );
                }
                parsed.updated_at = Utc::now();
                match self.registry().upsert_agent_profile(parsed).await {
                    Ok(saved) => {
                        if saved.backing_project_id.is_some() {
                            let _ = self
                                .registry()
                                .ensure_builtin_backing_steward_contexts()
                                .await;
                        }
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({ "profile": saved })),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::DeleteAgentProfile {
                project_id,
                profile_id,
            } => {
                let mut effective_pid = ProjectId::new(project_id);
                let delete_res = match self
                    .registry()
                    .delete_agent_profile(&effective_pid, &profile_id)
                    .await
                {
                    Ok(false) if effective_pid.as_str() != "*" => {
                        // Custom profiles created via `/api/projects/agents/upsert` are normalized
                        // under canonical `project_id = "*"` with `bound_projects = [pid]`.
                        let global_pid = ProjectId::new("*");
                        let matches_bound = self
                            .registry()
                            .list_agent_profiles(&effective_pid)
                            .await
                            .ok()
                            .is_some_and(|list| {
                                list.iter().any(|p| p.id == profile_id && p.project_id == global_pid)
                            });
                        if matches_bound {
                            effective_pid = global_pid;
                            self.registry()
                                .delete_agent_profile(&effective_pid, &profile_id)
                                .await
                        } else {
                            Ok(false)
                        }
                    }
                    other => other,
                };
                match delete_res {
                    Ok(deleted) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "deleted": deleted,
                            "project_id": effective_pid.as_str(),
                            "profile_id": profile_id,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::InvokeAgentProfile {
                project_id,
                profile_id,
                directive,
                harness_override,
                model_override,
                target_url,
                launch_hint,
                target_node,
            } => {
                let pid = ProjectId::new(project_id.trim());
                let clean_profile_id = profile_id.trim().to_string();
                if pid.as_str().is_empty() || clean_profile_id.is_empty() {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            "project_id and profile_id are required",
                        ),
                    );
                }
                let Some(profile) = self
                    .registry()
                    .get_agent_profile(&pid, &clean_profile_id)
                    .await
                    .ok()
                    .flatten()
                else {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("agent profile `{clean_profile_id}` not found on `{pid}`"),
                        ),
                    );
                };
                if !profile.enabled {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::InvalidRequest,
                            format!("agent profile `{clean_profile_id}` is currently disabled"),
                        ),
                    );
                }

                let effective_directive = directive
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        if profile.is_human_trier() {
                            format!(
                                "Test `{}` end-to-end as a real human user following your persona instructions and surface every visual, functional, data, or UX issue.",
                                pid
                            )
                        } else if profile.is_artifact_producer() {
                            format!(
                                "Produce the best-looking media walkthrough / deliverable artifact for `{}` drawing on your backing capability project and accumulated user feedback.",
                                pid
                            )
                        } else {
                            format!("Run `{}` on `{}`.", profile.name, pid)
                        }
                    });
                let eff_harness = harness_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| profile.harness.map(|h| h.as_str().to_string()));
                let eff_model = model_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| profile.model.clone());

                if profile.is_human_trier() {
                    let Some(trier_agent) = self.resolve_human_trier_agent() else {
                        return DaemonWireFrame::err(
                            req_id,
                            WireError::new(
                                WireErrorCode::Internal,
                                "Human Trier agent is not configured on this daemon",
                            ),
                        );
                    };
                    let run_id = format!(
                        "trier-run-{}",
                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                    );
                    let rt = self.clone();
                    let rid = run_id.clone();
                    let pid_bg = pid.clone();
                    let prof_clone = profile.clone();
                    let eff_url = target_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .or_else(|| profile.target_url.clone());
                    let eff_hint = launch_hint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .or_else(|| profile.launch_hint.clone());
                    let eff_node = target_node
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let eff_h_bg = eff_harness.clone();
                    let eff_m_bg = eff_model.clone();
                    tokio::spawn(async move {
                        let (ev_tx, mut ev_rx) = broadcast::channel::<CategorizerEvent>(128);
                        let rt_fwd = rt.clone();
                        let fwd_task = tokio::spawn(async move {
                            while let Ok(ev) = ev_rx.recv().await {
                                rt_fwd.forward_categorizer_event(ev);
                            }
                        });
                        let mut global_context =
                            rt.registry().global_context().await.unwrap_or_default();
                        global_context.nodes = rt.cluster_node_summaries().await;
                        global_context.quota_summary = rt.cached_quota_summary_line().await;
                        let history_tail = rt.history().recent(6).await.unwrap_or_default();
                        let burst_id = anvil_messages::BurstId::generate();
                        let configured_model = eff_m_bg
                            .clone()
                            .or_else(|| trier_agent.resolved_model_name());
                        let _ = ev_tx.send(CategorizerEvent::ResponderStarted {
                            call_id: rid.clone(),
                            burst_id: burst_id.clone(),
                            lane: "human_trier".to_string(),
                            project_id: Some(pid_bg.to_string()),
                            model: configured_model.clone(),
                            uses_global_context: true,
                            input_preview: format!(
                                "[Agent Hall Trier: {} ({})] {}",
                                prof_clone.name,
                                prof_clone.origin.as_str(),
                                effective_directive
                            ),
                            context_preview: global_context.render_for_prompt(),
                        });
                        let req = anvil_categorizer::HumanTrierRequest {
                            call_id: rid.clone(),
                            burst_id: burst_id.clone(),
                            project_id: Some(pid_bg.to_string()),
                            topic: prof_clone.name.clone(),
                            directive: effective_directive,
                            target_url: eff_url,
                            launch_hint: eff_hint,
                            target_node: eff_node,
                            focus_areas: Vec::new(),
                            question: None,
                            work_ids: Vec::new(),
                            harness_override: eff_h_bg,
                            model_override: eff_m_bg,
                            profile_id: Some(prof_clone.id.clone()),
                            persona_name: Some(prof_clone.name.clone()),
                            persona_instructions: Some(prof_clone.job_instructions.clone()),
                            origin: Some(prof_clone.origin.as_str().to_string()),
                            auto_deploy_feedback_packet: true,
                            history_tail,
                            global_context,
                        };
                        match trier_agent.handle(req, Some(&ev_tx)).await {
                            Ok(out) => {
                                let _ = ev_tx.send(CategorizerEvent::ResponderCompleted {
                                    call_id: rid,
                                    burst_id,
                                    lane: "human_trier".to_string(),
                                    project_id: Some(pid_bg.to_string()),
                                    model: out.model.or(configured_model),
                                    input_tokens: out.input_tokens,
                                    output_tokens: out.output_tokens,
                                    output_preview: out.content,
                                });
                            }
                            Err(err) => {
                                let _ = ev_tx.send(CategorizerEvent::ResponderFailed {
                                    call_id: rid,
                                    burst_id,
                                    lane: "human_trier".to_string(),
                                    project_id: Some(pid_bg.to_string()),
                                    model: configured_model,
                                    error: err.to_string(),
                                    destination: None,
                                    message_ids: Vec::new(),
                                });
                            }
                        }
                        drop(ev_tx);
                        let _ = fwd_task.await;
                    });
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "dispatched": true,
                            "run_id": run_id,
                            "agent_kind": "human_trier",
                            "origin": profile.origin.as_str(),
                            "project_id": pid.as_str(),
                            "profile_id": profile.id,
                            "harness": eff_harness.unwrap_or_else(|| "native".to_string()),
                            "model": eff_model,
                        })),
                    )
                } else if profile.is_artifact_producer() {
                    let run_id = format!(
                        "prod-run-{}",
                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                    );
                    let rt = self.clone();
                    let rid = run_id.clone();
                    let pid_bg = pid.clone();
                    let prof_clone = profile.clone();
                    let bm = self.ai_components.building_models.clone();
                    let eff_url = target_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .or_else(|| profile.target_url.clone());
                    let eff_hint = launch_hint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .or_else(|| profile.launch_hint.clone());
                    let eff_node = target_node
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let eff_h_bg = eff_harness.clone();
                    let eff_m_bg = eff_model.clone();
                    tokio::spawn(async move {
                        let (ev_tx, mut ev_rx) = broadcast::channel::<CategorizerEvent>(128);
                        let rt_fwd = rt.clone();
                        let fwd_task = tokio::spawn(async move {
                            while let Ok(ev) = ev_rx.recv().await {
                                rt_fwd.forward_categorizer_event(ev);
                            }
                        });
                        let req = ProjectArtifactProducerRequest {
                            project_id: pid_bg.clone(),
                            profile_id: prof_clone.id.clone(),
                            directive: effective_directive,
                            target_url: eff_url,
                            launch_hint: eff_hint,
                            target_node: eff_node,
                            work_ids: Vec::new(),
                            requested_by_user: true,
                            harness_override: eff_h_bg,
                            model_override: eff_m_bg,
                            delivery_mode: "async_packet".to_string(),
                        };
                        let _ = crate::artifact_producer::run_artifact_producer_once(
                            rt,
                            bm,
                            prof_clone,
                            req,
                            rid,
                            true,
                            ev_tx.clone(),
                        )
                        .await;
                        drop(ev_tx);
                        let _ = fwd_task.await;
                    });
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "dispatched": true,
                            "run_id": run_id,
                            "agent_kind": "artifact_producer",
                            "origin": profile.origin.as_str(),
                            "backing_project_id": profile.backing_project_id,
                            "project_id": pid.as_str(),
                            "profile_id": profile.id,
                            "harness": eff_harness.unwrap_or_else(|| "native".to_string()),
                            "model": eff_model,
                        })),
                    )
                } else {
                    let wake_id = format!(
                        "wake-ui-{}",
                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                    );
                    let _ = self.agent_wake_tx().send(AgentWakeRequest {
                        wake_id: wake_id.clone(),
                        source_kind: "agent".to_string(),
                        source_id: profile.id.clone(),
                        source_label: format!(
                            "{} [{}]",
                            profile.name,
                            profile.origin.as_str()
                        ),
                        project_id: pid.clone(),
                        profile_id: profile.id.clone(),
                        trigger_reason: "operator_manual_run".to_string(),
                        context_prompt: effective_directive,
                        completed_work_ids: Vec::new(),
                        required_harness: eff_harness.clone(),
                        required_model: eff_model.clone(),
                        skills: profile.skills.clone(),
                        target_url: target_url
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or_else(|| profile.target_url.clone()),
                        launch_hint: launch_hint
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                            .or_else(|| profile.launch_hint.clone()),
                        target_node: target_node
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                    });
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "dispatched": true,
                            "run_id": wake_id,
                            "agent_kind": "specialist",
                            "origin": profile.origin.as_str(),
                            "project_id": pid.as_str(),
                            "profile_id": profile.id,
                            "harness": eff_harness.unwrap_or_else(|| "native".to_string()),
                            "model": eff_model,
                        })),
                    )
                }
            }
            ClientRequest::ListProjectArtifacts {
                project_id,
                include_purged,
                limit,
            } => {
                let lim = limit.unwrap_or(100).clamp(1, 500);
                let pid_filter = project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ProjectId::new);
                match self
                    .registry()
                    .list_artifacts(pid_filter.as_ref(), include_purged, lim)
                    .await
                {
                    Ok(artifacts) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "artifacts": artifacts,
                            "storage_root": self.artifact_store.root_dir().display().to_string(),
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetProjectArtifact {
                project_id,
                artifact_id,
            } => {
                let pid = ProjectId::new(project_id);
                match self.registry().get_artifact(&pid, &artifact_id).await {
                    Ok(Some(artifact)) => {
                        let resolved = self
                            .artifact_store
                            .resolve_artifact_path(&artifact.storage_rel_path)
                            .ok();
                        let exists = artifact.purged_at.is_none()
                            && resolved.as_ref().is_some_and(|p| p.is_file());
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({
                                "artifact": artifact,
                                "file_path": resolved.map(|p| p.display().to_string()),
                                "exists": exists,
                            })),
                        )
                    }
                    Ok(None) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("artifact `{artifact_id}` not found on `{pid}`"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RegisterProjectArtifact {
                project_id,
                source_path,
                title,
                caption,
                source_kind,
                source_id,
                work_item_id,
                requested_by_user,
                retention,
                ttl_secs,
            } => {
                let pid = ProjectId::new(project_id);
                let parsed_source = source_kind
                    .as_deref()
                    .map(ArtifactSourceKind::parse_loose)
                    .unwrap_or(ArtifactSourceKind::Operator);
                let parsed_retention = retention
                    .as_deref()
                    .and_then(|r| ArtifactRetentionPolicy::parse(r, ttl_secs).ok());
                match self
                    .artifact_store
                    .ingest_file(
                        &self.registry(),
                        std::path::Path::new(&source_path),
                        crate::artifacts::NewArtifactInput {
                            project_id: pid,
                            title,
                            caption,
                            source_kind: parsed_source,
                            source_id,
                            backing_project_id: None,
                            work_item_id,
                            requested_by_user,
                            retention_override: parsed_retention,
                            duration_ms: None,
                        },
                    )
                    .await
                {
                    Ok(artifact) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "artifact": artifact })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err),
                    ),
                }
            }
            ClientRequest::SetArtifactRetention {
                project_id,
                artifact_id,
                retention,
                ttl_secs,
            } => {
                let policy = match ArtifactRetentionPolicy::parse(&retention, ttl_secs) {
                    Ok(p) => p,
                    Err(err) => {
                        return DaemonWireFrame::err(
                            req_id,
                            WireError::new(WireErrorCode::InvalidRequest, err),
                        );
                    }
                };
                let pid = ProjectId::new(project_id);
                match self
                    .artifact_store
                    .set_retention(&self.registry(), &pid, &artifact_id, policy)
                    .await
                {
                    Ok(artifact) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "artifact": artifact })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err),
                    ),
                }
            }
            ClientRequest::DeleteProjectArtifact {
                project_id,
                artifact_id,
            } => {
                let pid = ProjectId::new(project_id);
                match self
                    .artifact_store
                    .delete_artifact(&self.registry(), &pid, &artifact_id)
                    .await
                {
                    Ok(deleted) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "deleted": deleted,
                            "project_id": pid.to_string(),
                            "artifact_id": artifact_id,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err),
                    ),
                }
            }
            ClientRequest::PurgeExpiredArtifacts { project_id } => {
                let pid = project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ProjectId::new);
                let summary = self
                    .artifact_store
                    .purge_expired_and_over_quota(&self.registry(), pid.as_ref())
                    .await;
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(json!({ "summary": summary })),
                )
            }
            ClientRequest::SubmitArtifactFeedback {
                project_id,
                artifact_id,
                rating,
                notes,
                backing_project_id,
            } => {
                let pid = ProjectId::new(project_id);
                match crate::artifact_producer::dispatch_artifact_feedback(
                    self,
                    ProjectArtifactFeedbackRequest {
                        project_id: pid,
                        artifact_id,
                        rating,
                        notes,
                        backing_project_id,
                    },
                )
                .await
                {
                    Ok(message) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "ok": true,
                            "message": message,
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err),
                    ),
                }
            }
            ClientRequest::FireProjectSignal {
                project_id,
                source_kind,
                source_id,
                summary,
                profile_id,
            } => {
                let pid = ProjectId::new(project_id);
                let kind = match source_kind.trim().to_ascii_lowercase().as_str() {
                    "timer" => ProjectSignalSourceKind::Timer,
                    "scheduler" => ProjectSignalSourceKind::Scheduler,
                    "agent" => ProjectSignalSourceKind::Agent,
                    "system_ops" => ProjectSignalSourceKind::SystemOps,
                    "goal_director" => ProjectSignalSourceKind::GoalDirector,
                    "human_trier" => ProjectSignalSourceKind::HumanTrier,
                    "artifact_producer" => ProjectSignalSourceKind::ArtifactProducer,
                    _ => ProjectSignalSourceKind::Listener,
                };
                let resolved_profile_id = profile_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| Some(source_id.clone()));
                let profile_label = if let Some(ref prof_id) = resolved_profile_id {
                    self.registry()
                        .get_agent_profile(&pid, prof_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|p| p.name)
                        .unwrap_or_else(|| source_id.clone())
                } else {
                    source_id.clone()
                };
                let completed_ids: Vec<String> = self
                    .registry()
                    .completed_work_history(&pid, 10)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|w| w.id.to_string())
                    .collect();
                let signal_id = format!("sig-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                let packet = ProjectSignalPacket {
                    signal_id: signal_id.clone(),
                    project_id: pid.clone(),
                    source_kind: kind,
                    source_id: source_id.clone(),
                    source_label: profile_label,
                    trigger_reason: if kind == ProjectSignalSourceKind::Timer {
                        "timer_manual_fire".to_string()
                    } else {
                        "manual_signal".to_string()
                    },
                    summary: summary
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("Manual {} trigger for `{source_id}`", kind.as_str())),
                    completed_work_ids: completed_ids,
                    profile_id: resolved_profile_id,
                    required_harness: None,
                    required_model: None,
                    proposed_work_items: Vec::new(),
                    created_at: Utc::now(),
                };
                let _ = self.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                    project_id: pid.clone(),
                    signal: Box::new(packet),
                });
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(json!({
                        "signal_id": signal_id,
                        "project_id": pid.as_str(),
                        "source_kind": kind.as_str(),
                        "source_id": source_id,
                    })),
                )
            }
            ClientRequest::ListScheduledTasks { project_id } => {
                let pid = project_id.map(ProjectId::new);
                match self.registry().list_scheduled_tasks(pid.as_ref()).await {
                    Ok(tasks) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "tasks": tasks })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::UpsertScheduledTask { task } => {
                let parsed: ScheduledTask = match serde_json::from_value(task) {
                    Ok(t) => t,
                    Err(err) => {
                        return DaemonWireFrame::err(
                            req_id,
                            WireError::new(
                                WireErrorCode::InvalidRequest,
                                format!("invalid scheduled task JSON: {err}"),
                            ),
                        );
                    }
                };
                match self.registry().upsert_scheduled_task(parsed).await {
                    Ok(saved) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "task": saved })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::DeleteScheduledTask { task_id } => {
                match self.registry().delete_scheduled_task(&task_id).await {
                    Ok(deleted) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({ "deleted": deleted, "task_id": task_id })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::FireScheduledTask { task_id } => {
                match self.fire_scheduled_task_now(&task_id, "manual_fire").await {
                    Ok((task, dispatched_projects, signal_ids)) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "fired": true,
                            "task_id": task.id,
                            "signal_id": signal_ids.first().cloned().unwrap_or_default(),
                            "signal_ids": signal_ids,
                            "project_id": task.project_id.as_str(),
                            "dispatched_projects": dispatched_projects,
                        })),
                    ),
                    Err(msg) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, msg),
                    ),
                }
            }
            ClientRequest::ListComposableContexts => {
                match self.registry().list_composable_contexts().await {
                    Ok(contexts) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Json(json!({
                            "process_contexts": anvil_tools::builtin_process_contexts(),
                            "contexts": contexts,
                            "templates": anvil_tools::starter_context_templates(),
                            "driving_playbooks": anvil_tools::builtin_model_driving_contexts(),
                        })),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::UpsertComposableContext { context } => {
                let parsed: ComposableContext = match serde_json::from_value(context) {
                    Ok(c) => c,
                    Err(err) => {
                        return DaemonWireFrame::err(
                            req_id,
                            WireError::new(
                                WireErrorCode::InvalidRequest,
                                format!("invalid composable context payload: {err}"),
                            ),
                        );
                    }
                };
                match self.registry().upsert_composable_context(parsed).await {
                    Ok(saved) => {
                        sync_all_projects_stack_contracts(&self.registry(), &self.workers()).await;
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({ "context": saved })),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::DeleteComposableContext { context_id } => {
                match self.registry().delete_composable_context(&context_id).await {
                    Ok(deleted) => {
                        if deleted {
                            sync_all_projects_stack_contracts(&self.registry(), &self.workers())
                                .await;
                        }
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({
                                "deleted": deleted,
                                "context_id": context_id,
                            })),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::PreviewComposedContexts {
                project_id,
                target,
                harness,
                model,
                profile_id,
            } => {
                let role = anvil_tools::CompositionRole::parse_loose(&target)
                    .unwrap_or(anvil_tools::CompositionRole::Builder);
                let pid = project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ProjectId::new);
                let project = match pid.as_ref() {
                    Some(p) => self.registry().get_project(p).await.ok().flatten(),
                    None => None,
                };
                let effective_harness = harness
                    .as_deref()
                    .and_then(HarnessKind::parse_loose)
                    .or_else(|| project.as_ref().map(|p| p.properties.preferred_harness))
                    .unwrap_or(HarnessKind::Codex);
                let (harness_arg, model_arg): (Option<String>, Option<String>) = match role {
                    anvil_tools::CompositionRole::Builder => (
                        Some(effective_harness.as_str().to_string()),
                        model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                    ),
                    anvil_tools::CompositionRole::MasterDriver => {
                        let project_spec = project
                            .as_ref()
                            .filter(|p| p.properties.preferred_harness.is_master())
                            .map(|p| MasterHarnessSpec::parse_or_default(&p.properties.preferred_model))
                            .unwrap_or_default();
                        let sub_h = harness
                            .as_deref()
                            .and_then(HarnessKind::parse_loose)
                            .filter(|h| !h.is_master())
                            .unwrap_or(project_spec.subordinate_harness);
                        let sub_m = model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                if sub_h == project_spec.subordinate_harness {
                                    project_spec.subordinate_model.clone()
                                } else if sub_h == HarnessKind::Codex {
                                    "gpt-6.3-astra".to_string()
                                } else {
                                    sub_h.default_model().to_string()
                                }
                            });
                        (Some(sub_h.as_str().to_string()), Some(sub_m))
                    }
                    _ => (
                        None,
                        model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                    ),
                };
                let profile_arg = profile_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let bundle = compose_project_contexts_for_agent(
                    &self.registry(),
                    pid.as_ref(),
                    &[],
                    &[],
                    role,
                    harness_arg.as_deref(),
                    model_arg.as_deref(),
                    profile_arg,
                )
                .await;
                let effective_policy = project
                    .as_ref()
                    .map(|p| p.properties.default_context_policy)
                    .unwrap_or(ContextPolicy::Strict);
                let isolation_summary = if role == anvil_tools::CompositionRole::Builder {
                    Some(describe_harness_isolation(
                        effective_harness,
                        effective_policy,
                    ))
                } else {
                    None
                };
                let repo_root_instructions = if role == anvil_tools::CompositionRole::Builder
                    && effective_policy == ContextPolicy::ProjectOnly
                {
                    project
                        .as_ref()
                        .and_then(|p| p.local_repo_path())
                        .and_then(|ws| read_project_root_instructions(&ws))
                } else {
                    None
                };
                let agent_tuning = project.as_ref().and_then(|p| {
                    profile_arg.and_then(|prof| p.properties.tuning_for_agent(prof).cloned())
                });
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(json!({
                        "bundle": bundle,
                        "context_policy": effective_policy.as_str(),
                        "isolation_summary": isolation_summary,
                        "repo_root_instructions_present": repo_root_instructions.is_some(),
                        "repo_root_instructions_preview": repo_root_instructions,
                        "project_preview_url": project.as_ref().and_then(|p| p.properties.preview_url.clone()),
                        "project_launch_hint": project.as_ref().and_then(|p| p.properties.launch_hint.clone()),
                        "agent_tuning": agent_tuning,
                    })),
                )
            }
            ClientRequest::UpdateProjectContextConfig {
                project_id,
                default_context_policy,
                attached_contexts,
                disabled_contexts,
                default_skills,
                preview_url,
                launch_hint,
                agent_tunings,
            } => {
                let pid = ProjectId::new(project_id);
                let parsed_policy = match default_context_policy.as_deref() {
                    Some(raw) if !raw.trim().is_empty() => match ContextPolicy::parse_loose(raw) {
                        Some(p) => Some(p),
                        None => {
                            return DaemonWireFrame::err(
                                req_id,
                                WireError::new(
                                    WireErrorCode::InvalidRequest,
                                    format!(
                                        "unsupported default_context_policy '{raw}' (expected strict|project_only|host_default)"
                                    ),
                                ),
                            );
                        }
                    },
                    _ => None,
                };
                let parsed_tunings = match agent_tunings {
                    Some(val) => match serde_json::from_value::<
                        std::collections::BTreeMap<String, anvil_projects::ProjectAgentTuning>,
                    >(val)
                    {
                        Ok(map) => Some(map),
                        Err(e) => {
                            return DaemonWireFrame::err(
                                req_id,
                                WireError::new(
                                    WireErrorCode::InvalidRequest,
                                    format!("invalid agent_tunings payload: {e}"),
                                ),
                            );
                        }
                    },
                    None => None,
                };
                match self
                    .registry()
                    .update_project_context_config(
                        &pid,
                        parsed_policy,
                        attached_contexts,
                        disabled_contexts,
                        default_skills,
                        preview_url,
                        launch_hint,
                        parsed_tunings,
                    )
                    .await
                {
                    Ok(updated) => {
                        sync_all_projects_stack_contracts(&self.registry(), &self.workers()).await;
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Json(json!({ "project": updated })),
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListAvailableSkills { project_id } => {
                let ws_path = if let Some(raw_pid) = project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.registry()
                        .get_project(&ProjectId::new(raw_pid))
                        .await
                        .ok()
                        .flatten()
                        .and_then(|p| p.local_repo_path())
                } else {
                    None
                };
                let skills = discover_available_skills(ws_path.as_deref());
                DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::Json(json!({ "skills": skills })),
                )
            }
            ClientRequest::CreatePairingCode {
                label,
                surface,
                ttl_secs,
                scopes,
            } => {
                if !trusted_local {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::Unauthorized,
                            "creating pairing codes requires admin scope",
                        ),
                    );
                }
                let hint = self.leadership.self_advertise_addr().map(ToString::to_string);
                match self
                    .daemon_store
                    .create_pairing_code_with_scopes(label, surface, ttl_secs, scopes, hint)
                {
                    Ok(code) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::PairingCode(code))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ClaimPairingCode {
                code,
                label,
                surface,
            } => match self.daemon_store.claim_pairing_code(&code, label, surface) {
                Ok(claimed) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::ClaimedDevice(claimed))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Unauthorized, err.to_string()),
                ),
            },
            ClientRequest::ListDevices => match self.daemon_store.list_devices() {
                Ok(devices) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::Devices { devices })
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::UpdateDeviceScopes { device_id, scopes } => {
                match self.daemon_store.update_device_scopes(&device_id, scopes) {
                    Ok(Some(updated)) => {
                        self.update_active_session_scopes(&device_id, &updated.scopes);
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Device(updated))
                    }
                    Ok(None) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("active device '{device_id}' not found"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RevokeDevice { device_id } => {
                if !trusted_local {
                    return DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::Unauthorized,
                            "revoking devices requires admin scope",
                        ),
                    );
                }
                match self.daemon_store.revoke_device(&device_id) {
                    Ok(true) => {
                        let dropped = self.disconnect_device_sessions(&device_id);
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Ack {
                                message: format!(
                                    "revoked device {device_id} (disconnected {dropped} active session(s))"
                                ),
                            },
                        )
                    }
                    Ok(false) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("device '{device_id}' not found or already revoked"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListActiveSessions => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::ActiveSessions {
                    sessions: self.list_active_sessions(),
                },
            ),
            ClientRequest::DisconnectSession { session_id } => {
                if self.disconnect_active_session(&session_id) {
                    DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("disconnected remote session {session_id}"),
                        },
                    )
                } else {
                    DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("active session '{session_id}' not found"),
                        ),
                    )
                }
            }
            ClientRequest::RegisterNotificationHook {
                label,
                target,
                kinds,
                requires_reply_only,
            } => match self.daemon_store.register_notification_hook(
                label,
                target,
                kinds,
                requires_reply_only,
            ) {
                Ok(hook) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::NotificationHook(hook))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::ListNotificationHooks => {
                match self.daemon_store.list_notification_hooks() {
                    Ok(hooks) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::NotificationHooks { hooks },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RemoveNotificationHook { hook_id } => {
                match self.daemon_store.remove_notification_hook(&hook_id) {
                    Ok(true) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Ack {
                            message: format!("removed notification hook {hook_id}"),
                        },
                    ),
                    Ok(false) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::NotFound,
                            format!("notification hook '{hook_id}' not found"),
                        ),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            req @ (ClientRequest::InspectBuildingExecution { .. }
            | ClientRequest::InspectContextComposition { .. }
            | ClientRequest::GetMessageTrace { .. }
            | ClientRequest::ListRecentMessageTraces { .. }
            | ClientRequest::GetExecutionInbox
            | ClientRequest::DismissInboxEntry { .. }
            | ClientRequest::TriggerInboxCuration { .. }
            | ClientRequest::RestoreInboxCuration { .. }
            | ClientRequest::GetInboxStewardConfig
            | ClientRequest::UpdateInboxStewardConfig { .. }
            | ClientRequest::GetWorkItemDetail { .. }
            | ClientRequest::ListAllWorkItems { .. }
            | ClientRequest::RecordWorkEvidence { .. }
            | ClientRequest::ReopenWork { .. }
            | ClientRequest::AcknowledgeWorkReview { .. }
            | ClientRequest::UpdateWorkScope { .. }
            | ClientRequest::ListExecutionCheckpoints { .. }
            | ClientRequest::CaptureExecutionCheckpoint { .. }
            | ClientRequest::AssessCheckpointRecovery { .. }
            | ClientRequest::ResumeFromCheckpoint { .. }
            | ClientRequest::ExecuteIntervention { .. }
            | ClientRequest::ListInterventions { .. }
            | ClientRequest::GetClusterCapacityReport { .. }
            | ClientRequest::BranchFromHistory { .. }) => {
                Box::pin(self.execute_workbench_request(req_id.to_string(), req)).await
            }
        }
    }

    async fn execute_workbench_request(
        &self,
        req_id: String,
        request: ClientRequest,
    ) -> DaemonWireFrame {
        match request {
            ClientRequest::InspectBuildingExecution { building_id, limit } => {
                match Box::pin(self.inspect_building_execution(&building_id, limit)).await {
                    Ok(snap) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::BuildingDebugSnapshot(snap),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::InspectContextComposition {
                project_id,
                target_role,
                harness,
            } => {
                match Box::pin(self.inspect_context_composition(
                    project_id.as_deref(),
                    &target_role,
                    harness.as_deref(),
                ))
                .await
                {
                    Ok(report) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ContextComposition(report),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetMessageTrace { message_id } => {
                match Box::pin(self.get_message_trace(&message_id)).await {
                    Ok(trace) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::MessageTrace(trace))
                    }
                    Err(RuntimeError::NotFound(msg)) => {
                        DaemonWireFrame::err(req_id, WireError::new(WireErrorCode::NotFound, msg))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListRecentMessageTraces { limit } => {
                match Box::pin(self.list_recent_message_traces(limit)).await {
                    Ok(traces) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::MessageTraces { traces },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetExecutionInbox => match Box::pin(self.get_execution_inbox()).await {
                Ok(inbox) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::ExecutionInbox(inbox))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::DismissInboxEntry {
                entry_id,
                fingerprint,
                snooze_secs,
            } => {
                let eid = entry_id.trim().to_string();
                match self.daemon_store.dismiss_inbox_entry(
                    &eid,
                    fingerprint.as_deref(),
                    snooze_secs,
                    Utc::now(),
                ) {
                    Ok(()) => {
                        let _ = self.emit_event(DaemonEvent::InboxEntryDismissed {
                            entry_id: eid.clone(),
                        });
                        DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::Ack {
                                message: format!("Dismissed inbox entry '{eid}'"),
                            },
                        )
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::TriggerInboxCuration { force } => {
                match self
                    .inbox_steward
                    .request_manual_curation(self, force)
                    .await
                {
                    Ok(_) => match Box::pin(self.get_execution_inbox()).await {
                        Ok(inbox) => DaemonWireFrame::ok(
                            req_id,
                            ClientResponsePayload::ExecutionInbox(inbox),
                        ),
                        Err(err) => DaemonWireFrame::err(
                            req_id,
                            WireError::new(WireErrorCode::Internal, err.to_string()),
                        ),
                    },
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RestoreInboxCuration { entry_id } => {
                let eid = entry_id.trim().to_string();
                match self.daemon_store.restore_inbox_curation(&eid, Utc::now()) {
                    Ok(_) => {
                        self.inbox_steward.invalidate_fingerprint();
                        let active_count = self
                            .daemon_store
                            .list_active_inbox_curations(Utc::now())
                            .map(|v| v.len())
                            .unwrap_or(0);
                        let _ = self.emit_event(DaemonEvent::InboxCurationUpdated {
                            active_curations: active_count,
                            last_run_at: Utc::now(),
                            summary: Some(format!("Restored '{eid}' by operator")),
                        });
                        match Box::pin(self.get_execution_inbox()).await {
                            Ok(inbox) => DaemonWireFrame::ok(
                                req_id,
                                ClientResponsePayload::ExecutionInbox(inbox),
                            ),
                            Err(err) => DaemonWireFrame::err(
                                req_id,
                                WireError::new(WireErrorCode::Internal, err.to_string()),
                            ),
                        }
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetInboxStewardConfig => DaemonWireFrame::ok(
                req_id,
                ClientResponsePayload::InboxStewardConfig(self.inbox_steward_config()),
            ),
            ClientRequest::UpdateInboxStewardConfig { config } => {
                let saved = self.update_inbox_steward_config(config);
                DaemonWireFrame::ok(req_id, ClientResponsePayload::InboxStewardConfig(saved))
            }
            ClientRequest::GetWorkItemDetail {
                project_id,
                work_item_id,
            } => match Box::pin(self.get_work_item_detail(&project_id, &work_item_id)).await {
                Ok(detail) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkItemDetail(detail))
                }
                Err(RuntimeError::NotFound(msg)) => {
                    DaemonWireFrame::err(req_id, WireError::new(WireErrorCode::NotFound, msg))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::Internal, err.to_string()),
                ),
            },
            ClientRequest::ListAllWorkItems { project_id } => {
                match Box::pin(self.list_all_work_items_json(project_id.as_deref())).await {
                    Ok(val) => DaemonWireFrame::ok(req_id, ClientResponsePayload::Json(val)),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::RecordWorkEvidence {
                project_id,
                work_item_id,
                evidence,
            } => match Box::pin(self.record_work_evidence(&project_id, &work_item_id, evidence))
                .await
            {
                Ok(detail) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkItemDetail(detail))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::ReopenWork {
                project_id,
                work_item_id,
                reason,
            } => match Box::pin(self.reopen_work_item(&project_id, &work_item_id, reason)).await {
                Ok(detail) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkItemDetail(detail))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::AcknowledgeWorkReview {
                project_id,
                work_item_id,
                accepted,
                note,
            } => match Box::pin(self.acknowledge_work_review(
                &project_id,
                &work_item_id,
                accepted,
                note,
            ))
            .await
            {
                Ok(detail) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkItemDetail(detail))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::UpdateWorkScope {
                project_id,
                work_item_id,
                title,
                prompt,
                priority,
                depends_on,
            } => match Box::pin(self.update_work_item_scope(
                &project_id,
                &work_item_id,
                title,
                prompt,
                priority,
                depends_on,
            ))
            .await
            {
                Ok(detail) => {
                    DaemonWireFrame::ok(req_id, ClientResponsePayload::WorkItemDetail(detail))
                }
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::ListExecutionCheckpoints { project_id } => {
                match self
                    .daemon_store
                    .list_execution_checkpoints(project_id.as_deref())
                {
                    Ok(checkpoints) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ExecutionCheckpoints { checkpoints },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::CaptureExecutionCheckpoint {
                project_id,
                thread_id,
                reason,
            } => match Box::pin(self.capture_execution_checkpoint(
                &project_id,
                thread_id.as_deref(),
                reason.as_deref().unwrap_or("manual"),
            ))
            .await
            {
                Ok(cp) => DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::ExecutionCheckpoint(cp),
                ),
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::AssessCheckpointRecovery { checkpoint_id } => {
                match Box::pin(self.assess_checkpoint_recovery(&checkpoint_id)).await {
                    Ok(assessment) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::CheckpointRecoveryAssessment(assessment),
                    ),
                    Err(RuntimeError::NotFound(msg)) => {
                        DaemonWireFrame::err(req_id, WireError::new(WireErrorCode::NotFound, msg))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::ResumeFromCheckpoint {
                checkpoint_id,
                target_worker_id,
                target_harness,
                target_model,
                extra_instructions,
            } => match Box::pin(self.resume_from_checkpoint(
                &checkpoint_id,
                target_worker_id.as_deref(),
                target_harness.as_deref(),
                target_model.as_deref(),
                extra_instructions.as_deref(),
            ))
            .await
            {
                Ok(res) => DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::CheckpointResumeResult(res),
                ),
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            ClientRequest::ExecuteIntervention { action } => {
                match Box::pin(self.execute_intervention(action)).await {
                    Ok(rec) => {
                        DaemonWireFrame::ok(req_id, ClientResponsePayload::Intervention(rec))
                    }
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                    ),
                }
            }
            ClientRequest::ListInterventions { project_id, limit } => {
                match self
                    .daemon_store
                    .list_interventions(project_id.as_deref(), limit)
                {
                    Ok(interventions) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::Interventions { interventions },
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::GetClusterCapacityReport { refresh_quotas } => {
                match Box::pin(self.get_cluster_capacity_report(refresh_quotas)).await {
                    Ok(report) => DaemonWireFrame::ok(
                        req_id,
                        ClientResponsePayload::ClusterCapacityReport(report),
                    ),
                    Err(err) => DaemonWireFrame::err(
                        req_id,
                        WireError::new(WireErrorCode::Internal, err.to_string()),
                    ),
                }
            }
            ClientRequest::BranchFromHistory {
                name,
                source_snapshot_id,
                up_to_seq,
                description,
                switch_immediately,
            } => match Box::pin(self.branch_from_history(
                name,
                source_snapshot_id,
                up_to_seq,
                description,
                switch_immediately,
            ))
            .await
            {
                Ok(branch) => DaemonWireFrame::ok(
                    req_id,
                    ClientResponsePayload::HistoricalBranch(branch),
                ),
                Err(err) => DaemonWireFrame::err(
                    req_id,
                    WireError::new(WireErrorCode::InvalidRequest, err.to_string()),
                ),
            },
            _ => unreachable!("non-workbench request routed to execute_workbench_request"),
        }
    }

    pub async fn list_project_overviews(&self) -> Result<Vec<ProjectOverviewDto>> {
        let projects = self
            .registry()
            .list_projects()
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let mut out = Vec::with_capacity(projects.len());
        for p in &projects {
            out.push(self.project_overview(p).await);
        }
        Ok(out)
    }

    async fn project_overview(&self, p: &Project) -> ProjectOverviewDto {
        let binding = p.properties.git_repo.as_acquired();
        let host_status = self
            .leadership
            .workspace_host_status(binding.map(|b| &b.worker_id));
        let workspace_host = binding.map(|b| {
            if b.worker_id.is_local() {
                self.identity.node_id.clone()
            } else {
                NodeId::new(b.worker_id.as_str())
            }
        });
        let stack = self.registry().project_stack(&p.id).await.ok();
        let active_work_title = stack
            .as_ref()
            .and_then(|s| s.active.as_ref().map(|w| w.title.clone()));
        let queued_count = stack.as_ref().map(|s| s.queued.len()).unwrap_or(0);
        let mut replicas = Vec::with_capacity(p.properties.workspace_replicas.len());
        for rep in &p.properties.workspace_replicas {
            let wid = if rep.worker_id.is_local() {
                self.identity.node_id.to_string()
            } else {
                rep.worker_id.to_string()
            };
            let label = if !rep.worker_label.is_empty() {
                rep.worker_label.clone()
            } else {
                self.workers().worker_label_for(&rep.worker_id).await
            };
            replicas.push(WorkspaceReplicaDto {
                worker_id: wid,
                label,
                path: rep.path.clone(),
                branch: rep.branch.clone(),
                head_commit: rep.head_commit.clone(),
                sync_commit: rep.sync_commit.clone(),
                working_tree_oid: rep.working_tree_oid.clone(),
                has_dirty_snapshot: rep.has_dirty_snapshot,
                sync_generation: rep.sync_generation,
                last_synced_at: rep.last_synced_at,
            });
        }

        let recovery_assessment = if host_status.is_offline() {
            self.assess_replica_recovery_for_project(p).await.ok()
        } else {
            None
        };

        ProjectOverviewDto {
            project_id: p.id.to_string(),
            name: p.name.clone(),
            summary: p.summary.clone(),
            aliases: p.aliases.clone(),
            workspace_host,
            workspace_path: binding.map(|b| b.path.clone()),
            host_status,
            preferred_harness: p.properties.preferred_harness.to_string(),
            preferred_model: p.properties.preferred_model.clone(),
            builder_paused: p.properties.builder_paused,
            stack_revision: p.stack_revision,
            active_work_title,
            queued_count,
            replicas,
            recovery_assessment,
        }
    }

    // --- Peer State Snapshot & Incremental Event Replication ---

    /// Export full portable state snapshot from this peer (typically the Leader) so a newly joined
    /// or lagging peer (or a saved Profile / Snapshot) captures 100% of Anvil's runtime state.
    pub async fn export_snapshot(&self) -> Result<PeerRuntimeSnapshot> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.export_snapshot_inner().await
    }

    async fn export_snapshot_inner(&self) -> Result<PeerRuntimeSnapshot> {
        // ANV-27 / Cross-Node #2: Capture the durable event log boundary (`<= head.seq`) FIRST,
        // BEFORE reading any materialized store (`projects.db`, `history.db`, `daemon.db` projections).
        // Because every state mutation commits its materialized store row BEFORE emitting its durable
        // event, capturing `events` first and capping strictly at `head.seq` guarantees that EVERY
        // event in `snapshot.events` is already reflected in the exported tables — eliminating the
        // race where a concurrent lease/work write lands in `events` after `leases_json` was read,
        // causing followers to advance `head_cursor` past an unmaterialized lease or work item!
        let head = self.head_cursor();
        let mut events = Vec::new();
        if head.seq > 0 {
            let mut ev_after = 0u64;
            loop {
                let batch = self.daemon_store.all_events_after(ev_after, 10_000)?;
                if batch.is_empty() {
                    break;
                }
                let mut hit_cap = false;
                let mut next_ev = ev_after;
                for env in batch {
                    if env.cursor.seq > head.seq {
                        hit_cap = true;
                        break;
                    }
                    next_ev = env.cursor.seq;
                    events.push(env);
                }
                if hit_cap || next_ev <= ev_after || next_ev >= head.seq {
                    break;
                }
                ev_after = next_ev;
            }
        }
        let expected_event_count = events.len() as u64;

        let initial_msg_count = self
            .history()
            .count()
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;

        // ANV-03: Unbounded paginated read of ALL messages (no arbitrary 50*2000 limit).
        let mut messages = Vec::with_capacity(initial_msg_count as usize);
        let mut msg_after = 0u64;
        loop {
            let batch = self
                .history()
                .range_after(msg_after, 5000)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?;
            if batch.is_empty() {
                break;
            }
            let next_after = batch.last().map(|m| m.seq).unwrap_or(msg_after);
            if next_after <= msg_after {
                break;
            }
            msg_after = next_after;
            let done = batch.len() < 5000;
            messages.extend(batch);
            if done {
                break;
            }
        }
        if (messages.len() as u64) < initial_msg_count {
            return Err(RuntimeError::Storage(format!(
                "snapshot export verification failed: expected at least {initial_msg_count} messages, exported {}",
                messages.len()
            )));
        }
        let expected_msg_count = messages.len() as u64;

        let chat_stacks = self
            .history()
            .list_chat_stacks(0)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;
        let mut chat_stacks_json = Vec::with_capacity(chat_stacks.len());
        for c in chat_stacks {
            chat_stacks_json.push(
                serde_json::to_value(c)
                    .map_err(|e| RuntimeError::Storage(format!("serialize chat_stack: {e}")))?,
            );
        }

        let projects = self
            .registry()
            .list_projects()
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?;

        let mut work_items_json = Vec::new();
        let mut leases_json = Vec::new();
        let mut threads_json = Vec::new();
        let mut harness_events_json = Vec::new();
        let mut watermarks: BTreeMap<String, String> = BTreeMap::new();
        let mut kb_docs = Vec::new();
        let mut projects_json = Vec::with_capacity(projects.len());
        let mut agent_profiles_json = Vec::new();
        let mut seen_profiles: HashSet<(String, String)> = HashSet::new();

        // Export reusable global specialist agent profiles (`*`).
        for prof in self
            .registry()
            .store()
            .list_agent_profiles(&ProjectId::new(GLOBAL_AGENT_SCOPE))
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
        {
            let key = (prof.project_id.to_string(), prof.id.clone());
            if seen_profiles.insert(key) {
                agent_profiles_json.push(serde_json::to_value(prof).map_err(|e| {
                    RuntimeError::Storage(format!("serialize global agent_profile: {e}"))
                })?);
            }
        }

        for p in &projects {
            let mut portable = p.clone();
            if let anvil_projects::PropertyState::Acquired(ref mut b) = portable.properties.git_repo
                && b.worker_id.is_local()
            {
                b.worker_id = WorkerId::new(self.identity.node_id.as_str());
            }
            for rep in &mut portable.properties.workspace_replicas {
                if rep.worker_id.is_local() {
                    rep.worker_id = WorkerId::new(self.identity.node_id.as_str());
                }
                if rep.worker_label.is_empty()
                    && rep.worker_id.as_str() == self.identity.node_id.as_str()
                {
                    rep.worker_label = self.identity.label.clone();
                }
            }
            projects_json.push(serde_json::to_value(&portable).map_err(|e| {
                RuntimeError::Storage(format!("serialize project '{}': {e}", p.id))
            })?);

            for wi in self
                .registry()
                .store()
                .list_work_items(&p.id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                work_items_json.push(
                    serde_json::to_value(wi)
                        .map_err(|e| RuntimeError::Storage(format!("serialize work_item: {e}")))?,
                );
            }
            // ANV-03: Unbounded lease export (`limit = 0`), canonicalizing `"local"` worker IDs (AA-002).
            for mut l in self
                .registry()
                .list_leases(&p.id, 0)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                if l.worker_id.is_local() {
                    l.worker_id = WorkerId::new(self.identity.node_id.as_str());
                }
                leases_json.push(
                    serde_json::to_value(l)
                        .map_err(|e| RuntimeError::Storage(format!("serialize lease: {e}")))?,
                );
            }
            for mut t in self
                .registry()
                .store()
                .list_threads(&p.id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                if t.worker_id.is_local() {
                    t.worker_id = WorkerId::new(self.identity.node_id.as_str());
                }
                threads_json.push(
                    serde_json::to_value(t)
                        .map_err(|e| RuntimeError::Storage(format!("serialize thread: {e}")))?,
                );
            }
            // ANV-03: Unbounded paginated harness event export (no 1,000 cap).
            let mut he_after = 0u64;
            loop {
                let batch = self
                    .registry()
                    .store()
                    .list_harness_events(&p.id, he_after, 5000)
                    .await
                    .map_err(|e| RuntimeError::Storage(e.to_string()))?;
                if batch.is_empty() {
                    break;
                }
                let next_he = batch.last().map(|h| h.seq).unwrap_or(he_after);
                if next_he <= he_after {
                    break;
                }
                he_after = next_he;
                let done = batch.len() < 5000;
                for he in batch {
                    harness_events_json.push(serde_json::to_value(he).map_err(|e| {
                        RuntimeError::Storage(format!("serialize harness_event: {e}"))
                    })?);
                }
                if done {
                    break;
                }
            }
            if let Some(wm) = self
                .registry()
                .store()
                .get_stack_drain_watermark(&p.id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                watermarks.insert(p.id.to_string(), wm);
            }
            for doc in self
                .registry()
                .kb()
                .list_docs(&p.id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                kb_docs.push(ReplicatedKbDoc {
                    project_id: p.id.to_string(),
                    slug: doc.slug,
                    title: doc.title,
                    content: doc.content,
                });
            }
            for prof in self
                .registry()
                .store()
                .list_agent_profiles(&p.id)
                .await
                .map_err(|e| RuntimeError::Storage(e.to_string()))?
            {
                let key = (prof.project_id.to_string(), prof.id.clone());
                if seen_profiles.insert(key) {
                    agent_profiles_json.push(serde_json::to_value(prof).map_err(|e| {
                        RuntimeError::Storage(format!("serialize agent_profile: {e}"))
                    })?);
                }
            }
        }

        let mut schedules_json = Vec::new();
        for t in self
            .registry()
            .list_scheduled_tasks(None)
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
        {
            schedules_json.push(
                serde_json::to_value(t)
                    .map_err(|e| RuntimeError::Storage(format!("serialize schedule: {e}")))?,
            );
        }

        let mut composable_contexts_json = Vec::new();
        for c in self
            .registry()
            .list_composable_contexts()
            .await
            .map_err(|e| RuntimeError::Storage(e.to_string()))?
        {
            composable_contexts_json.push(
                serde_json::to_value(c)
                    .map_err(|e| RuntimeError::Storage(format!("serialize context: {e}")))?,
            );
        }

        // Durable events were already exported above at the start of `export_snapshot_inner`
        // (capped at `<= head.seq`) before reading materialized stores so every exported event
        // is guaranteed to be reflected in the exported tables.

        let pending_replies = self.daemon_store.list_all_pending_replies()?;
        let mut question_prompts_json = Vec::new();
        for qp in self.daemon_store.list_all_question_prompts()? {
            question_prompts_json.push(
                serde_json::to_value(qp)
                    .map_err(|e| RuntimeError::Storage(format!("serialize question_prompt: {e}")))?,
            );
        }
        let mut idempotency_keys_json = Vec::new();
        for ik in self.daemon_store.list_all_idempotency_keys()? {
            idempotency_keys_json.push(
                serde_json::to_value(ik)
                    .map_err(|e| RuntimeError::Storage(format!("serialize idempotency_key: {e}")))?,
            );
        }
        let mut global_goals_json = Vec::new();
        for g in self.daemon_store.list_global_goals()? {
            global_goals_json.push(
                serde_json::to_value(g)
                    .map_err(|e| RuntimeError::Storage(format!("serialize global_goal: {e}")))?,
            );
        }
        let mut goal_dispatches_json = Vec::new();
        for d in self.daemon_store.list_all_goal_dispatches()? {
            goal_dispatches_json.push(
                serde_json::to_value(d)
                    .map_err(|e| RuntimeError::Storage(format!("serialize goal_dispatch: {e}")))?,
            );
        }
        let mut execution_checkpoints_json = Vec::new();
        for cp in self.daemon_store.list_all_execution_checkpoints()? {
            execution_checkpoints_json.push(serde_json::to_value(cp).map_err(|e| {
                RuntimeError::Storage(format!("serialize execution_checkpoint: {e}"))
            })?);
        }
        let mut execution_spans_json = Vec::new();
        for sp in self.daemon_store.list_all_execution_spans()? {
            execution_spans_json.push(serde_json::to_value(sp).map_err(|e| {
                RuntimeError::Storage(format!("serialize execution_span: {e}"))
            })?);
        }
        let mut interventions_json = Vec::new();
        for iv in self.daemon_store.list_all_interventions()? {
            interventions_json.push(serde_json::to_value(iv).map_err(|e| {
                RuntimeError::Storage(format!("serialize intervention: {e}"))
            })?);
        }
        let mut placement_decisions_json = Vec::new();
        for pd in self.daemon_store.list_all_placement_decisions()? {
            placement_decisions_json.push(serde_json::to_value(pd).map_err(|e| {
                RuntimeError::Storage(format!("serialize placement_decision: {e}"))
            })?);
        }
        let mut completion_notifications_json = Vec::new();
        for (pid, wid, mid, ts) in self.daemon_store.list_all_completion_notifications()? {
            completion_notifications_json.push(json!({
                "project_id": pid,
                "work_item_id": wid,
                "message_id": mid,
                "delivered_at": ts.to_rfc3339(),
            }));
        }
        let workspace_sync_conflicts = self.list_workspace_sync_conflicts(None);

        let mut messages_json = Vec::with_capacity(messages.len());
        for m in messages {
            messages_json.push(
                serde_json::to_value(m)
                    .map_err(|e| RuntimeError::Storage(format!("serialize message: {e}")))?,
            );
        }
        let (active_profile_id, active_profile_name) = self.profiles.active_profile_info();

        Ok(PeerRuntimeSnapshot {
            term: self.leadership.current_term().max(head.term),
            seq: head.seq,
            state_epoch: self.state_epoch(),
            active_profile_id: Some(active_profile_id),
            active_profile_name: Some(active_profile_name),
            origin_node: self.identity.node_id.clone(),
            captured_at: Utc::now(),
            messages_json,
            chat_stacks_json,
            projects_json,
            work_items_json,
            leases_json,
            threads_json,
            harness_events_json,
            watermarks,
            kb_docs,
            events,
            pending_replies,
            schedules_json,
            agent_profiles_json,
            composable_contexts_json,
            building_models: self.building_models_snapshot(),
            burst_config: Some(self.current_burst_snapshot()),
            global_goals_json,
            goal_dispatches_json,
            goal_director_config: Some(self.goal_director_config()),
            question_prompts_json,
            idempotency_keys_json,
            expected_message_count: Some(expected_msg_count),
            expected_event_count: Some(expected_event_count),
            workspace_sync_conflicts,
            execution_checkpoints_json,
            execution_spans_json,
            interventions_json,
            placement_decisions_json,
            completion_notifications_json,
        })
    }

    /// Hydrate this Follower's local SQLite stores + Markdown KB + schedules + specialists + durable event log from a Leader snapshot.
    pub async fn apply_snapshot(&self, snapshot: PeerRuntimeSnapshot) -> Result<()> {
        self.apply_snapshot_with_options(snapshot, false).await
    }

    /// Hydrate from a Leader snapshot, optionally forcing full transactional state replacement even
    /// when `state_epoch`, `profile_id`, and `seq` match (required for AA-006/AA-007 zero-lag divergence reconciliation).
    pub async fn apply_snapshot_with_options(
        &self,
        snapshot: PeerRuntimeSnapshot,
        force_full_replace: bool,
    ) -> Result<()> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let local_head = self.head_cursor();
        let local_epoch = self.state_epoch();
        let (local_profile_id, _) = self.profiles.active_profile_info();
        let snap_epoch = snapshot.state_epoch;
        let profile_id = snapshot
            .active_profile_id
            .clone()
            .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
        let profile_name = snapshot.active_profile_name.clone();

        self.profiles
            .sync_active_profile_hint(&profile_id, profile_name.as_deref());
        let (_, resolved_name) = self.profiles.active_profile_info();

        let needs_full_replace = force_full_replace
            || snap_epoch != local_epoch
            || snapshot.seq < local_head.seq
            || profile_id != local_profile_id;
        if needs_full_replace {
            self.replace_runtime_state_locked(
                snapshot,
                snap_epoch,
                Some((
                    profile_id,
                    resolved_name,
                    None,
                    "peer_snapshot_replicated".to_string(),
                )),
            )
            .await?;
            return Ok(());
        }

        // Incremental additive hydration when joining fresh at the same state_epoch.
        let mut parsed_msgs: Vec<StoredMessage> = snapshot
            .messages_json
            .into_iter()
            .filter_map(|v| serde_json::from_value::<StoredMessage>(v).ok())
            .collect();
        parsed_msgs.sort_by_key(|m| m.seq);
        let _ = self.history().bulk_restore(parsed_msgs).await;
        for raw_chat in snapshot.chat_stacks_json {
            if let Ok(chat) = serde_json::from_value::<ChatStackSummary>(raw_chat) {
                let title = if chat.title.trim().is_empty() {
                    None
                } else {
                    Some(chat.title.as_str())
                };
                let _ = self
                    .history()
                    .register_chat_stack(&chat.destination, title)
                    .await;
            }
        }

        for raw_proj in snapshot.projects_json {
            if let Ok(proj) = serde_json::from_value::<Project>(raw_proj) {
                let _ = self.registry().store().upsert_project(&proj).await;
                let _ = self.registry().kb().ensure_project_kb(&proj).await;
            }
        }
        for raw_wi in snapshot.work_items_json {
            if let Ok(wi) = serde_json::from_value::<WorkItem>(raw_wi) {
                let _ = self.registry().store().upsert_work_item(&wi).await;
            }
        }
        for raw_lease in snapshot.leases_json {
            if let Ok(lease) = serde_json::from_value::<StackLease>(raw_lease) {
                let _ = self.registry().store().upsert_lease_replicated(&lease).await;
            }
        }
        for raw_thread in snapshot.threads_json {
            if let Ok(thread) = serde_json::from_value::<TrackedThread>(raw_thread) {
                let _ = self.registry().store().upsert_thread(&thread).await;
            }
        }
        let harness_events: Vec<HarnessEventRecord> = snapshot
            .harness_events_json
            .into_iter()
            .filter_map(|v| serde_json::from_value::<HarnessEventRecord>(v).ok())
            .collect();
        let _ = self
            .registry()
            .store()
            .upsert_harness_events_batch(&harness_events)
            .await;
        for raw_profile in snapshot.agent_profiles_json {
            if let Ok(profile) = serde_json::from_value::<AgentProfile>(raw_profile) {
                let _ = self.registry().store().upsert_agent_profile(&profile).await;
            }
        }
        for raw_task in snapshot.schedules_json {
            if let Ok(task) = serde_json::from_value::<ScheduledTask>(raw_task) {
                let _ = self.registry().store().upsert_scheduled_task(&task).await;
            }
        }
        for raw_ctx in snapshot.composable_contexts_json {
            if let Ok(ctx) = serde_json::from_value::<ComposableContext>(raw_ctx) {
                let _ = self.registry().store().upsert_composable_context(&ctx).await;
            }
        }
        for (pid, wid) in snapshot.watermarks {
            let _ = self
                .registry()
                .store()
                .set_stack_drain_watermark(&ProjectId::new(pid), &wid)
                .await;
        }
        for doc in snapshot.kb_docs {
            let pid = ProjectId::new(doc.project_id);
            let _ = self
                .registry()
                .kb()
                .write_doc(&pid, &doc.slug, &doc.title, &doc.content)
                .await;
        }
        for env in self.daemon_store.insert_replicated_events_batch(&snapshot.events)? {
            let _ = self.events_tx.send(env);
        }
        for pending in snapshot.pending_replies {
            let _ = self.daemon_store.upsert_pending_reply(&pending);
        }
        for raw_qp in snapshot.question_prompts_json {
            if let Ok(row) = serde_json::from_value::<StoredQuestionPromptRow>(raw_qp) {
                let _ = self
                    .daemon_store
                    .upsert_question_prompt(&row.prompt, row.message_id.as_deref());
            }
        }
        let idem_rows: Vec<StoredIdempotencyRow> = snapshot
            .idempotency_keys_json
            .into_iter()
            .filter_map(|v| serde_json::from_value::<StoredIdempotencyRow>(v).ok())
            .collect();
        let _ = self.daemon_store.restore_idempotency_keys(&idem_rows);
        for raw_goal in snapshot.global_goals_json {
            if let Ok(goal) = serde_json::from_value::<GlobalGoalDto>(raw_goal) {
                let _ = self.daemon_store.upsert_global_goal(goal);
            }
        }
        for raw_dispatch in snapshot.goal_dispatches_json {
            if let Ok(dispatch) = serde_json::from_value::<GoalDispatchDto>(raw_dispatch) {
                let _ = self.daemon_store.upsert_goal_dispatch(&dispatch);
            }
        }
        for raw_cp in snapshot.execution_checkpoints_json {
            if let Ok(cp) = serde_json::from_value::<anvil_protocol::ExecutionCheckpointDto>(raw_cp) {
                let _ = self.daemon_store.upsert_execution_checkpoint(&cp);
            }
        }
        for raw_sp in snapshot.execution_spans_json {
            if let Ok(sp) = serde_json::from_value::<anvil_protocol::ExecutionSpanDto>(raw_sp) {
                let _ = self.daemon_store.upsert_execution_span(&sp);
            }
        }
        for raw_iv in snapshot.interventions_json {
            if let Ok(iv) = serde_json::from_value::<anvil_protocol::InterventionRecordDto>(raw_iv) {
                let _ = self.daemon_store.upsert_intervention(&iv);
            }
        }
        for raw_pd in snapshot.placement_decisions_json {
            if let Ok(pd) = serde_json::from_value::<anvil_protocol::PlacementDecisionRecordDto>(raw_pd) {
                let _ = self.daemon_store.insert_placement_decision(&pd);
            }
        }
        for notif in snapshot.completion_notifications_json {
            if let (Some(pid), Some(wid)) = (
                notif.get("project_id").and_then(|v| v.as_str()),
                notif.get("work_item_id").and_then(|v| v.as_str()),
            ) {
                let mid = notif.get("message_id").and_then(|v| v.as_str());
                let ts = notif
                    .get("delivered_at")
                    .and_then(|v| v.as_str())
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                let _ = self
                    .daemon_store
                    .record_completion_notification(pid, wid, mid, ts);
            }
        }
        // ANV-28: Authoritatively reconcile open workspace sync conflicts on additive snapshot hydration
        // so conflicts resolved on the leader are removed from the follower too!
        let effective_conflicts = if snapshot.workspace_sync_conflicts.is_empty() {
            self.daemon_store
                .rebuild_open_workspace_sync_conflicts_from_events()
                .unwrap_or_default()
        } else {
            snapshot.workspace_sync_conflicts
        };
        let _ = self
            .daemon_store
            .replace_workspace_sync_conflicts(&effective_conflicts);
        if let Ok(mut map) = self.workspace_sync_conflicts.write() {
            map.clear();
            for conflict in effective_conflicts {
                map.insert(conflict.conflict_id.clone(), conflict);
            }
        }
        if let Some(gd_cfg) = snapshot.goal_director_config {
            *self
                .goal_director_config
                .write()
                .expect("goal_director_config lock") = gd_cfg.clamped();
        }
        if !snapshot.building_models.is_empty() {
            let restored = self.apply_building_models_state(snapshot.building_models);
            let _ = self.emit_event(DaemonEvent::BuildingModelsUpdated { models: restored });
        }

        self.refresh_workspace_host_statuses().await;
        Ok(())
    }

    /// Apply one replicated `(term, seq)` event from the Leader onto a Follower peer's local stores.
    /// Returns `Ok(true)` if newly applied.
    pub async fn apply_replicated_event(&self, envelope: DaemonEventEnvelope) -> Result<bool> {
        let inserted = self.daemon_store.insert_replicated_event(&envelope)?;
        if !inserted {
            return Ok(false);
        }

        match &envelope.event {
            DaemonEvent::UserMessageAccepted {
                message_id,
                sender,
                destination,
                content,
                reply_context,
                ..
            } => {
                let mid = anvil_messages::MessageId::new(message_id.clone());
                if self.history().get(&mid).await.ok().flatten().is_none() {
                    let s = match sender.as_str() {
                        "assistant" => Sender::Assistant,
                        "system" => Sender::System,
                        _ => Sender::User,
                    };
                    let mut inbound = InboundMessage::new(s, content.clone())
                        .with_id(mid)
                        .with_timestamp(envelope.timestamp)
                        .with_metadata("destination", json!(destination))
                        .with_metadata("origin_node", json!(envelope.origin_node.as_str()));
                    if let Some(rc) = reply_context {
                        inbound = attach_reply_context_metadata(inbound, rc);
                    }
                    let _ = self.history().append(inbound).await;
                }
            }
            DaemonEvent::OutboundDelivered {
                message_id,
                destination,
                content,
                metadata_json,
                ..
            } => {
                let mid = anvil_messages::MessageId::new(message_id.clone());
                if self.history().get(&mid).await.ok().flatten().is_none() {
                    let mut inbound = InboundMessage::new(Sender::Assistant, content.clone())
                        .with_id(mid)
                        .with_timestamp(envelope.timestamp)
                        .with_metadata("destination", json!(destination));
                    if let Some(serde_json::Value::Object(map)) = metadata_json {
                        for (k, v) in map {
                            inbound = inbound.with_metadata(k.clone(), v.clone());
                        }
                        if let Some(ledger) = map.get("receipt_ledger").and_then(|v| v.as_array()) {
                            for entry in ledger {
                                if entry.get("status").and_then(|s| s.as_str()) == Some("completed")
                                    && let Some(pid) =
                                        entry.get("project_id").and_then(|s| s.as_str())
                                    && let Some(wids) =
                                        entry.get("work_ids").and_then(|w| w.as_array())
                                {
                                    for wid in wids.iter().filter_map(|w| w.as_str()) {
                                        let _ = self.daemon_store.record_completion_notification(
                                            pid,
                                            wid,
                                            Some(message_id.as_str()),
                                            envelope.timestamp,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    let _ = self.history().append(inbound).await;
                }
            }
            DaemonEvent::ProjectUpserted {
                project_id,
                name,
                summary,
                aliases,
                workspace_host,
                workspace_path,
                preferred_harness,
                preferred_model,
                builder_paused,
                stack_revision,
                properties_json,
                ..
            } => {
                let pid = ProjectId::new(project_id.clone());
                let mut proj = self
                    .registry()
                    .store()
                    .get_project(&pid)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| Project::new(pid.clone(), name.clone()));
                let prev_replicas = proj.properties.workspace_replicas.clone();
                let prev_max_gen = prev_replicas
                    .iter()
                    .map(|r| r.sync_generation)
                    .max()
                    .unwrap_or(0);
                let prev_binding = proj.properties.git_repo.clone();
                proj.name = name.clone();
                proj.summary = summary.clone();
                proj.aliases = aliases.clone();
                if *stack_revision >= proj.stack_revision {
                    proj.stack_revision = *stack_revision;
                }
                if let Some(raw_props) = properties_json
                    && let Ok(mut incoming_props) =
                        serde_json::from_value::<anvil_projects::ProjectProperties>(
                            raw_props.clone(),
                        )
                {
                    let incoming_max_gen = incoming_props
                        .workspace_replicas
                        .iter()
                        .map(|r| r.sync_generation)
                        .max()
                        .unwrap_or(0);
                    // Guard against an async out-of-order ProjectUpserted regressing fresher
                    // WorkspaceReplicated replica metadata or primary promotion (AA-005).
                    if prev_max_gen > incoming_max_gen {
                        for prev_rep in prev_replicas {
                            let incoming_gen = incoming_props
                                .replica_for_worker(prev_rep.worker_id.as_str())
                                .map(|r| r.sync_generation)
                                .unwrap_or(0);
                            if prev_rep.sync_generation > incoming_gen {
                                incoming_props.upsert_replica(prev_rep);
                            }
                        }
                        if prev_binding.is_acquired() && incoming_props.git_repo.is_acquired() {
                            incoming_props.git_repo = prev_binding;
                        }
                    }
                    proj.properties = incoming_props;
                } else {
                    proj.properties.builder_paused = *builder_paused;
                    if let Some(h) = HarnessKind::parse_loose(preferred_harness) {
                        proj.properties.preferred_harness = h;
                    }
                    if !preferred_model.is_empty() {
                        proj.properties.preferred_model = preferred_model.clone();
                    }
                    if let (Some(host), Some(path)) = (workspace_host, workspace_path) {
                        let new_wid = WorkerId::new(host.as_str());
                        let mut binding = WorkspaceBinding::on_worker(new_wid.clone(), path.clone());
                        if let Some(prev) = proj.properties.git_repo.as_acquired()
                            && prev.worker_id == new_wid
                            && prev.path == *path
                        {
                            binding.verified_git = prev.verified_git;
                            binding.default_branch = prev.default_branch.clone();
                            binding.git_remote = prev.git_remote.clone();
                        }
                        proj = proj.with_workspace(binding);
                    }
                }
                let _ = self.registry().store().upsert_project(&proj).await;
                let _ = self.registry().kb().ensure_project_kb(&proj).await;
            }
            DaemonEvent::WorkItemChanged {
                project_id,
                work_item_id,
                title,
                status,
                priority,
                summary,
                stack_revision,
                prompt,
                agent_name,
                origin,
                work_item_json,
                ..
            } => {
                let pid = ProjectId::new(project_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    if let Some(raw_wi) = work_item_json
                        && let Ok(mut full_wi) = serde_json::from_value::<WorkItem>(raw_wi.clone())
                    {
                        // Canonicalize leader-relative `"local"` machine assignments using the
                        // event's `origin_node` so followers never misattribute leader-local work
                        // to themselves (which causes persistent divergence at lag=0 in doctor).
                        if full_wi
                            .assigned_machine
                            .as_deref()
                            .is_some_and(|m| m.eq_ignore_ascii_case("local"))
                        {
                            full_wi.assigned_machine = Some(envelope.origin_node.to_string());
                        }
                        // Cross-Node #2/#3/#6: Preserve monotonically accumulated evidence, modified files,
                        // and lifecycle entries if an out-of-order WorkItemChanged arrives with older metadata.
                        if let Ok(Some(existing)) = self
                            .registry()
                            .store()
                            .get_work_item(&pid, &full_wi.id)
                            .await
                        {
                            for ev in existing.verification_evidence {
                                if !full_wi.verification_evidence.iter().any(|e| e.id == ev.id) {
                                    full_wi.verification_evidence.push(ev);
                                }
                            }
                            full_wi.merge_files_modified(existing.files_modified);
                            if existing.lifecycle_history.len() > full_wi.lifecycle_history.len() {
                                for entry in existing.lifecycle_history {
                                    let dup = full_wi.lifecycle_history.iter().any(|e| {
                                        e.kind == entry.kind
                                            && e.timestamp == entry.timestamp
                                            && e.summary == entry.summary
                                    });
                                    if !dup {
                                        full_wi.lifecycle_history.push(entry);
                                    }
                                }
                                full_wi.lifecycle_history.sort_by_key(|e| e.timestamp);
                            }
                            if full_wi.result_summary.is_none() && existing.result_summary.is_some() {
                                full_wi.result_summary = existing.result_summary;
                            }
                            if full_wi.assigned_machine.is_none() && existing.assigned_machine.is_some() {
                                full_wi.assigned_machine = existing.assigned_machine;
                            }
                            if full_wi.assigned_thread_id.is_none() && existing.assigned_thread_id.is_some() {
                                full_wi.assigned_thread_id = existing.assigned_thread_id;
                            }
                        }
                        let is_completed =
                            full_wi.status == anvil_projects::WorkItemStatus::Completed;
                        let wid_str = full_wi.id.to_string();
                        let _ = self.registry().store().upsert_work_item(&full_wi).await;
                        if is_completed {
                            let _ = self
                                .registry()
                                .store()
                                .set_stack_drain_watermark(&pid, &wid_str)
                                .await;
                        }
                    } else {
                        let wid = WorkItemId::new(work_item_id.clone());
                        let parsed_status = match status.as_str() {
                            "active" => anvil_projects::WorkItemStatus::Active,
                            "completed" => anvil_projects::WorkItemStatus::Completed,
                            "cancelled" => anvil_projects::WorkItemStatus::Cancelled,
                            "failed" => anvil_projects::WorkItemStatus::Failed,
                            _ => anvil_projects::WorkItemStatus::Queued,
                        };
                        let mut item = self
                            .registry()
                            .store()
                            .get_work_item(&pid, &wid)
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WorkItem {
                                id: wid,
                                project_id: pid.clone(),
                                title: title.clone(),
                                prompt: prompt.clone().unwrap_or_else(|| title.clone()),
                                status: parsed_status,
                                priority: *priority,
                                agent_name: if agent_name.is_empty() {
                                    "default".to_string()
                                } else {
                                    agent_name.clone()
                                },
                                origin: if origin.is_empty() {
                                    "user".to_string()
                                } else {
                                    origin.clone()
                                },
                                required_harness: None,
                                required_model: None,
                                source_message_ids: Vec::new(),
                                steering_notes: Vec::new(),
                                progress_note: None,
                                result_summary: None,
                                original_request: None,
                                creation_reason: None,
                                depends_on: Vec::new(),
                                assigned_machine: None,
                                assigned_thread_id: None,
                                files_modified: Vec::new(),
                                verification_evidence: Vec::new(),
                                lifecycle_history: Vec::new(),
                                review_status: if parsed_status == anvil_projects::WorkItemStatus::Completed {
                                    anvil_projects::WorkReviewStatus::PendingReview
                                } else {
                                    anvil_projects::WorkReviewStatus::NotReady
                                },
                                reopen_count: 0,
                                last_reopen_reason: None,
                                delivery_kind: anvil_projects::infer_work_delivery_kind(
                                    agent_name,
                                    title,
                                    prompt.as_deref().unwrap_or(title),
                                ),
                                created_at: envelope.timestamp,
                                updated_at: envelope.timestamp,
                            });
                        item.title = title.clone();
                        if let Some(p) = prompt {
                            item.prompt = p.clone();
                        }
                        if !agent_name.is_empty() {
                            item.agent_name = agent_name.clone();
                        }
                        if !origin.is_empty() {
                            item.origin = origin.clone();
                        }
                        item.status = parsed_status;
                        item.priority = *priority;
                        if parsed_status == anvil_projects::WorkItemStatus::Completed
                            && item.review_status == anvil_projects::WorkReviewStatus::NotReady
                        {
                            item.review_status = anvil_projects::WorkReviewStatus::PendingReview;
                        }
                        if !summary.is_empty() {
                            // Cross-Node #3/#6: Never clobber completion summaries with legacy
                            // evidence/review synthetic summaries!
                            let is_synthetic_meta = summary.starts_with("Evidence [")
                                || summary.starts_with("Review: ");
                            if parsed_status.is_terminal() && !is_synthetic_meta {
                                item.result_summary = Some(summary.clone());
                            } else if !parsed_status.is_terminal() {
                                item.progress_note = Some(summary.clone());
                            }
                        }
                        item.updated_at = envelope.timestamp;
                        let _ = self.registry().store().upsert_work_item(&item).await;
                    }
                    if let Ok(Some(mut proj)) = self.registry().store().get_project(&pid).await
                        && *stack_revision > proj.stack_revision
                    {
                        proj.stack_revision = *stack_revision;
                        proj.updated_at = envelope.timestamp;
                        let _ = self.registry().store().upsert_project(&proj).await;
                    }
                }
            }
            DaemonEvent::WorkEvidenceRecorded {
                project_id,
                work_item_id,
                evidence_json,
                work_item_json,
            } => {
                // Cross-Node #3: Dedicated verification evidence replay preserving result_summary!
                let pid = ProjectId::new(project_id.clone());
                let wid = WorkItemId::new(work_item_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    let parsed_ev =
                        serde_json::from_value::<anvil_projects::WorkVerificationEvidence>(
                            evidence_json.clone(),
                        )
                        .ok();
                    let existing_opt = self
                        .registry()
                        .store()
                        .get_work_item(&pid, &wid)
                        .await
                        .ok()
                        .flatten();
                    let mut target_opt = existing_opt.or_else(|| {
                        work_item_json
                            .as_ref()
                            .and_then(|v| serde_json::from_value::<WorkItem>(v.clone()).ok())
                    });
                    if let Some(ref mut item) = target_opt {
                        let has_full_wi = work_item_json.is_some();
                        if let Some(ev) = parsed_ev
                            && !item.verification_evidence.iter().any(|e| e.id == ev.id)
                        {
                            let summary_line = format!("Evidence [{}]: {}", ev.status, ev.title);
                            let actor = ev
                                .recorded_by
                                .clone()
                                .unwrap_or_else(|| "system".to_string());
                            item.verification_evidence.push(ev);
                            if !has_full_wi
                                && !item.lifecycle_history.iter().any(|e| {
                                    e.kind == "evidence_recorded" && e.summary == summary_line
                                })
                            {
                                item.push_lifecycle("evidence_recorded", actor, summary_line, None);
                            }
                        }
                        if let Some(raw_wi) = work_item_json
                            && let Ok(full_wi) = serde_json::from_value::<WorkItem>(raw_wi.clone())
                        {
                            for ev in full_wi.verification_evidence {
                                if !item.verification_evidence.iter().any(|e| e.id == ev.id) {
                                    item.verification_evidence.push(ev);
                                }
                            }
                            if item.result_summary.is_none() && full_wi.result_summary.is_some() {
                                item.result_summary = full_wi.result_summary;
                            }
                            for entry in full_wi.lifecycle_history {
                                let dup = item.lifecycle_history.iter().any(|e| {
                                    e.kind == entry.kind
                                        && e.timestamp == entry.timestamp
                                        && e.summary == entry.summary
                                });
                                if !dup {
                                    item.lifecycle_history.push(entry);
                                }
                            }
                            item.lifecycle_history.sort_by_key(|e| e.timestamp);
                        }
                        item.updated_at = item.updated_at.max(envelope.timestamp);
                        let _ = self.registry().store().upsert_work_item(item).await;
                    }
                }
            }
            DaemonEvent::WorkReviewChanged {
                project_id,
                work_item_id,
                review_status,
                note,
                work_item_json,
            } => {
                // Cross-Node #6: Dedicated review-state & lifecycle replay!
                let pid = ProjectId::new(project_id.clone());
                let wid = WorkItemId::new(work_item_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    let parsed_rs = match review_status.trim().to_ascii_lowercase().as_str() {
                        "approved" => anvil_projects::WorkReviewStatus::Approved,
                        "reopened" => anvil_projects::WorkReviewStatus::Reopened,
                        "not_ready" => anvil_projects::WorkReviewStatus::NotReady,
                        _ => anvil_projects::WorkReviewStatus::PendingReview,
                    };
                    let existing_opt = self
                        .registry()
                        .store()
                        .get_work_item(&pid, &wid)
                        .await
                        .ok()
                        .flatten();
                    let mut target_opt = existing_opt.or_else(|| {
                        work_item_json
                            .as_ref()
                            .and_then(|v| serde_json::from_value::<WorkItem>(v.clone()).ok())
                    });
                    if let Some(ref mut item) = target_opt {
                        item.review_status = parsed_rs;
                        if let Some(raw_wi) = work_item_json
                            && let Ok(full_wi) = serde_json::from_value::<WorkItem>(raw_wi.clone())
                        {
                            for entry in full_wi.lifecycle_history {
                                let dup = item.lifecycle_history.iter().any(|e| {
                                    e.kind == entry.kind
                                        && e.timestamp == entry.timestamp
                                        && e.summary == entry.summary
                                });
                                if !dup {
                                    item.lifecycle_history.push(entry);
                                }
                            }
                            item.lifecycle_history.sort_by_key(|e| e.timestamp);
                        } else {
                            let msg = note
                                .clone()
                                .unwrap_or_else(|| format!("Review status set to `{}`", parsed_rs.as_str()));
                            item.push_lifecycle("reviewed", "operator", msg, None);
                        }
                        item.updated_at = item.updated_at.max(envelope.timestamp);
                        let _ = self.registry().store().upsert_work_item(item).await;
                    }
                }
            }
            DaemonEvent::WorkAssignmentChanged {
                project_id,
                work_item_id,
                assigned_machine,
                assigned_thread_id,
                agent_name,
                files_modified,
                work_item_json,
            } => {
                // Cross-Node #2 & #7: Dedicated work assignment & modified-file tracking replay!
                let pid = ProjectId::new(project_id.clone());
                let wid = WorkItemId::new(work_item_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    let existing_opt = self
                        .registry()
                        .store()
                        .get_work_item(&pid, &wid)
                        .await
                        .ok()
                        .flatten();
                    let mut target_opt = existing_opt.or_else(|| {
                        work_item_json
                            .as_ref()
                            .and_then(|v| serde_json::from_value::<WorkItem>(v.clone()).ok())
                    });
                    if let Some(ref mut item) = target_opt {
                        if let Some(m) = assigned_machine {
                            item.assigned_machine = Some(m.clone());
                        }
                        if let Some(t) = assigned_thread_id {
                            item.assigned_thread_id = Some(t.clone());
                        }
                        if let Some(a) = agent_name
                            && !a.trim().is_empty()
                        {
                            item.agent_name = a.clone();
                        }
                        item.merge_files_modified(files_modified.clone());
                        if let Some(raw_wi) = work_item_json
                            && let Ok(full_wi) = serde_json::from_value::<WorkItem>(raw_wi.clone())
                        {
                            item.merge_files_modified(full_wi.files_modified);
                            for entry in full_wi.lifecycle_history {
                                let dup = item.lifecycle_history.iter().any(|e| {
                                    e.kind == entry.kind
                                        && e.timestamp == entry.timestamp
                                        && e.summary == entry.summary
                                });
                                if !dup {
                                    item.lifecycle_history.push(entry);
                                }
                            }
                            item.lifecycle_history.sort_by_key(|e| e.timestamp);
                        }
                        item.updated_at = item.updated_at.max(envelope.timestamp);
                        let _ = self.registry().store().upsert_work_item(item).await;
                    }
                }
            }
            DaemonEvent::LeaseChanged {
                project_id,
                lease_id,
                state,
                summary,
                harness,
                worker_id,
                thread_id,
                stack_revision,
                claimed_work_ids,
                negotiation_round,
                role,
                owned_paths,
                worktree_path,
                access,
                skills,
                context_policy,
                lease_json,
            } => {
                // AA-002: Replicate execution lease creation, updates, cancellation, and settlement
                // idempotently onto every follower node.
                let pid = ProjectId::new(project_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    let lease = if let Some(raw) = lease_json
                        && let Ok(parsed) = serde_json::from_value::<StackLease>(raw.clone())
                    {
                        parsed
                    } else {
                        let existing_created = self
                            .registry()
                            .store()
                            .list_leases(&pid, 0)
                            .await
                            .ok()
                            .and_then(|ls| {
                                ls.into_iter()
                                    .find(|l| l.lease_id == *lease_id)
                                    .map(|l| (l.created_at, l.baseline_git_head))
                            });
                        let (created_at, baseline_git_head) =
                            existing_created.unwrap_or((envelope.timestamp, None));
                        let parsed_state = match state.as_str() {
                            "active" => anvil_projects::LeaseState::Active,
                            "negotiating" => anvil_projects::LeaseState::Negotiating,
                            "waiting_for_user" => anvil_projects::LeaseState::WaitingForUser,
                            "settled" => anvil_projects::LeaseState::Settled,
                            _ => anvil_projects::LeaseState::Released,
                        };
                        let parsed_harness =
                            HarnessKind::parse_loose(harness).unwrap_or(HarnessKind::Pi);
                        let parsed_access = match access.as_str() {
                            "read_only" => anvil_projects::LeaseAccess::ReadOnly,
                            _ => anvil_projects::LeaseAccess::ReadWrite,
                        };
                        let parsed_cp = anvil_projects::ContextPolicy::parse_loose(context_policy)
                            .unwrap_or_default();
                        StackLease {
                            lease_id: lease_id.clone(),
                            project_id: pid.clone(),
                            thread_id: thread_id.clone(),
                            worker_id: WorkerId::new(worker_id.as_str()),
                            harness_kind: parsed_harness,
                            stack_revision: *stack_revision,
                            claimed_work_ids: claimed_work_ids
                                .iter()
                                .map(WorkItemId::new)
                                .collect(),
                            state: parsed_state,
                            negotiation_round: *negotiation_round,
                            baseline_git_head,
                            note: (!summary.is_empty()).then(|| summary.clone()),
                            role: role.clone(),
                            owned_paths: owned_paths.clone(),
                            worktree_path: worktree_path.clone(),
                            access: parsed_access,
                            skills: skills.clone(),
                            context_policy: parsed_cp,
                            created_at,
                            updated_at: envelope.timestamp,
                        }
                    };
                    let _ = self.registry().store().upsert_lease_replicated(&lease).await;
                }
            }
            DaemonEvent::BuilderThreadChanged {
                project_id,
                thread_id,
                worker_id,
                harness,
                model,
                requested_model,
                status,
                active_turn_id,
                provider_backoff,
                rolling_summary,
                thread_json,
                ..
            } => {
                // AA-002 / AA-004 / ANV-33: Replicate builder thread activity & provider backoff status onto follower nodes.
                let pid = ProjectId::new(project_id.clone());
                if self.registry().store().get_project(&pid).await.ok().flatten().is_some() {
                    let thread = if let Some(raw) = thread_json
                        && let Ok(parsed) = serde_json::from_value::<TrackedThread>(raw.clone())
                    {
                        parsed
                    } else {
                        let parsed_harness =
                            HarnessKind::parse_loose(harness).unwrap_or(HarnessKind::Pi);
                        let parsed_status = match status.as_str() {
                            "busy" => ThreadStatus::Busy,
                            "waiting" => ThreadStatus::Waiting,
                            "error" => ThreadStatus::Error,
                            _ => ThreadStatus::Idle,
                        };
                        let wid = WorkerId::new(worker_id.as_str());
                        let mut t = self
                            .registry()
                            .store()
                            .list_threads(&pid)
                            .await
                            .ok()
                            .and_then(|list| {
                                list.into_iter().find(|t| {
                                    t.thread_id == *thread_id
                                        || (t.worker_id == wid && t.harness_kind == parsed_harness)
                                })
                            })
                            .unwrap_or_else(|| {
                                TrackedThread::new_managed(
                                    thread_id.clone(),
                                    pid.clone(),
                                    wid.clone(),
                                    parsed_harness,
                                    "",
                                    model.clone(),
                                )
                            });
                        t.worker_id = wid;
                        if !model.is_empty() {
                            t.model = model.clone();
                        }
                        if requested_model.is_some() {
                            t.requested_model = requested_model.clone();
                        }
                        t.status = parsed_status;
                        t.active_turn_id = active_turn_id.clone();
                        t.provider_backoff = provider_backoff
                            .as_ref()
                            .map(Self::provider_backoff_from_dto);
                        if !rolling_summary.is_empty() {
                            t.rolling_summary = rolling_summary.clone();
                        }
                        t.updated_at = envelope.timestamp;
                        t
                    };
                    let _ = self.registry().store().upsert_thread(&thread).await;
                }
            }
            DaemonEvent::QuestionPromptUpdated { prompt, .. } => {
                let _ = self.daemon_store.upsert_question_prompt(prompt, None);
            }
            DaemonEvent::PendingReplyResolved { message_id, .. } => {
                let _ = self.daemon_store.resolve_pending_reply(message_id);
            }
            DaemonEvent::WorkspaceReplicated {
                project_id,
                source_worker,
                source_label,
                source_path,
                target_worker,
                target_label,
                target_path,
                branch,
                head_commit,
                sync_commit,
                working_tree_oid,
                sync_generation,
                last_synced_at,
                has_dirty_snapshot,
                promoted_primary,
                ..
            } => {
                let pid = ProjectId::new(project_id.clone());
                if let Ok(existing_opt) = self.registry().store().get_project(&pid).await {
                    let mut proj = existing_opt
                        .unwrap_or_else(|| Project::new(pid.clone(), pid.as_str()));
                    let existing_src_gen = proj
                        .properties
                        .replica_for_worker(source_worker.as_str())
                        .map(|r| r.sync_generation)
                        .unwrap_or(0);
                    let existing_dst_gen = proj
                        .properties
                        .replica_for_worker(target_worker.as_str())
                        .map(|r| r.sync_generation)
                        .unwrap_or(0);
                    let existing_pair_max = existing_src_gen.max(existing_dst_gen);
                    // ANV-29: Guard against out-of-order older WorkspaceReplicated events AND
                    // guarantee idempotent replay never advances sync_generation!
                    if *sync_generation > 0 && *sync_generation < existing_pair_max {
                        return Ok(true);
                    }
                    let effective_gen = if *sync_generation > 0 {
                        *sync_generation
                    } else if existing_pair_max > 0
                        && proj
                            .properties
                            .replica_for_worker(target_worker.as_str())
                            .is_some_and(|r| {
                                r.head_commit == *head_commit
                                    && r.working_tree_oid == *working_tree_oid
                                    && r.branch == *branch
                                    && r.has_dirty_snapshot == *has_dirty_snapshot
                            })
                    {
                        existing_pair_max
                    } else {
                        proj.properties.next_sync_generation()
                    };
                    let synced_at = last_synced_at.unwrap_or(envelope.timestamp);

                    // Replicate BOTH source and destination metadata together with identical
                    // commit hashes, branch, dirty state, working_tree_oid, and sync_generation (AA-005).
                    if !source_worker.trim().is_empty() {
                        let resolved_src_path = if !source_path.trim().is_empty() {
                            source_path.clone()
                        } else if let Some(prev) =
                            proj.properties.replica_for_worker(source_worker.as_str())
                        {
                            prev.path.clone()
                        } else if let Some(b) = proj.properties.git_repo.as_acquired()
                            && b.worker_id.as_str() == source_worker.as_str()
                        {
                            b.path.clone()
                        } else {
                            String::new()
                        };
                        if !resolved_src_path.is_empty() {
                            let resolved_src_label = if !source_label.trim().is_empty() {
                                source_label.clone()
                            } else {
                                proj.properties
                                    .replica_for_worker(source_worker.as_str())
                                    .map(|r| r.worker_label.clone())
                                    .unwrap_or_default()
                            };
                            let src_replica = WorkspaceReplica {
                                worker_id: WorkerId::new(source_worker.as_str()),
                                worker_label: resolved_src_label,
                                path: resolved_src_path,
                                branch: branch.clone(),
                                head_commit: head_commit.clone(),
                                sync_commit: sync_commit.clone(),
                                has_dirty_snapshot: *has_dirty_snapshot,
                                sync_generation: effective_gen,
                                working_tree_oid: working_tree_oid.clone(),
                                last_synced_at: synced_at,
                            };
                            if src_replica.worker_id.as_str() != target_worker.as_str() {
                                proj.properties.upsert_replica(src_replica);
                            }
                        }
                    }

                    let target_replica = WorkspaceReplica {
                        worker_id: WorkerId::new(target_worker.as_str()),
                        worker_label: target_label.clone(),
                        path: target_path.clone(),
                        branch: branch.clone(),
                        head_commit: head_commit.clone(),
                        sync_commit: sync_commit.clone(),
                        has_dirty_snapshot: *has_dirty_snapshot,
                        sync_generation: effective_gen,
                        working_tree_oid: working_tree_oid.clone(),
                        last_synced_at: synced_at,
                    };
                    if *promoted_primary {
                        let mut b = target_replica.to_binding();
                        if let Some(prev) = proj.properties.git_repo.as_acquired()
                            && b.git_remote.is_none()
                        {
                            b.git_remote = prev.git_remote.clone();
                        }
                        proj.properties.git_repo = anvil_projects::PropertyState::Acquired(b);
                    }
                    proj.properties.upsert_replica(target_replica);
                    proj.updated_at = synced_at;
                    let _ = self.registry().store().upsert_project(&proj).await;
                }
            }
            DaemonEvent::WorkspaceSyncConflictDetected { conflict } => {
                let _ = self.daemon_store.upsert_workspace_sync_conflict(conflict);
                if let Ok(mut map) = self.workspace_sync_conflicts.write() {
                    map.insert(conflict.conflict_id.clone(), conflict.clone());
                }
            }
            DaemonEvent::WorkspaceSyncConflictResolved { conflict_id, .. } => {
                let _ = self.daemon_store.delete_workspace_sync_conflict(conflict_id);
                if let Ok(mut map) = self.workspace_sync_conflicts.write() {
                    map.remove(conflict_id);
                }
            }
            DaemonEvent::ExecutionCheckpointUpdated { checkpoint } => {
                let _ = self.daemon_store.upsert_execution_checkpoint(checkpoint);
            }
            DaemonEvent::KbDocWritten {
                project_id,
                slug,
                title,
                content,
            } => {
                let pid = ProjectId::new(project_id.clone());
                let _ = self
                    .registry()
                    .kb()
                    .write_doc(&pid, slug, title, content)
                    .await;
            }
            DaemonEvent::BrowserHandoffUpdated { session } => {
                self.browser.upsert_handoff(session.clone()).await;
            }
            DaemonEvent::GlobalGoalUpdated { goal } => {
                let _ = self.daemon_store.upsert_global_goal(goal.clone());
            }
            DaemonEvent::GlobalGoalDeleted { goal_id } => {
                let _ = self.daemon_store.delete_global_goal(goal_id);
            }
            DaemonEvent::GoalDirectorConfigUpdated { config } => {
                let clamped = config.clone().clamped();
                *self
                    .goal_director_config
                    .write()
                    .expect("goal_director_config lock") = clamped.clone();
                if let Ok(raw) = serde_json::to_string(&clamped) {
                    let _ = self
                        .daemon_store
                        .set_meta("runtime:goal_director_config_json", &raw);
                }
            }
            DaemonEvent::GoalDispatchUpdated { dispatch } => {
                let _ = self.daemon_store.upsert_goal_dispatch(dispatch);
            }
            DaemonEvent::BuildingModelsUpdated { models } => {
                let _ = self.apply_building_models_state(models.clone());
            }
            DaemonEvent::AgentProfileChanged {
                project_id,
                profile_id,
                action,
                profile_json,
                ..
            } => {
                // Cross-Node #2: Replicate per-project/global AgentProfile mutations incrementally.
                let pid = ProjectId::new(project_id.clone());
                if action == "deleted" {
                    let _ = self
                        .registry()
                        .store()
                        .delete_agent_profile(&pid, profile_id)
                        .await;
                } else if let Some(raw) = profile_json
                    && let Ok(profile) = serde_json::from_value::<AgentProfile>(raw.clone())
                {
                    let _ = self.registry().store().upsert_agent_profile(&profile).await;
                }
            }
            DaemonEvent::ScheduledTaskChanged {
                task_id,
                action,
                task_json,
                ..
            } => {
                if action == "deleted" {
                    let _ = self.registry().store().delete_scheduled_task(task_id).await;
                } else if let Some(raw) = task_json
                    && let Ok(parsed) = serde_json::from_value::<ScheduledTask>(raw.clone())
                {
                    let _ = self.registry().store().upsert_scheduled_task(&parsed).await;
                }
            }
            DaemonEvent::ComposableContextChanged {
                context_id,
                action,
                context_json,
                ..
            } => {
                if action == "deleted" {
                    let _ = self
                        .registry()
                        .store()
                        .delete_composable_context(context_id)
                        .await;
                } else if let Some(raw) = context_json
                    && let Ok(parsed) = serde_json::from_value::<ComposableContext>(raw.clone())
                {
                    let _ = self
                        .registry()
                        .store()
                        .upsert_composable_context(&parsed)
                        .await;
                }
            }
            _ => {}
        }

        let _ = self.events_tx.send(envelope);
        Ok(true)
    }

    /// Gracefully stop background loops, local builder subprocesses, and drain ingress.
    pub async fn shutdown(&self) {
        self.workers().shutdown_all_local_projects().await;
        let _ = self.ingress().shutdown().await;
        let mut tasks = self.tasks.lock().await;
        for h in tasks.drain(..) {
            h.abort();
        }
    }

    async fn spawn_background_loops(
        &self,
        mut burst_rx: mpsc::UnboundedReceiver<anvil_messages::MessageBurst>,
        mut floor_rx: mpsc::UnboundedReceiver<ProjectFloorTrigger>,
        mut agent_wake_rx: mpsc::UnboundedReceiver<AgentWakeRequest>,
        pipeline: Option<BurstPipeline>,
        project_organizer: Option<Arc<dyn ProjectStackOrganizer>>,
        checkpoint_interval_secs: u64,
    ) {
        let mut tasks = Vec::new();
        // AA-013: Pre-warm cluster resource telemetry cache asynchronously right on startup so
        // disk-aware placement has live disk/CPU/RAM data without blocking the first chat burst.
        {
            let rt_warm = self.clone();
            tasks.push(tokio::spawn(async move {
                let _ = rt_warm.inspect_node_resources(None).await;
            }));
        }
        // Native Project Artifact Retention Sweeper: periodically purges expired ephemeral/retained
        // media captures and enforces per-project unpinned storage caps while never touching pinned items.
        {
            let rt_purge = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(15 * 60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                // Run first pass after 60s so startup stays crisp.
                tokio::time::sleep(Duration::from_secs(60)).await;
                loop {
                    if rt_purge.leadership.is_writable_leader() {
                        let summary = rt_purge
                            .artifact_store()
                            .purge_expired_and_over_quota(&rt_purge.registry(), None)
                            .await;
                        if summary.purged_expired > 0 || summary.purged_over_quota > 0 {
                            tracing::info!(
                                expired = summary.purged_expired,
                                quota = summary.purged_over_quota,
                                bytes_reclaimed = summary.bytes_reclaimed,
                                pinned_preserved = summary.pinned_preserved,
                                "artifact retention sweeper purged expired/over-quota items"
                            );
                        }
                    }
                    interval.tick().await;
                }
            }));
        }
        let (floor_events_tx, mut floor_events_rx) = broadcast::channel::<CategorizerEvent>(256);

        // 1b. Shared Read-Only Agent Hall Wake Runner:
        //     Receives wake pings directly from the Global Scheduler (or lifecycle hooks),
        //     wakes the reusable read-only Specialist Agent on `agent_hall` WITHOUT waking
        //     the target Project Manager first, and ONLY delivers the Agent's finished
        //     message (`source_kind = Agent`) to the Project Manager's Docking Pad (`floor_tx`)!
        if let Some(org) = project_organizer.clone() {
            let rt = self.clone();
            let ev_tx = floor_events_tx.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(wake_req) = agent_wake_rx.recv().await {
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let org = org.clone();
                    let rt = rt.clone();
                    let ev_tx = ev_tx.clone();
                    tokio::spawn(async move {
                        let pid = wake_req.project_id.clone();
                        let sched_in_flight_key = if wake_req.source_kind == "scheduler" {
                            Some(schedule_in_flight_key(&wake_req.source_id, &pid))
                        } else {
                            None
                        };
                        let profile_opt = rt
                            .registry()
                            .get_agent_profile(&pid, &wake_req.profile_id)
                            .await
                            .ok()
                            .flatten();

                        if let Some(profile) = profile_opt.as_ref().filter(|p| p.enabled && p.is_human_trier()) {
                            if let Some(trier_agent) = rt.resolve_human_trier_agent() {
                                let eff_h = wake_req
                                    .required_harness
                                    .clone()
                                    .or_else(|| profile.harness.map(|h| h.as_str().to_string()));
                                let eff_m = wake_req
                                    .required_model
                                    .clone()
                                    .or_else(|| profile.model.clone());
                                let mut global_context =
                                    rt.registry().global_context().await.unwrap_or_default();
                                global_context.nodes = rt.cluster_node_summaries().await;
                                global_context.quota_summary = rt.cached_quota_summary_line().await;
                                let history_tail = rt.history().recent(6).await.unwrap_or_default();
                                let burst_id = anvil_messages::BurstId::generate();
                                let configured_model = eff_m
                                    .clone()
                                    .or_else(|| trier_agent.resolved_model_name());
                                let _ = ev_tx.send(CategorizerEvent::SchedulerPingedAgent {
                                    wake_id: wake_req.wake_id.clone(),
                                    source_kind: wake_req.source_kind.clone(),
                                    source_id: wake_req.source_id.clone(),
                                    source_label: wake_req.source_label.clone(),
                                    project_id: pid.to_string(),
                                    profile_id: profile.id.clone(),
                                    trigger_reason: wake_req.trigger_reason.clone(),
                                    summary: wake_req.context_prompt.clone(),
                                    required_harness: eff_h.clone(),
                                    required_model: eff_m.clone(),
                                });
                                let req = HumanTrierRequest {
                                    call_id: wake_req.wake_id.clone(),
                                    burst_id: burst_id.clone(),
                                    project_id: Some(pid.to_string()),
                                    topic: wake_req.source_label.clone(),
                                    directive: wake_req.context_prompt.clone(),
                                    target_url: wake_req
                                        .target_url
                                        .clone()
                                        .or_else(|| profile.target_url.clone()),
                                    launch_hint: wake_req
                                        .launch_hint
                                        .clone()
                                        .or_else(|| profile.launch_hint.clone()),
                                    target_node: wake_req.target_node.clone(),
                                    focus_areas: Vec::new(),
                                    question: None,
                                    work_ids: wake_req.completed_work_ids.clone(),
                                    harness_override: eff_h,
                                    model_override: eff_m,
                                    profile_id: Some(profile.id.clone()),
                                    persona_name: Some(profile.name.clone()),
                                    persona_instructions: Some(profile.job_instructions.clone()),
                                    origin: Some(profile.origin.as_str().to_string()),
                                    auto_deploy_feedback_packet: true,
                                    history_tail,
                                    global_context,
                                };
                                match trier_agent.handle(req, Some(&ev_tx)).await {
                                    Ok(out) => {
                                        let _ = ev_tx.send(CategorizerEvent::ResponderCompleted {
                                            call_id: wake_req.wake_id.clone(),
                                            burst_id,
                                            lane: "human_trier".to_string(),
                                            project_id: Some(pid.to_string()),
                                            model: out.model.or(configured_model),
                                            input_tokens: out.input_tokens,
                                            output_tokens: out.output_tokens,
                                            output_preview: out.content,
                                        });
                                    }
                                    Err(err) => {
                                        let _ = ev_tx.send(CategorizerEvent::ResponderFailed {
                                            call_id: wake_req.wake_id.clone(),
                                            burst_id,
                                            lane: "human_trier".to_string(),
                                            project_id: Some(pid.to_string()),
                                            model: configured_model,
                                            error: err.to_string(),
                                            destination: None,
                                            message_ids: Vec::new(),
                                        });
                                        let signal = ProjectSignalPacket::new(
                                            wake_req.wake_id.clone(),
                                            pid.clone(),
                                            ProjectSignalSourceKind::HumanTrier,
                                            profile.id.clone(),
                                            format!("{} (error)", profile.name),
                                            "human_trier:error",
                                            format!("Scheduled Human Trier run failed: {err}"),
                                        );
                                        let _ = rt.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                                            project_id: pid.clone(),
                                            signal: Box::new(signal),
                                        });
                                    }
                                }
                            }
                            if let Some(ref key) = sched_in_flight_key {
                                rt.in_flight_schedules.lock().await.remove(key);
                            }
                            return;
                        }

                        if let Some(profile) = profile_opt
                            .as_ref()
                            .filter(|p| p.enabled && p.is_artifact_producer())
                        {
                            let eff_h = wake_req
                                .required_harness
                                .clone()
                                .or_else(|| profile.harness.map(|h| h.as_str().to_string()));
                            let eff_m = wake_req
                                .required_model
                                .clone()
                                .or_else(|| profile.model.clone());
                            let _ = ev_tx.send(CategorizerEvent::SchedulerPingedAgent {
                                wake_id: wake_req.wake_id.clone(),
                                source_kind: wake_req.source_kind.clone(),
                                source_id: wake_req.source_id.clone(),
                                source_label: wake_req.source_label.clone(),
                                project_id: pid.to_string(),
                                profile_id: profile.id.clone(),
                                trigger_reason: wake_req.trigger_reason.clone(),
                                summary: wake_req.context_prompt.clone(),
                                required_harness: eff_h.clone(),
                                required_model: eff_m.clone(),
                            });
                            let prod_req = ProjectArtifactProducerRequest {
                                project_id: pid.clone(),
                                profile_id: profile.id.clone(),
                                directive: wake_req.context_prompt.clone(),
                                target_url: wake_req
                                    .target_url
                                    .clone()
                                    .or_else(|| profile.target_url.clone()),
                                launch_hint: wake_req
                                    .launch_hint
                                    .clone()
                                    .or_else(|| profile.launch_hint.clone()),
                                target_node: wake_req.target_node.clone(),
                                work_ids: wake_req.completed_work_ids.clone(),
                                requested_by_user: false,
                                harness_override: eff_h,
                                model_override: eff_m,
                                delivery_mode: "async_packet".to_string(),
                            };
                            let _ = crate::artifact_producer::run_artifact_producer_once(
                                rt.clone(),
                                rt.ai_components.building_models.clone(),
                                profile.clone(),
                                prod_req,
                                wake_req.wake_id.clone(),
                                true,
                                ev_tx.clone(),
                            )
                            .await;
                            if let Some(ref key) = sched_in_flight_key {
                                rt.in_flight_schedules.lock().await.remove(key);
                            }
                            return;
                        }

                        let outcome = org.wake_shared_agent(wake_req, &rt.registry(), &ev_tx).await;
                        if let Some(ref key) = sched_in_flight_key {
                            rt.in_flight_schedules.lock().await.remove(key);
                        }
                        if let Ok(Some(agent_msg)) = outcome {
                            let _ = rt.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                                project_id: pid,
                                signal: Box::new(agent_msg),
                            });
                        }
                    });
                }
            }));
        }

        let has_project_organizer = project_organizer.is_some();

        // 1. Project Floor trigger runner with loop guard + leader check + HostOffline guard.
        if let Some(org) = project_organizer {
            let rt = self.clone();
            let ev_tx = floor_events_tx.clone();
            tasks.push(tokio::spawn(async move {
                let mut loop_guard = anvil_project_manager::AutoDispatchLoopGuard::default();
                while let Some(trigger) = floor_rx.recv().await {
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let pid = trigger.project_id().clone();
                    // Check host availability before dispatching to any builder (AA-008: attempt safe
                    // auto-recovery onto a verified online replica before pausing on HostOffline).
                    if let Ok(Some(proj)) = rt.registry().get_project(&pid).await {
                        let wid = proj.properties.git_repo.as_acquired().map(|b| &b.worker_id);
                        let host_status = rt.leadership.workspace_host_status(wid);
                        if host_status.is_offline() {
                            match rt.try_auto_promote_safe_replica(&pid).await {
                                Ok(Some(rep)) => {
                                    tracing::info!(
                                        project_id = %pid,
                                        promoted_worker = %rep.worker_id,
                                        sync_generation = rep.sync_generation,
                                        "AA-008: Project Floor safely promoted verified replica for offline primary"
                                    );
                                }
                                Ok(None) => {}
                                Err(reason) => {
                                    if let Some(w) = wid {
                                        let _ = rt.emit_event(DaemonEvent::WorkspaceHostStatusChanged {
                                            project_id: pid.to_string(),
                                            host_id: NodeId::new(w.as_str()),
                                            status: WorkspaceHostStatus::HostOffline {
                                                host_id: NodeId::new(w.as_str()),
                                                reason,
                                            },
                                        });
                                    }
                                    continue;
                                }
                            }
                        }
                    }

                    match &trigger {
                        ProjectFloorTrigger::OutsideStackChanged { .. }
                        | ProjectFloorTrigger::UserDirective(_) => {
                            loop_guard.record_operator_reset(&pid);
                        }
                        ProjectFloorTrigger::ThreadCheckpoint {
                            reason, delta_text, ..
                        } => {
                            if let Ok(Some(proj)) = rt.registry().get_project(&pid).await
                                && proj.properties.builder_paused
                            {
                                continue;
                            }
                            if let Ok(Some(lease)) = rt.registry().get_active_lease(&pid).await
                                && lease.state.blocks_auto_dispatch()
                            {
                                continue;
                            }
                            let guard_decision = if reason.starts_with("builder_error:") {
                                loop_guard.record_builder_error(&pid, delta_text)
                            } else if anvil_project_manager::is_agent_settled_reason(reason) {
                                let active_work_ids: Vec<String> = rt
                                    .registry()
                                    .project_stack(&pid)
                                    .await
                                    .map(|stack| {
                                        stack
                                            .all_active()
                                            .into_iter()
                                            .map(|w| w.id.to_string())
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                loop_guard.record_agent_settled(
                                    &pid,
                                    &active_work_ids,
                                    std::time::Instant::now(),
                                )
                            } else {
                                anvil_project_manager::LoopGuardDecision::Allow
                            };
                            if let anvil_project_manager::LoopGuardDecision::Trip(trip) =
                                guard_decision
                            {
                                let _ = rt.registry().set_builder_paused(&pid, true).await;
                                let _ = rt
                                    .outbound_bus()
                                    .publish(
                                        OutboundItem::blocker(
                                            format!("project:{pid}"),
                                            trip.message(&pid),
                                        )
                                        .with_lane("project")
                                        .with_project(pid.to_string())
                                        .with_requires_reply(true)
                                        .with_title(trip.title()),
                                    )
                                    .await;
                                continue;
                            }
                        }
                        ProjectFloorTrigger::PropertyMissing { .. } => {}
                        ProjectFloorTrigger::InternalSignal { signal, .. } => {
                            if let Ok(Some(proj)) = rt.registry().get_project(&pid).await
                                && proj.properties.builder_paused
                            {
                                continue;
                            }
                            let stack_is_idle = rt
                                .registry()
                                .project_stack(&pid)
                                .await
                                .map(|stack| stack.is_idle())
                                .unwrap_or(false);
                            loop_guard.record_internal_signal(
                                &pid,
                                signal.source_kind,
                                stack_is_idle,
                            );
                        }
                        ProjectFloorTrigger::BuilderQuestionRequested { .. } => {}
                    }
                    let org_clone = org.clone();
                    let reg_clone = rt.registry();
                    let ev_tx_clone = ev_tx.clone();
                    let rt_after = rt.clone();
                    let in_flight_clone = Arc::clone(&rt.in_flight_schedules);
                    let sched_signal_key = match &trigger {
                        ProjectFloorTrigger::InternalSignal { signal, .. }
                            if signal.source_kind == ProjectSignalSourceKind::Scheduler =>
                        {
                            Some(schedule_in_flight_key(&signal.source_id, &pid))
                        }
                        _ => None,
                    };
                    let builder_q_req_id = match &trigger {
                        ProjectFloorTrigger::BuilderQuestionRequested { request_id, .. } => {
                            Some(request_id.clone())
                        }
                        _ => None,
                    };
                    tokio::spawn(async move {
                        let _ = org_clone
                            .handle_trigger(trigger, &reg_clone, &ev_tx_clone)
                            .await;
                        if let Some(req_id) = builder_q_req_id {
                            // Fail-safe: if the PM turn finished/errored without resolving or
                            // proxying the builder's blocking question, surface it directly to the
                            // user in Chat so the coding builder never deadlocks.
                            rt_after
                                .ensure_builder_question_proxied_if_still_triaging(&req_id)
                                .await;
                        }
                        if let Some(key) = sched_signal_key {
                            in_flight_clone.lock().await.remove(&key);
                        }
                    });
                }
            }));
        }

        // 2. Floor CategorizerEvent -> VizTelemetry (Studio only) + ChatActivityChanged.
        {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                while let Ok(ev) = floor_events_rx.recv().await {
                    rt.forward_categorizer_event(ev);
                }
            }));
        }

        // 3. Builder CanonicalThreadEvent -> TrackedThread + Builder topic events + AgentSettled/Error triggers.
        {
            let mut worker_rx = self.workers().subscribe();
            let rt = self.clone();
            let fast_events_tx = floor_events_tx.clone();
            tasks.push(tokio::spawn(async move {
                let mut error_deduper = BuilderErrorDeduper::default();
                while let Ok(ev) = worker_rx.recv().await {
                    match ev {
                        CanonicalThreadEvent::ThreadStarted {
                            project_id,
                            thread_id,
                            worker_id,
                            harness_kind,
                            model,
                            requested_model,
                            session_ref,
                        } => {
                            let canonical_wid = if worker_id.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                worker_id.clone()
                            };
                            let live_snap = rt
                                .workers()
                                .thread_snapshot(&project_id, &worker_id, harness_kind)
                                .await
                                .ok()
                                .flatten();
                            let is_live_busy = live_snap.as_ref().is_some_and(|s| s.is_busy);
                            let live_turn_id = live_snap.as_ref().and_then(|s| s.active_turn_id.clone());
                            let live_backoff = live_snap.as_ref().and_then(|s| s.provider_backoff.clone());
                            let live_paired = live_snap.as_ref().and_then(|s| s.paired_state.clone());
                            let effective_perms =
                                live_snap.and_then(|s| s.effective_permissions);
                            let mut t = TrackedThread::new_managed(
                                thread_id.clone(),
                                project_id.clone(),
                                canonical_wid.clone(),
                                harness_kind,
                                session_ref,
                                model.clone(),
                            );
                            t.requested_model = requested_model.clone().or(t.requested_model);
                            t.effective_permissions = effective_perms.clone();
                            t.active_turn_id = live_turn_id.clone();
                            t.provider_backoff = live_backoff.clone();
                            t.paired_state = live_paired;
                            if is_live_busy {
                                t.status = if live_backoff.is_some() {
                                    ThreadStatus::Waiting
                                } else {
                                    ThreadStatus::Busy
                                };
                            }
                            let t_json = serde_json::to_value(&t).ok();
                            if rt.leadership.is_writable_leader() {
                                let _ = rt.registry().upsert_thread(t).await;
                                // Keep any open StackLease for this `(worker, harness)` bound to
                                // the authoritative thread_id ONLY when the lease still holds a
                                // placeholder/empty thread_id and the incoming thread_id is not
                                // from an already-closed lease (wi-8).
                                let placeholder_tid = format!("{harness_kind}-{project_id}");
                                let all_leases = rt
                                    .registry()
                                    .list_leases(&project_id, 64)
                                    .await
                                    .unwrap_or_default();
                                let is_closed_thread = all_leases
                                    .iter()
                                    .any(|l| !l.state.is_open() && l.thread_id == thread_id);
                                if !is_closed_thread
                                    && let Some(mut lease) = all_leases.into_iter().find(|l| {
                                        l.state.is_open()
                                            && l.harness_kind == harness_kind
                                            && rt.worker_ids_match(&l.worker_id, &canonical_wid)
                                    })
                                    && lease.thread_id != thread_id
                                    && (lease.thread_id.is_empty()
                                        || lease.thread_id == placeholder_tid)
                                {
                                    lease.thread_id = thread_id.clone();
                                    lease.updated_at = chrono::Utc::now();
                                    let _ = rt.registry().upsert_lease(lease).await;
                                }
                            } else {
                                // Executing follower persists local thread status without mutating replicated leases.
                                let _ = rt.registry().store().upsert_thread(&t).await;
                            }
                            let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: canonical_wid.to_string(),
                                harness: harness_kind.to_string(),
                                model,
                                requested_model,
                                effective_access: effective_perms
                                    .as_ref()
                                    .map(|p| p.effective_access.as_str().to_string()),
                                effective_sandbox: effective_perms
                                    .as_ref()
                                    .map(|p| p.sandbox_mode.clone())
                                    .filter(|s| !s.is_empty()),
                                status: if !is_live_busy {
                                    "idle".to_string()
                                } else if live_backoff.is_some() {
                                    "waiting".to_string()
                                } else {
                                    "busy".to_string()
                                },
                                active_tool: None,
                                active_turn_id: live_turn_id,
                                provider_backoff: live_backoff
                                    .as_ref()
                                    .map(Self::provider_backoff_to_dto),
                                rolling_summary: String::new(),
                                thread_json: t_json,
                            });
                        }
                        CanonicalThreadEvent::TurnStarted {
                            project_id,
                            thread_id,
                        } => {
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            let canonical_wid = if wid.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                wid.clone()
                            };
                            let live_snap = rt
                                .workers()
                                .thread_snapshot(&project_id, &wid, harness)
                                .await
                                .ok()
                                .flatten();
                            let existing_active_work_ids: Vec<WorkItemId> = rt
                                .registry()
                                .list_threads(&project_id)
                                .await
                                .ok()
                                .and_then(|list| {
                                    list.into_iter().find(|t| {
                                        t.thread_id == thread_id
                                            || (t.harness_kind == harness
                                                && (t.worker_id == wid
                                                    || t.worker_id == canonical_wid))
                                    })
                                })
                                .map(|t| t.active_work_ids)
                                .unwrap_or_default();
                            let mut persisted_thread = match &live_snap {
                                Some(s) => {
                                    let mut t = TrackedThread::new_managed(
                                        s.thread_id.clone(),
                                        project_id.clone(),
                                        canonical_wid.clone(),
                                        s.harness_kind,
                                        s.session_ref.clone(),
                                        s.model.clone(),
                                    );
                                    t.requested_model = s.requested_model.clone();
                                    t.effective_permissions = s.effective_permissions.clone();
                                    t.rolling_summary = s.rolling_summary.clone();
                                    t.active_turn_id = s.active_turn_id.clone();
                                    t.provider_backoff = s.provider_backoff.clone();
                                    t.paired_state = s.paired_state.clone();
                                    t.active_work_ids = existing_active_work_ids;
                                    t
                                }
                                None => rt
                                    .registry()
                                    .list_threads(&project_id)
                                    .await
                                    .ok()
                                    .and_then(|list| {
                                        list.into_iter().find(|t| {
                                            t.thread_id == thread_id
                                                || (t.harness_kind == harness
                                                    && (t.worker_id == wid
                                                        || t.worker_id == canonical_wid))
                                        })
                                    })
                                    .unwrap_or_else(|| {
                                        TrackedThread::new_managed(
                                            thread_id.clone(),
                                            project_id.clone(),
                                            canonical_wid.clone(),
                                            harness,
                                            "",
                                            String::new(),
                                        )
                                    }),
                            };
                            persisted_thread.worker_id = canonical_wid.clone();
                            persisted_thread.status = if persisted_thread.provider_backoff.is_some() {
                                ThreadStatus::Waiting
                            } else {
                                ThreadStatus::Busy
                            };
                            persisted_thread.updated_at = Utc::now();
                            let t_json = serde_json::to_value(&persisted_thread).ok();
                            // AA-004: Always persist Busy/Waiting status on the executing node (Leader or Follower).
                            if rt.leadership.is_writable_leader() {
                                let _ = rt.registry().upsert_thread(persisted_thread.clone()).await;
                            } else {
                                let _ = rt.registry().store().upsert_thread(&persisted_thread).await;
                            }
                            let (model, requested_model, effective_access, effective_sandbox) = (
                                persisted_thread.model,
                                persisted_thread.requested_model,
                                persisted_thread
                                    .effective_permissions
                                    .as_ref()
                                    .map(|p| p.effective_access.as_str().to_string()),
                                persisted_thread
                                    .effective_permissions
                                    .as_ref()
                                    .map(|p| p.sandbox_mode.clone())
                                    .filter(|m| !m.is_empty()),
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: canonical_wid.to_string(),
                                harness: harness.to_string(),
                                model,
                                requested_model,
                                effective_access,
                                effective_sandbox,
                                status: if persisted_thread.provider_backoff.is_some() {
                                    "waiting".to_string()
                                } else {
                                    "busy".to_string()
                                },
                                active_tool: persisted_thread.active_tool,
                                active_turn_id: persisted_thread.active_turn_id,
                                provider_backoff: persisted_thread
                                    .provider_backoff
                                    .as_ref()
                                    .map(Self::provider_backoff_to_dto),
                                rolling_summary: persisted_thread.rolling_summary,
                                thread_json: t_json,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoff {
                            project_id,
                            thread_id,
                            backoff,
                        } => {
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            let canonical_wid = if wid.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                wid.clone()
                            };
                            let mut persisted_thread = rt
                                .registry()
                                .store()
                                .list_threads(&project_id)
                                .await
                                .ok()
                                .and_then(|list| {
                                    list.into_iter().find(|t| {
                                        t.thread_id == thread_id
                                            || (t.harness_kind == harness
                                                && (t.worker_id == wid
                                                    || t.worker_id == canonical_wid))
                                    })
                                })
                                .unwrap_or_else(|| {
                                    TrackedThread::new_managed(
                                        thread_id.clone(),
                                        project_id.clone(),
                                        canonical_wid.clone(),
                                        harness,
                                        "",
                                        String::new(),
                                    )
                                });
                            persisted_thread.worker_id = canonical_wid.clone();
                            persisted_thread.status = ThreadStatus::Waiting;
                            persisted_thread.provider_backoff = Some(backoff.clone());
                            persisted_thread.updated_at = Utc::now();
                            let t_json = serde_json::to_value(&persisted_thread).ok();
                            if rt.leadership.is_writable_leader() {
                                let _ = rt.registry().upsert_thread(persisted_thread.clone()).await;
                            } else {
                                let _ = rt.registry().store().upsert_thread(&persisted_thread).await;
                            }
                            // ANV-19: Automatically capture a checkpoint on provider quota/rate-limit
                            // backoff so another supported agent/harness can continue seamlessly.
                            if rt.leadership.is_writable_leader() {
                                let _ = rt
                                    .capture_execution_checkpoint(
                                        project_id.as_str(),
                                        Some(&thread_id),
                                        "quota_exhausted",
                                    )
                                    .await;
                            }
                            let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: canonical_wid.to_string(),
                                harness: harness.to_string(),
                                model: persisted_thread.model,
                                requested_model: persisted_thread.requested_model,
                                effective_access: persisted_thread
                                    .effective_permissions
                                    .as_ref()
                                    .map(|p| p.effective_access.as_str().to_string()),
                                effective_sandbox: persisted_thread
                                    .effective_permissions
                                    .as_ref()
                                    .map(|p| p.sandbox_mode.clone())
                                    .filter(|m| !m.is_empty()),
                                status: "waiting".to_string(),
                                active_tool: persisted_thread.active_tool,
                                active_turn_id: persisted_thread.active_turn_id,
                                provider_backoff: Some(Self::provider_backoff_to_dto(&backoff)),
                                rolling_summary: persisted_thread.rolling_summary,
                                thread_json: t_json,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoffCleared {
                            project_id,
                            thread_id,
                        } => {
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            let canonical_wid = if wid.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                wid.clone()
                            };
                            if let Some(mut persisted_thread) = rt
                                .registry()
                                .store()
                                .list_threads(&project_id)
                                .await
                                .ok()
                                .and_then(|list| {
                                    list.into_iter().find(|t| {
                                        t.thread_id == thread_id
                                            || (t.harness_kind == harness
                                                && (t.worker_id == wid
                                                    || t.worker_id == canonical_wid))
                                    })
                                })
                            {
                                persisted_thread.worker_id = canonical_wid.clone();
                                if persisted_thread.status == ThreadStatus::Waiting {
                                    persisted_thread.status = ThreadStatus::Busy;
                                }
                                persisted_thread.provider_backoff = None;
                                persisted_thread.updated_at = Utc::now();
                                let t_json = serde_json::to_value(&persisted_thread).ok();
                                let status_str =
                                    format!("{:?}", persisted_thread.status).to_lowercase();
                                if rt.leadership.is_writable_leader() {
                                    let _ = rt
                                        .registry()
                                        .upsert_thread(persisted_thread.clone())
                                        .await;
                                } else {
                                    let _ = rt
                                        .registry()
                                        .store()
                                        .upsert_thread(&persisted_thread)
                                        .await;
                                }
                                let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                    project_id: project_id.to_string(),
                                    thread_id,
                                    worker_id: canonical_wid.to_string(),
                                    harness: harness.to_string(),
                                    model: persisted_thread.model,
                                    requested_model: persisted_thread.requested_model,
                                    effective_access: persisted_thread
                                        .effective_permissions
                                        .as_ref()
                                        .map(|p| p.effective_access.as_str().to_string()),
                                    effective_sandbox: persisted_thread
                                        .effective_permissions
                                        .as_ref()
                                        .map(|p| p.sandbox_mode.clone())
                                        .filter(|m| !m.is_empty()),
                                    status: status_str,
                                    active_tool: persisted_thread.active_tool,
                                    active_turn_id: persisted_thread.active_turn_id,
                                    provider_backoff: None,
                                    rolling_summary: persisted_thread.rolling_summary,
                                    thread_json: t_json,
                                });
                            }
                        }
                        CanonicalThreadEvent::ToolStarted {
                            project_id,
                            thread_id,
                            tool_call_id,
                            tool_name,
                            args_summary,
                        } => {
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            rt.record_builder_span_tool(
                                project_id.as_str(),
                                &harness.to_string(),
                                &tool_call_id,
                                &tool_name,
                                "started",
                                false,
                                &args_summary,
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderToolActivity {
                                project_id: project_id.to_string(),
                                thread_id: thread_id.clone(),
                                tool_call_id,
                                tool_name,
                                phase: "started".to_string(),
                                is_error: false,
                                summary: args_summary,
                            });
                            if harness.is_master()
                                && let Ok(Some(snap)) =
                                    rt.workers().thread_snapshot(&project_id, &wid, harness).await
                            {
                                let canonical_wid = if wid.is_local() {
                                    WorkerId::new(rt.identity.node_id.as_str())
                                } else {
                                    wid.clone()
                                };
                                let mut t = TrackedThread::new_managed(
                                    snap.thread_id.clone(),
                                    project_id.clone(),
                                    canonical_wid.clone(),
                                    snap.harness_kind,
                                    snap.session_ref.clone(),
                                    snap.model.clone(),
                                );
                                t.requested_model = snap.requested_model.clone();
                                t.effective_permissions = snap.effective_permissions.clone();
                                t.status = if snap.provider_backoff.is_some() {
                                    ThreadStatus::Waiting
                                } else if snap.is_busy {
                                    ThreadStatus::Busy
                                } else {
                                    ThreadStatus::Idle
                                };
                                t.active_tool = snap.active_tool.clone();
                                t.active_turn_id = snap.active_turn_id.clone();
                                t.provider_backoff = snap.provider_backoff.clone();
                                t.paired_state = snap.paired_state.clone();
                                t.rolling_summary = snap.rolling_summary.clone();
                                let t_json = serde_json::to_value(&t).ok();
                                let _ = rt.registry().store().upsert_thread(&t).await;
                                let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                    project_id: project_id.to_string(),
                                    thread_id: snap.thread_id,
                                    worker_id: canonical_wid.to_string(),
                                    harness: harness.to_string(),
                                    model: snap.model,
                                    requested_model: snap.requested_model,
                                    effective_access: snap
                                        .effective_permissions
                                        .as_ref()
                                        .map(|p| p.effective_access.as_str().to_string()),
                                    effective_sandbox: snap
                                        .effective_permissions
                                        .as_ref()
                                        .map(|p| p.sandbox_mode.clone())
                                        .filter(|s| !s.is_empty()),
                                    status: t.status.as_str().to_string(),
                                    active_tool: snap.active_tool,
                                    active_turn_id: snap.active_turn_id,
                                    provider_backoff: snap
                                        .provider_backoff
                                        .as_ref()
                                        .map(Self::provider_backoff_to_dto),
                                    rolling_summary: snap.rolling_summary,
                                    thread_json: t_json,
                                });
                            }
                        }
                        CanonicalThreadEvent::ToolFinished {
                            project_id,
                            thread_id,
                            tool_call_id,
                            tool_name,
                            is_error,
                            result_summary,
                        } => {
                            let (_, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            rt.record_builder_span_tool(
                                project_id.as_str(),
                                &harness.to_string(),
                                &tool_call_id,
                                &tool_name,
                                "finished",
                                is_error,
                                &result_summary,
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderToolActivity {
                                project_id: project_id.to_string(),
                                thread_id,
                                tool_call_id,
                                tool_name,
                                phase: "finished".to_string(),
                                is_error,
                                summary: result_summary,
                            });
                        }
                        CanonicalThreadEvent::PlanUpdated {
                            project_id,
                            thread_id,
                            items,
                        } => {
                            let _ = rt.emit_event(DaemonEvent::BuilderPlanUpdated {
                                project_id: project_id.to_string(),
                                thread_id,
                                items,
                            });
                        }
                        CanonicalThreadEvent::ReasoningUpdated {
                            project_id,
                            thread_id,
                            summary,
                            is_final,
                        } => {
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            rt.record_builder_span_reasoning(
                                project_id.as_str(),
                                &harness.to_string(),
                                &summary,
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderReasoningUpdated {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: wid.to_string(),
                                harness: harness.to_string(),
                                summary,
                                is_final,
                            });
                        }
                        CanonicalThreadEvent::TokenUsageReported {
                            project_id,
                            thread_id,
                            worker_id,
                            harness_kind,
                            model,
                            input_tokens,
                            output_tokens,
                            cached_input_tokens,
                        } => {
                            rt.record_builder_span_tokens(
                                project_id.as_str(),
                                &harness_kind.to_string(),
                                &model,
                                input_tokens,
                                output_tokens,
                                cached_input_tokens,
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderTokenUsage {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: worker_id.to_string(),
                                harness: harness_kind.to_string(),
                                model,
                                input_tokens,
                                output_tokens,
                                cached_input_tokens,
                            });
                        }
                        CanonicalThreadEvent::AgentSettled {
                            project_id,
                            thread_id,
                            aborted,
                            last_assistant_text,
                        } => {
                            let settled_started_at = std::time::Instant::now();
                            let is_leader = rt.leadership.is_writable_leader();
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            let canonical_wid = if wid.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                wid.clone()
                            };
                            // wi-8: Fence delayed AgentSettled from released/displaced executions
                            // before draining live deltas, mutating TrackedThread/spans, or
                            // triggering fast-dispatch / PM checkpoints.
                            if rt
                                .is_stale_worker_thread_event(
                                    &project_id,
                                    &thread_id,
                                    &canonical_wid,
                                    harness,
                                )
                                .await
                            {
                                tracing::debug!(
                                    project_id = %project_id,
                                    thread_id = %thread_id,
                                    harness = %harness,
                                    "fenced stale AgentSettled event from released/displaced worker thread"
                                );
                                continue;
                            }
                            // AA-003: ONLY the writable Leader calls destructive `take_delta_since_last_check`
                            // so executing Followers never starve the Leader's remote delta fetch!
                            let snap_and_delta = if is_leader {
                                rt.workers()
                                    .take_delta_since_last_check(&project_id, &wid, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .filter(|(_, s)| {
                                        s.thread_id.is_empty() || s.thread_id == thread_id
                                    })
                            } else {
                                rt.workers()
                                    .thread_snapshot(&project_id, &wid, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .filter(|s| s.thread_id.is_empty() || s.thread_id == thread_id)
                                    .map(|s| (String::new(), s))
                            };
                            let (delta_text, settled_model, settled_req_model, settled_perms, settled_thread_json) =
                                match snap_and_delta {
                                    Some((delta, snap)) => {
                                        let m = snap.model.clone();
                                        let rm = snap.requested_model.clone();
                                        let ep = snap.effective_permissions.clone();
                                        let mut t = TrackedThread::new_managed(
                                            snap.thread_id,
                                            project_id.clone(),
                                            canonical_wid.clone(),
                                            snap.harness_kind,
                                            snap.session_ref,
                                            snap.model,
                                        );
                                        t.requested_model = rm.clone();
                                        t.effective_permissions = ep.clone();
                                        t.status = ThreadStatus::Idle;
                                        t.active_turn_id = None;
                                        t.provider_backoff = None;
                                        t.paired_state = snap.paired_state;
                                        t.rolling_summary = snap.rolling_summary;
                                        let tj = serde_json::to_value(&t).ok();
                                        if is_leader {
                                            let _ = rt.registry().upsert_thread(t).await;
                                        } else {
                                            let _ = rt.registry().store().upsert_thread(&t).await;
                                        }
                                        (delta, m, rm, ep, tj)
                                    }
                                    None => {
                                        // AA-004: Always transition existing DB thread row back to Idle even
                                        // when the subprocess was already removed (abort / shutdown / RPC error).
                                        let mut t = rt
                                            .registry()
                                            .list_threads(&project_id)
                                            .await
                                            .ok()
                                            .and_then(|threads| {
                                                threads
                                                    .into_iter()
                                                    .find(|t| t.thread_id == thread_id)
                                            })
                                            .unwrap_or_else(|| {
                                                TrackedThread::new_managed(
                                                    thread_id.clone(),
                                                    project_id.clone(),
                                                    canonical_wid.clone(),
                                                    harness,
                                                    "",
                                                    String::new(),
                                                )
                                            });
                                        let m = t.model.clone();
                                        let rm = t.requested_model.clone();
                                        let ep = t.effective_permissions.clone();
                                        t.worker_id = canonical_wid.clone();
                                        t.status = ThreadStatus::Idle;
                                        t.active_turn_id = None;
                                        t.provider_backoff = None;
                                        if let Some(ref txt) = last_assistant_text
                                            && !txt.trim().is_empty()
                                        {
                                            t.rolling_summary = txt.clone();
                                        }
                                        t.updated_at = Utc::now();
                                        let tj = serde_json::to_value(&t).ok();
                                        if is_leader {
                                            let _ = rt.registry().upsert_thread(t).await;
                                        } else {
                                            let _ = rt.registry().store().upsert_thread(&t).await;
                                        }
                                        (
                                            last_assistant_text.clone().unwrap_or_default(),
                                            m,
                                            rm,
                                            ep,
                                            tj,
                                        )
                                    }
                                };

                            if !aborted && is_leader {
                                let is_paused = rt
                                    .registry()
                                    .get_project(&project_id)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|p| p.properties.builder_paused);
                                let blocks_auto = rt
                                    .registry()
                                    .get_active_lease_for_harness(&project_id, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|l| l.state.blocks_auto_dispatch());
                                if !is_paused && !blocks_auto {
                                    let has_pending_questions = rt
                                        .pending_builder_questions
                                        .lock()
                                        .await
                                        .values()
                                        .any(|q| q.project_id == project_id);
                                    let has_sync_conflicts = rt
                                        .workspace_sync_conflicts
                                        .read()
                                        .map(|m| {
                                            m.values()
                                                .any(|c| c.project_id == project_id.as_str())
                                        })
                                        .unwrap_or(false);
                                    let settled_text_for_fast = if delta_text.trim().is_empty() {
                                        last_assistant_text.as_deref().unwrap_or("")
                                    } else {
                                        delta_text.as_str()
                                    };
                                    // ANV-14: Finish the settled builder's execution span BEFORE
                                    // `try_fast_dispatch_next_queued_item` emits a new `FeederDispatched`
                                    // span, preventing the fast-dispatch race from overwriting & closing
                                    // the follow-up builder's active span.
                                    rt.finish_builder_span(
                                        project_id.as_str(),
                                        &harness.to_string(),
                                        &settled_model,
                                        settled_req_model.clone(),
                                        if aborted { "aborted" } else { "completed" },
                                        last_assistant_text.clone().unwrap_or_default(),
                                        None,
                                    );
                                    // AA-013: Deterministic zero-LLM post-settlement follow-up
                                    // dispatcher — immediately claims & dispatches the next
                                    // eligible queued item in <100ms while preserving strict
                                    // same-project serialization and `depends_on` ordering.
                                    // Skip fast-dispatch whenever the builder explicitly handed
                                    // off a PM-only action (e.g. `coordinate_worktrees` removal).
                                    let needs_pm_action =
                                        settlement_requests_pm_action(settled_text_for_fast);
                                    if !needs_pm_action
                                        && let Some(outcome) =
                                            anvil_project_manager::try_fast_dispatch_next_queued_item(
                                                &rt.registry(),
                                                &rt.workers(),
                                                &fast_events_tx,
                                                &project_id,
                                                harness,
                                                &thread_id,
                                                settled_text_for_fast,
                                                settled_started_at,
                                                has_pending_questions,
                                                has_sync_conflicts,
                                            )
                                            .await
                                    {
                                        let latency_dto = anvil_protocol::WorkLatencyMetricsDto {
                                            queue_wait_ms: outcome.queue_wait_ms,
                                            planning_ms: 0,
                                            dispatch_ms: outcome.dispatch_ms,
                                            harness_startup_ms: 0,
                                            settlement_ms: outcome.settlement_ms,
                                            followup_dispatch_ms: Some(outcome.followup_dispatch_ms),
                                            total_ms: outcome.followup_dispatch_ms,
                                            deterministic_fast_path: true,
                                        };
                                        let _ = fast_events_tx.send(
                                            CategorizerEvent::ContextMeasured {
                                                call_id: format!(
                                                    "fast-dispatch-{}-{}",
                                                    project_id,
                                                    outcome.dispatched_work_id
                                                ),
                                                lane: outcome.harness.as_str().to_string(),
                                                project_id: Some(project_id.to_string()),
                                                cached_input_tokens: 0,
                                                uncached_input_tokens: 0,
                                                context_report_json: None,
                                                latency_json: serde_json::to_value(&latency_dto)
                                                    .ok(),
                                            },
                                        );
                                        if !outcome.settled_work_ids.is_empty() {
                                            let files_note = if outcome.files_modified.is_empty() {
                                                String::new()
                                            } else {
                                                format!(
                                                    " ({} file(s) modified)",
                                                    outcome.files_modified.len()
                                                )
                                            };
                                            let msg = format!(
                                                "Completed {} on `{}`{files_note}; immediately dispatched follow-up `{}` ({}) in {}ms (deterministic fast-path).",
                                                outcome.settled_work_ids.join(", "),
                                                outcome.executing_node,
                                                outcome.dispatched_work_id,
                                                outcome.dispatched_title,
                                                outcome.followup_dispatch_ms
                                            );
                                            let _ = rt
                                                .outbound_bus()
                                                .publish(
                                                    OutboundItem::result(
                                                        format!("project:{project_id}"),
                                                        msg,
                                                    )
                                                    .with_lane("project")
                                                    .with_project(project_id.to_string())
                                                    .with_title(format!(
                                                        "Completed & Dispatched Next on {}",
                                                        outcome.executing_node
                                                    ))
                                                    .with_receipt_hint(
                                                        anvil_categorizer::StackReceiptHint {
                                                            project_id: project_id.to_string(),
                                                            work_ids: outcome.settled_work_ids,
                                                            action: anvil_categorizer::ReceiptActionKind::Completed,
                                                        },
                                                    ),
                                                )
                                                .await;
                                        }
                                    } else {
                                        // AA-015 / Cross-Node #7 / Cross-Node #8:
                                        // Capture live baseline-aware workspace diff on the ACTUAL executing
                                        // worker & worktree for ALL work items claimed by this builder's lease,
                                        // and embed the pre-captured diff summary into `delta_text` so the PM
                                        // does not need to burn an extra `inspect_workspace_diff` turn!
                                        let mut enriched_delta = delta_text;
                                        if let Ok(Some(proj)) =
                                            rt.registry().get_project(&project_id).await
                                            && let Some(binding) =
                                                proj.properties.git_repo.as_acquired()
                                            && let Ok(stack) =
                                                rt.registry().project_stack(&project_id).await
                                        {
                                            let leases = rt
                                                .registry()
                                                .list_leases(&project_id, 12)
                                                .await
                                                .unwrap_or_default();
                                            let placeholder_tid = format!("{harness}-{project_id}");
                                            let matched_lease = leases
                                                .iter()
                                                .find(|l| {
                                                    l.harness_kind == harness
                                                        && l.state.is_open()
                                                        && (l.thread_id == thread_id
                                                            || l.thread_id.is_empty()
                                                            || l.thread_id == placeholder_tid)
                                                });
                                            let exec_worker = matched_lease
                                                .map(|l| l.worker_id.clone())
                                                .unwrap_or_else(|| canonical_wid.clone());
                                            let exec_path = matched_lease
                                                .and_then(|l| l.worktree_path.as_deref())
                                                .or_else(|| {
                                                    proj.properties
                                                        .replica_for_worker(exec_worker.as_str())
                                                        .map(|r| r.path.as_str())
                                                })
                                                .unwrap_or(binding.path.as_str());
                                            let baseline = matched_lease
                                                .and_then(|l| l.baseline_git_head.as_deref());
                                            let mut target_ids: Vec<WorkItemId> = matched_lease
                                                .map(|l| l.claimed_work_ids.clone())
                                                .unwrap_or_default();
                                            if target_ids.is_empty() {
                                                target_ids = stack
                                                    .all_active()
                                                    .into_iter()
                                                    .filter(|w| {
                                                        w.assigned_thread_id
                                                            .as_deref()
                                                            .is_none_or(|assigned| {
                                                                assigned.is_empty()
                                                                    || assigned == thread_id
                                                            })
                                                    })
                                                    .map(|w| w.id.clone())
                                                    .collect();
                                            }
                                            if !target_ids.is_empty() {
                                                let (_, diff_snippet) = anvil_project_manager::capture_settlement_workspace_evidence_with_baseline(
                                                    &rt.registry(),
                                                    &rt.workers(),
                                                    &project_id,
                                                    &exec_worker,
                                                    harness,
                                                    exec_path,
                                                    &target_ids,
                                                    Some(thread_id.as_str()),
                                                    baseline,
                                                )
                                                .await;
                                                if let Some(snippet) = diff_snippet {
                                                    if !enriched_delta.is_empty() {
                                                        enriched_delta.push_str("\n\n");
                                                    }
                                                    enriched_delta.push_str(&snippet);
                                                }
                                            }
                                        }
                                        let _ = rt.floor_tx().send(
                                            ProjectFloorTrigger::ThreadCheckpoint {
                                                project_id: project_id.clone(),
                                                reason: format!("agent_settled:{harness}"),
                                                delta_text: enriched_delta,
                                            },
                                        );
                                    }
                                }
                            }

                            // Fallback: finish span if the fast-dispatch branch didn't run (e.g., aborted or skipped).
                            rt.finish_builder_span(
                                project_id.as_str(),
                                &harness.to_string(),
                                &settled_model,
                                settled_req_model.clone(),
                                if aborted { "aborted" } else { "completed" },
                                last_assistant_text.clone().unwrap_or_default(),
                                None,
                            );
                            let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                project_id: project_id.to_string(),
                                thread_id,
                                worker_id: canonical_wid.to_string(),
                                harness: harness.to_string(),
                                model: settled_model,
                                requested_model: settled_req_model,
                                effective_access: settled_perms
                                    .as_ref()
                                    .map(|p| p.effective_access.as_str().to_string()),
                                effective_sandbox: settled_perms
                                    .as_ref()
                                    .map(|p| p.sandbox_mode.clone())
                                    .filter(|s| !s.is_empty()),
                                status: "idle".to_string(),
                                active_tool: None,
                                active_turn_id: None,
                                provider_backoff: None,
                                rolling_summary: last_assistant_text.unwrap_or_default(),
                                thread_json: settled_thread_json,
                            });
                        }
                        CanonicalThreadEvent::UserInputRequested {
                            project_id,
                            thread_id,
                            worker_id,
                            harness_kind,
                            request_id,
                            title,
                            questions,
                        } => {
                            if rt.leadership.is_writable_leader() {
                                rt.handle_builder_user_input_requested(
                                    project_id,
                                    thread_id,
                                    worker_id,
                                    harness_kind,
                                    request_id,
                                    title,
                                    questions,
                                    has_project_organizer,
                                )
                                .await;
                            }
                        }
                        CanonicalThreadEvent::UserInputResolved {
                            request_id,
                            ..
                        } => {
                            rt.pending_builder_questions.lock().await.remove(&request_id);
                        }
                        CanonicalThreadEvent::Error {
                            project_id,
                            thread_id,
                            message,
                        } => {
                            let is_leader = rt.leadership.is_writable_leader();
                            let (wid, harness) = rt
                                .resolve_thread_worker_and_harness(&project_id, &thread_id)
                                .await;
                            let canonical_wid = if wid.is_local() {
                                WorkerId::new(rt.identity.node_id.as_str())
                            } else {
                                wid.clone()
                            };
                            // wi-8: Fence delayed Error events from released/displaced executions
                            // before draining live deltas, marking TrackedThread/spans failed,
                            // capturing checkpoints, or waking the PM / error-loop guard.
                            if rt
                                .is_stale_worker_thread_event(
                                    &project_id,
                                    &thread_id,
                                    &canonical_wid,
                                    harness,
                                )
                                .await
                            {
                                tracing::debug!(
                                    project_id = %project_id,
                                    thread_id = %thread_id,
                                    harness = %harness,
                                    "fenced stale Error event from released/displaced worker thread"
                                );
                                continue;
                            }
                            let err_snap_and_delta = if is_leader {
                                rt.workers()
                                    .take_delta_since_last_check(&project_id, &wid, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .filter(|(_, s)| {
                                        s.thread_id.is_empty() || s.thread_id == thread_id
                                    })
                            } else {
                                rt.workers()
                                    .thread_snapshot(&project_id, &wid, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .filter(|s| s.thread_id.is_empty() || s.thread_id == thread_id)
                                    .map(|s| (String::new(), s))
                            };
                            let (drained_delta, err_model, err_req_model, err_perms, err_thread_json) =
                                match err_snap_and_delta {
                                    Some((delta, snap)) => {
                                        let m = snap.model.clone();
                                        let rm = snap.requested_model.clone();
                                        let ep = snap.effective_permissions.clone();
                                        let mut t = TrackedThread::new_managed(
                                            snap.thread_id,
                                            project_id.clone(),
                                            canonical_wid.clone(),
                                            snap.harness_kind,
                                            snap.session_ref,
                                            snap.model,
                                        );
                                        t.requested_model = rm.clone();
                                        t.effective_permissions = ep.clone();
                                        t.status = ThreadStatus::Error;
                                        t.active_turn_id = None;
                                        t.provider_backoff = None;
                                        t.rolling_summary = message.clone();
                                        let tj = serde_json::to_value(&t).ok();
                                        if is_leader {
                                            let _ = rt.registry().upsert_thread(t).await;
                                        } else {
                                            let _ = rt.registry().store().upsert_thread(&t).await;
                                        }
                                        (delta, m, rm, ep, tj)
                                    }
                                    None => {
                                        let mut t = rt
                                            .registry()
                                            .list_threads(&project_id)
                                            .await
                                            .ok()
                                            .and_then(|threads| {
                                                threads
                                                    .into_iter()
                                                    .find(|t| t.thread_id == thread_id)
                                            })
                                            .unwrap_or_else(|| {
                                                TrackedThread::new_managed(
                                                    thread_id.clone(),
                                                    project_id.clone(),
                                                    canonical_wid.clone(),
                                                    harness,
                                                    "",
                                                    String::new(),
                                                )
                                            });
                                        let m = t.model.clone();
                                        let rm = t.requested_model.clone();
                                        let ep = t.effective_permissions.clone();
                                        t.worker_id = canonical_wid.clone();
                                        t.status = ThreadStatus::Error;
                                        t.active_turn_id = None;
                                        t.provider_backoff = None;
                                        t.rolling_summary = message.clone();
                                        t.updated_at = Utc::now();
                                        let tj = serde_json::to_value(&t).ok();
                                        if is_leader {
                                            let _ = rt.registry().upsert_thread(t).await;
                                        } else {
                                            let _ = rt.registry().store().upsert_thread(&t).await;
                                        }
                                        (String::new(), m, rm, ep, tj)
                                    }
                                };

                            rt.finish_builder_span(
                                project_id.as_str(),
                                &harness.to_string(),
                                &err_model,
                                err_req_model.clone(),
                                "failed",
                                drained_delta.clone(),
                                Some(message.clone()),
                            );
                            if is_leader {
                                let _ = rt
                                    .capture_execution_checkpoint(
                                        project_id.as_str(),
                                        Some(&thread_id),
                                        "worker_error",
                                    )
                                    .await;
                            }
                            let _ = rt.emit_event(DaemonEvent::BuilderThreadChanged {
                                project_id: project_id.to_string(),
                                thread_id: thread_id.clone(),
                                worker_id: canonical_wid.to_string(),
                                harness: harness.to_string(),
                                model: err_model,
                                requested_model: err_req_model,
                                effective_access: err_perms
                                    .as_ref()
                                    .map(|p| p.effective_access.as_str().to_string()),
                                effective_sandbox: err_perms
                                    .as_ref()
                                    .map(|p| p.sandbox_mode.clone())
                                    .filter(|s| !s.is_empty()),
                                status: "error".to_string(),
                                active_tool: None,
                                active_turn_id: None,
                                provider_backoff: None,
                                rolling_summary: message.clone(),
                                thread_json: err_thread_json,
                            });

                            if rt.leadership.is_writable_leader()
                                && error_deduper.should_wake(&project_id, &thread_id, &message)
                            {
                                let is_paused = rt
                                    .registry()
                                    .get_project(&project_id)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|p| p.properties.builder_paused);
                                let blocks_auto = rt
                                    .registry()
                                    .get_active_lease_for_harness(&project_id, harness)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|l| l.state.blocks_auto_dispatch());
                                if !is_paused && !blocks_auto {
                                    let delta_text = if drained_delta.trim().is_empty() {
                                        format!(
                                            "Builder `{harness}` on worker `{wid}` (thread `{thread_id}`) failed with runtime error:\n{message}"
                                        )
                                    } else {
                                        format!(
                                            "Builder `{harness}` on worker `{wid}` (thread `{thread_id}`) failed with runtime error:\n{message}\n\nRecent thread delta:\n{}",
                                            drained_delta.trim()
                                        )
                                    };
                                    let _ = rt.floor_tx().send(ProjectFloorTrigger::ThreadCheckpoint {
                                        project_id: project_id.clone(),
                                        reason: format!("builder_error:{harness}"),
                                        delta_text,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }));
        }

        // 4. Periodic progress checkpoint tick (leader + online local hosts only).
        if checkpoint_interval_secs > 0 {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval =
                    tokio::time::interval(Duration::from_secs(checkpoint_interval_secs));
                interval.tick().await;
                loop {
                    interval.tick().await;
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let Ok(projects) = rt.registry().list_projects().await else {
                        continue;
                    };
                    for proj in projects {
                        if proj.properties.builder_paused {
                            continue;
                        }
                        let Some(binding) = proj.properties.git_repo.as_acquired() else {
                            continue;
                        };
                        if rt
                            .leadership
                            .workspace_host_status(Some(&binding.worker_id))
                            .is_offline()
                        {
                            continue;
                        }
                        let active_leases = rt
                            .registry()
                            .list_active_leases(&proj.id)
                            .await
                            .unwrap_or_default();
                        let mut harnesses_to_check: Vec<HarnessKind> = active_leases
                            .iter()
                            .filter(|l| !l.state.blocks_auto_dispatch())
                            .map(|l| l.harness_kind)
                            .collect();
                        if harnesses_to_check.is_empty()
                            && active_leases.is_empty()
                        {
                            harnesses_to_check.push(proj.properties.preferred_harness);
                        }
                        harnesses_to_check.sort_by_key(|h| h.as_str());
                        harnesses_to_check.dedup();
                        for harness in harnesses_to_check {
                            if let Ok(Some(snap)) = rt
                                .workers()
                                .thread_snapshot(&proj.id, &binding.worker_id, harness)
                                .await
                                && snap.is_busy
                            {
                                // ANV-19: Capture periodic recovery checkpoint while builder is actively working.
                                let _ = rt
                                    .capture_execution_checkpoint(
                                        proj.id.as_str(),
                                        Some(&snap.thread_id),
                                        "periodic",
                                    )
                                    .await;
                                if let Ok(Some((delta, _))) = rt
                                    .workers()
                                    .take_delta_since_last_check(
                                        &proj.id,
                                        &binding.worker_id,
                                        harness,
                                    )
                                    .await
                                    && anvil_project_manager::should_wake_pm_for_periodic_delta(&delta)
                                {
                                    let _ = rt.floor_tx().send(ProjectFloorTrigger::ThreadCheckpoint {
                                        project_id: proj.id.clone(),
                                        reason: format!("scheduled_tick:{harness}"),
                                        delta_text: delta,
                                    });
                                }
                            }
                        }
                    }
                }
            }));
        }

        // 5. Durable verbatim raw harness event persistence.
        {
            let mut raw_rx = self.workers().subscribe_raw();
            let reg = self.registry().clone();
            tasks.push(tokio::spawn(async move {
                while let Ok(raw) = raw_rx.recv().await {
                    let stack_revision = reg
                        .get_project(&raw.project_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|p| p.stack_revision)
                        .unwrap_or(0);
                    let lease_id = reg
                        .get_active_lease_for_harness(&raw.project_id, raw.harness_kind)
                        .await
                        .ok()
                        .flatten()
                        .or_else(|| None)
                        .map(|l| l.lease_id);
                    let _ = reg
                        .append_harness_event(NewHarnessEvent {
                            project_id: raw.project_id,
                            thread_id: raw.thread_id,
                            worker_id: raw.worker_id,
                            harness_kind: raw.harness_kind,
                            lease_id,
                            stack_revision,
                            event_type: raw.event_type,
                            summary: raw.summary,
                            raw_json: raw.raw_json,
                        })
                        .await;
                }
            }));
        }

        // 6. Global Scheduler: drives ALL durable `ScheduledTask`s (one-shot delays + recurring
        //    intervals) AND any legacy `AgentTrigger::Timer` profiles across all tracked projects,
        //    dispatching Courier packets to target Project Docking Pads or Shared Agent Hall runs!
        {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    ticker.tick().await;
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let now_utc = Utc::now();
                    if let Ok(scheduled) = rt.registry().list_scheduled_tasks(None).await {
                        for mut task in scheduled {
                            if !task.is_due(now_utc) {
                                continue;
                            }
                            let is_interval = matches!(task.schedule, ScheduleKind::Interval { .. });
                            if task.is_system_ops() {
                                let ops_key = schedule_in_flight_key(
                                    &task.id,
                                    &ProjectId::new(SYSTEM_OPS_SCHEDULE_SCOPE),
                                );
                                if is_interval
                                    && rt.in_flight_schedules.lock().await.contains(&ops_key)
                                {
                                    task.advance_after_skip(now_utc);
                                    let _ = rt
                                        .registry()
                                        .upsert_scheduled_task_with_action(
                                            task,
                                            "skipped_in_flight",
                                        )
                                        .await;
                                    continue;
                                }
                                let reason = match task.schedule {
                                    ScheduleKind::OneShot { .. } => {
                                        "scheduled_one_shot".to_string()
                                    }
                                    ScheduleKind::Interval { interval_secs, .. } => {
                                        format!("scheduled_interval:{interval_secs}s")
                                    }
                                };
                                task.advance_after_fire(now_utc);
                                let _ = rt.registry().upsert_scheduled_task(task.clone()).await;
                                let _ = rt
                                    .dispatch_scheduled_system_ops_task(&task, &reason)
                                    .await;
                                continue;
                            }
                            let target_projects = rt.resolve_schedule_target_projects(&task).await;
                            if target_projects.is_empty() {
                                if is_interval && task.is_global() {
                                    task.advance_after_skip(now_utc);
                                    let _ = rt
                                        .registry()
                                        .upsert_scheduled_task_with_action(task, "skipped_unchanged")
                                        .await;
                                }
                                continue;
                            }

                            let mut to_dispatch: Vec<ProjectId> = Vec::new();
                            let mut any_in_flight = false;
                            for target_pid in target_projects {
                                if is_interval {
                                    // Gate 1 (Single-Flight): never overlap a second tick of the same
                                    // recurring task on the same target project while still in flight!
                                    let key = schedule_in_flight_key(&task.id, &target_pid);
                                    if rt.in_flight_schedules.lock().await.contains(&key) {
                                        any_in_flight = true;
                                        continue;
                                    }
                                    // Gate 2 (0-LLM State Change Fingerprint): skip redundant recurring
                                    // ticks cleanly when nothing on this target project changed since
                                    // the last actual fire (zero agent LLM wake, zero PM spam!).
                                    if task.skip_if_unchanged {
                                        let fp = rt
                                            .compute_project_schedule_fingerprint(&target_pid)
                                            .await;
                                        if task.fingerprint_for(target_pid.as_str())
                                            == Some(fp.as_str())
                                        {
                                            continue;
                                        }
                                        task.set_fingerprint_for(target_pid.as_str(), fp);
                                    }
                                }
                                to_dispatch.push(target_pid);
                            }

                            if to_dispatch.is_empty() {
                                if is_interval {
                                    task.advance_after_skip(now_utc);
                                    let skip_action = if any_in_flight {
                                        "skipped_in_flight"
                                    } else {
                                        "skipped_unchanged"
                                    };
                                    let _ = rt
                                        .registry()
                                        .upsert_scheduled_task_with_action(task, skip_action)
                                        .await;
                                }
                                continue;
                            }

                            let reason = match task.schedule {
                                ScheduleKind::OneShot { .. } => "scheduled_one_shot".to_string(),
                                ScheduleKind::Interval { interval_secs, .. } => {
                                    format!("scheduled_interval:{interval_secs}s")
                                }
                            };
                            task.advance_after_fire(now_utc);
                            let _ = rt.registry().upsert_scheduled_task(task.clone()).await;
                            for target_pid in to_dispatch {
                                let _ = rt
                                    .dispatch_scheduled_task_for_project(
                                        &task,
                                        &target_pid,
                                        &reason,
                                    )
                                    .await;
                            }
                        }
                    }

                    // Also support legacy `AgentTrigger::Timer { interval_secs }` profiles on Agent Hall.
                    let Ok(projects) = rt.registry().list_projects().await else {
                        continue;
                    };
                    let now = std::time::Instant::now();
                    for proj in projects {
                        if proj.properties.builder_paused {
                            continue;
                        }
                        let Ok(profiles) = rt.registry().list_agent_profiles(&proj.id).await else {
                            continue;
                        };
                        for profile in profiles {
                            let Some((interval_secs, timer_prompt)) = profile.timer_trigger() else {
                                continue;
                            };
                            let key = (proj.id.clone(), profile.id.clone());
                            let due = {
                                let mut map = rt.timer_last_fired.lock().await;
                                match map.get(&key) {
                                    None => {
                                        map.insert(key.clone(), now);
                                        false
                                    }
                                    Some(prev)
                                        if now.duration_since(*prev)
                                            >= Duration::from_secs(interval_secs) =>
                                    {
                                        map.insert(key.clone(), now);
                                        true
                                    }
                                    Some(_) => false,
                                }
                            };
                            if !due {
                                continue;
                            }
                            let completed_ids: Vec<String> = rt
                                .registry()
                                .completed_work_history(&proj.id, 10)
                                .await
                                .unwrap_or_default()
                                .into_iter()
                                .map(|w| w.id.to_string())
                                .collect();
                            let _ = rt.agent_wake_tx().send(AgentWakeRequest {
                                wake_id: format!(
                                    "wake-tmr-{}",
                                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                                ),
                                source_kind: "timer".to_string(),
                                source_id: profile.id.clone(),
                                source_label: profile.name.clone(),
                                project_id: proj.id.clone(),
                                profile_id: profile.id.clone(),
                                trigger_reason: format!("timer_tick:{interval_secs}s"),
                                context_prompt: timer_prompt
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        format!(
                                            "Scheduled {interval_secs}s timer ping for `{}`",
                                            profile.name
                                        )
                                    }),
                                completed_work_ids: completed_ids,
                                required_harness: None,
                                required_model: None,
                                skills: profile.skills.clone(),
                                target_url: profile.target_url.clone(),
                                launch_hint: profile.launch_hint.clone(),
                                target_node: None,
                            });
                        }
                    }
                }
            }));
        }

        // 5c. Zero-LLM deterministic Telemetry Threshold Watcher (Leader-only):
        //     Periodically checks cluster node resources & AI subscription quotas against
        //     persisted `TelemetryWatchConfig` thresholds (with consecutive-sample confirmation,
        //     recovery hysteresis, and per-alert cooldown). Only wakes `System Ops` (`lane_ops`)
        //     in strictly advisory mode on a confirmed OK -> BREACHED transition.
        if self.enable_live_llm {
            let rt = self.clone();
            let ev_tx = floor_events_tx.clone();
            tasks.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(15));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // Let initial peer heartbeats & local workers finish settling before first sample.
                ticker.tick().await;
                let mut watcher = crate::telemetry::TelemetryThresholdWatcher::new();
                let mut last_res_poll: Option<std::time::Instant> = None;
                let mut last_quota_poll: Option<std::time::Instant> = None;

                loop {
                    ticker.tick().await;
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let cfg = rt.telemetry_watch_config();
                    if !cfg.enabled {
                        continue;
                    }
                    let now = std::time::Instant::now();
                    let mut breaches: Vec<TelemetryThresholdBreach> = Vec::new();
                    let mut res_snap: Option<ClusterResourcesSnapshot> = None;
                    let mut quota_snap: Option<SubscriptionQuotasSnapshot> = None;

                    if last_res_poll.is_none_or(|t| {
                        now.duration_since(t) >= Duration::from_secs(cfg.resource_poll_secs)
                    }) {
                        let snap = rt.inspect_node_resources(None).await;
                        last_res_poll = Some(now);
                        breaches.extend(watcher.evaluate_resources(&cfg, &snap, now));
                        res_snap = Some(snap);
                    }

                    if last_quota_poll.is_none_or(|t| {
                        now.duration_since(t) >= Duration::from_secs(cfg.quota_poll_secs)
                    }) {
                        let snap = rt.inspect_subscription_quotas(true).await;
                        last_quota_poll = Some(now);
                        breaches.extend(watcher.evaluate_quotas(&cfg, &snap, now));
                        quota_snap = Some(snap);
                    }

                    if !breaches.is_empty() {
                        if res_snap.is_none() {
                            res_snap = Some(rt.inspect_node_resources(None).await);
                        }
                        if quota_snap.is_none() {
                            quota_snap = Some(rt.inspect_subscription_quotas(false).await);
                        }
                        let _ = rt
                            .trigger_telemetry_threshold_ops(
                                breaches,
                                res_snap,
                                quota_snap,
                                Some(&ev_tx),
                            )
                            .await;
                    }
                }
            }));
        }

        // 5d. Zero-LLM Pre-Flight Veto Countdown Executor (Leader-only):
        //     Executes staged `PendingVeto` Goal Director dispatches once their countdown expires,
        //     re-checking project idle state & provider reserve floor immediately before dispatching.
        {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let _ = rt.process_due_pending_veto_dispatches(Utc::now()).await;
                }
            }));
        }

        // 5e. Zero-LLM Continuous Worktree Hygiene Watcher (Durable SQLite Cooldowns):
        //     Periodically audits locally-hosted tracked git workspaces (0 LLM tokens when clean):
        //     1) Losslessly prunes dead/missing `prunable` worktrees (`git worktree prune`) and
        //        removes unleased linked worktrees that are 100% clean AND 100% merged into main
        //        whenever a `direct-to-master` / worktree-hygiene Law applies or count > limit.
        //     2) On the writable leader, checks durable SQLite `watcher_cooldowns` AND open
        //        `worktree_hygiene:<pid>` question prompts before docking onto the PM Docking Pad
        //        so daemon restarts NEVER re-trigger duplicate worktree cleanup prompts.
        {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                let interval_dur = Duration::from_secs(
                    crate::worktree_hygiene::DEFAULT_WORKTREE_HYGIENE_INTERVAL_SECS,
                );
                let cooldown_secs = crate::worktree_hygiene::DEFAULT_WORKTREE_HYGIENE_COOLDOWN_SECS;
                let cooldown_dur = Duration::from_secs(cooldown_secs);
                // Initial pass 45s after startup so peer heartbeats & leases settle first.
                tokio::time::sleep(Duration::from_secs(45)).await;
                let mut ticker = tokio::time::interval(interval_dur);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    let is_leader = rt.leadership.is_writable_leader();
                    let self_node_id = rt.identity.node_id.as_str();
                    let reg = rt.registry();
                    let projects = reg.list_projects().await.unwrap_or_default();
                    let contexts = reg.list_composable_contexts().await.unwrap_or_default();
                    let now_inst = std::time::Instant::now();
                    let now_utc = Utc::now();

                    for proj in projects {
                        let Some(binding) = proj.properties.git_repo.as_acquired() else {
                            continue;
                        };
                        let owned_locally = binding.worker_id.as_str() == self_node_id
                            || binding.worker_id.as_str() == anvil_projects::LOCAL_WORKER_ID;
                        if !owned_locally {
                            continue;
                        }
                        if let Some((report, maybe_signal)) =
                            crate::worktree_hygiene::sweep_project_worktrees(
                                &reg,
                                &proj,
                                &contexts,
                                None,
                                now_inst,
                                cooldown_dur,
                            )
                            .await
                        {
                            if report.prunable_pruned > 0
                                || !report.merged_clean_removed.is_empty()
                            {
                                tracing::info!(
                                    project_id = %report.project_id,
                                    prunable_pruned = report.prunable_pruned,
                                    merged_clean_removed = report.merged_clean_removed.len(),
                                    remaining = report.total_after,
                                    "worktree hygiene watcher safely cleaned stale worktrees"
                                );
                            }
                            if is_leader
                                && rt.enable_live_llm
                                && let Some(signal) = maybe_signal
                            {
                                let fp = crate::worktree_hygiene::triage_fingerprint(
                                    &report.leftover_for_triage,
                                );
                                let topic_key = format!(
                                    "worktree_hygiene:{}",
                                    proj.id.as_str().to_ascii_lowercase()
                                );
                                let on_cooldown = rt
                                    .daemon_store
                                    .is_watcher_on_cooldown(
                                        "worktree_hygiene",
                                        proj.id.as_str(),
                                        &fp,
                                        now_utc,
                                    )
                                    .unwrap_or(false);
                                let has_open_prompt = rt
                                    .daemon_store
                                    .find_open_question_by_topic(Some(proj.id.as_str()), &topic_key)
                                    .ok()
                                    .flatten()
                                    .is_some();
                                if !on_cooldown && !has_open_prompt {
                                    let _ = rt.daemon_store.record_watcher_cooldown(
                                        "worktree_hygiene",
                                        proj.id.as_str(),
                                        &fp,
                                        cooldown_secs,
                                        now_utc,
                                    );
                                    let _ =
                                        rt.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                                            project_id: proj.id.clone(),
                                            signal: Box::new(signal),
                                        });
                                }
                            }
                        }
                    }
                    ticker.tick().await;
                }
            }));
        }

        // 5f. Event-Driven Inbox Steward Coalescing Loop (Leader-only, 0-LLM pre-gated):
        tasks.push(crate::inbox_steward::spawn_inbox_steward_loop(self.clone()));

        // 5e. Dynamic Quota-Aware Goal Director Evaluation Loop (Leader-only):
        //     Runs a lightweight 0-LLM pre-gate (enabled, active Global Goals, idle cluster,
        //     headroom above reserve floor, evaluation cadence / dynamic next_evaluation_at)
        //     before waking `HarnessGoalDirectorAgent` to analyze daily usage & reset windows.
        if self.enable_live_llm {
            let rt = self.clone();
            let ev_tx = floor_events_tx.clone();
            tasks.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(30));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    if !rt.leadership.is_writable_leader() {
                        continue;
                    }
                    let cfg = rt.goal_director_config();
                    if !cfg.enabled {
                        continue;
                    }
                    let now = Utc::now();
                    let due = match cfg.next_evaluation_at {
                        Some(next_at) => now >= next_at,
                        None => match cfg.last_evaluation_at {
                            Some(last_at) => {
                                now.signed_duration_since(last_at).num_seconds()
                                    >= cfg.evaluation_interval_secs as i64
                            }
                            None => true,
                        },
                    };
                    if !due {
                        continue;
                    }
                    let has_active_goals = rt
                        .daemon_store
                        .list_global_goals()
                        .ok()
                        .is_some_and(|gs| gs.iter().any(|g| g.status == GlobalGoalStatus::Active));
                    if !has_active_goals {
                        continue;
                    }
                    let _ = rt.reconcile_stale_or_blocked_goal_dispatches().await;
                    let in_flight = rt
                        .daemon_store
                        .active_or_pending_goal_dispatches()
                        .map(|v| v.len())
                        .unwrap_or(0);
                    if in_flight >= cfg.max_concurrent_goal_runs as usize {
                        continue;
                    }
                    let (cluster_idle, _idle_secs, _active_builders) =
                        rt.cluster_idle_snapshot().await;
                    if !cluster_idle && !cfg.allow_busy_projects {
                        continue;
                    }
                    let _ = rt
                        .trigger_goal_director_sweep(
                            "scheduled_idle_quota_check",
                            false,
                            Some(&ev_tx),
                        )
                        .await;
                }
            }));
        }

        // 6. OutboundChatBus -> durable `OutboundDelivered` + notification hooks + VizTelemetry.
        {
            let mut out_rx = self.outbound_bus().subscribe();
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                while let Ok(ev) = out_rx.recv().await {
                    match ev {
                        OutboundBusEvent::BatchDelivered(mut delivery) => {
                            let dest_key = delivery.destination.key();
                            let active_handoffs = rt.list_browser_handoffs().await;
                            let has_question_widget = delivery
                                .widgets
                                .iter()
                                .any(|w| matches!(w, ChatWidget::QuestionPrompt(_)));
                            if !has_question_widget && !active_handoffs.is_empty() {
                                for item in &mut delivery.items {
                                    if item.requires_reply
                                        && blocker_covered_by_handoffs(
                                            &active_handoffs,
                                            item.project_id
                                                .as_deref()
                                                .or(delivery.project_id.as_deref()),
                                            item.kind.as_str(),
                                            &delivery.content,
                                            Some(&item.content),
                                            item.attached_widgets
                                                .iter()
                                                .any(|w| matches!(w, ChatWidget::QuestionPrompt(_))),
                                            !item.facts.choices.is_empty(),
                                        )
                                    {
                                        item.requires_reply = false;
                                    }
                                }
                            }
                            let requires_reply = delivery.items.iter().any(|i| i.requires_reply);
                            let primary_kind = delivery
                                .items
                                .iter()
                                .find(|i| i.requires_reply)
                                .or_else(|| delivery.items.first())
                                .map(|i| i.kind.as_str().to_string())
                                .unwrap_or_else(|| "result".to_string());
                            let project_id = delivery.project_id.clone();
                            let content = delivery.content.clone();
                            rt.record_outbound_span_completed(
                                &delivery.batch_id,
                                &dest_key,
                                project_id.as_deref(),
                                delivery.model.as_deref(),
                                &content,
                                delivery.input_tokens,
                                delivery.output_tokens,
                            );
                            let stored_meta = rt
                                .history()
                                .get(&anvil_messages::MessageId::new(delivery.message_id.clone()))
                                .await
                                .ok()
                                .flatten()
                                .map(|m| serde_json::Value::Object(m.metadata.into_iter().collect()));
                            let daemon_ev = map_outbound_delivery(delivery, stored_meta);
                            if let Ok(env) = rt.emit_event(daemon_ev)
                                && let Ok(hooks) = rt.daemon_store.list_notification_hooks()
                            {
                                dispatch_notification_hooks(
                                    hooks,
                                    env,
                                    primary_kind,
                                    requires_reply,
                                    project_id,
                                    content,
                                );
                            }
                            let _ = rt.emit_event(DaemonEvent::ChatActivityChanged {
                                destination: dest_key,
                                project_id: None,
                                activity: ChatActivityState::Idle,
                            });
                        }
                        OutboundBusEvent::ComposeStarted { batch_id, items, .. } => {
                            let dest = items
                                .first()
                                .map(|i| i.destination.key())
                                .unwrap_or_else(|| "local_chat".to_string());
                            let project_id = items.iter().find_map(|i| i.project_id.clone());
                            let burst_id = items.iter().find_map(|i| i.burst_id.as_ref().map(|b| b.to_string()));
                            let summary = items
                                .iter()
                                .map(|i| format!("[{}] {}", i.kind.as_str(), i.content))
                                .collect::<Vec<_>>()
                                .join("\n");
                            rt.record_outbound_span_started(
                                &batch_id,
                                &dest,
                                project_id,
                                burst_id,
                                &summary,
                            );
                            let _ = rt.emit_event(DaemonEvent::ChatActivityChanged {
                                destination: dest,
                                project_id: None,
                                activity: ChatActivityState::Composing,
                            });
                            let _ = rt.emit_event(DaemonEvent::VizTelemetry {
                                kind: "outbound_compose_started".to_string(),
                                payload: json!({}),
                            });
                        }
                        OutboundBusEvent::ComposeFailed {
                            batch_id,
                            error,
                            ..
                        } => {
                            rt.record_outbound_span_failed(&batch_id, &error);
                            let _ = rt.emit_event(DaemonEvent::VizTelemetry {
                                kind: "outbound_compose_failed".to_string(),
                                payload: json!({
                                    "batch_id": batch_id,
                                    "error": error,
                                }),
                            });
                        }
                        other => {
                            if let Ok(payload) = serde_json::to_value(&other) {
                                let _ = rt.emit_event(DaemonEvent::VizTelemetry {
                                    kind: "outbound_bus_event".to_string(),
                                    payload,
                                });
                            }
                        }
                    }
                }
            }));
        }

        // 7. BurstPipeline consumer + CategorizerEvent forwarder.
        if let Some(pipe) = pipeline {
            let rt_pipe = self.clone();
            let pipe_runner = pipe.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(burst) = burst_rx.recv().await {
                    let dest = burst
                        .messages
                        .last()
                        .map(|m| m.destination().to_string())
                        .unwrap_or_else(|| "local_chat".to_string());
                    let msg_ids: Vec<String> =
                        burst.messages.iter().map(|m| m.id.to_string()).collect();
                    rt_pipe.record_burst_destination(&burst.id.to_string(), dest.clone(), msg_ids.clone());
                    match pipe_runner.process_burst(&burst).await {
                        Ok(processed) => {
                            // If every clause was silent (e.g. DroppedFluff) and nothing was published
                            // onto OutboundChatBus, explicitly return chat activity to Idle so the
                            // client never hangs indefinitely in Thinking/Buffering.
                            if processed.replies.is_empty() {
                                let _ = rt_pipe.emit_event(DaemonEvent::ChatActivityChanged {
                                    destination: dest,
                                    project_id: None,
                                    activity: ChatActivityState::Idle,
                                });
                            }
                        }
                        Err(err) => {
                            // `CategorizationFailed` is emitted inside `process_burst` when the LLM
                            // call itself fails; handle any pre/post-categorizer error (e.g. store/routing)
                            // so clients always get Idle + actionable failure feedback.
                            let err_str = err.to_string();
                            let _ = rt_pipe.emit_event(DaemonEvent::ChatActivityChanged {
                                destination: dest.clone(),
                                project_id: None,
                                activity: ChatActivityState::Idle,
                            });
                            if !err_str.contains("categoriz")
                                && !err_str.contains("LLM")
                                && !err_str.contains("provider")
                            {
                                let _ = rt_pipe.emit_event(DaemonEvent::MessageProcessingFailed {
                                    message_ids: msg_ids,
                                    burst_id: Some(burst.id.to_string()),
                                    destination: dest,
                                    stage: anvil_protocol::ChatProcessingStage::Routing,
                                    actionable_hint: actionable_hint_for_llm_error(&err_str),
                                    error: err_str,
                                    retryable: true,
                                    failed_at: Utc::now(),
                                });
                            }
                        }
                    }
                }
            }));
            let mut cat_rx = pipe.subscribe();
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                while let Ok(ev) = cat_rx.recv().await {
                    rt.forward_categorizer_event(ev);
                }
            }));
        } else {
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(burst) = burst_rx.recv().await {
                    let dest = burst
                        .messages
                        .last()
                        .map(|m| m.destination().to_string())
                        .unwrap_or_else(|| "local_chat".to_string());
                    let msg_ids: Vec<String> =
                        burst.messages.iter().map(|m| m.id.to_string()).collect();
                    let err_msg = "No LLM provider is configured or available on this daemon.";
                    let _ = rt.emit_event(DaemonEvent::ChatActivityChanged {
                        destination: dest.clone(),
                        project_id: None,
                        activity: ChatActivityState::Idle,
                    });
                    let _ = rt.emit_event(DaemonEvent::MessageProcessingFailed {
                        message_ids: msg_ids,
                        burst_id: Some(burst.id.to_string()),
                        destination: dest,
                        stage: anvil_protocol::ChatProcessingStage::Categorization,
                        error: err_msg.to_string(),
                        actionable_hint: "Configure an LLM provider API key (GEMINI_API_KEY, OPENAI_API_KEY, or ANTHROPIC_API_KEY) or start a local model provider, then tap Retry on this message.".to_string(),
                        retryable: true,
                        failed_at: Utc::now(),
                    });
                    let _ = rt.emit_event(DaemonEvent::VizTelemetry {
                        kind: "categorization_failed".to_string(),
                        payload: json!({
                            "burst_id": burst.id.to_string(),
                            "error": err_msg,
                        }),
                    });
                }
            }));
        }

        // 8. MessageIngress -> BurstFlushed + buffering chat activity.
        {
            let mut ingress_rx = self.ingress().subscribe();
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                let mut buffered: usize = 0;
                while let Ok(ev) = ingress_rx.recv().await {
                    match ev {
                        IngressEvent::MessageStored { message } => {
                            buffered += 1;
                            let dest = message
                                .metadata
                                .get("destination")
                                .and_then(|v| v.as_str())
                                .unwrap_or("local_chat")
                                .to_string();
                            let _ = rt.emit_event(DaemonEvent::ChatActivityChanged {
                                destination: dest,
                                project_id: None,
                                activity: ChatActivityState::Buffering { count: buffered },
                            });
                        }
                        IngressEvent::BurstFlushed { burst } => {
                            buffered = 0;
                            let dest = burst
                                .messages
                                .last()
                                .map(|m| m.destination().to_string())
                                .unwrap_or_else(|| "local_chat".to_string());
                            let msg_ids: Vec<String> =
                                burst.messages.iter().map(|m| m.id.to_string()).collect();
                            rt.record_burst_destination(&burst.id.to_string(), dest, msg_ids);
                            let (first_seq, last_seq) = burst.seq_range().unwrap_or((0, 0));
                            let message_seqs = burst.messages.iter().map(|m| m.seq).collect();
                            let _ = rt.emit_event(DaemonEvent::BurstFlushed {
                                burst_id: burst.id.to_string(),
                                first_seq,
                                last_seq,
                                message_seqs,
                                flush_reason: format!("{:?}", burst.flush_reason).to_lowercase(),
                                coalesced_preview: burst.coalesced_text(),
                            });
                        }
                    }
                }
            }));
        }

        // 9. ProjectRegistry -> durable `Projects` topic events.
        {
            let mut proj_rx = self.registry().subscribe();
            let rt = self.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    match proj_rx.recv().await {
                        Ok(ev) => rt.forward_project_event(ev).await,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped,
                                "ANV-27/CN-2: ProjectRegistry event forwarder lagged; continuing without dropping replication task"
                            );
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }));
        }

        *self.tasks.lock().await = tasks;
    }

    fn record_burst_destination(
        &self,
        burst_id: &str,
        destination: String,
        message_ids: Vec<String>,
    ) {
        let mut map = self
            .burst_destinations
            .write()
            .expect("burst_destinations lock");
        if map.len() > 256 {
            map.clear();
        }
        map.insert(burst_id.to_string(), (destination, message_ids));
    }

    fn lookup_burst_context(&self, burst_id: &str) -> Option<(String, Vec<String>)> {
        self.burst_destinations
            .read()
            .expect("burst_destinations lock")
            .get(burst_id)
            .cloned()
    }

    pub(crate) fn upsert_in_flight_span(&self, key: String, span: ExecutionSpanDto) {
        if let Ok(mut guard) = self.active_spans.write() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(key, span);
        }
    }

    pub(crate) fn mutate_in_flight_span<F: FnOnce(&mut ExecutionSpanDto)>(&self, key: &str, f: F) {
        if let Ok(mut guard) = self.active_spans.write()
            && let Some(span) = guard.get_mut(key)
        {
            f(span);
        }
    }

    pub(crate) fn take_in_flight_span(&self, key: &str) -> Option<ExecutionSpanDto> {
        self.active_spans
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(key))
    }

    pub(crate) fn find_in_flight_span_for_building(
        &self,
        building_id: &str,
    ) -> Option<ExecutionSpanDto> {
        self.active_spans.read().ok().and_then(|guard| {
            guard
                .values()
                .find(|s| s.building_id == building_id)
                .cloned()
                .map(|mut span| {
                    if span.finished_at.is_none() {
                        span.duration_ms = chrono::Utc::now()
                            .signed_duration_since(span.started_at)
                            .num_milliseconds()
                            .max(0) as u64;
                    }
                    span
                })
        })
    }

    fn forward_categorizer_event(&self, ev: CategorizerEvent) {
        let completed_cached_tokens = self.record_categorizer_span(&ev);
        match &ev {
            CategorizerEvent::CategorizationStarted {
                burst_id,
                preview,
                destination,
                message_ids,
                ..
            } => {
                let dest = destination
                    .clone()
                    .or_else(|| self.lookup_burst_context(&burst_id.to_string()).map(|(d, _)| d))
                    .unwrap_or_else(|| "local_chat".to_string());
                if !message_ids.is_empty() {
                    self.record_burst_destination(
                        &burst_id.to_string(),
                        dest.clone(),
                        message_ids.clone(),
                    );
                }
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: dest,
                    project_id: None,
                    activity: ChatActivityState::Thinking {
                        summary: format!("Routing: {}", truncate_chars(preview, 80)),
                    },
                });
            }
            CategorizerEvent::CategorizationFailed {
                burst_id,
                error,
                destination,
                message_ids,
                ..
            } => {
                let fallback = self.lookup_burst_context(&burst_id.to_string());
                let dest = destination
                    .clone()
                    .or_else(|| fallback.as_ref().map(|(d, _)| d.clone()))
                    .unwrap_or_else(|| "local_chat".to_string());
                let ids = if !message_ids.is_empty() {
                    message_ids.clone()
                } else {
                    fallback.map(|(_, ids)| ids).unwrap_or_default()
                };
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: dest.clone(),
                    project_id: None,
                    activity: ChatActivityState::Idle,
                });
                let _ = self.emit_event(DaemonEvent::MessageProcessingFailed {
                    message_ids: ids,
                    burst_id: Some(burst_id.to_string()),
                    destination: dest,
                    stage: anvil_protocol::ChatProcessingStage::Categorization,
                    actionable_hint: actionable_hint_for_llm_error(error),
                    error: error.clone(),
                    retryable: true,
                    failed_at: Utc::now(),
                });
            }
            CategorizerEvent::ResponderStarted {
                burst_id,
                lane,
                project_id,
                ..
            } => {
                let dest = self
                    .lookup_burst_context(&burst_id.to_string())
                    .map(|(d, _)| d)
                    .unwrap_or_else(|| "local_chat".to_string());
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: dest,
                    project_id: project_id.clone(),
                    activity: ChatActivityState::Thinking {
                        summary: format!("Responding ({lane})"),
                    },
                });
            }
            CategorizerEvent::ResponderFailed {
                burst_id,
                project_id,
                error,
                destination,
                message_ids,
                ..
            } => {
                let fallback = self.lookup_burst_context(&burst_id.to_string());
                let dest = destination
                    .clone()
                    .or_else(|| fallback.as_ref().map(|(d, _)| d.clone()))
                    .unwrap_or_else(|| "local_chat".to_string());
                let ids = if !message_ids.is_empty() {
                    message_ids.clone()
                } else {
                    fallback.map(|(_, ids)| ids).unwrap_or_default()
                };
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: dest.clone(),
                    project_id: project_id.clone(),
                    activity: ChatActivityState::Idle,
                });
                let _ = self.emit_event(DaemonEvent::MessageProcessingFailed {
                    message_ids: ids,
                    burst_id: Some(burst_id.to_string()),
                    destination: dest,
                    stage: anvil_protocol::ChatProcessingStage::Responder,
                    actionable_hint: actionable_hint_for_llm_error(error),
                    error: error.clone(),
                    retryable: true,
                    failed_at: Utc::now(),
                });
            }
            CategorizerEvent::FactoryCapabilityStarted {
                factory_id,
                capability_name,
                ..
            } if factory_id == "system_ops" => {
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: None,
                    activity: ChatActivityState::Thinking {
                        summary: format!("System Ops ({capability_name})"),
                    },
                });
            }
            CategorizerEvent::FactoryCapabilityStarted {
                factory_id,
                capability_name,
                ..
            } if factory_id == "goal_director" => {
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: None,
                    activity: ChatActivityState::Thinking {
                        summary: format!("Goal Director ({capability_name})"),
                    },
                });
            }
            CategorizerEvent::FactoryCapabilityStarted {
                factory_id,
                capability_name,
                ..
            } if factory_id == "human_trier" || factory_id.starts_with("agent_hall:") => {
                let agent_label = factory_id
                    .strip_prefix("agent_hall:")
                    .unwrap_or("human-trier");
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: None,
                    activity: ChatActivityState::Thinking {
                        summary: format!("Agent Hall · {agent_label} ({capability_name})"),
                    },
                });
            }
            CategorizerEvent::ClauseRouted { action, .. } => {
                if let RouteAction::DelegatedToProjectAgent { project_id, .. } = action.as_ref()
                    && let Ok(pending_items) = self.daemon_store.list_pending_replies(None)
                {
                    let pid_str = project_id.as_str();
                    for item in pending_items {
                        if item
                            .project_id
                            .as_deref()
                            .is_some_and(|p| p.eq_ignore_ascii_case(pid_str))
                            && let Some(dest) = self.resolve_pending_reply_with_linked_prompts(
                                &item.message_id,
                                QuestionPromptStatus::Answered,
                                "pm_continuation",
                            )
                        {
                            let resolved_by = self.head_cursor().seq + 1;
                            let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                                message_id: item.message_id,
                                destination: dest,
                                resolved_by_seq: resolved_by,
                            });
                        }
                    }
                }
            }
            CategorizerEvent::ProjectToolCallStarted {
                project_id,
                tool_name,
                ..
            } => {
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: Some(project_id.clone()),
                    activity: ChatActivityState::Thinking {
                        summary: format!("Coordinating {project_id} ({tool_name})"),
                    },
                });
            }
            CategorizerEvent::BurstCategorized { cut_burst } => {
                if cut_burst.input_tokens > 0 || cut_burst.output_tokens > 0 {
                    let _ = self.emit_event(DaemonEvent::LlmUsageRecorded {
                        call_id: format!("cat:{}", cut_burst.burst_id),
                        lane: "categorizer".to_string(),
                        project_id: None,
                        source_label: "Categorizer".to_string(),
                        model: (!cut_burst.model.trim().is_empty())
                            .then(|| cut_burst.model.clone()),
                        input_tokens: cut_burst.input_tokens,
                        output_tokens: cut_burst.output_tokens,
                        cached_input_tokens: completed_cached_tokens.min(cut_burst.input_tokens),
                    });
                }
            }
            CategorizerEvent::ResponderCompleted {
                call_id,
                lane,
                project_id,
                model,
                input_tokens,
                output_tokens,
                ..
            } => {
                if *input_tokens > 0 || *output_tokens > 0 {
                    let source_label = match lane.as_str() {
                        "project" => project_id
                            .as_deref()
                            .map(|p| format!("PM ({p})"))
                            .unwrap_or_else(|| "Project PM".to_string()),
                        "general" => "General Q".to_string(),
                        "unsure" => "Lookback ?".to_string(),
                        "system_ops" => "System Ops".to_string(),
                        "goal_director" => "Goal Director".to_string(),
                        "human_trier" => "Human Trier".to_string(),
                        "artifact_producer" => "Artifact Producer".to_string(),
                        "discovery" => "Project Discovery".to_string(),
                        other => other.to_string(),
                    };
                    let _ = self.emit_event(DaemonEvent::LlmUsageRecorded {
                        call_id: format!("resp:{call_id}"),
                        lane: lane.clone(),
                        project_id: project_id.clone(),
                        source_label,
                        model: model.clone(),
                        input_tokens: *input_tokens,
                        output_tokens: *output_tokens,
                        cached_input_tokens: completed_cached_tokens.min(*input_tokens),
                    });
                }
            }
            CategorizerEvent::SpecialistAgentUpdated {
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
                input_tokens,
                output_tokens,
            } => {
                if status == "running" {
                    let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                        destination: "local_chat".to_string(),
                        project_id: Some(project_id.clone()),
                        activity: ChatActivityState::Thinking {
                            summary: format!("Running specialist `{profile_name}` on {project_id}"),
                        },
                    });
                }
                let _ = self.emit_event(DaemonEvent::SpecialistAgentUpdated {
                    project_id: project_id.clone(),
                    profile_id: profile_id.clone(),
                    profile_name: profile_name.clone(),
                    trigger: trigger.clone(),
                    access: access.clone(),
                    status: status.clone(),
                    target_harness: target_harness.clone(),
                    skills: skills.clone(),
                    summary: summary.clone(),
                    findings: findings.clone(),
                    model: model.clone(),
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                });
                if status != "running" && (*input_tokens > 0 || *output_tokens > 0) {
                    let _ = self.emit_event(DaemonEvent::LlmUsageRecorded {
                        call_id: format!("spec:{profile_id}:{}", uuid::Uuid::new_v4().simple()),
                        lane: "agent_hall".to_string(),
                        project_id: Some(project_id.clone()),
                        source_label: format!("Agent Hall · {profile_name}"),
                        model: model.clone(),
                        input_tokens: *input_tokens,
                        output_tokens: *output_tokens,
                        cached_input_tokens: 0,
                    });
                }
                return;
            }
            CategorizerEvent::SchedulerPingedAgent {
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
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: Some(project_id.clone()),
                    activity: ChatActivityState::Thinking {
                        summary: format!(
                            "Global Scheduler woke {profile_id} ({trigger_reason}) for {project_id}"
                        ),
                    },
                });
                let _ = self.emit_event(DaemonEvent::SchedulerPingedAgent {
                    wake_id: wake_id.clone(),
                    source_kind: source_kind.clone(),
                    source_id: source_id.clone(),
                    source_label: source_label.clone(),
                    project_id: project_id.clone(),
                    profile_id: profile_id.clone(),
                    trigger_reason: trigger_reason.clone(),
                    summary: summary.clone(),
                    required_harness: required_harness.clone(),
                    required_model: required_model.clone(),
                });
                return;
            }
            CategorizerEvent::ProjectSignalEmitted {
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
                let _ = self.emit_event(DaemonEvent::ChatActivityChanged {
                    destination: "local_chat".to_string(),
                    project_id: Some(project_id.clone()),
                    activity: ChatActivityState::Thinking {
                        summary: format!(
                            "Internal {source_kind} signal ({trigger_reason}) → {project_id}"
                        ),
                    },
                });
                let _ = self.emit_event(DaemonEvent::ProjectSignalEmitted {
                    signal_id: signal_id.clone(),
                    project_id: project_id.clone(),
                    source_kind: source_kind.clone(),
                    source_id: source_id.clone(),
                    source_label: source_label.clone(),
                    trigger_reason: trigger_reason.clone(),
                    summary: summary.clone(),
                    completed_work_ids: completed_work_ids.clone(),
                    proposed_work_titles: proposed_work_titles.clone(),
                });
                return;
            }
            CategorizerEvent::PmInboxUpdated {
                project_id,
                active,
                queued,
            } => {
                let _ = self.emit_event(DaemonEvent::PmInboxUpdated {
                    project_id: project_id.clone(),
                    active: active.as_ref().map(|item| PmInboxItemDto {
                        id: item.id.clone(),
                        source_kind: item.source_kind.clone(),
                        label: item.label.clone(),
                        active: item.active,
                    }),
                    queued: queued
                        .iter()
                        .map(|item| PmInboxItemDto {
                            id: item.id.clone(),
                            source_kind: item.source_kind.clone(),
                            label: item.label.clone(),
                            active: item.active,
                        })
                        .collect(),
                });
                return;
            }
            CategorizerEvent::ReadOnlyPmConsultUpdated {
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
                let _ = self.emit_event(DaemonEvent::ReadOnlyPmConsultUpdated {
                    consult_id: consult_id.clone(),
                    project_id: project_id.clone(),
                    requester_profile_id: requester_profile_id.clone(),
                    status: status.clone(),
                    question_preview: question_preview.clone(),
                    answer_preview: answer_preview.clone(),
                    model: model.clone(),
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                });
                return;
            }
            _ => {}
        }
        if let Ok(payload) = serde_json::to_value(&ev) {
            let _ = self.emit_event(DaemonEvent::VizTelemetry {
                kind: "categorizer_event".to_string(),
                payload,
            });
        }
    }

    async fn forward_project_event(&self, ev: ProjectEvent) {
        if !self.leadership.is_writable_leader() {
            return;
        }
        match ev {
            ProjectEvent::ProjectUpserted { project } => {
                self.emit_project_upserted(&project);
            }
            ProjectEvent::ProjectSummaryUpdated { project_id, .. }
            | ProjectEvent::ProjectPropertiesUpdated { project_id, .. } => {
                if let Ok(Some(project)) = self.registry().get_project(&project_id).await {
                    self.emit_project_upserted(&project);
                }
            }
            ProjectEvent::WorkQueued {
                project_id,
                work_item,
            }
            | ProjectEvent::WorkActivated {
                project_id,
                work_item,
            }
            | ProjectEvent::WorkAmended {
                project_id,
                work_item,
            }
            | ProjectEvent::WorkCompleted {
                project_id,
                work_item,
            }
            | ProjectEvent::WorkReopened {
                project_id,
                work_item,
                ..
            } => {
                let mut work_item = work_item;
                if work_item.assigned_machine.as_deref().is_some_and(|m| {
                    m.eq_ignore_ascii_case("local")
                        || m.eq_ignore_ascii_case(&self.identity.label)
                }) {
                    work_item.assigned_machine = Some(self.identity.node_id.to_string());
                }
                let is_completed = work_item.status == anvil_projects::WorkItemStatus::Completed;
                let wi_id_str = work_item.id.to_string();
                let wi_title = work_item.title.clone();
                let wi_prompt = work_item.prompt.clone();
                let wi_summary = work_item
                    .result_summary
                    .clone()
                    .or_else(|| work_item.progress_note.clone())
                    .unwrap_or_default();
                let wi_json = serde_json::to_value(&work_item).ok();
                let rev = self.project_revision(&project_id).await;
                let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                    project_id: project_id.to_string(),
                    work_item_id: wi_id_str.clone(),
                    title: work_item.title,
                    status: work_item.status.as_str().to_string(),
                    priority: work_item.priority,
                    summary: wi_summary.clone(),
                    stack_revision: rev,
                    prompt: Some(work_item.prompt),
                    agent_name: work_item.agent_name,
                    origin: work_item.origin,
                    work_item_json: wi_json,
                });
                if is_completed {
                    self.reconcile_goal_dispatch_from_work_event(
                        &project_id,
                        &wi_id_str,
                        &wi_title,
                        &wi_prompt,
                        true,
                        &wi_summary,
                    )
                    .await;
                    self.check_stack_drained_listeners(&project_id).await;
                }
            }
            ProjectEvent::WorkCancelled {
                project_id,
                work_item,
                reason,
            } => {
                let wi_id_str = work_item.id.to_string();
                let wi_title = work_item.title.clone();
                let wi_prompt = work_item.prompt.clone();
                let wi_json = serde_json::to_value(&work_item).ok();
                let rev = self.project_revision(&project_id).await;
                let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                    project_id: project_id.to_string(),
                    work_item_id: wi_id_str.clone(),
                    title: work_item.title,
                    status: work_item.status.as_str().to_string(),
                    priority: work_item.priority,
                    summary: reason.clone(),
                    stack_revision: rev,
                    prompt: Some(work_item.prompt),
                    agent_name: work_item.agent_name,
                    origin: work_item.origin,
                    work_item_json: wi_json,
                });
                self.reconcile_goal_dispatch_from_work_event(
                    &project_id,
                    &wi_id_str,
                    &wi_title,
                    &wi_prompt,
                    false,
                    &reason,
                )
                .await;
            }
            ProjectEvent::WorkFailed {
                project_id,
                work_item,
                error,
            } => {
                let wi_id_str = work_item.id.to_string();
                let wi_title = work_item.title.clone();
                let wi_prompt = work_item.prompt.clone();
                let wi_json = serde_json::to_value(&work_item).ok();
                let rev = self.project_revision(&project_id).await;
                let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                    project_id: project_id.to_string(),
                    work_item_id: wi_id_str.clone(),
                    title: work_item.title,
                    status: work_item.status.as_str().to_string(),
                    priority: work_item.priority,
                    summary: error.clone(),
                    stack_revision: rev,
                    prompt: Some(work_item.prompt),
                    agent_name: work_item.agent_name,
                    origin: work_item.origin,
                    work_item_json: wi_json,
                });
                self.reconcile_goal_dispatch_from_work_event(
                    &project_id,
                    &wi_id_str,
                    &wi_title,
                    &wi_prompt,
                    false,
                    &error,
                )
                .await;
            }
            ProjectEvent::WorkProgressUpdated {
                project_id,
                work_item_id,
                progress,
            } => {
                let rev = self.project_revision(&project_id).await;
                let full_item = self
                    .registry()
                    .store()
                    .get_work_item(&project_id, &work_item_id)
                    .await
                    .ok()
                    .flatten();
                let wi_json = full_item.as_ref().and_then(|w| serde_json::to_value(w).ok());
                let (title, priority, agent_name, origin) = full_item
                    .map(|w| (w.title, w.priority, w.agent_name, w.origin))
                    .unwrap_or_default();
                let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    title,
                    status: "active".to_string(),
                    priority,
                    summary: progress,
                    stack_revision: rev,
                    prompt: None,
                    agent_name,
                    origin,
                    work_item_json: wi_json,
                });
            }
            ProjectEvent::WorkSteered {
                project_id,
                work_item_id,
                note,
            } => {
                let rev = self.project_revision(&project_id).await;
                let full_item = self
                    .registry()
                    .store()
                    .get_work_item(&project_id, &work_item_id)
                    .await
                    .ok()
                    .flatten();
                let wi_json = full_item.as_ref().and_then(|w| serde_json::to_value(w).ok());
                let (title, status, priority, agent_name, origin) = full_item
                    .map(|w| {
                        (
                            w.title,
                            w.status.as_str().to_string(),
                            w.priority,
                            w.agent_name,
                            w.origin,
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            String::new(),
                            "active".to_string(),
                            0,
                            String::new(),
                            "user".to_string(),
                        )
                    });
                let _ = self.emit_event(DaemonEvent::WorkItemChanged {
                    project_id: project_id.to_string(),
                    work_item_id: work_item_id.to_string(),
                    title,
                    status,
                    priority,
                    summary: note.directive,
                    stack_revision: rev,
                    prompt: None,
                    agent_name,
                    origin,
                    work_item_json: wi_json,
                });
            }
            ProjectEvent::WorkEvidenceRecorded {
                project_id,
                work_item_id,
                evidence,
            } => {
                // Cross-Node #3: Emit first-class WorkEvidenceRecorded event so followers store
                // verification evidence independently without ever overwriting result_summary!
                if let Ok(Some(w)) = self
                    .registry()
                    .store()
                    .get_work_item(&project_id, &work_item_id)
                    .await
                {
                    let wi_json = serde_json::to_value(&w).ok();
                    let ev_json = serde_json::to_value(&evidence).unwrap_or_else(|_| json!({}));
                    let _ = self.emit_event(DaemonEvent::WorkEvidenceRecorded {
                        project_id: project_id.to_string(),
                        work_item_id: work_item_id.to_string(),
                        evidence_json: ev_json,
                        work_item_json: wi_json,
                    });
                }
            }
            ProjectEvent::WorkReviewUpdated {
                project_id,
                work_item_id,
                review_status,
                note,
            } => {
                // Cross-Node #6: Emit first-class WorkReviewChanged event so review transitions
                // replicate cleanly without being misrouted as WorkCompleted!
                if let Ok(Some(w)) = self
                    .registry()
                    .store()
                    .get_work_item(&project_id, &work_item_id)
                    .await
                {
                    let wi_json = serde_json::to_value(&w).ok();
                    let _ = self.emit_event(DaemonEvent::WorkReviewChanged {
                        project_id: project_id.to_string(),
                        work_item_id: work_item_id.to_string(),
                        review_status: review_status.as_str().to_string(),
                        note,
                        work_item_json: wi_json,
                    });
                }
            }
            ProjectEvent::WorkAssignmentUpdated {
                project_id,
                mut work_item,
            } => {
                // Cross-Node #2 & #7: Canonicalize "local" assigned_machine and replicate
                // assignments, modified files, and `"assigned"` lifecycle entries incrementally!
                if work_item
                    .assigned_machine
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("local"))
                {
                    work_item.assigned_machine = Some(self.identity.node_id.to_string());
                    let _ = self.registry().store().update_work_item(&work_item).await;
                }
                let wi_json = serde_json::to_value(&work_item).ok();
                let _ = self.emit_event(DaemonEvent::WorkAssignmentChanged {
                    project_id: project_id.to_string(),
                    work_item_id: work_item.id.to_string(),
                    assigned_machine: work_item.assigned_machine,
                    assigned_thread_id: work_item.assigned_thread_id,
                    agent_name: Some(work_item.agent_name),
                    files_modified: work_item.files_modified,
                    work_item_json: wi_json,
                });
            }
            ProjectEvent::LeaseUpdated { mut lease } => {
                if lease.worker_id.is_local() {
                    lease.worker_id = WorkerId::new(self.identity.node_id.as_str());
                }
                let lease_json = serde_json::to_value(&lease).ok();
                let lease_closed = !lease.state.is_open();
                let lease_pid = lease.project_id.clone();
                let _ = self.emit_event(DaemonEvent::LeaseChanged {
                    project_id: lease.project_id.to_string(),
                    lease_id: lease.lease_id,
                    state: lease.state.as_str().to_string(),
                    summary: lease.note.unwrap_or_default(),
                    harness: lease.harness_kind.to_string(),
                    worker_id: lease.worker_id.to_string(),
                    thread_id: lease.thread_id,
                    stack_revision: lease.stack_revision,
                    claimed_work_ids: lease
                        .claimed_work_ids
                        .into_iter()
                        .map(|w| w.to_string())
                        .collect(),
                    negotiation_round: lease.negotiation_round,
                    role: lease.role,
                    owned_paths: lease.owned_paths,
                    worktree_path: lease.worktree_path,
                    access: lease.access.as_str().to_string(),
                    skills: lease.skills,
                    context_policy: lease.context_policy.as_str().to_string(),
                    lease_json,
                });
                if lease_closed {
                    self.check_stack_drained_listeners(&lease_pid).await;
                }
            }
            ProjectEvent::ThreadUpdated { mut thread } => {
                if thread.worker_id.is_local() {
                    thread.worker_id = WorkerId::new(self.identity.node_id.as_str());
                }
                let thread_json = serde_json::to_value(&thread).ok();
                let _ = self.emit_event(DaemonEvent::BuilderThreadChanged {
                    project_id: thread.project_id.to_string(),
                    thread_id: thread.thread_id,
                    worker_id: thread.worker_id.to_string(),
                    harness: thread.harness_kind.to_string(),
                    model: thread.model,
                    requested_model: thread.requested_model,
                    effective_access: thread
                        .effective_permissions
                        .as_ref()
                        .map(|p| p.effective_access.as_str().to_string()),
                    effective_sandbox: thread
                        .effective_permissions
                        .as_ref()
                        .map(|p| p.sandbox_mode.clone())
                        .filter(|s| !s.is_empty()),
                    status: format!("{:?}", thread.status).to_lowercase(),
                    active_tool: thread.active_tool,
                    active_turn_id: thread.active_turn_id,
                    provider_backoff: thread
                        .provider_backoff
                        .as_ref()
                        .map(Self::provider_backoff_to_dto),
                    rolling_summary: thread.rolling_summary,
                    thread_json,
                });
            }
            ProjectEvent::KbUpdated { project_id, slug } => {
                if let Ok(Some(doc)) = self.registry().kb().read_doc(&project_id, &slug).await {
                    let _ = self.emit_event(DaemonEvent::KbDocWritten {
                        project_id: project_id.to_string(),
                        slug: doc.slug,
                        title: doc.title,
                        content: doc.content,
                    });
                }
            }
            ProjectEvent::AgentProfileChanged { profile, action } => {
                let has_stack_drained = profile.stack_drained_trigger().is_some();
                let has_agent_settled = profile
                    .triggers
                    .iter()
                    .any(|t| matches!(t, AgentTrigger::OnAgentSettled { .. }));
                let timer_secs = profile.timer_trigger().map(|(s, _)| s);
                let profile_json = if action == "deleted" {
                    None
                } else {
                    serde_json::to_value(&profile).ok()
                };
                let _ = self.emit_event(DaemonEvent::AgentProfileChanged {
                    project_id: profile.project_id.to_string(),
                    profile_id: profile.id,
                    profile_name: profile.name,
                    enabled: profile.enabled,
                    action,
                    has_stack_drained_listener: has_stack_drained,
                    has_agent_settled_listener: has_agent_settled,
                    timer_interval_secs: timer_secs,
                    description: profile.description,
                    access: profile.access.as_str().to_string(),
                    skills: profile.skills,
                    process_contexts: profile.process_contexts,
                    allowed_tools: profile.allowed_tools,
                    model: profile.model,
                    agent_kind: profile.agent_kind.as_str().to_string(),
                    origin: profile.origin.as_str().to_string(),
                    backing_project_id: profile.backing_project_id,
                    profile_json,
                });
            }
            ProjectEvent::ScheduledTaskChanged { task, action } => {
                let task_json = serde_json::to_value(&task).ok();
                let (schedule_kind, interval_secs, next_run_at) = match task.schedule {
                    ScheduleKind::OneShot { run_at } => {
                        ("one_shot".to_string(), None, run_at.to_rfc3339())
                    }
                    ScheduleKind::Interval {
                        interval_secs,
                        next_run_at,
                    } => (
                        "interval".to_string(),
                        Some(interval_secs),
                        next_run_at.to_rfc3339(),
                    ),
                };
                let (target_kind, target_agent_id) = match task.target {
                    ScheduleTarget::PingProject => ("ping_project".to_string(), None),
                    ScheduleTarget::RunAgent { profile_id, .. } => {
                        ("run_agent".to_string(), Some(profile_id))
                    }
                    ScheduleTarget::AskProjectQuestion { .. } => {
                        ("ask_question".to_string(), None)
                    }
                    ScheduleTarget::RunSystemOps { target_node } => (
                        "run_system_ops".to_string(),
                        target_node
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| Some("system_ops".to_string())),
                    ),
                };
                let _ = self.emit_event(DaemonEvent::ScheduledTaskChanged {
                    task_id: task.id,
                    project_id: task.project_id.to_string(),
                    title: task.title,
                    prompt: task.prompt,
                    schedule_kind,
                    interval_secs,
                    next_run_at,
                    target_kind,
                    target_agent_id,
                    required_harness: task.required_harness,
                    required_model: task.required_model,
                    enabled: task.enabled,
                    fire_count: task.fire_count,
                    action,
                    task_json,
                });
            }
            ProjectEvent::ComposableContextChanged { context, action } => {
                let context_json = serde_json::to_value(&context).ok();
                let _ = self.emit_event(DaemonEvent::ComposableContextChanged {
                    context_id: context.id,
                    name: context.name,
                    kind: context.kind.as_str().to_string(),
                    scope: context.scope.as_str().to_string(),
                    enabled: context.enabled,
                    action,
                    context_json,
                });
            }
        }
    }

    /// Compute a fast deterministic 0-LLM fingerprint of a project's live state
    /// (`stack_revision`, open & completed work items, active builder leases, and local git
    /// `HEAD` + `status --porcelain`) so recurring Global Scheduler intervals skip cleanly when
    /// nothing has changed since the last fire instead of waking agents and spamming the PM.
    async fn compute_project_schedule_fingerprint(&self, project_id: &ProjectId) -> String {
        use sha2::{Digest, Sha256};

        let mut hasher = Sha256::new();
        if let Ok(Some(proj)) = self.registry().get_project(project_id).await {
            hasher.update(format!("rev:{};", proj.stack_revision).as_bytes());
            if let Some(binding) = proj.properties.git_repo.as_acquired() {
                if self.is_local_worker_id(binding.worker_id.as_str()) {
                    let ws_path = binding.path.clone();
                    let git_sig = tokio::task::spawn_blocking(move || {
                        let run_git = |args: &[&str]| -> String {
                            std::process::Command::new("git")
                                .args(args)
                                .current_dir(&ws_path)
                                .output()
                                .ok()
                                .filter(|o| o.status.success())
                                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                                .unwrap_or_default()
                        };
                        let head = run_git(&["rev-parse", "--short", "HEAD"]);
                        let status = run_git(&["status", "--porcelain=v1"]);
                        format!("head={head}|status={status}")
                    })
                    .await
                    .unwrap_or_default();
                    hasher.update(git_sig.as_bytes());
                } else if let Some(peer_ops) = self.peer_ops()
                    && let Ok(resp) = peer_ops
                        .assess_peer_workspace_fingerprint(
                            binding.worker_id.as_str(),
                            project_id.as_str(),
                            &binding.path,
                        )
                        .await
                    && resp.ok
                    && resp.exists
                {
                    let remote_sig = format!(
                        "remote_head={}|fp={}",
                        resp.git_head.as_deref().unwrap_or(""),
                        resp.fingerprint
                    );
                    hasher.update(remote_sig.as_bytes());
                } else if let Some(rep) = proj.properties.replica_for_worker(binding.worker_id.as_str()) {
                    let rep_sig = format!(
                        "rep_head={}|rep_tree={}|rep_gen={}",
                        rep.head_commit.as_deref().unwrap_or(""),
                        rep.working_tree_oid.as_deref().unwrap_or(""),
                        rep.sync_generation
                    );
                    hasher.update(rep_sig.as_bytes());
                }
            }
        }
        if let Ok(stack) = self.registry().project_stack(project_id).await {
            for item in stack.all_active() {
                hasher.update(format!("act:{}:{};", item.id, item.status.as_str()).as_bytes());
            }
            for item in &stack.queued {
                hasher.update(format!("q:{}:{};", item.id, item.status.as_str()).as_bytes());
            }
        }
        if let Ok(done) = self.registry().completed_work_history(project_id, 6).await {
            hasher.update(format!("done_n:{};", done.len()).as_bytes());
            for item in done {
                hasher.update(format!("done:{};", item.id).as_bytes());
            }
        }
        if let Ok(leases) = self.registry().list_active_leases(project_id).await {
            for lease in leases {
                hasher.update(
                    format!(
                        "lease:{}:{}:{}:{};",
                        lease.lease_id,
                        lease.harness_kind,
                        lease.state.as_str(),
                        lease.access.as_str()
                    )
                    .as_bytes(),
                );
            }
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(12);
        for b in digest.iter().take(6) {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    /// Resolve which concrete non-paused projects a [`ScheduledTask`] targets right now.
    /// Single-project tasks yield `[task.project_id]` (if present and unpaused); global `"*"`
    /// tasks fan out across all non-paused tracked projects matching `applies_to_project`.
    pub(crate) async fn resolve_schedule_target_projects(
        &self,
        task: &ScheduledTask,
    ) -> Vec<ProjectId> {
        if task.is_global() {
            return self
                .registry()
                .list_projects()
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|p| !p.properties.builder_paused && task.applies_to_project(p.id.as_str()))
                .map(|p| p.id)
                .collect();
        }
        match self.registry().get_project(&task.project_id).await {
            Ok(Some(proj)) if !proj.properties.builder_paused => vec![proj.id],
            _ => Vec::new(),
        }
    }

    /// Manually fire a durable [`ScheduledTask`] immediately, fanning out across all matching
    /// non-paused projects when `project_id == "*"`.
    pub async fn fire_scheduled_task_now(
        &self,
        task_id: &str,
        trigger_reason: &str,
    ) -> std::result::Result<(ScheduledTask, Vec<String>, Vec<String>), String> {
        let Some(mut task) = self
            .registry()
            .get_scheduled_task(task_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Err(format!("scheduled task `{task_id}` not found"));
        };
        if task.is_system_ops() {
            let now = Utc::now();
            task.advance_after_fire(now);
            let saved = self
                .registry()
                .upsert_scheduled_task(task.clone())
                .await
                .map_err(|e| e.to_string())?;
            let run_id = self
                .dispatch_scheduled_system_ops_task(&saved, trigger_reason)
                .await;
            let target_label = match &saved.target {
                ScheduleTarget::RunSystemOps {
                    target_node: Some(n),
                } if !n.trim().is_empty() => format!("system_ops:{n}"),
                _ => "system_ops".to_string(),
            };
            return Ok((saved, vec![target_label], vec![run_id]));
        }
        let target_projects = self.resolve_schedule_target_projects(&task).await;
        if target_projects.is_empty() {
            return Err(if task.is_global() {
                "no active non-paused tracked projects match this global (*) schedule".to_string()
            } else {
                format!("target project `{}` is paused or not found", task.project_id)
            });
        }
        let now = Utc::now();
        task.advance_after_fire(now);
        let saved = self
            .registry()
            .upsert_scheduled_task(task.clone())
            .await
            .map_err(|e| e.to_string())?;
        let mut signal_ids = Vec::with_capacity(target_projects.len());
        let mut dispatched_projects = Vec::with_capacity(target_projects.len());
        for target_pid in target_projects {
            let sid = self
                .dispatch_scheduled_task_for_project(&saved, &target_pid, trigger_reason)
                .await;
            signal_ids.push(sid);
            dispatched_projects.push(target_pid.to_string());
        }
        Ok((saved, dispatched_projects, signal_ids))
    }

    /// Dispatch a due [`ScheduledTask`] cleanly to one concrete `target_pid` according to its target:
    /// - [`ScheduleTarget::RunAgent`]: pings the reusable read-only Agent directly on the Shared
    ///   Agent Hall (`agent_wake_tx`) with the PM-configured context & references; the Agent runs
    ///   first and delivers its finished message to the Project Manager afterward.
    /// - [`ScheduleTarget::PingProject`]: pings the target Project Manager directly (`floor_tx`).
    async fn dispatch_scheduled_task_for_project(
        &self,
        task: &ScheduledTask,
        target_pid: &ProjectId,
        trigger_reason: &str,
    ) -> String {
        let completed_ids: Vec<String> = self
            .registry()
            .completed_work_history(target_pid, 10)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id.to_string())
            .collect();
        let in_flight_key = schedule_in_flight_key(&task.id, target_pid);
        match &task.target {
            ScheduleTarget::RunAgent {
                profile_id,
                target_url,
                launch_hint,
                target_node,
            } => {
                let wake_id = format!(
                    "wake-sch-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                );
                self.in_flight_schedules
                    .lock()
                    .await
                    .insert(in_flight_key.clone());
                if self
                    .agent_wake_tx()
                    .send(AgentWakeRequest {
                        wake_id: wake_id.clone(),
                        source_kind: "scheduler".to_string(),
                        source_id: task.id.clone(),
                        source_label: task.title.clone(),
                        project_id: target_pid.clone(),
                        profile_id: profile_id.clone(),
                        trigger_reason: trigger_reason.to_string(),
                        context_prompt: task.prompt.clone(),
                        completed_work_ids: completed_ids,
                        required_harness: task.required_harness.clone(),
                        required_model: task.required_model.clone(),
                        skills: task.skills.clone(),
                        target_url: target_url.clone(),
                        launch_hint: launch_hint.clone(),
                        target_node: target_node.clone(),
                    })
                    .is_err()
                {
                    self.in_flight_schedules.lock().await.remove(&in_flight_key);
                }
                wake_id
            }
            ScheduleTarget::PingProject => {
                let mut proposed_work_items = Vec::new();
                if task.required_harness.is_some()
                    || task.required_model.is_some()
                    || !task.skills.is_empty()
                    || task.access.is_some()
                {
                    proposed_work_items.push(anvil_projects::ProposedWorkItem {
                        title: task.title.clone(),
                        prompt: task.prompt.clone(),
                        priority: 0,
                        target_harness: task.required_harness.clone(),
                        required_model: task.required_model.clone(),
                        access: task.access,
                        skills: task.skills.clone(),
                        owned_paths: Vec::new(),
                        role: Some("scheduled-task".to_string()),
                    });
                }
                let signal_id = format!(
                    "sig-sch-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                );
                let packet = ProjectSignalPacket {
                    signal_id: signal_id.clone(),
                    project_id: target_pid.clone(),
                    source_kind: ProjectSignalSourceKind::Scheduler,
                    source_id: task.id.clone(),
                    source_label: task.title.clone(),
                    trigger_reason: trigger_reason.to_string(),
                    summary: task.prompt.clone(),
                    completed_work_ids: completed_ids,
                    profile_id: None,
                    required_harness: task.required_harness.clone(),
                    required_model: task.required_model.clone(),
                    proposed_work_items,
                    created_at: Utc::now(),
                };
                self.in_flight_schedules
                    .lock()
                    .await
                    .insert(in_flight_key.clone());
                if self
                    .floor_tx()
                    .send(ProjectFloorTrigger::InternalSignal {
                        project_id: target_pid.clone(),
                        signal: Box::new(packet),
                    })
                    .is_err()
                {
                    self.in_flight_schedules.lock().await.remove(&in_flight_key);
                }
                signal_id
            }
            ScheduleTarget::AskProjectQuestion {
                question,
                context_summary,
                choices,
            } => {
                let q_id = format!(
                    "pmq-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                );
                let mut facts = OutboundFacts::default()
                    .with_subject(task.title.clone())
                    .with_question(question.clone())
                    .with_question_id(q_id.clone());
                if let Some(ctx) = context_summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    facts = facts
                        .with_fact(ctx.to_string())
                        .with_question_context(ctx.to_string());
                }
                if !choices.is_empty() {
                    facts = facts.with_choices(choices.clone());
                }
                let mut item = OutboundItem::question(
                    format!("project:{target_pid}"),
                    question.clone(),
                )
                .with_lane("project")
                .with_project(target_pid.to_string())
                .with_requires_reply(true)
                .with_facts(facts)
                .with_title(task.title.clone());
                if !choices.is_empty() {
                    let candidate_dto = QuestionPromptDto {
                        prompt_id: q_id.clone(),
                        source: QuestionPromptSource::AnvilAgent,
                        title: task.title.clone(),
                        summary: context_summary.clone(),
                        project_id: Some(target_pid.to_string()),
                        harness: None,
                        worker_id: None,
                        thread_id: None,
                        destination: Some("local_chat".to_string()),
                        topic_key: Some(format!("schedule_question:{}", task.id)),
                        fingerprint: None,
                        superseded_by: None,
                        questions: vec![StructuredQuestionDto {
                            id: "q1".to_string(),
                            header: Some(task.title.clone()),
                            question: question.clone(),
                            options: choices
                                .iter()
                                .map(|c| QuestionOptionDto {
                                    label: c.clone(),
                                    description: None,
                                    recommended: c.to_ascii_lowercase().contains("(recommended)"),
                                })
                                .collect(),
                            multi_select: false,
                            allow_other: true,
                            is_secret: false,
                        }],
                        status: QuestionPromptStatus::Pending,
                        answers: Vec::new(),
                        resolved_by: None,
                        created_at: Utc::now(),
                        resolved_at: None,
                    };
                    let cooldown_h = self.inbox_steward.config().topic_reask_cooldown_hours;
                    match crate::inbox_ingress::admit_question_prompt(
                        &self.daemon_store,
                        candidate_dto,
                        cooldown_h,
                        Utc::now(),
                    ) {
                        Ok(crate::inbox_ingress::QuestionAdmissionResult::AdmittedNew(dto)) => {
                            let widget = question_prompt_dto_to_widget(&dto);
                            item = item.with_widget(ChatWidget::QuestionPrompt(widget));
                        }
                        Ok(crate::inbox_ingress::QuestionAdmissionResult::UpdatedExisting(dto)) => {
                            let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                                destination: dto
                                    .destination
                                    .clone()
                                    .unwrap_or_else(|| "local_chat".to_string()),
                                prompt: dto.clone(),
                            });
                            return dto.prompt_id;
                        }
                        Ok(crate::inbox_ingress::QuestionAdmissionResult::AlreadyResolved {
                            prompt,
                            ..
                        }) => {
                            return prompt.prompt_id;
                        }
                        Err(_) => {}
                    }
                }
                let _ = self.outbound_bus().publish(item).await;
                q_id
            }
            ScheduleTarget::RunSystemOps { .. } => {
                self.dispatch_scheduled_system_ops_task(task, trigger_reason)
                    .await
            }
        }
    }

    /// Dispatch a due [`ScheduleTarget::RunSystemOps`] task directly to System Ops (`lane_ops`)
    /// without requiring any tracked project, publishing its finished summary to Chat/Studio/Mobile.
    async fn dispatch_scheduled_system_ops_task(
        &self,
        task: &ScheduledTask,
        trigger_reason: &str,
    ) -> String {
        let run_id = format!(
            "ops-sch-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let target_node = match &task.target {
            ScheduleTarget::RunSystemOps { target_node } => target_node
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            _ => None,
        };
        if let Some(ops_agent) = self.resolve_system_ops_agent() {
            let rt = self.clone();
            let in_flight = Arc::clone(&self.in_flight_schedules);
            let ops_key = schedule_in_flight_key(
                &task.id,
                &ProjectId::new(SYSTEM_OPS_SCHEDULE_SCOPE),
            );
            let task_id = task.id.clone();
            let title = task.title.clone();
            let prompt = task.prompt.clone();
            let reason = trigger_reason.to_string();
            let rid = run_id.clone();
            in_flight.lock().await.insert(ops_key.clone());
            tokio::spawn(async move {
                let (ev_tx, mut ev_rx) = broadcast::channel::<CategorizerEvent>(128);
                let rt_fwd = rt.clone();
                let fwd_task = tokio::spawn(async move {
                    while let Ok(ev) = ev_rx.recv().await {
                        rt_fwd.forward_categorizer_event(ev);
                    }
                });

                let mut global_context = rt.registry().global_context().await.unwrap_or_default();
                global_context.nodes = rt.cluster_node_summaries().await;
                global_context.quota_summary = rt.cached_quota_summary_line().await;
                let history_tail = rt.history().recent(6).await.unwrap_or_default();
                let resources = rt.inspect_node_resources(target_node.as_deref()).await;
                let node_lines: Vec<String> = resources
                    .nodes
                    .iter()
                    .filter(|n| n.online)
                    .map(|n| {
                        format!(
                            "- `{}`: disk={:.1}% avail ({:.1} / {:.1} GiB on {}), mem={:.1}% used, cpu={:.1}%, active_builders={}",
                            n.node_label,
                            n.canonical_disk_available_percent().unwrap_or(0.0),
                            n.disk_available_gib,
                            n.disk_total_gib,
                            n.disk_path,
                            n.mem_used_percent,
                            n.cpu_usage_percent.unwrap_or(0.0),
                            n.active_builders
                        )
                    })
                    .collect();
                let target_desc = target_node
                    .as_deref()
                    .unwrap_or("local (or all online nodes as needed)");
                let directive = format!(
                    "[Global Scheduler -> System Ops]\n\
                     Schedule: `{task_id}` — {title}\n\
                     Trigger: {reason}\n\
                     Target Node: {target_desc}\n\n\
                     Live Node Telemetry:\n{}\n\n\
                     Scheduled Instructions:\n{prompt}\n\n\
                     Guardrails:\n\
                     - Never edit user project source files, downgrade models, kill active builds, or delete persisted Anvil data (`~/.local/share/anvil-agentd`, `~/.local/share/anvil-viz/recordings`, `/var/lib/anvil-agentd`), credentials, dirty git work, or non-regenerable user state/archives without asking the operator in chat first.\n\
                     - Keep your final report concise with concrete numbers (before/after free GiB & %, items cleaned, and any large non-regenerable items needing operator approval).",
                    if node_lines.is_empty() {
                        "- (no online node telemetry sampled)".to_string()
                    } else {
                        node_lines.join("\n")
                    }
                );

                let burst_id = anvil_messages::BurstId::generate();
                let configured_model = ops_agent.resolved_model_name();
                let _ = ev_tx.send(CategorizerEvent::ResponderStarted {
                    call_id: rid.clone(),
                    burst_id: burst_id.clone(),
                    lane: "system_ops".to_string(),
                    project_id: None,
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!("[Scheduled OPS: {title}] {prompt}"),
                    context_preview: global_context.render_for_prompt(),
                });

                let req = SystemOpsRequest {
                    call_id: rid.clone(),
                    burst_id: burst_id.clone(),
                    project_id: None,
                    topic: format!("scheduled_system_ops:{task_id}"),
                    directive,
                    history_tail,
                    global_context,
                };

                let (completed_ok, report_text) = match ops_agent.handle(req, Some(&ev_tx)).await {
                    Ok(out) => {
                        let _ = ev_tx.send(CategorizerEvent::ResponderCompleted {
                            call_id: rid.clone(),
                            burst_id,
                            lane: "system_ops".to_string(),
                            project_id: None,
                            model: out.model.or(configured_model),
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.content.clone(),
                        });
                        (true, out.content.trim().to_string())
                    }
                    Err(err) => {
                        let _ = ev_tx.send(CategorizerEvent::ResponderFailed {
                            call_id: rid.clone(),
                            burst_id,
                            lane: "system_ops".to_string(),
                            project_id: None,
                            model: configured_model,
                            error: err.to_string(),
                            destination: None,
                            message_ids: Vec::new(),
                        });
                        (
                            false,
                            format!("Scheduled System Ops run `{title}` (`{task_id}`) failed: {err}"),
                        )
                    }
                };

                if !report_text.is_empty() {
                    let mut facts = OutboundFacts::default()
                        .with_subject(format!("Scheduled System Ops: {title}"))
                        .with_scope_completed(completed_ok)
                        .with_fact(format!("schedule_id={task_id}"))
                        .with_fact(format!("trigger={reason}"));
                    if let Some(node) = target_node.as_deref() {
                        facts = facts.with_fact(format!("target_node={node}"));
                    }
                    facts = facts.with_facts(
                        report_text
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .take(12)
                            .map(ToString::to_string),
                    );
                    let item = if completed_ok {
                        OutboundItem::result(format!("system_ops:schedule:{task_id}"), report_text)
                    } else {
                        OutboundItem::blocker(format!("system_ops:schedule:{task_id}"), report_text)
                    };
                    let _ = rt
                        .outbound_bus()
                        .publish(
                            item.with_lane("system_ops")
                                .with_title(format!("System Ops · {title}"))
                                .with_facts(facts)
                                .with_requires_reply(false)
                                .with_batchable(false),
                        )
                        .await;
                }

                drop(ev_tx);
                let _ = fwd_task.await;
                in_flight.lock().await.remove(&ops_key);
            });
        }
        run_id
    }

    /// Fire any configured `AgentTrigger::OnStackDrained` Event Listeners when a project's
    /// active + queued work stack is completely drained AND all open leases are settled/released.
    async fn check_stack_drained_listeners(&self, project_id: &ProjectId) {
        if !self.leadership.is_writable_leader() {
            return;
        }
        let Ok(Some(proj)) = self.registry().get_project(project_id).await else {
            return;
        };
        if proj.properties.builder_paused {
            return;
        }
        let Ok(stack) = self.registry().project_stack(project_id).await else {
            return;
        };
        if !stack.is_idle() {
            return;
        }
        let open_leases = self
            .registry()
            .list_active_leases(project_id)
            .await
            .unwrap_or_default();
        if !open_leases.is_empty() {
            return;
        }
        let Ok(profiles) = self.registry().list_agent_profiles(project_id).await else {
            return;
        };
        let matching: Vec<(AgentProfile, bool)> = profiles
            .into_iter()
            .filter_map(|p| p.stack_drained_trigger().map(|ignore_int| (p, ignore_int)))
            .collect();
        if matching.is_empty() {
            return;
        }
        let completed = self
            .registry()
            .completed_work_history(project_id, 20)
            .await
            .unwrap_or_default();
        if completed.is_empty() {
            return;
        }
        for (profile, ignore_internal_work) in matching {
            let eligible: Vec<String> = completed
                .iter()
                .filter(|w| !ignore_internal_work || !w.is_internal())
                .map(|w| w.id.to_string())
                .collect();
            if eligible.is_empty() {
                continue;
            }
            let batch_sig = eligible.join(",");
            let durable_wm = self
                .registry()
                .get_stack_drain_watermark(project_id)
                .await
                .ok()
                .flatten();
            let key = (project_id.clone(), profile.id.clone());
            {
                let mut watermarks = self.stack_drained_watermarks.lock().await;
                let mem_match = watermarks.get(&key).map(String::as_str) == Some(batch_sig.as_str());
                let db_match = durable_wm.as_deref() == Some(batch_sig.as_str());
                if mem_match || db_match {
                    watermarks.insert(key, batch_sig);
                    continue;
                }
                watermarks.insert(key, batch_sig.clone());
            }
            let _ = self
                .registry()
                .set_stack_drain_watermark(project_id, &batch_sig)
                .await;
            let _ = self.agent_wake_tx().send(AgentWakeRequest {
                wake_id: format!(
                    "wake-lst-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                ),
                source_kind: "listener".to_string(),
                source_id: "on_stack_drained".to_string(),
                source_label: format!("Stack Drain Hook ({})", proj.name),
                project_id: project_id.clone(),
                profile_id: profile.id.clone(),
                trigger_reason: "stack_drained".to_string(),
                context_prompt: format!(
                    "Work stack drained (0 active, 0 queued, 0 open leases) after completing [{}].",
                    eligible.join(", ")
                ),
                completed_work_ids: eligible,
                required_harness: None,
                required_model: None,
                skills: profile.skills.clone(),
                target_url: profile.target_url.clone(),
                launch_hint: profile.launch_hint.clone(),
                target_node: None,
            });
        }
    }

    fn emit_project_upserted(&self, project: &Project) {
        let mut portable_props = project.properties.clone();
        if let anvil_projects::PropertyState::Acquired(ref mut b) = portable_props.git_repo
            && b.worker_id.is_local()
        {
            b.worker_id = WorkerId::new(self.identity.node_id.as_str());
        }
        for rep in &mut portable_props.workspace_replicas {
            if rep.worker_id.is_local() {
                rep.worker_id = WorkerId::new(self.identity.node_id.as_str());
            }
            if rep.worker_label.is_empty()
                && rep.worker_id.as_str() == self.identity.node_id.as_str()
            {
                rep.worker_label = self.identity.label.clone();
            }
        }
        let binding = portable_props.git_repo.as_acquired();
        let host_status = self
            .leadership
            .workspace_host_status(binding.map(|b| &b.worker_id));
        let workspace_host = binding.map(|b| NodeId::new(b.worker_id.as_str()));
        let properties_json = serde_json::to_value(&portable_props).ok();
        let _ = self.emit_event(DaemonEvent::ProjectUpserted {
            project_id: project.id.to_string(),
            name: project.name.clone(),
            summary: project.summary.clone(),
            aliases: project.aliases.clone(),
            workspace_host,
            workspace_path: binding.map(|b| b.path.clone()),
            host_status,
            preferred_harness: portable_props.preferred_harness.to_string(),
            preferred_model: portable_props.preferred_model.clone(),
            builder_paused: portable_props.builder_paused,
            stack_revision: project.stack_revision,
            properties_json,
        });
    }

    async fn project_revision(&self, project_id: &ProjectId) -> u64 {
        self.registry()
            .get_project(project_id)
            .await
            .ok()
            .flatten()
            .map(|p| p.stack_revision)
            .unwrap_or(0)
    }

    async fn project_worker_and_harness(&self, project_id: &ProjectId) -> (WorkerId, HarnessKind) {
        self.registry()
            .get_project(project_id)
            .await
            .ok()
            .flatten()
            .map(|p| {
                (
                    p.properties
                        .git_repo
                        .as_acquired()
                        .map(|b| b.worker_id.clone())
                        .unwrap_or_else(|| WorkerId::new(self.identity.node_id.as_str())),
                    p.properties.preferred_harness,
                )
            })
            .unwrap_or_else(|| (WorkerId::new(self.identity.node_id.as_str()), HarnessKind::Pi))
    }

    async fn resolve_thread_worker_and_harness(
        &self,
        project_id: &ProjectId,
        thread_id: &str,
    ) -> (WorkerId, HarnessKind) {
        if let Ok(threads) = self.registry().list_threads(project_id).await
            && let Some(found) = threads.into_iter().find(|t| t.thread_id == thread_id)
        {
            return (found.worker_id, found.harness_kind);
        }
        if let Ok(leases) = self.registry().list_active_leases(project_id).await
            && let Some(found) = leases.into_iter().find(|l| l.thread_id == thread_id)
        {
            return (found.worker_id, found.harness_kind);
        }
        let (wid, default_harness) = self.project_worker_and_harness(project_id).await;
        if let Some((prefix, _)) = thread_id.split_once('-')
            && let Some(parsed) = HarnessKind::parse_loose(prefix)
        {
            return (wid, parsed);
        }
        // Check live worker adapters across all harnesses before falling back to project default,
        // so real provider session UUIDs (Claude/Codex/Agy/Pi) never misattribute to a sibling bay.
        for candidate_harness in [
            HarnessKind::Codex,
            HarnessKind::Claude,
            HarnessKind::Agy,
            HarnessKind::Pi,
        ] {
            if let Ok(Some(snap)) = self
                .workers()
                .thread_snapshot(project_id, &wid, candidate_harness)
                .await
                && snap.thread_id == thread_id
            {
                return (wid, candidate_harness);
            }
        }
        (wid, default_harness)
    }

    fn worker_ids_match(&self, a: &WorkerId, b: &WorkerId) -> bool {
        if a == b {
            return true;
        }
        let local_node = self.identity.node_id.as_str();
        let a_local = a.is_local() || a.as_str() == local_node;
        let b_local = b.is_local() || b.as_str() == local_node;
        a_local && b_local
    }

    /// Returns `true` when a terminal worker event (`AgentSettled` / `Error`) originates from a
    /// `thread_id` whose lease has already been released/displaced or superseded by another open
    /// lease on the same `(worker_id, harness_kind)` (wi-8).
    async fn is_stale_worker_thread_event(
        &self,
        project_id: &ProjectId,
        thread_id: &str,
        canonical_wid: &WorkerId,
        harness: HarnessKind,
    ) -> bool {
        if thread_id.trim().is_empty() {
            return false;
        }
        let leases = self
            .registry()
            .list_leases(project_id, 64)
            .await
            .unwrap_or_default();
        if leases.is_empty() {
            return false;
        }
        // 1. If this exact thread currently owns an open lease, the event is authoritative.
        if leases
            .iter()
            .any(|l| l.state.is_open() && l.thread_id == thread_id)
        {
            return false;
        }
        // 2. If this thread belongs to an already-closed (Released/Settled) lease and does not
        //    hold any open lease, it is a delayed event after release or displacement.
        if leases
            .iter()
            .any(|l| !l.state.is_open() && l.thread_id == thread_id)
        {
            return true;
        }
        // 3. If another thread currently holds an open lease on the same `(worker_id, harness)`
        //    (with a real, non-placeholder thread_id), this event belongs to a displaced/foreign
        //    execution on that slot.
        let placeholder_tid = format!("{harness}-{project_id}");
        if leases.iter().any(|l| {
            l.state.is_open()
                && l.harness_kind == harness
                && self.worker_ids_match(&l.worker_id, canonical_wid)
                && !l.thread_id.is_empty()
                && l.thread_id != placeholder_tid
                && l.thread_id != thread_id
        }) {
            return true;
        }
        false
    }
}

#[derive(Clone)]
struct ResolvedAiComponents {
    categorizer: Option<Arc<dyn BurstCategorizer>>,
    responder: Option<Arc<dyn ResponseSpeaker>>,
    organizer: Option<Arc<dyn ProjectStackOrganizer>>,
    composer: Option<Arc<dyn OutboundComposer>>,
    discoverer: Option<Arc<dyn ProjectDiscoverer>>,
    system_ops: Option<Arc<dyn SystemOpsAgent>>,
    goal_director: Option<Arc<dyn GoalDirectorAgent>>,
    human_trier: Option<Arc<dyn HumanTrierAgent>>,
    shared_model: Option<harness::prelude::FallbackModel>,
    building_models: Option<BuildingModelRegistry>,
    llm_status: LlmProviderStatus,
}

#[allow(clippy::too_many_arguments)]
fn build_pipeline_on_existing_bus(
    runtime: &AnvilRuntime,
    self_node: &NodeId,
    enable_live_llm: bool,
    ai: &ResolvedAiComponents,
    history: Arc<dyn HistoryStore>,
    registry: ProjectRegistry,
    workers: WorkerRegistry,
    outbound_bus: OutboundChatBus,
) -> (Option<BurstPipeline>, Option<Arc<dyn ProjectStackOrganizer>>) {
    let final_system_ops: Option<Arc<dyn SystemOpsAgent>> = runtime.resolve_system_ops_agent();
    let final_goal_director: Option<Arc<dyn GoalDirectorAgent>> =
        runtime.resolve_goal_director_agent();
    let final_human_trier: Option<Arc<dyn HumanTrierAgent>> = runtime.resolve_human_trier_agent();

    let pm_ops_bridge: Option<Arc<dyn ProjectSystemOpsPort>> = final_system_ops
        .as_ref()
        .map(|ops| runtime.project_system_ops_bridge(Arc::clone(ops)));
    let pm_trier_bridge: Option<Arc<dyn ProjectHumanTrierPort>> = final_human_trier
        .as_ref()
        .map(|trier| runtime.project_human_trier_bridge(Arc::clone(trier)));
    let pm_builder_q_bridge: Arc<dyn ProjectBuilderQuestionPort> =
        runtime.project_builder_question_bridge();
    let pm_artifact_bridge: Arc<dyn ProjectArtifactPort> = runtime.project_artifact_bridge();
    let pm_producer_bridge: Arc<dyn ProjectArtifactProducerPort> =
        runtime.project_artifact_producer_bridge(ai.building_models.clone());

    let final_organizer: Option<Arc<dyn ProjectStackOrganizer>> =
        ai.organizer.clone().or_else(|| {
            if enable_live_llm {
                ai.shared_model
                    .clone()
                    .or_else(|| build_live_openai_model().ok().map(|(m, _)| m))
                    .map(|model| {
                        let mut org = HarnessProjectOrganizer::new(model)
                            .with_workers(workers)
                            .with_history(Arc::clone(&history))
                            .with_builder_questions(Arc::clone(&pm_builder_q_bridge))
                            .with_artifacts(Arc::clone(&pm_artifact_bridge))
                            .with_artifact_producer(Arc::clone(&pm_producer_bridge))
                            .with_browser_mcp(Arc::new(
                                crate::browser::RuntimeSpecialistBrowserMcpPort,
                            ))
                            .with_outbound(
                                Arc::new(outbound_bus.clone()) as Arc<dyn OutboundPublisher>
                            );
                        if let Some(ref bm) = ai.building_models {
                            org = org.with_building_models(bm.clone());
                        }
                        if let Some(ref bridge) = pm_ops_bridge {
                            org = org.with_system_ops(Arc::clone(bridge));
                        }
                        if let Some(ref bridge) = pm_trier_bridge {
                            org = org.with_human_trier(Arc::clone(bridge));
                        }
                        Arc::new(org) as Arc<dyn ProjectStackOrganizer>
                    })
            } else {
                None
            }
        });

    let cluster_provider: Arc<dyn ClusterContextProvider> =
        Arc::new(RuntimeClusterContextProvider::new(runtime.clone()));

    let adopter: Arc<dyn WorkspaceAdopter> = Arc::new(RuntimeLocalWorkspaceAdopter {
        self_node: self_node.clone(),
        runtime: runtime.clone(),
    });

    let pipeline = ai.categorizer.clone().map(|cat| {
        let mut pipe = BurstPipeline::new(cat, history, registry)
            .with_outbound_bus(outbound_bus)
            .with_workspace_adopter(adopter)
            .with_cluster_context_provider(cluster_provider);
        if let Some(resp) = ai.responder.clone() {
            pipe = pipe.with_responder(resp);
        }
        if let Some(org) = final_organizer.clone() {
            pipe = pipe.with_project_organizer(org);
        }
        if let Some(disc) = ai.discoverer.clone() {
            pipe = pipe.with_project_discoverer(disc);
        }
        if let Some(ops) = final_system_ops.clone() {
            pipe = pipe.with_system_ops_agent(ops);
        }
        if let Some(gd) = final_goal_director.clone() {
            pipe = pipe.with_goal_director_agent(gd);
        }
        if let Some(trier) = final_human_trier.clone() {
            pipe = pipe.with_human_trier_agent(trier);
        }
        pipe
    });

    (pipeline, final_organizer)
}

struct BuiltPipelineStack {
    outbound_bus: OutboundChatBus,
    pipeline: Option<BurstPipeline>,
    final_organizer: Option<Arc<dyn ProjectStackOrganizer>>,
}

#[allow(clippy::too_many_arguments)]
fn build_pipeline_stack(
    runtime: &AnvilRuntime,
    self_node: &NodeId,
    enable_live_llm: bool,
    outbound_batch_config: OutboundBatchConfig,
    ai: &ResolvedAiComponents,
    history: Arc<dyn HistoryStore>,
    registry: ProjectRegistry,
    workers: WorkerRegistry,
) -> Result<BuiltPipelineStack> {
    let verifier: Arc<dyn StackReceiptVerifier> = Arc::new(registry.clone());
    let outbound_bus = OutboundChatBus::spawn_with_verifier(
        Arc::clone(&history),
        ai.composer.clone(),
        Some(verifier),
        outbound_batch_config,
    )
    .map_err(|e| RuntimeError::Internal(format!("spawn outbound bus: {e}")))?;

    let (pipeline, final_organizer) = build_pipeline_on_existing_bus(
        runtime,
        self_node,
        enable_live_llm,
        ai,
        history,
        registry,
        workers,
        outbound_bus.clone(),
    );
    Ok(BuiltPipelineStack {
        outbound_bus,
        pipeline,
        final_organizer,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_ai_components(
    enable_live_llm: bool,
    cat_ov: Option<Arc<dyn BurstCategorizer>>,
    resp_ov: Option<Arc<dyn ResponseSpeaker>>,
    org_ov: Option<Arc<dyn ProjectStackOrganizer>>,
    comp_ov: Option<Arc<dyn OutboundComposer>>,
    disc_ov: Option<Arc<dyn ProjectDiscoverer>>,
    ops_ov: Option<Arc<dyn SystemOpsAgent>>,
    gd_ov: Option<Arc<dyn GoalDirectorAgent>>,
    trier_ov: Option<Arc<dyn HumanTrierAgent>>,
    history: Arc<dyn HistoryStore>,
    _workers: WorkerRegistry,
    initial_building_models: BTreeMap<String, String>,
) -> ResolvedAiComponents {
    if !enable_live_llm {
        return ResolvedAiComponents {
            categorizer: cat_ov,
            responder: resp_ov,
            organizer: org_ov,
            composer: comp_ov,
            discoverer: disc_ov,
            system_ops: ops_ov,
            goal_director: gd_ov,
            human_trier: trier_ov,
            shared_model: None,
            building_models: None,
            llm_status: LlmProviderStatus {
                configured: false,
                provider: "disabled".to_string(),
                model: "none".to_string(),
                auth_source: "none".to_string(),
                fallback_tiers: Vec::new(),
                error: None,
            },
        };
    }

    match build_live_openai_model() {
        Ok((model, status)) => {
            let bm = BuildingModelRegistry::new(model.clone(), status.model.clone());
            bm.replace_all(initial_building_models);
            let cat = cat_ov.unwrap_or_else(|| {
                Arc::new(HarnessCategorizer::new(model.clone()).with_building_models(bm.clone()))
            });
            let resp = resp_ov.unwrap_or_else(|| {
                Arc::new(
                    HarnessResponder::new(model.clone())
                        .with_building_models(bm.clone())
                        .with_history(Arc::clone(&history)),
                )
            });
            let comp = comp_ov.unwrap_or_else(|| {
                let comp_model = build_outbound_instant_model()
                    .map(|(m, _)| m)
                    .unwrap_or_else(|_| model.clone());
                Arc::new(HarnessOutboundComposer::new(comp_model).with_building_models(bm.clone()))
            });
            let disc = disc_ov.or_else(|| {
                LocalHomeDiscoverySource::from_home().ok().map(|src| {
                    Arc::new(HarnessProjectDiscoverer::new(
                        model.clone(),
                        Arc::new(src) as Arc<dyn ProjectDiscoverySource>,
                    )) as Arc<dyn ProjectDiscoverer>
                })
            });
            ResolvedAiComponents {
                categorizer: Some(cat),
                responder: Some(resp),
                organizer: org_ov,
                composer: Some(comp),
                discoverer: disc,
                system_ops: ops_ov,
                goal_director: gd_ov,
                human_trier: trier_ov,
                shared_model: Some(model),
                building_models: Some(bm),
                llm_status: status,
            }
        }
        Err(err) => ResolvedAiComponents {
            categorizer: cat_ov,
            responder: resp_ov,
            organizer: org_ov,
            composer: comp_ov,
            discoverer: disc_ov,
            system_ops: ops_ov,
            goal_director: gd_ov,
            human_trier: trier_ov,
            shared_model: None,
            building_models: None,
            llm_status: LlmProviderStatus {
                configured: false,
                provider: "unconfigured".to_string(),
                model: "none".to_string(),
                auth_source: "none".to_string(),
                fallback_tiers: Vec::new(),
                error: Some(err.to_string()),
            },
        },
    }
}

fn map_outbound_delivery(
    delivery: OutboundDelivery,
    metadata_json: Option<serde_json::Value>,
) -> DaemonEvent {
    let widgets = delivery
        .widgets
        .into_iter()
        .map(|w| match w {
            ChatWidget::ProjectQueueReceipt(r) => ChatWidgetDto::QueueReceipt(ChatReceiptDto {
                receipt_key: r.receipt_key,
                supersedes_key: r.supersedes_key,
                project_id: r.project_id,
                project_name: r.project_name,
                goal: r.goal,
                understood: r.understood,
                status: r.status.as_str().to_string(),
                work_item_ids: r.work_item_ids,
                active_work_item_id: r.active_work_item_id,
                next_step: if r.next_step.is_empty() {
                    None
                } else {
                    Some(r.next_step)
                },
                stack_revision: r.stack_revision,
                items: r
                    .items
                    .into_iter()
                    .map(|it| ChatReceiptItemDto {
                        title: it.title,
                        status: it.status.as_str().to_string(),
                    })
                    .collect(),
                executing_node: r.executing_node,
                project_remaining_active: r.project_remaining_active,
                project_remaining_queued: r.project_remaining_queued,
                cluster_remaining_active: r.cluster_remaining_active,
                cluster_remaining_queued: r.cluster_remaining_queued,
                cluster_active_projects: r.cluster_active_projects,
                warnings: r.warnings,
                dependency_issues: r.dependency_issues,
                technical_caveats: r.technical_caveats,
                files_modified: r.files_modified,
                verification_evidence: r.verification_evidence,
                artifact_paths: r.artifact_paths,
            }),
            ChatWidget::GoalDispatchNotice(n) => {
                let status = match n.status.as_str() {
                    "awaiting_approval" => GoalDispatchStatus::AwaitingApproval,
                    "dispatched" => GoalDispatchStatus::Dispatched,
                    "completed" => GoalDispatchStatus::Completed,
                    "failed" => GoalDispatchStatus::Failed,
                    "vetoed" => GoalDispatchStatus::Vetoed,
                    "skipped" => GoalDispatchStatus::Skipped,
                    _ => GoalDispatchStatus::PendingVeto,
                };
                ChatWidgetDto::GoalDispatchNotice(GoalDispatchNoticeDto {
                    dispatch_id: n.dispatch_id,
                    goal_id: n.goal_id,
                    goal_title: n.goal_title,
                    project_id: n.project_id,
                    title: n.title,
                    provider: n.provider,
                    required_harness: n.required_harness,
                    required_model: n.required_model,
                    rationale: n.rationale,
                    status,
                    execute_at: n.execute_at,
                    remaining_percent_label: n.remaining_percent_label,
                    reset_countdown_label: n.reset_countdown_label,
                })
            }
            ChatWidget::QuestionPrompt(qp) => {
                ChatWidgetDto::QuestionPrompt(question_prompt_widget_to_dto(qp))
            }
            ChatWidget::ArtifactGallery(g) => ChatWidgetDto::ArtifactGallery(ArtifactGalleryDto {
                project_id: g.project_id,
                title: g.title,
                summary: g.summary,
                artifacts: g
                    .artifacts
                    .into_iter()
                    .map(|a| ArtifactGalleryItemDto {
                        artifact_id: a.artifact_id,
                        project_id: a.project_id,
                        title: a.title,
                        caption: a.caption,
                        artifact_kind: a.artifact_kind,
                        mime_type: a.mime_type,
                        url: a.url,
                        size_bytes: a.size_bytes,
                        source_kind: a.source_kind,
                        retention: a.retention,
                        expires_at: a.expires_at,
                        duration_ms: a.duration_ms,
                    })
                    .collect(),
            }),
        })
        .collect();
    let requires_reply = delivery.items.iter().any(|i| i.requires_reply);
    let items = delivery
        .items
        .into_iter()
        .map(|i| {
            let is_blocker = i.kind == anvil_categorizer::OutboundKind::Blocker;
            let question = i
                .facts
                .question
                .filter(|q| !(is_blocker && is_generic_blocker_question(q)));
            ChatDeliveryItemDto {
                id: i.id,
                source: i.source_component,
                kind: i.kind.as_str().to_string(),
                title: i.title,
                project_id: i.project_id,
                lane: i.lane,
                requires_reply: i.requires_reply,
                question,
                choices: i.facts.choices,
            }
        })
        .collect();

    DaemonEvent::OutboundDelivered {
        delivery_id: delivery.batch_id,
        message_id: delivery.message_id,
        history_seq: delivery.seq,
        destination: delivery.destination.key(),
        project_id: delivery.project_id,
        lane: delivery.lane,
        content: delivery.content,
        widgets,
        items,
        requires_reply,
        composed: delivery.composed,
        fallback_used: delivery.fallback_used,
        model: delivery.model,
        input_tokens: delivery.input_tokens,
        output_tokens: delivery.output_tokens,
        metadata_json,
    }
}

/// Detect generic boilerplate blocker prompts that carry no actual blocker details on their own.
pub(crate) fn is_generic_blocker_question(q: &str) -> bool {
    let normalized = q
        .trim()
        .trim_end_matches(['?', '.', '!'])
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "how would you like to proceed"
            | "what would you like to do"
            | "how should we proceed"
            | "how should i proceed"
            | "please confirm how to proceed"
    )
}

/// Returns `true` when an unstructured `blocker` outbound item is already covered by an active
/// `WaitingForUser` Live Browser Handoff (matching session ID or owning project), so emitting a
/// second `pending_replies` banner at the bottom of chat would duplicate the top handoff banner.
pub(crate) fn blocker_covered_by_handoffs(
    handoffs: &[BrowserHandoffSessionDto],
    project_id: Option<&str>,
    kind: &str,
    delivered_content: &str,
    raw_item_content: Option<&str>,
    has_question_widget: bool,
    has_choices: bool,
) -> bool {
    if kind != "blocker" || has_question_widget || has_choices {
        return false;
    }
    handoffs.iter().any(|h| {
        if h.status != BrowserHandoffStatus::WaitingForUser {
            return false;
        }
        let mentions_session = delivered_content.contains(&h.session_id)
            || raw_item_content.is_some_and(|raw| raw.contains(&h.session_id));
        let same_project = matches!(
            (h.project_id.as_deref(), project_id),
            (Some(hp), Some(pp)) if hp.eq_ignore_ascii_case(pp)
        );
        mentions_session || same_project
    })
}

/// Truncate a summary string cleanly at a word boundary (up to `max_chars` Unicode scalar values),
/// appending `…` when clipped so UI cards never end mid-word.
fn truncate_summary_clean(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let slice: String = trimmed.chars().take(max_chars).collect();
    if let Some(pos) = slice.rfind(|c: char| c.is_whitespace())
        && pos > max_chars / 2
    {
        let clean = slice[..pos].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
        return format!("{clean}…");
    }
    format!("{}…", slice.trim_end())
}

fn runtime_err_to_wire(err: RuntimeError) -> WireError {
    match err {
        RuntimeError::InvalidArgument(msg) => WireError::new(WireErrorCode::InvalidRequest, msg),
        RuntimeError::Unauthorized(msg) => WireError::new(WireErrorCode::Unauthorized, msg),
        RuntimeError::NotFound(msg) => WireError::new(WireErrorCode::NotFound, msg),
        RuntimeError::NotLeader(msg) => WireError::new(WireErrorCode::NotLeader, msg),
        other => WireError::new(WireErrorCode::Internal, other.to_string()),
    }
}

/// Canonical fine-grained scope matrix separating viewing, execution, and administration (`ANV-04`).
pub fn required_scope_for_request(req: &ClientRequest) -> AuthScope {
    match req {
        // Read-only / viewing operations
        ClientRequest::Hello { .. }
        | ClientRequest::Ping
        | ClientRequest::GetHealth
        | ClientRequest::GetClusterStatus
        | ClientRequest::GetClusterDoctor
        | ClientRequest::GetReconciliationStatus
        | ClientRequest::DiscoverMeshPeers
        | ClientRequest::ProbePeer { .. }
        | ClientRequest::InspectSubscriptionQuotas { .. }
        | ClientRequest::InspectNodeResources { .. }
        | ClientRequest::GetGoalDirectorOverview { .. }
        | ClientRequest::GetDailyUsageAnalytics { .. }
        | ClientRequest::GetOpsPolicy
        | ClientRequest::ListBrowserHandoffs
        | ClientRequest::CaptureBrowserHandoffFrame { .. }
        | ClientRequest::ListProfiles
        | ClientRequest::GetChatTimeline { .. }
        | ClientRequest::GetPendingReplies { .. }
        | ClientRequest::ListQuestionPrompts { .. }
        | ClientRequest::ListChats { .. }
        | ClientRequest::SearchChatArchive { .. }
        | ClientRequest::Subscribe { .. }
        | ClientRequest::FetchEventsPage { .. }
        | ClientRequest::Unsubscribe
        | ClientRequest::ListProjects
        | ClientRequest::GetGlobalContext
        | ClientRequest::InspectWorkspaceFsTree { .. }
        | ClientRequest::InspectWorkspaceFileDiff { .. }
        | ClientRequest::ListWorkspaceSyncConflicts { .. }
        | ClientRequest::InspectReplicaRecovery { .. }
        | ClientRequest::ListHarnesses
        | ClientRequest::GetBuildingModels
        | ClientRequest::ListAgentProfiles { .. }
        | ClientRequest::ListProjectArtifacts { .. }
        | ClientRequest::GetProjectArtifact { .. }
        | ClientRequest::ListScheduledTasks { .. }
        | ClientRequest::ListComposableContexts
        | ClientRequest::PreviewComposedContexts { .. }
        | ClientRequest::ListAvailableSkills { .. }
        | ClientRequest::GetProjectThreads { .. }
        | ClientRequest::GetProjectHarnessEvents { .. }
        | ClientRequest::GetProjectEvidence { .. }
        | ClientRequest::GetProjectLeases { .. }
        | ClientRequest::ClaimPairingCode { .. }
        | ClientRequest::InspectBuildingExecution { .. }
        | ClientRequest::InspectContextComposition { .. }
        | ClientRequest::GetMessageTrace { .. }
        | ClientRequest::ListRecentMessageTraces { .. }
        | ClientRequest::GetExecutionInbox
        | ClientRequest::GetInboxStewardConfig
        | ClientRequest::GetWorkItemDetail { .. }
        | ClientRequest::ListAllWorkItems { .. }
        | ClientRequest::ListExecutionCheckpoints { .. }
        | ClientRequest::AssessCheckpointRecovery { .. }
        | ClientRequest::ListInterventions { .. }
        | ClientRequest::GetClusterCapacityReport { .. } => AuthScope::View,

        // Interactive execution operations
        ClientRequest::SendMessage { .. }
        | ClientRequest::RetryMessageProcessing { .. }
        | ClientRequest::FlushBurst
        | ClientRequest::PublishOutbound { .. }
        | ClientRequest::FlushOutbound
        | ClientRequest::ResolvePendingReply { .. }
        | ClientRequest::DismissInboxEntry { .. }
        | ClientRequest::TriggerInboxCuration { .. }
        | ClientRequest::RestoreInboxCuration { .. }
        | ClientRequest::AnswerQuestion { .. }
        | ClientRequest::DismissQuestion { .. }
        | ClientRequest::CreateChat { .. }
        | ClientRequest::RegisterProject { .. }
        | ClientRequest::EnqueueWork { .. }
        | ClientRequest::ClaimNextWork { .. }
        | ClientRequest::UpdateWorkProgress { .. }
        | ClientRequest::SteerWork { .. }
        | ClientRequest::CompleteWork { .. }
        | ClientRequest::FailWork { .. }
        | ClientRequest::CancelWork { .. }
        | ClientRequest::RerouteWork { .. }
        | ClientRequest::WriteKbDoc { .. }
        | ClientRequest::SetBuilderPaused { .. }
        | ClientRequest::SetBuilderHarness { .. }
        | ClientRequest::AbortBuilder { .. }
        | ClientRequest::TriggerFeeder { .. }
        | ClientRequest::FireProjectSignal { .. }
        | ClientRequest::FireScheduledTask { .. }
        | ClientRequest::VetoGoalDispatch { .. }
        | ClientRequest::ExecuteGoalDispatchNow { .. }
        | ClientRequest::TriggerGoalDirectorSweep { .. }
        | ClientRequest::DispatchBrowserHandoffInput { .. }
        | ClientRequest::RelayBrowserOAuthCallback { .. }
        | ClientRequest::CompleteBrowserHandoff { .. }
        | ClientRequest::CloseBrowserHandoff { .. }
        | ClientRequest::SyncProjectWorkspace { .. }
        | ClientRequest::ResolveWorkspaceSyncConflict { .. }
        | ClientRequest::PromoteReplicaForRecovery { .. }
        | ClientRequest::RecordWorkEvidence { .. }
        | ClientRequest::ReopenWork { .. }
        | ClientRequest::AcknowledgeWorkReview { .. }
        | ClientRequest::UpdateWorkScope { .. }
        | ClientRequest::CaptureExecutionCheckpoint { .. }
        | ClientRequest::ResumeFromCheckpoint { .. }
        | ClientRequest::ExecuteIntervention { .. }
        | ClientRequest::RegisterProjectArtifact { .. }
        | ClientRequest::SetArtifactRetention { .. }
        | ClientRequest::DeleteProjectArtifact { .. }
        | ClientRequest::PurgeExpiredArtifacts { .. }
        | ClientRequest::SubmitArtifactFeedback { .. } => AuthScope::Execute,

        // Privileged administrative operations
        ClientRequest::ConnectPeer { .. }
        | ClientRequest::RemovePeer { .. }
        | ClientRequest::SetNodeCapabilities { .. }
        | ClientRequest::ReconcileCluster { .. }
        | ClientRequest::RunOpsCode { .. }
        | ClientRequest::CancelOpsCode { .. }
        | ClientRequest::UpdateBurstConfig { .. }
        | ClientRequest::ResetRuntime
        | ClientRequest::CreateProfile { .. }
        | ClientRequest::SwitchProfile { .. }
        | ClientRequest::UpdateProfile { .. }
        | ClientRequest::DeleteProfile { .. }
        | ClientRequest::CaptureSnapshot { .. }
        | ClientRequest::RestoreSnapshot { .. }
        | ClientRequest::UpdateSnapshot { .. }
        | ClientRequest::DeleteSnapshot { .. }
        | ClientRequest::BindWorkspace { .. }
        | ClientRequest::InitScratchWorkspace { .. }
        | ClientRequest::DismissGitRepo { .. }
        | ClientRequest::SetHarnessPersistSessions { .. }
        | ClientRequest::SetBuildingModel { .. }
        | ClientRequest::UpsertAgentProfile { .. }
        | ClientRequest::DeleteAgentProfile { .. }
        | ClientRequest::InvokeAgentProfile { .. }
        | ClientRequest::UpsertScheduledTask { .. }
        | ClientRequest::DeleteScheduledTask { .. }
        | ClientRequest::UpsertComposableContext { .. }
        | ClientRequest::DeleteComposableContext { .. }
        | ClientRequest::UpdateProjectContextConfig { .. }
        | ClientRequest::UpsertGlobalGoal { .. }
        | ClientRequest::DeleteGlobalGoal { .. }
        | ClientRequest::UpdateGoalDirectorConfig { .. }
        | ClientRequest::UpdateInboxStewardConfig { .. }
        | ClientRequest::CreatePairingCode { .. }
        | ClientRequest::ListDevices
        | ClientRequest::UpdateDeviceScopes { .. }
        | ClientRequest::RevokeDevice { .. }
        | ClientRequest::ListActiveSessions
        | ClientRequest::DisconnectSession { .. }
        | ClientRequest::RegisterNotificationHook { .. }
        | ClientRequest::ListNotificationHooks
        | ClientRequest::RemoveNotificationHook { .. }
        | ClientRequest::BranchFromHistory { .. } => AuthScope::Admin,
    }
}

fn request_requires_leader(req: &ClientRequest) -> bool {
    matches!(
        req,
        ClientRequest::SendMessage { .. }
            | ClientRequest::RetryMessageProcessing { .. }
            | ClientRequest::CreateChat { .. }
            | ClientRequest::FlushBurst
            | ClientRequest::UpdateBurstConfig { .. }
            | ClientRequest::ResetRuntime
            | ClientRequest::ListProfiles
            | ClientRequest::CreateProfile { .. }
            | ClientRequest::SwitchProfile { .. }
            | ClientRequest::UpdateProfile { .. }
            | ClientRequest::DeleteProfile { .. }
            | ClientRequest::CaptureSnapshot { .. }
            | ClientRequest::RestoreSnapshot { .. }
            | ClientRequest::UpdateSnapshot { .. }
            | ClientRequest::DeleteSnapshot { .. }
            | ClientRequest::ConnectPeer { .. }
            | ClientRequest::RemovePeer { .. }
            | ClientRequest::SetNodeCapabilities { .. }
            | ClientRequest::GetClusterDoctor
            | ClientRequest::InspectNodeResources { .. }
            | ClientRequest::GetClusterCapacityReport { .. }
            | ClientRequest::RunOpsCode { .. }
            | ClientRequest::CancelOpsCode { .. }
            | ClientRequest::ListBrowserHandoffs
            | ClientRequest::CaptureBrowserHandoffFrame { .. }
            | ClientRequest::DispatchBrowserHandoffInput { .. }
            | ClientRequest::RelayBrowserOAuthCallback { .. }
            | ClientRequest::CompleteBrowserHandoff { .. }
            | ClientRequest::CloseBrowserHandoff { .. }
            | ClientRequest::PublishOutbound { .. }
            | ClientRequest::FlushOutbound
            | ClientRequest::ResolvePendingReply { .. }
        | ClientRequest::DismissInboxEntry { .. }
            | ClientRequest::TriggerInboxCuration { .. }
            | ClientRequest::RestoreInboxCuration { .. }
            | ClientRequest::UpdateInboxStewardConfig { .. }
            | ClientRequest::AnswerQuestion { .. }
            | ClientRequest::DismissQuestion { .. }
            | ClientRequest::RegisterProject { .. }
            | ClientRequest::BindWorkspace { .. }
            | ClientRequest::InitScratchWorkspace { .. }
            | ClientRequest::SyncProjectWorkspace { .. }
            | ClientRequest::ResolveWorkspaceSyncConflict { .. }
            | ClientRequest::InspectReplicaRecovery { .. }
            | ClientRequest::PromoteReplicaForRecovery { .. }
            | ClientRequest::EnqueueWork { .. }
            | ClientRequest::ClaimNextWork { .. }
            | ClientRequest::UpdateWorkProgress { .. }
            | ClientRequest::SteerWork { .. }
            | ClientRequest::CompleteWork { .. }
            | ClientRequest::FailWork { .. }
            | ClientRequest::CancelWork { .. }
            | ClientRequest::RerouteWork { .. }
            | ClientRequest::DismissGitRepo { .. }
            | ClientRequest::WriteKbDoc { .. }
            | ClientRequest::SetBuilderPaused { .. }
            | ClientRequest::SetBuilderHarness { .. }
            | ClientRequest::SetHarnessPersistSessions { .. }
            | ClientRequest::GetBuildingModels
            | ClientRequest::SetBuildingModel { .. }
            | ClientRequest::AbortBuilder { .. }
            | ClientRequest::TriggerFeeder { .. }
            | ClientRequest::UpsertAgentProfile { .. }
            | ClientRequest::DeleteAgentProfile { .. }
            | ClientRequest::InvokeAgentProfile { .. }
            | ClientRequest::RegisterProjectArtifact { .. }
            | ClientRequest::SetArtifactRetention { .. }
            | ClientRequest::DeleteProjectArtifact { .. }
            | ClientRequest::PurgeExpiredArtifacts { .. }
            | ClientRequest::SubmitArtifactFeedback { .. }
            | ClientRequest::FireProjectSignal { .. }
            | ClientRequest::ListScheduledTasks { .. }
            | ClientRequest::UpsertScheduledTask { .. }
            | ClientRequest::DeleteScheduledTask { .. }
            | ClientRequest::FireScheduledTask { .. }
            | ClientRequest::ListComposableContexts
            | ClientRequest::UpsertComposableContext { .. }
            | ClientRequest::DeleteComposableContext { .. }
            | ClientRequest::UpdateProjectContextConfig { .. }
            | ClientRequest::GetGoalDirectorOverview { .. }
            | ClientRequest::UpsertGlobalGoal { .. }
            | ClientRequest::DeleteGlobalGoal { .. }
            | ClientRequest::UpdateGoalDirectorConfig { .. }
            | ClientRequest::TriggerGoalDirectorSweep { .. }
            | ClientRequest::VetoGoalDispatch { .. }
            | ClientRequest::ExecuteGoalDispatchNow { .. }
            | ClientRequest::RegisterNotificationHook { .. }
            | ClientRequest::RemoveNotificationHook { .. }
            | ClientRequest::RecordWorkEvidence { .. }
            | ClientRequest::ReopenWork { .. }
            | ClientRequest::AcknowledgeWorkReview { .. }
            | ClientRequest::UpdateWorkScope { .. }
            | ClientRequest::CaptureExecutionCheckpoint { .. }
            | ClientRequest::ResumeFromCheckpoint { .. }
            | ClientRequest::ExecuteIntervention { .. }
            | ClientRequest::BranchFromHistory { .. }
    )
}

fn format_short_duration_secs(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 && s == 0 {
        format!("{m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

fn retag_cached_response(mut cached: DaemonWireFrame, new_req_id: String) -> DaemonWireFrame {
    if let DaemonWireFrame::Response {
        ref mut request_id,
        ref mut payload,
        ..
    } = cached
    {
        *request_id = new_req_id;
        if let Some(ClientResponsePayload::MessageAccepted { deduplicated, .. }) = payload {
            *deduplicated = true;
        }
    }
    cached
}

fn extract_host_ip(addr: &str) -> Option<String> {
    let stripped = addr
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host_port = stripped.split('/').next()?;
    let host = host_port.split(':').next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn load_meta_string_map(store: &DaemonStore, key: &str) -> BTreeMap<String, String> {
    store
        .get_meta(key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
        .unwrap_or_default()
}

fn save_meta_string_map(store: &DaemonStore, key: &str, values: &BTreeMap<String, String>) {
    if let Ok(json) = serde_json::to_string(values) {
        let _ = store.set_meta(key, &json);
    }
}

fn load_meta_string_list(store: &DaemonStore, key: &str) -> Vec<String> {
    store
        .get_meta(key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

fn save_meta_string_list(store: &DaemonStore, key: &str, items: &[String]) -> Result<()> {
    let raw = serde_json::to_string(items)
        .map_err(|e| RuntimeError::Storage(format!("serialize meta '{key}': {e}")))?;
    store.set_meta(key, &raw)?;
    Ok(())
}

fn normalize_peer_url_opt(raw: &str, default_port: u16) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else if trimmed.contains(':') {
        Some(format!("http://{trimmed}"))
    } else {
        Some(format!("http://{trimmed}:{default_port}"))
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

struct RuntimeLocalWorkspaceAdopter {
    self_node: NodeId,
    runtime: AnvilRuntime,
}

#[async_trait]
impl WorkspaceAdopter for RuntimeLocalWorkspaceAdopter {
    async fn adopt_existing_repo(
        &self,
        raw_path: &str,
    ) -> std::result::Result<AdoptedRepoReport, String> {
        let trimmed_raw = raw_path
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '`'));
        let expanded = expand_tilde(trimmed_raw);
        if expanded.is_dir() {
            let canon = expanded
                .canonicalize()
                .map_err(|e| format!("canonicalize failed: {e}"))?;
            let canon_str = canon.to_string_lossy().to_string();
            let check = anvil_workers::verify_local_workspace(&canon_str)
                .await
                .map_err(|e| e.to_string())?;
            let mut binding = WorkspaceBinding::on_worker(
                WorkerId::new(self.self_node.as_str()),
                canon_str.clone(),
            )
            .with_git_verified(check.is_git_repo);
            if let Some(b) = &check.default_branch {
                binding = binding.with_branch(b.clone());
            }
            if let Some(r) = &check.git_remote {
                binding = binding.with_remote(r.clone());
            }
            return Ok(AdoptedRepoReport {
                canonical_path: canon_str,
                verified_git: check.is_git_repo,
                branch: check.default_branch,
                head_commit: None,
                dirty_files: 0,
                detected_stack: None,
                readme_summary: None,
                binding,
            });
        }

        // Not present on this (Leader) node's local disk — probe online peer nodes over the mesh
        // (`POST /v1/peer/fs/tree`) so adopting a repository on a peer (e.g. `ubuntu-wsl` while
        // `archlinux` leads) works seamlessly without bouncing back to Lookback.
        if let Some(ops) = self.runtime.peer_ops() {
            let peers = self.runtime.leadership().cluster_node_summaries();
            for peer in peers.into_iter().filter(|p| !p.is_local && p.online) {
                let req = PeerFsTreeRequest {
                    path: trimmed_raw.to_string(),
                    worktree_path: None,
                    include_worktrees: true,
                };
                let resp = ops
                    .inspect_peer_fs_tree(&peer.node_id, &peer.label, req)
                    .await;
                if resp.ok {
                    let resolved = if !resp.resolved_path.trim().is_empty() {
                        resp.resolved_path.clone()
                    } else {
                        trimmed_raw.to_string()
                    };
                    let verified_git = !resp.worktrees.is_empty()
                        || resp
                            .entries
                            .iter()
                            .any(|e| e.path == ".git" || e.path.starts_with(".git/"));
                    let branch = resp
                        .worktrees
                        .first()
                        .and_then(|w| w.branch.clone())
                        .filter(|b| !b.is_empty());
                    let mut binding = WorkspaceBinding::on_worker(
                        WorkerId::new(peer.node_id.as_str()),
                        resolved.clone(),
                    )
                    .with_git_verified(verified_git);
                    if let Some(b) = &branch {
                        binding = binding.with_branch(b.clone());
                    }
                    return Ok(AdoptedRepoReport {
                        canonical_path: resolved,
                        verified_git,
                        branch,
                        head_commit: resp.worktrees.first().and_then(|w| w.head_commit.clone()),
                        dirty_files: resp
                            .entries
                            .iter()
                            .filter(|e| !e.is_dir && e.status != "clean")
                            .count(),
                        detected_stack: None,
                        readme_summary: None,
                        binding,
                    });
                }
            }
        }

        Err(format!(
            "directory does not exist locally or on any online cluster peer: {}",
            expanded.display()
        ))
    }

    async fn init_scratch_on_worker(
        &self,
        project_id: &str,
        target_worker: &str,
    ) -> std::result::Result<InitializedScratchReport, String> {
        let pid = ProjectId::new(project_id);
        let (_saved, binding, worker_label) = self
            .runtime
            .init_scratch_workspace(&pid, None, Some(target_worker))
            .await
            .map_err(|e| e.message)?;
        Ok(InitializedScratchReport {
            worker_id: binding.worker_id.to_string(),
            worker_label,
            workspace_path: binding.path.clone(),
            verified_git: binding.verified_git,
            branch: binding.default_branch.clone(),
            binding,
        })
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | '`'));
    if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn build_ops_output_excerpt(res: &OpsCodeNodeResult) -> String {
    let raw = if !res.stdout.trim().is_empty() {
        res.stdout.trim()
    } else if !res.stderr.trim().is_empty() {
        res.stderr.trim()
    } else if let Some(ref err) = res.error {
        err.trim()
    } else {
        ""
    };
    let clipped: String = raw.chars().take(240).collect();
    if raw.chars().count() > 240 {
        format!("{clipped}…")
    } else {
        clipped
    }
}

/// Canonical runtime bridge wiring Project Manager `consult_system_ops` calls straight into
/// the live [`SystemOpsAgent`] (`lane_ops`) with real Studio telemetry and optional async
/// return-packet delivery back to the calling project's Docking Pad (`DOCK`) & PM Inbox Queue.
struct RuntimeProjectSystemOpsBridge {
    runtime: AnvilRuntime,
    ops_agent: Arc<dyn SystemOpsAgent>,
    /// Per-project timestamps of recent async ops dispatches (anti-recursion guard).
    recent_async_packets: Arc<std::sync::Mutex<HashMap<ProjectId, Vec<std::time::Instant>>>>,
}

impl RuntimeProjectSystemOpsBridge {
    fn check_async_budget(&self, project_id: &ProjectId) -> std::result::Result<(), String> {
        const WINDOW_SECS: u64 = 60;
        const MAX_PER_WINDOW: usize = 3;
        let now = std::time::Instant::now();
        let mut map = self
            .recent_async_packets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(project_id.clone()).or_default();
        entry.retain(|ts| now.duration_since(*ts) < Duration::from_secs(WINDOW_SECS));
        if entry.len() >= MAX_PER_WINDOW {
            return Err(format!(
                "async system_ops delegation limit ({MAX_PER_WINDOW} packets per {WINDOW_SECS}s) reached for `{project_id}`; summarize findings or escalate to user"
            ));
        }
        entry.push(now);
        Ok(())
    }

    async fn run_ops_once(
        runtime: AnvilRuntime,
        ops_agent: Arc<dyn SystemOpsAgent>,
        req: ProjectSystemOpsRequest,
        packet_id: String,
        events: broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectSystemOpsReport, String> {
        let mut global_context = runtime
            .registry()
            .global_context()
            .await
            .unwrap_or_default();
        global_context.nodes = runtime.cluster_node_summaries().await;
        global_context.quota_summary = runtime.cached_quota_summary_line().await;
        let history_tail = runtime
            .history()
            .recent(8)
            .await
            .unwrap_or_default();

        let burst_id = anvil_messages::BurstId::generate();
        let call_id = format!("ops-pm-{}-{}", req.project_id, &packet_id[..packet_id.len().min(12)]);
        let target_label = req.target_node.as_deref().unwrap_or("auto");
        let full_directive = format!(
            "[Delegated from Project Manager: `{}` | topic=`{}` | target_node=`{}`]\n{}\n\n\
             Diagnose the exact issue at hand with full context using whichever tools are actually necessary (`inspect_cluster_nodes`, `run_ops_code`, `install_browser_stack`, `run_browser_cua`, `browser_handoff`, etc.). NEVER treat offline-only checks (`codex login status`, `app-server initialize`, or `pi` `get_state`) as proof of live auth — verify live before claiming `READY:`. Return a concise structured report starting with `READY:` (with verified tool paths/versions and live-verified harness) or `MANUAL_BLOCKER:` (with any already-started login flow, exact device code / verification URL, and/or Live Browser Handoff session details).",
            req.project_id, req.topic, target_label, req.directive
        );

        let configured_model = ops_agent.resolved_model_name();
        let _ = events.send(CategorizerEvent::ResponderStarted {
            call_id: call_id.clone(),
            burst_id: burst_id.clone(),
            lane: "system_ops".to_string(),
            project_id: Some(req.project_id.to_string()),
            model: configured_model.clone(),
            uses_global_context: true,
            input_preview: format!("[PM:{} -> OPS] {}", req.project_id, req.directive),
            context_preview: global_context.render_for_prompt(),
        });

        let ops_req = SystemOpsRequest {
            call_id: call_id.clone(),
            burst_id: burst_id.clone(),
            project_id: Some(req.project_id.to_string()),
            topic: req.topic.clone(),
            directive: full_directive,
            history_tail,
            global_context,
        };

        match ops_agent.handle(ops_req, Some(&events)).await {
            Ok(out) => {
                let model = out.model.clone().or(configured_model);
                let _ = events.send(CategorizerEvent::ResponderCompleted {
                    call_id,
                    burst_id,
                    lane: "system_ops".to_string(),
                    project_id: Some(req.project_id.to_string()),
                    model: model.clone(),
                    input_tokens: out.input_tokens,
                    output_tokens: out.output_tokens,
                    output_preview: out.content.clone(),
                });
                Ok(ProjectSystemOpsReport {
                    packet_id,
                    dispatched_async: false,
                    summary: out.content,
                    model,
                    tool_calls_executed: out.tool_calls_executed,
                })
            }
            Err(err) => {
                let _ = events.send(CategorizerEvent::ResponderFailed {
                    call_id,
                    burst_id,
                    lane: "system_ops".to_string(),
                    project_id: Some(req.project_id.to_string()),
                    model: configured_model,
                    error: err.to_string(),
                    destination: None,
                    message_ids: Vec::new(),
                });
                Err(err.to_string())
            }
        }
    }
}

#[async_trait]
impl ProjectSystemOpsPort for RuntimeProjectSystemOpsBridge {
    async fn consult_system_ops(
        &self,
        req: ProjectSystemOpsRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectSystemOpsReport, String> {
        let packet_id = format!("ops-pkt-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let is_async = req.delivery_mode.eq_ignore_ascii_case("async_packet")
            || req.delivery_mode.eq_ignore_ascii_case("packet");

        if is_async {
            self.check_async_budget(&req.project_id)?;
            let runtime = self.runtime.clone();
            let ops_agent = Arc::clone(&self.ops_agent);
            let ev_tx = events.clone();
            let pid = req.project_id.clone();
            let pid_display = pid.to_string();
            let topic = req.topic.clone();
            let target_hint = req.target_node.clone();
            let pkt_id = packet_id.clone();

            tokio::spawn(async move {
                let outcome = Self::run_ops_once(
                    runtime.clone(),
                    ops_agent,
                    req,
                    pkt_id.clone(),
                    ev_tx,
                )
                .await;
                let (trigger_reason, summary) = match outcome {
                    Ok(report) => (
                        format!("ops_completed:{topic}"),
                        format!(
                            "System Ops completed packet `{pkt_id}` (target=`{}`, tools={}):\n{}",
                            target_hint.as_deref().unwrap_or("auto"),
                            report.tool_calls_executed,
                            report.summary
                        ),
                    ),
                    Err(err) => (
                        format!("ops_failed:{topic}"),
                        format!(
                            "System Ops failed executing packet `{pkt_id}` (target=`{}`): {err}",
                            target_hint.as_deref().unwrap_or("auto")
                        ),
                    ),
                };
                let signal = ProjectSignalPacket::new(
                    pkt_id.clone(),
                    pid.clone(),
                    ProjectSignalSourceKind::SystemOps,
                    pkt_id,
                    format!("System Ops ({})", target_hint.as_deref().unwrap_or("cluster")),
                    trigger_reason,
                    summary,
                );
                let _ = runtime.floor_tx().send(ProjectFloorTrigger::InternalSignal {
                    project_id: pid,
                    signal: Box::new(signal),
                });
            });

            return Ok(ProjectSystemOpsReport {
                packet_id: packet_id.clone(),
                dispatched_async: true,
                summary: format!(
                    "Scheduled internal ops packet `{packet_id}` to System Ops (`lane_ops`). When finished, a return `OPS` packet will automatically dock at `{pid_display}`'s PM Inbox Queue to resume work."
                ),
                model: self.ops_agent.resolved_model_name(),
                tool_calls_executed: 0,
            });
        }

        // Synchronous delegation: wait for System Ops to finish right now and emit a visual
        // Docking Pad return receipt so Iso Studio renders the full round-trip cleanly.
        let pid = req.project_id.clone();
        let topic = req.topic.clone();
        let target_label = req.target_node.clone().unwrap_or_else(|| "cluster".into());
        let report = Self::run_ops_once(
            self.runtime.clone(),
            Arc::clone(&self.ops_agent),
            req,
            packet_id.clone(),
            events.clone(),
        )
        .await?;

        let _ = events.send(CategorizerEvent::ProjectSignalEmitted {
            signal_id: packet_id.clone(),
            project_id: pid.to_string(),
            source_kind: ProjectSignalSourceKind::SystemOps.as_str().to_string(),
            source_id: packet_id,
            source_label: format!("System Ops ({target_label})"),
            trigger_reason: format!("ops_sync:{topic}"),
            summary: report.summary.clone(),
            completed_work_ids: Vec::new(),
            proposed_work_titles: Vec::new(),
        });

        Ok(report)
    }
}

struct RuntimeBuilderQuestionBridge {
    runtime: AnvilRuntime,
}

#[async_trait]
impl ProjectBuilderQuestionPort for RuntimeBuilderQuestionBridge {
    async fn resolve_builder_question(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        action: ProjectBuilderQuestionAction,
    ) -> std::result::Result<String, String> {
        self.runtime
            .resolve_builder_question_from_pm(project_id, request_id, action)
            .await
            .map_err(|e| e.to_string())
    }

    async fn admit_agent_question(
        &self,
        _project_id: &ProjectId,
        widget: QuestionPromptWidget,
    ) -> AgentQuestionAdmission {
        let dto = question_prompt_widget_to_dto(widget.clone());
        let cooldown_h = self.runtime.inbox_steward_config().topic_reask_cooldown_hours;
        match crate::inbox_ingress::admit_question_prompt(
            &self.runtime.daemon_store,
            dto,
            cooldown_h,
            Utc::now(),
        ) {
            Ok(crate::inbox_ingress::QuestionAdmissionResult::AdmittedNew(admitted)) => {
                AgentQuestionAdmission::PublishNew(question_prompt_dto_to_widget(&admitted))
            }
            Ok(crate::inbox_ingress::QuestionAdmissionResult::UpdatedExisting(existing)) => {
                let _ = self.runtime.emit_event(DaemonEvent::QuestionPromptUpdated {
                    destination: existing
                        .destination
                        .clone()
                        .unwrap_or_else(|| "local_chat".to_string()),
                    prompt: existing.clone(),
                });
                AgentQuestionAdmission::UpdatedExisting {
                    prompt_id: existing.prompt_id,
                    title: existing.title,
                }
            }
            Ok(crate::inbox_ingress::QuestionAdmissionResult::AlreadyResolved {
                prompt,
                answer_summary,
            }) => AgentQuestionAdmission::AlreadyResolved {
                prompt_id: prompt.prompt_id,
                status: prompt.status.as_str().to_string(),
                answer_summary,
            },
            Err(_) => AgentQuestionAdmission::PublishNew(widget),
        }
    }

    async fn format_project_question_memory(&self, project_id: &ProjectId) -> Option<String> {
        crate::inbox_ingress::format_project_question_memory(
            &self.runtime.daemon_store,
            project_id.as_str(),
        )
    }
}

struct RuntimeProjectArtifactBridge {
    runtime: AnvilRuntime,
}

#[async_trait]
impl ProjectArtifactPort for RuntimeProjectArtifactBridge {
    async fn ingest_file_artifact(
        &self,
        req: ProjectArtifactIngestRequest,
    ) -> std::result::Result<ProjectArtifact, String> {
        self.runtime
            .artifact_store()
            .ingest_file(
                &self.runtime.registry(),
                &req.source_path,
                crate::artifacts::NewArtifactInput {
                    project_id: req.project_id,
                    title: req.title,
                    caption: req.caption,
                    source_kind: req.source_kind,
                    source_id: req.source_id,
                    backing_project_id: req.backing_project_id,
                    work_item_id: req.work_item_id,
                    requested_by_user: req.requested_by_user,
                    retention_override: req.retention_override,
                    duration_ms: None,
                },
            )
            .await
    }

    async fn set_artifact_retention(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
        policy: ArtifactRetentionPolicy,
    ) -> std::result::Result<ProjectArtifact, String> {
        self.runtime
            .artifact_store()
            .set_retention(&self.runtime.registry(), project_id, artifact_id, policy)
            .await
    }

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> std::result::Result<bool, String> {
        self.runtime
            .artifact_store()
            .delete_artifact(&self.runtime.registry(), project_id, artifact_id)
            .await
    }

    async fn purge_expired_artifacts(
        &self,
        project_id: Option<&ProjectId>,
    ) -> std::result::Result<ArtifactPurgeSummary, String> {
        Ok(self
            .runtime
            .artifact_store()
            .purge_expired_and_over_quota(&self.runtime.registry(), project_id)
            .await)
    }

    async fn submit_artifact_feedback(
        &self,
        req: ProjectArtifactFeedbackRequest,
    ) -> std::result::Result<String, String> {
        crate::artifact_producer::dispatch_artifact_feedback(&self.runtime, req).await
    }
}

impl AnvilRuntime {
    pub fn project_artifact_bridge(&self) -> Arc<dyn ProjectArtifactPort> {
        Arc::new(RuntimeProjectArtifactBridge {
            runtime: self.clone(),
        })
    }

    pub fn project_artifact_producer_bridge(
        &self,
        building_models: Option<BuildingModelRegistry>,
    ) -> Arc<dyn ProjectArtifactProducerPort> {
        Arc::new(RuntimeProjectArtifactProducerBridge::new(
            self.clone(),
            building_models,
        ))
    }

    pub fn project_builder_question_bridge(&self) -> Arc<dyn ProjectBuilderQuestionPort> {
        Arc::new(RuntimeBuilderQuestionBridge {
            runtime: self.clone(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_builder_user_input_requested(
        &self,
        project_id: ProjectId,
        thread_id: String,
        worker_id: WorkerId,
        harness_kind: HarnessKind,
        request_id: String,
        title: String,
        questions: Vec<BuilderQuestionItem>,
        has_project_organizer: bool,
    ) {
        if questions.is_empty() {
            return;
        }
        let dto_questions: Vec<StructuredQuestionDto> = questions
            .iter()
            .map(builder_question_to_dto)
            .collect();
        let widget_questions: Vec<StructuredQuestionWidget> = dto_questions
            .iter()
            .map(structured_question_dto_to_widget)
            .collect();
        let destination = "local_chat".to_string();

        let pending = PendingBuilderQuestion {
            request_id: request_id.clone(),
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: worker_id.clone(),
            harness_kind,
            title: title.clone(),
            questions: dto_questions,
            destination: destination.clone(),
            state: BuilderQuestionState::TriagingByPm,
            created_at: Utc::now(),
        };
        self.pending_builder_questions
            .lock()
            .await
            .insert(request_id.clone(), pending);

        if has_project_organizer {
            let _ = self
                .floor_tx()
                .send(ProjectFloorTrigger::BuilderQuestionRequested {
                    project_id,
                    request_id,
                    thread_id,
                    worker_id: worker_id.to_string(),
                    harness: harness_kind.to_string(),
                    title,
                    questions: widget_questions,
                });
        } else {
            let _ = self
                .proxy_builder_question_to_user(&request_id, None, Some(destination))
                .await;
        }
    }

    async fn ensure_builder_question_proxied_if_still_triaging(&self, request_id: &str) {
        let still_triaging = self
            .pending_builder_questions
            .lock()
            .await
            .get(request_id)
            .is_some_and(|p| p.state == BuilderQuestionState::TriagingByPm);
        if still_triaging {
            let _ = self
                .proxy_builder_question_to_user(request_id, None, None)
                .await;
        }
    }

    async fn resolve_builder_question_from_pm(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        action: ProjectBuilderQuestionAction,
    ) -> Result<String> {
        let pending = {
            let map = self.pending_builder_questions.lock().await;
            map.get(request_id).cloned()
        }
        .ok_or_else(|| {
            RuntimeError::NotFound(format!(
                "pending builder question `{request_id}` not found or already resolved"
            ))
        })?;
        if pending.project_id != *project_id {
            return Err(RuntimeError::InvalidArgument(format!(
                "builder question `{request_id}` belongs to project `{}` (not `{project_id}`)",
                pending.project_id
            )));
        }
        if pending.state == BuilderQuestionState::Resolved {
            return Err(RuntimeError::InvalidArgument(format!(
                "builder question `{request_id}` was already resolved"
            )));
        }

        match action {
            ProjectBuilderQuestionAction::Answer { answers, rationale } => {
                let worker_answers: Vec<BuilderQuestionAnswer> = answers
                    .iter()
                    .map(|a| BuilderQuestionAnswer {
                        question_id: a.question_id.clone(),
                        answers: a.answers.clone(),
                    })
                    .collect();
                self.workers()
                    .respond_to_user_input(
                        &pending.project_id,
                        &pending.worker_id,
                        pending.harness_kind,
                        request_id,
                        BuilderUserInputResolution::Answered {
                            answers: worker_answers,
                        },
                    )
                    .await
                    .map_err(|e| RuntimeError::Internal(e.to_string()))?;

                if let Some(entry) = self.pending_builder_questions.lock().await.get_mut(request_id)
                {
                    entry.state = BuilderQuestionState::Resolved;
                }
                self.pending_builder_questions
                    .lock()
                    .await
                    .remove(request_id);

                let dto_answers: Vec<QuestionAnswerDto> = answers
                    .into_iter()
                    .map(|a| QuestionAnswerDto {
                        question_id: a.question_id,
                        selected: a.answers,
                        other_text: None,
                    })
                    .collect();
                let resolved_prompt = QuestionPromptDto {
                    prompt_id: request_id.to_string(),
                    source: QuestionPromptSource::BuilderHarness,
                    title: pending.title.clone(),
                    summary: rationale.clone(),
                    project_id: Some(pending.project_id.to_string()),
                    harness: Some(pending.harness_kind.to_string()),
                    worker_id: Some(pending.worker_id.to_string()),
                    thread_id: Some(pending.thread_id.clone()),
                    destination: Some(pending.destination.clone()),
                    topic_key: Some(format!(
                        "builder_question:{}:{}:{}",
                        pending.project_id, pending.thread_id, request_id
                    )),
                    fingerprint: Some(crate::inbox_ingress::compute_question_fingerprint(
                        &pending.title,
                        &pending.questions,
                    )),
                    superseded_by: None,
                    questions: pending.questions.clone(),
                    status: QuestionPromptStatus::AnsweredByPm,
                    answers: dto_answers,
                    resolved_by: Some("project_manager".to_string()),
                    created_at: pending.created_at,
                    resolved_at: Some(Utc::now()),
                };
                let _ = self
                    .daemon_store
                    .upsert_question_prompt(&resolved_prompt, None);
                let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                    destination: pending.destination.clone(),
                    prompt: resolved_prompt,
                });

                Ok(format!(
                    "Answered `{}` question `{request_id}` directly from Project Manager context; builder resumed.",
                    pending.harness_kind
                ))
            }
            ProjectBuilderQuestionAction::ProxyToUser {
                user_note,
                destination,
            } => {
                self.proxy_builder_question_to_user(request_id, user_note, Some(destination))
                    .await?;
                Ok(format!(
                    "Proxied `{}` question `{request_id}` to the user in Chat as an interactive option card (lease paused until user responds).",
                    pending.harness_kind
                ))
            }
            ProjectBuilderQuestionAction::Cancel { reason } => {
                self.workers()
                    .respond_to_user_input(
                        &pending.project_id,
                        &pending.worker_id,
                        pending.harness_kind,
                        request_id,
                        BuilderUserInputResolution::Cancelled {
                            reason: reason.clone(),
                        },
                    )
                    .await
                    .map_err(|e| RuntimeError::Internal(e.to_string()))?;
                self.pending_builder_questions
                    .lock()
                    .await
                    .remove(request_id);
                let dismissed = QuestionPromptDto {
                    prompt_id: request_id.to_string(),
                    source: QuestionPromptSource::BuilderHarness,
                    title: pending.title.clone(),
                    summary: reason,
                    project_id: Some(pending.project_id.to_string()),
                    harness: Some(pending.harness_kind.to_string()),
                    worker_id: Some(pending.worker_id.to_string()),
                    thread_id: Some(pending.thread_id.clone()),
                    destination: Some(pending.destination.clone()),
                    topic_key: Some(format!(
                        "builder_question:{}:{}:{}",
                        pending.project_id, pending.thread_id, request_id
                    )),
                    fingerprint: Some(crate::inbox_ingress::compute_question_fingerprint(
                        &pending.title,
                        &pending.questions,
                    )),
                    superseded_by: None,
                    questions: pending.questions.clone(),
                    status: QuestionPromptStatus::Dismissed,
                    answers: Vec::new(),
                    resolved_by: Some("project_manager".to_string()),
                    created_at: pending.created_at,
                    resolved_at: Some(Utc::now()),
                };
                let _ = self.daemon_store.upsert_question_prompt(&dismissed, None);
                let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                    destination: pending.destination.clone(),
                    prompt: dismissed,
                });
                Ok(format!("Cancelled builder question `{request_id}`."))
            }
        }
    }

    async fn proxy_builder_question_to_user(
        &self,
        request_id: &str,
        user_note: Option<String>,
        destination_override: Option<String>,
    ) -> Result<()> {
        let pending = {
            let mut map = self.pending_builder_questions.lock().await;
            let Some(entry) = map.get_mut(request_id) else {
                return Err(RuntimeError::NotFound(format!(
                    "pending builder question `{request_id}` not found"
                )));
            };
            if entry.state != BuilderQuestionState::TriagingByPm {
                return Ok(());
            }
            entry.state = BuilderQuestionState::ProxiedToUser;
            if let Some(dest) = destination_override
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                entry.destination = dest.to_string();
            }
            entry.clone()
        };

        // Park the builder's active lease in `WaitingForUser` while waiting on the human's selection.
        if let Ok(Some(mut lease)) = self
            .registry()
            .get_active_lease_for_harness(&pending.project_id, pending.harness_kind)
            .await
            && lease.state != LeaseState::WaitingForUser
        {
            lease.state = LeaseState::WaitingForUser;
            lease.note = Some(format!("Waiting for your input: {}", pending.title));
            lease.updated_at = Utc::now();
            let _ = self.registry().upsert_lease(lease).await;
        }

        let summary_text = user_note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                pending
                    .questions
                    .first()
                    .map(|q| q.question.clone())
                    .unwrap_or_else(|| pending.title.clone())
            });

        let dto = QuestionPromptDto {
            prompt_id: pending.request_id.clone(),
            source: QuestionPromptSource::BuilderHarness,
            title: pending.title.clone(),
            summary: Some(summary_text.clone()),
            project_id: Some(pending.project_id.to_string()),
            harness: Some(pending.harness_kind.to_string()),
            worker_id: Some(pending.worker_id.to_string()),
            thread_id: Some(pending.thread_id.clone()),
            destination: Some(pending.destination.clone()),
            topic_key: Some(format!(
                "builder_question:{}:{}:{}",
                pending.project_id, pending.thread_id, pending.request_id
            )),
            fingerprint: Some(crate::inbox_ingress::compute_question_fingerprint(
                &pending.title,
                &pending.questions,
            )),
            superseded_by: None,
            questions: pending.questions.clone(),
            status: QuestionPromptStatus::Pending,
            answers: Vec::new(),
            resolved_by: None,
            created_at: pending.created_at,
            resolved_at: None,
        };
        let _ = self.daemon_store.upsert_question_prompt(&dto, None);
        let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
            destination: pending.destination.clone(),
            prompt: dto.clone(),
        });

        let flat_choices: Vec<String> = pending
            .questions
            .first()
            .map(|q| q.options.iter().map(|o| o.label.clone()).collect())
            .unwrap_or_default();
        let facts = OutboundFacts::default()
            .with_subject(pending.title.clone())
            .with_question(summary_text.clone())
            .with_question_id(pending.request_id.clone())
            .with_choices(flat_choices);
        let widget = question_prompt_dto_to_widget(&dto);
        let item = OutboundItem::question(
            format!("project:{}", pending.project_id),
            summary_text,
        )
        .with_lane("project")
        .with_destination(OutboundDestination::from_key(&pending.destination))
        .with_project(pending.project_id.to_string())
        .with_requires_reply(true)
        .with_facts(facts)
        .with_title(pending.title.clone())
        .with_widget(ChatWidget::QuestionPrompt(widget))
        .with_batchable(false);
        let _ = self.outbound_bus().publish(item).await;
        Ok(())
    }

    pub async fn answer_question_prompt(
        &self,
        prompt_id: &str,
        answers: Vec<QuestionAnswerDto>,
        destination_override: Option<&str>,
    ) -> Result<QuestionPromptDto> {
        let mut prompt = self
            .daemon_store
            .get_question_prompt(prompt_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("question prompt '{prompt_id}' not found"))
            })?;
        if !prompt.status.is_open() {
            return Err(RuntimeError::InvalidArgument(format!(
                "question prompt '{prompt_id}' is already {}",
                prompt.status.as_str()
            )));
        }

        let dest = destination_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| prompt.destination.clone())
            .unwrap_or_else(|| "local_chat".to_string());

        let formatted_visible = format_question_answers_for_chat(&prompt, &answers, true);
        let formatted_agent = format_question_answers_for_agent(&prompt, &answers);

        if prompt.source == QuestionPromptSource::BuilderHarness {
            let pending = self
                .pending_builder_questions
                .lock()
                .await
                .remove(prompt_id);
            let Some(pending) = pending else {
                prompt.status = QuestionPromptStatus::Expired;
                prompt.resolved_at = Some(Utc::now());
                let _ = self.daemon_store.upsert_question_prompt(&prompt, None);
                let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                    destination: dest,
                    prompt: prompt.clone(),
                });
                return Err(RuntimeError::NotFound(format!(
                    "builder question '{prompt_id}' is no longer waiting on the harness"
                )));
            };

            let worker_answers: Vec<BuilderQuestionAnswer> = answers
                .iter()
                .map(|a| BuilderQuestionAnswer {
                    question_id: a.question_id.clone(),
                    answers: a.flattened_values(),
                })
                .filter(|a| !a.answers.is_empty())
                .collect();
            self.workers()
                .respond_to_user_input(
                    &pending.project_id,
                    &pending.worker_id,
                    pending.harness_kind,
                    prompt_id,
                    BuilderUserInputResolution::Answered {
                        answers: worker_answers,
                    },
                )
                .await
                .map_err(|e| RuntimeError::Internal(e.to_string()))?;

            // Resume active lease cleanly out of `WaitingForUser`.
            if let Ok(Some(mut lease)) = self
                .registry()
                .get_active_lease_for_harness(&pending.project_id, pending.harness_kind)
                .await
                && lease.state == LeaseState::WaitingForUser
            {
                lease.state = LeaseState::Active;
                lease.note = Some(format!("Resumed after user answered: {}", pending.title));
                lease.updated_at = Utc::now();
                let _ = self.registry().upsert_lease(lease).await;
            }
        }

        // Mask secret answers before persisting to durable chat/event storage.
        let secret_ids: HashSet<&str> = prompt
            .questions
            .iter()
            .filter(|q| q.is_secret)
            .map(|q| q.id.as_str())
            .collect();
        let stored_answers: Vec<QuestionAnswerDto> = answers
            .iter()
            .map(|a| {
                if secret_ids.contains(a.question_id.as_str()) {
                    QuestionAnswerDto {
                        question_id: a.question_id.clone(),
                        selected: vec!["••••••••".to_string()],
                        other_text: None,
                    }
                } else {
                    a.clone()
                }
            })
            .collect();

        prompt.status = QuestionPromptStatus::Answered;
        prompt.answers = stored_answers;
        prompt.resolved_by = Some("user".to_string());
        prompt.resolved_at = Some(Utc::now());
        prompt.destination = Some(dest.clone());

        self.daemon_store.upsert_question_prompt(&prompt, None)?;
        let source_msg_id = self
            .daemon_store
            .find_message_id_for_prompt(prompt_id)
            .ok()
            .flatten();
        if let Some(ref msg_id) = source_msg_id
            && let Ok(Some(pending_dest)) = self.daemon_store.resolve_pending_reply(msg_id)
        {
            let resolved_by = self.head_cursor().seq + 1;
            let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                message_id: msg_id.clone(),
                destination: pending_dest,
                resolved_by_seq: resolved_by,
            });
        }
        let reply_ctx = build_question_prompt_reply_context(&prompt, source_msg_id);
        let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
            destination: dest.clone(),
            prompt: prompt.clone(),
        });

        // Layer 1 sibling topic cleanup: if any legacy duplicate open prompts share the exact
        // same `(project_id, canonical topic_key)`, mark them superseded immediately so the user
        // never has to answer the same topic twice.
        let answered_topic = crate::inbox_ingress::derive_question_topic_key(
            prompt.topic_key.as_deref(),
            prompt.project_id.as_deref(),
            &prompt.title,
            prompt.questions.first().map(|q| q.question.as_str()),
        );
        if let Ok(other_open) = self.daemon_store.list_question_prompts(None, false) {
            let now_clean = Utc::now();
            for mut sib in other_open {
                if sib.prompt_id == prompt.prompt_id || !sib.status.is_open() {
                    continue;
                }
                let same_proj = match (
                    prompt.project_id.as_deref().map(str::trim),
                    sib.project_id.as_deref().map(str::trim),
                ) {
                    (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                };
                if !same_proj {
                    continue;
                }
                let sib_topic = crate::inbox_ingress::derive_question_topic_key(
                    sib.topic_key.as_deref(),
                    sib.project_id.as_deref(),
                    &sib.title,
                    sib.questions.first().map(|q| q.question.as_str()),
                );
                if sib_topic == answered_topic {
                    sib.status = QuestionPromptStatus::Superseded;
                    sib.superseded_by = Some(prompt.prompt_id.clone());
                    sib.resolved_by = Some("inbox_ingress_dedup".to_string());
                    sib.resolved_at = Some(now_clean);
                    let _ = self.daemon_store.upsert_question_prompt(&sib, None);
                    if let Ok(Some(sib_mid)) =
                        self.daemon_store.find_message_id_for_prompt(&sib.prompt_id)
                        && let Ok(Some(sib_dest)) =
                            self.daemon_store.resolve_pending_reply(&sib_mid)
                    {
                        let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                            message_id: sib_mid,
                            destination: sib_dest,
                            resolved_by_seq: self.head_cursor().seq + 1,
                        });
                    }
                    let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                        destination: sib
                            .destination
                            .clone()
                            .unwrap_or_else(|| dest.clone()),
                        prompt: sib,
                    });
                }
            }
        }

        self.mark_user_activity();
        if prompt.source == QuestionPromptSource::BuilderHarness {
            // Log the user's visible answer into Chat History so the timeline & future PM turns
            // see the decision without launching a duplicate Categorizer burst.
            let msg = attach_reply_context_metadata(
                InboundMessage::new(Sender::User, formatted_visible)
                    .with_metadata("destination", json!(&dest))
                    .with_metadata("origin_node", json!(self.identity.node_id.as_str()))
                    .with_metadata("answered_prompt_id", json!(prompt_id))
                    .with_metadata("builder_question_reply", json!(true)),
                &reply_ctx,
            );
            if let Ok(stored) = self.history().append(msg).await {
                let _ = self.emit_event(DaemonEvent::UserMessageAccepted {
                    message_id: stored.id.to_string(),
                    history_seq: stored.seq,
                    sender: stored.sender.to_string(),
                    destination: dest,
                    content: stored.content,
                    idempotency_key: None,
                    source_surface: None,
                    bypasses_burst_crate: true,
                    reply_context: Some(reply_ctx),
                });
            }
        } else if let Some(ref pid_str) = prompt.project_id
            && let pid = ProjectId::new(pid_str)
            && self.registry().get_project(&pid).await.ok().flatten().is_some()
        {
            // Project-scoped Anvil-native question (PM publish_update / AskProjectQuestion):
            // persist the masked visible answer in chat history and wake the asking project's PM
            // deterministically (zero Categorizer calls, immune to interleaved messages, secret-safe).
            let msg = attach_reply_context_metadata(
                InboundMessage::new(Sender::User, formatted_visible)
                    .with_metadata("destination", json!(&dest))
                    .with_metadata("origin_node", json!(self.identity.node_id.as_str()))
                    .with_metadata("answered_prompt_id", json!(prompt_id))
                    .with_metadata("project_id", json!(pid.as_str())),
                &reply_ctx,
            );
            let mut source_message_ids = Vec::new();
            if let Ok(stored) = self.history().append(msg).await {
                source_message_ids.push(stored.id.to_string());
                let _ = self.emit_event(DaemonEvent::UserMessageAccepted {
                    message_id: stored.id.to_string(),
                    history_seq: stored.seq,
                    sender: stored.sender.to_string(),
                    destination: dest.clone(),
                    content: stored.content,
                    idempotency_key: None,
                    source_surface: None,
                    bypasses_burst_crate: true,
                    reply_context: Some(reply_ctx),
                });
            }
            let history_tail = self
                .history()
                .recent_for_destination(&dest, 12)
                .await
                .unwrap_or_default();
            let global_context = self
                .registry()
                .global_context()
                .await
                .unwrap_or_default();
            let project_context = match self.registry().project_plinth(&pid, 1500, 3).await {
                Ok(plinth) => {
                    let mut s = plinth.snapshot.render_compact();
                    if !plinth.kb_summary.trim().is_empty() {
                        s.push_str("\nKB:\n");
                        s.push_str(plinth.kb_summary.trim());
                    }
                    s
                }
                Err(_) => String::new(),
            };
            let organize_req = anvil_categorizer::ProjectOrganizeRequest {
                call_id: format!("qans-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                burst_id: anvil_messages::BurstId::generate(),
                project_id: pid,
                intent: anvil_categorizer::ClauseIntent::Steer,
                title: format!("Answer: {}", prompt.title),
                directive: formatted_agent,
                priority: 10,
                source_message_ids,
                target_work_id: None,
                history_tail,
                global_context,
                project_context,
            };
            let _ = self
                .floor_tx()
                .send(ProjectFloorTrigger::UserDirective(Box::new(organize_req)));
        } else {
            // Unscoped Anvil-native question (? Clarifier, discovery_ai) -> route straight through
            // MessageIngress + flush now so the Categorizer routes the clarified choice immediately.
            let inbound = attach_reply_context_metadata(
                InboundMessage::new(Sender::User, formatted_agent)
                    .with_metadata("destination", json!(&dest))
                    .with_metadata("origin_node", json!(self.identity.node_id.as_str()))
                    .with_metadata("answered_prompt_id", json!(prompt_id)),
                &reply_ctx,
            );
            if let Ok(stored) = self.ingress().ingest(inbound).await {
                let _ = self.emit_event(DaemonEvent::UserMessageAccepted {
                    message_id: stored.id.to_string(),
                    history_seq: stored.seq,
                    sender: stored.sender.to_string(),
                    destination: dest,
                    content: formatted_visible,
                    idempotency_key: None,
                    source_surface: None,
                    bypasses_burst_crate: false,
                    reply_context: Some(reply_ctx),
                });
                let _ = self.ingress().flush_now().await;
            }
        }

        Ok(prompt)
    }

    pub async fn dismiss_question_prompt(
        &self,
        prompt_id: &str,
        reason: Option<&str>,
    ) -> Result<QuestionPromptDto> {
        let mut prompt = self
            .daemon_store
            .get_question_prompt(prompt_id)?
            .ok_or_else(|| {
                RuntimeError::NotFound(format!("question prompt '{prompt_id}' not found"))
            })?;
        let dest = prompt
            .destination
            .clone()
            .unwrap_or_else(|| "local_chat".to_string());

        if prompt.source == QuestionPromptSource::BuilderHarness
            && let Some(pending) = self.pending_builder_questions.lock().await.remove(prompt_id)
        {
            let _ = self
                .workers()
                .respond_to_user_input(
                    &pending.project_id,
                    &pending.worker_id,
                    pending.harness_kind,
                    prompt_id,
                    BuilderUserInputResolution::Cancelled {
                        reason: reason.map(str::to_string),
                    },
                )
                .await;
            if let Ok(Some(mut lease)) = self
                .registry()
                .get_active_lease_for_harness(&pending.project_id, pending.harness_kind)
                .await
                && lease.state == LeaseState::WaitingForUser
            {
                lease.state = LeaseState::Active;
                lease.updated_at = Utc::now();
                let _ = self.registry().upsert_lease(lease).await;
            }
        }

        prompt.status = QuestionPromptStatus::Dismissed;
        prompt.resolved_by = Some("user".to_string());
        prompt.resolved_at = Some(Utc::now());
        self.daemon_store.upsert_question_prompt(&prompt, None)?;

        if let Ok(Some(msg_id)) = self.daemon_store.find_message_id_for_prompt(prompt_id)
            && let Ok(Some(pending_dest)) = self.daemon_store.resolve_pending_reply(&msg_id)
        {
            let resolved_by = self.head_cursor().seq + 1;
            let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                message_id: msg_id,
                destination: pending_dest,
                resolved_by_seq: resolved_by,
            });
        }
        let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
            destination: dest.clone(),
            prompt: prompt.clone(),
        });

        // Layer 1 sibling cleanup: dismiss any remaining legacy open prompts sharing the same
        // (project_id, derived topic_key) so dismissing a collapsed card clears all duplicates.
        let dismissed_topic = crate::inbox_ingress::derive_question_topic_key(
            prompt.topic_key.as_deref(),
            prompt.project_id.as_deref(),
            &prompt.title,
            prompt.questions.first().map(|q| q.question.as_str()),
        );
        let now_clean = Utc::now();
        if let Ok(remaining_open) = self.daemon_store.list_question_prompts(None, false) {
            for mut sib in remaining_open {
                if sib.prompt_id == prompt.prompt_id {
                    continue;
                }
                let same_proj = match (prompt.project_id.as_deref(), sib.project_id.as_deref()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    (None, None) => true,
                    _ => false,
                };
                if !same_proj {
                    continue;
                }
                let sib_topic = crate::inbox_ingress::derive_question_topic_key(
                    sib.topic_key.as_deref(),
                    sib.project_id.as_deref(),
                    &sib.title,
                    sib.questions.first().map(|q| q.question.as_str()),
                );
                if sib_topic == dismissed_topic {
                    sib.status = QuestionPromptStatus::Superseded;
                    sib.superseded_by = Some(prompt.prompt_id.clone());
                    sib.resolved_by = Some("inbox_ingress_dedup".to_string());
                    sib.resolved_at = Some(now_clean);
                    let _ = self.daemon_store.upsert_question_prompt(&sib, None);
                    if let Ok(Some(sib_mid)) =
                        self.daemon_store.find_message_id_for_prompt(&sib.prompt_id)
                        && let Ok(Some(sib_dest)) =
                            self.daemon_store.resolve_pending_reply(&sib_mid)
                    {
                        let _ = self.emit_event(DaemonEvent::PendingReplyResolved {
                            message_id: sib_mid,
                            destination: sib_dest,
                            resolved_by_seq: self.head_cursor().seq + 1,
                        });
                    }
                    let _ = self.emit_event(DaemonEvent::QuestionPromptUpdated {
                        destination: sib
                            .destination
                            .clone()
                            .unwrap_or_else(|| dest.clone()),
                        prompt: sib,
                    });
                }
            }
        }
        Ok(prompt)
    }

    fn enrich_reply_context(
        &self,
        raw: Option<ReplyContextDto>,
        destination: &str,
    ) -> Option<ReplyContextDto> {
        let mut ctx = raw?.normalized()?;
        if let Some(ref target_mid) = ctx.reply_to_message_id
            && (ctx.project_id.is_none()
                || ctx.question_title.is_none()
                || ctx.question_preview.is_none()
                || ctx.prompt_id.is_none())
            && let Ok(items) = self.daemon_store.list_pending_replies(Some(destination))
            && let Some(item) = items.into_iter().find(|p| p.message_id == *target_mid)
        {
            if ctx.project_id.is_none() {
                ctx.project_id = item.project_id.clone();
            }
            if ctx.prompt_id.is_none() {
                ctx.prompt_id = item.question_prompt.as_ref().map(|q| q.prompt_id.clone());
            }
            if ctx.question_title.is_none() {
                ctx.question_title = item.title.clone().or_else(|| {
                    item.question_prompt.as_ref().map(|q| q.title.clone())
                });
            }
            if ctx.question_preview.is_none() {
                let preview = item
                    .question
                    .as_deref()
                    .filter(|q| !(item.kind == "blocker" && is_generic_blocker_question(q)))
                    .or_else(|| {
                        item.question_prompt
                            .as_ref()
                            .and_then(|q| q.questions.first().map(|sq| sq.question.as_str()))
                    })
                    .unwrap_or(item.content.as_str());
                ctx.question_preview = Some(preview.to_string());
            }
        }
        ctx.normalized()
    }
}

fn attach_reply_context_metadata(
    mut inbound: InboundMessage,
    ctx: &ReplyContextDto,
) -> InboundMessage {
    if let Ok(val) = serde_json::to_value(ctx) {
        inbound = inbound.with_metadata("reply_context", val);
    }
    if let Some(ref mid) = ctx.reply_to_message_id {
        inbound = inbound.with_metadata("reply_to_message_id", json!(mid));
    }
    if let Some(ref pid) = ctx.project_id {
        inbound = inbound.with_metadata("reply_to_project_id", json!(pid));
    }
    if let Some(ref qid) = ctx.prompt_id {
        inbound = inbound.with_metadata("answered_prompt_id", json!(qid));
    }
    if let Some(ref title) = ctx.question_title {
        inbound = inbound.with_metadata("reply_to_question_title", json!(title));
    }
    if let Some(ref preview) = ctx.question_preview {
        inbound = inbound.with_metadata("reply_to_question_preview", json!(preview));
    }
    inbound
}

fn build_question_prompt_reply_context(
    prompt: &QuestionPromptDto,
    source_msg_id: Option<String>,
) -> ReplyContextDto {
    let preview = prompt
        .questions
        .first()
        .map(|q| q.question.clone())
        .or_else(|| prompt.summary.clone());
    ReplyContextDto {
        reply_to_message_id: source_msg_id,
        prompt_id: Some(prompt.prompt_id.clone()),
        project_id: prompt.project_id.clone(),
        question_title: Some(prompt.title.clone()),
        question_preview: preview,
    }
    .normalized()
    .unwrap_or_default()
}

fn builder_question_to_dto(q: &BuilderQuestionItem) -> StructuredQuestionDto {
    StructuredQuestionDto {
        id: q.id.clone(),
        header: q.header.clone(),
        question: q.question.clone(),
        options: q
            .options
            .iter()
            .map(|o| QuestionOptionDto {
                label: o.label.clone(),
                description: o.description.clone(),
                recommended: o.recommended,
            })
            .collect(),
        multi_select: q.multi_select,
        allow_other: q.allow_other,
        is_secret: q.is_secret,
    }
}

fn structured_question_dto_to_widget(q: &StructuredQuestionDto) -> StructuredQuestionWidget {
    StructuredQuestionWidget {
        id: q.id.clone(),
        header: q.header.clone(),
        question: q.question.clone(),
        options: q
            .options
            .iter()
            .map(|o| QuestionOptionWidget {
                label: o.label.clone(),
                description: o.description.clone(),
                recommended: o.recommended,
            })
            .collect(),
        multi_select: q.multi_select,
        allow_other: q.allow_other,
        is_secret: q.is_secret,
    }
}

fn question_prompt_dto_to_widget(dto: &QuestionPromptDto) -> QuestionPromptWidget {
    QuestionPromptWidget {
        prompt_id: dto.prompt_id.clone(),
        source: match dto.source {
            QuestionPromptSource::AnvilAgent => "anvil_agent".to_string(),
            QuestionPromptSource::BuilderHarness => "builder_harness".to_string(),
        },
        title: dto.title.clone(),
        summary: dto.summary.clone(),
        project_id: dto.project_id.clone(),
        harness: dto.harness.clone(),
        worker_id: dto.worker_id.clone(),
        thread_id: dto.thread_id.clone(),
        destination: dto.destination.clone(),
        topic_key: dto.topic_key.clone(),
        fingerprint: dto.fingerprint.clone(),
        superseded_by: dto.superseded_by.clone(),
        questions: dto
            .questions
            .iter()
            .map(structured_question_dto_to_widget)
            .collect(),
        status: dto.status.as_str().to_string(),
        answers: dto
            .answers
            .iter()
            .map(|a| QuestionAnswerWidget {
                question_id: a.question_id.clone(),
                selected: a.selected.clone(),
                other_text: a.other_text.clone(),
            })
            .collect(),
        resolved_by: dto.resolved_by.clone(),
        created_at: dto.created_at,
        resolved_at: dto.resolved_at,
    }
}

fn question_prompt_widget_to_dto(w: QuestionPromptWidget) -> QuestionPromptDto {
    let source = match w.source.as_str() {
        "builder_harness" => QuestionPromptSource::BuilderHarness,
        _ => QuestionPromptSource::AnvilAgent,
    };
    let status = match w.status.as_str() {
        "answered" => QuestionPromptStatus::Answered,
        "answered_by_pm" => QuestionPromptStatus::AnsweredByPm,
        "dismissed" => QuestionPromptStatus::Dismissed,
        "expired" => QuestionPromptStatus::Expired,
        "superseded" => QuestionPromptStatus::Superseded,
        _ => QuestionPromptStatus::Pending,
    };
    QuestionPromptDto {
        prompt_id: w.prompt_id,
        source,
        title: w.title,
        summary: w.summary,
        project_id: w.project_id,
        harness: w.harness,
        worker_id: w.worker_id,
        thread_id: w.thread_id,
        destination: w.destination,
        topic_key: w.topic_key,
        fingerprint: w.fingerprint,
        superseded_by: w.superseded_by,
        questions: w
            .questions
            .into_iter()
            .map(|q| StructuredQuestionDto {
                id: q.id,
                header: q.header,
                question: q.question,
                options: q
                    .options
                    .into_iter()
                    .map(|o| QuestionOptionDto {
                        label: o.label,
                        description: o.description,
                        recommended: o.recommended,
                    })
                    .collect(),
                multi_select: q.multi_select,
                allow_other: q.allow_other,
                is_secret: q.is_secret,
            })
            .collect(),
        status,
        answers: w
            .answers
            .into_iter()
            .map(|a| QuestionAnswerDto {
                question_id: a.question_id,
                selected: a.selected,
                other_text: a.other_text,
            })
            .collect(),
        resolved_by: w.resolved_by,
        created_at: w.created_at,
        resolved_at: w.resolved_at,
    }
}

fn format_question_answers_for_chat(
    prompt: &QuestionPromptDto,
    answers: &[QuestionAnswerDto],
    mask_secrets: bool,
) -> String {
    if prompt.questions.len() == 1
        && let (Some(q), Some(a)) = (prompt.questions.first(), answers.first())
    {
        if mask_secrets && q.is_secret {
            return format!(
                "{}: ••••••••",
                q.header.as_deref().unwrap_or(&prompt.title)
            );
        }
        let vals = a.flattened_values();
        if !vals.is_empty() {
            return vals.join(", ");
        }
    }
    let mut parts = Vec::new();
    for q in &prompt.questions {
        if let Some(a) = answers.iter().find(|ans| ans.question_id == q.id) {
            let vals = if mask_secrets && q.is_secret {
                vec!["••••••••".to_string()]
            } else {
                a.flattened_values()
            };
            if !vals.is_empty() {
                let label = q.header.as_deref().unwrap_or(q.question.as_str());
                parts.push(format!("{label}: {}", vals.join(", ")));
            }
        }
    }
    if parts.is_empty() {
        answers
            .iter()
            .flat_map(QuestionAnswerDto::flattened_values)
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        parts.join("\n")
    }
}

/// Returns `true` when settled builder output explicitly hands off a PM-only follow-up action
/// (e.g. `coordinate_worktrees` removal after backup verification) so zero-LLM `fast_dispatch`
/// does not skip the Project Manager checkpoint and silently drop the approved PM action.
pub(crate) fn settlement_requests_pm_action(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const PM_HANDOFF_MARKERS: &[&str] = &[
        "ready for pm",
        "coordinate_worktrees",
        "pm removal",
        "pm cleanup",
        "pm to remove",
        "pm action required",
        "hand off to pm",
        "handoff to pm",
        "awaiting pm",
        "requires pm action",
    ];
    PM_HANDOFF_MARKERS.iter().any(|m| lower.contains(m))
}

/// Format a structured Q&A payload for downstream PM / Categorizer LLMs so even a single-choice
/// answer (e.g. `"Yes"` or `"Option A"`) always arrives with its originating question title,
/// project scope, prompt ID, and exact question prompt text.
fn format_question_answers_for_agent(
    prompt: &QuestionPromptDto,
    answers: &[QuestionAnswerDto],
) -> String {
    let mut out = format!(
        "[Answer to Structured Question: \"{}\" (prompt_id=`{}`{})]\n",
        prompt.title.trim(),
        prompt.prompt_id,
        prompt
            .project_id
            .as_deref()
            .map(|pid| format!(" | project=`{pid}`"))
            .unwrap_or_default()
    );
    let mut qa_lines = Vec::new();
    for q in &prompt.questions {
        if let Some(a) = answers.iter().find(|ans| ans.question_id == q.id) {
            let vals = a.flattened_values();
            if !vals.is_empty() {
                let prefix = q
                    .header
                    .as_deref()
                    .map(|h| format!("[{h}] "))
                    .unwrap_or_default();
                qa_lines.push(format!(
                    "- Q: {prefix}{}\n  User Answer: {}",
                    q.question.trim(),
                    vals.join(", ")
                ));
            }
        }
    }
    if qa_lines.is_empty() {
        out.push_str(&format_question_answers_for_chat(prompt, answers, false));
    } else {
        out.push_str(&qa_lines.join("\n"));
    }
    out
}

/// Deduplicates back-to-back `CanonicalThreadEvent::Error` frames emitted by a single failing
/// builder turn (for example, Codex emits both an `"error"` notification and a `"turn/completed"`
/// with `status: "failed"` milliseconds apart) so the Project Manager is woken once per failure.
#[derive(Default)]
struct BuilderErrorDeduper {
    recent: HashMap<(ProjectId, String), (std::time::Instant, String)>,
}

impl BuilderErrorDeduper {
    const SAME_MSG_WINDOW: Duration = Duration::from_secs(15);
    const RAPID_SECONDARY_WINDOW: Duration = Duration::from_secs(3);

    fn should_wake(&mut self, project_id: &ProjectId, thread_id: &str, message: &str) -> bool {
        self.should_wake_at(project_id, thread_id, message, std::time::Instant::now())
    }

    fn should_wake_at(
        &mut self,
        project_id: &ProjectId,
        thread_id: &str,
        message: &str,
        now: std::time::Instant,
    ) -> bool {
        self.recent
            .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < Self::SAME_MSG_WINDOW);
        let key = (project_id.clone(), thread_id.to_string());
        let normalized = message.trim().to_string();
        if let Some((prev_ts, prev_msg)) = self.recent.get(&key) {
            let elapsed = now.saturating_duration_since(*prev_ts);
            if *prev_msg == normalized && elapsed < Self::SAME_MSG_WINDOW {
                return false;
            }
            if elapsed < Self::RAPID_SECONDARY_WINDOW {
                return false;
            }
        }
        self.recent.insert(key, (now, normalized));
        true
    }
}

fn schedule_in_flight_key(task_id: &str, project_id: &ProjectId) -> String {
    format!("{task_id}::{}", project_id.as_str())
}

fn actionable_hint_for_llm_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("no llm")
        || lower.contains("not configured")
        || lower.contains("api_key")
        || lower.contains("api key")
        || lower.contains("missing key")
    {
        "Configure an LLM provider API key (GEMINI_API_KEY, OPENAI_API_KEY, or ANTHROPIC_API_KEY) or a local model endpoint, then tap Retry.".to_string()
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("authentication")
        || lower.contains("invalid token")
    {
        "Verify your model provider credentials / OAuth login in Settings, then tap Retry.".to_string()
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("quota")
        || lower.contains("exhausted")
    {
        "Provider rate limit or quota reached — wait briefly or switch to another model/provider, then tap Retry.".to_string()
    } else if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection refused")
        || lower.contains("dns")
        || lower.contains("network")
        || lower.contains("unreachable")
    {
        "Model provider endpoint is unreachable or timed out — check network connectivity or local model server status, then tap Retry.".to_string()
    } else {
        "Inspect the failure stage and error details above, resolve the underlying provider issue, and tap Retry without duplicating your message.".to_string()
    }
}

#[cfg(test)]
mod builder_error_tests {
    use super::*;

    #[test]
    fn builder_error_deduper_suppresses_back_to_back_duplicate_and_allows_new_thread_or_later_retry() {
        let mut deduper = BuilderErrorDeduper::default();
        let pid = ProjectId::new("hazy-trade");
        let t0 = std::time::Instant::now();

        // First Codex error wakes PM.
        assert!(deduper.should_wake_at(
            &pid,
            "codex-thr-1",
            "Your access token could not be refreshed because your refresh token was already used.",
            t0,
        ));
        // Duplicate turn/completed(failed) 50ms later on same thread is suppressed.
        assert!(!deduper.should_wake_at(
            &pid,
            "codex-thr-1",
            "Your access token could not be refreshed because your refresh token was already used.",
            t0 + Duration::from_millis(50),
        ));
        // Fallback secondary "codex turn failed" 200ms later on same thread is also suppressed.
        assert!(!deduper.should_wake_at(
            &pid,
            "codex-thr-1",
            "codex turn failed",
            t0 + Duration::from_millis(200),
        ));
        // A different thread (e.g. after switching harness or restarting) wakes PM immediately.
        assert!(deduper.should_wake_at(
            &pid,
            "codex-thr-2",
            "Your access token could not be refreshed because your refresh token was already used.",
            t0 + Duration::from_millis(500),
        ));
        // After the 15s dedupe window expires, a fresh error on the same thread wakes PM again.
        assert!(deduper.should_wake_at(
            &pid,
            "codex-thr-1",
            "Your access token could not be refreshed because your refresh token was already used.",
            t0 + Duration::from_secs(16),
        ));
    }

    #[test]
    fn generic_blocker_question_and_handoff_coverage_rules() {
        assert!(is_generic_blocker_question("How would you like to proceed?"));
        assert!(is_generic_blocker_question("  how would you like to proceed "));
        assert!(!is_generic_blocker_question(
            "Should we switch archlinux to Codex instead of Claude Code?"
        ));

        let waiting = BrowserHandoffSessionDto {
            session_id: "brw-handoff-abc123".into(),
            node_id: NodeId::new("node-arch"),
            node_label: "archlinux".into(),
            project_id: Some("hazy-trade".into()),
            backend: BrowserBackendKind::CuaDriver,
            title: "Sign in to Claude Code on archlinux".into(),
            reason: "Complete sign-in".into(),
            target_url: None,
            current_url: None,
            page_title: None,
            oauth_url: None,
            callback_port: Some(44532),
            profile: "default".into(),
            cdp_port: Some(44198),
            interactive_stream: true,
            status: BrowserHandoffStatus::WaitingForUser,
            completion_note: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        // Matching project_id or explicit session_id suppresses duplicate blocker pending reply.
        assert!(blocker_covered_by_handoffs(
            std::slice::from_ref(&waiting),
            Some("hazy-trade"),
            "blocker",
            "Claude Code needs sign-in on archlinux",
            None,
            false,
            false,
        ));
        assert!(blocker_covered_by_handoffs(
            std::slice::from_ref(&waiting),
            Some("other-proj"),
            "blocker",
            "Complete sign-in in handoff brw-handoff-abc123",
            None,
            false,
            false,
        ));
        // Structured question cards / explicit choices / non-blockers are never suppressed.
        assert!(!blocker_covered_by_handoffs(
            std::slice::from_ref(&waiting),
            Some("hazy-trade"),
            "blocker",
            "Choose fallback harness",
            None,
            false,
            true,
        ));
        assert!(!blocker_covered_by_handoffs(
            std::slice::from_ref(&waiting),
            Some("hazy-trade"),
            "question",
            "Keep dark mode?",
            None,
            false,
            false,
        ));
        // Completed handoff does NOT cover a new blocker.
        let mut completed = waiting;
        completed.status = BrowserHandoffStatus::Completed;
        assert!(!blocker_covered_by_handoffs(
            &[completed],
            Some("hazy-trade"),
            "blocker",
            "Still failing",
            None,
            false,
            false,
        ));
    }

    #[tokio::test]
    async fn five_hour_quota_is_only_a_low_headroom_guard_in_summary_and_goal_dispatch() {
        use anvil_protocol::{GlobalGoalKind, QuotaWindowDto, SubscriptionQuotaDto};

        let dir = std::env::temp_dir().join(format!(
            "anvil-5h-guard-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-5h-test".into()),
            node_label: Some("test-host".into()),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let pid = ProjectId::new("anvil-agents");
        rt.registry()
            .register_project(Project::new(pid.clone(), "Anvil Agents"))
            .await
            .unwrap();
        let goal = rt
            .upsert_global_goal(GlobalGoalDto {
                id: String::new(),
                title: "Weekly quota review".into(),
                description: "Review docs using expiring weekly quota".into(),
                kind: GlobalGoalKind::Evergreen,
                status: GlobalGoalStatus::Active,
                priority: 10,
                target_projects: vec!["*".into()],
                excluded_projects: Vec::new(),
                preferred_providers: Vec::new(),
                preferred_harnesses: Vec::new(),
                autonomy: GoalAutonomyMode::PreFlightVeto,
                cooldown_secs: 600,
                last_dispatched_at: None,
                dispatch_count: 0,
                completed_count: 0,
                vetoed_count: 0,
                progress_notes: Vec::new(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .expect("upsert goal");

        let mk_snap = |weekly_rem: f64, five_h_rem: f64| SubscriptionQuotasSnapshot {
            fetched_at: Utc::now().to_rfc3339(),
            cached: false,
            subscriptions: vec![SubscriptionQuotaDto {
                provider: "anthropic-claude".into(),
                display_name: "Anthropic Claude".into(),
                harnesses: vec!["claude".into()],
                plan: Some("max".into()),
                account: None,
                source_node: "test-host".into(),
                status: "ok".into(),
                windows: vec![
                    QuotaWindowDto {
                        id: "claude-five_hour".into(),
                        label: "5-Hour Session Limit".into(),
                        window: "5h".into(),
                        remaining_percent: five_h_rem,
                        used_percent: 100.0 - five_h_rem,
                        metered: true,
                        resets_at: Some((Utc::now() + chrono::Duration::hours(3)).to_rfc3339()),
                        reset_after_secs: Some(10_800),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    },
                    QuotaWindowDto {
                        id: "claude-seven_day".into(),
                        label: "7-Day All Models".into(),
                        window: "weekly".into(),
                        remaining_percent: weekly_rem,
                        used_percent: 100.0 - weekly_rem,
                        metered: true,
                        resets_at: Some((Utc::now() + chrono::Duration::days(2)).to_rfc3339()),
                        reset_after_secs: Some(172_800),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    },
                ],
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: None,
                fetched_at: Utc::now().to_rfc3339(),
            }],
        };

        // 1. Healthy weekly (85%) + healthy 5h (98%):
        //    - cached_quota_summary_line omits healthy 5h (shows weekly only)
        //    - stage_goal_dispatch REJECTS targeting `claude-five_hour` as consumption target
        //    - stage_goal_dispatch ALLOWS targeting `claude-seven_day`
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(85.0, 98.0)));
        let summary_healthy = rt.cached_quota_summary_line().await.unwrap();
        assert!(summary_healthy.contains("weekly 85%"), "got: {summary_healthy}");
        assert!(
            !summary_healthy.contains("5h"),
            "healthy 5h window should be omitted from summary: {summary_healthy}"
        );

        let err_5h_target = rt
            .stage_goal_dispatch(
                goal.id.clone(),
                "anvil-agents".into(),
                "Burn untouched 5h quota".into(),
                "Try to consume 5h window".into(),
                "anthropic-claude".into(),
                Some("claude-five_hour".into()),
                "claude".into(),
                None,
                "5h resets in 3h".into(),
                Some(300),
            )
            .await
            .expect_err("must reject targeting 5h window for consumption");
        assert!(
            err_5h_target.to_string().contains("short-burst (5h)"),
            "unexpected error: {err_5h_target}"
        );

        // 2. Healthy weekly (85%) + LOW 5h (12% < 20% reserve floor):
        //    - cached_quota_summary_line SURFACES `5h 12% LOW - switch pool`
        //    - stage_goal_dispatch BLOCKS dispatching onto anthropic-claude so we switch providers
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(85.0, 12.0)));
        let summary_low = rt.cached_quota_summary_line().await.unwrap();
        assert!(summary_low.contains("weekly 85%"), "got: {summary_low}");
        assert!(
            summary_low.contains("5h 12% LOW"),
            "low 5h window must surface as switch-pool guard: {summary_low}"
        );

        let err_low_5h = rt
            .stage_goal_dispatch(
                goal.id.clone(),
                "anvil-agents".into(),
                "Review docs".into(),
                "Audit README".into(),
                "anthropic-claude".into(),
                Some("claude-seven_day".into()),
                "claude".into(),
                None,
                "Weekly has 85% left".into(),
                Some(300),
            )
            .await
            .expect_err("must block dispatch when 5h window is below reserve floor");
        assert!(
            err_low_5h.to_string().contains("switch to another provider"),
            "unexpected error: {err_low_5h}"
        );

        // 3. Healthy weekly (85%) + healthy 5h (65%): dispatch succeeds targeting weekly window!
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(85.0, 65.0)));
        let ok_dispatch = rt
            .stage_goal_dispatch(
                goal.id.clone(),
                "anvil-agents".into(),
                "Review docs".into(),
                "Audit README".into(),
                "anthropic-claude".into(),
                None,
                "claude".into(),
                None,
                "Weekly has 85% left".into(),
                Some(300),
            )
            .await
            .expect("should allow dispatch when weekly & 5h are both healthy");
        assert_eq!(ok_dispatch.window_id.as_deref(), Some("claude-seven_day"));
        assert_eq!(ok_dispatch.remaining_percent_at_plan, Some(85.0));

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn execution_inbox_failed_goal_retry_low_disk_and_handoff_dedupe() {
        use anvil_protocol::{
            BrowserBackendKind, BrowserHandoffSessionDto, BrowserHandoffStatus,
            ClusterResourcesSnapshot, GlobalGoalKind, GoalDispatchDto, GoalDispatchStatus,
            InboxCategory, InboxSeverity, NodeResourceSnapshot, PendingReplyItem,
        };

        let dir = std::env::temp_dir().join(format!(
            "anvil-inbox-unit-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-inbox-u".into()),
            node_label: Some("ubuntu-wsl".into()),
            advertise_addr: Some("http://127.0.0.1:4194".into()),
            mesh_provider: MeshProviderKind::Static,
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        };
        let rt = AnvilRuntime::start(cfg).await.expect("start runtime");

        rt.registry()
            .register_project(
                Project::new("demo-proj", "Demo Proj")
                    .with_summary("Demo")
                    .with_default_agent("claude"),
            )
            .await
            .unwrap();

        // 1. Failed Goal Director dispatch -> surfaces in inbox with Retry + Dismiss, and
        //    execute_goal_dispatch_now accepts Failed status (no longer errors "already failed").
        let goal = rt
            .upsert_global_goal(GlobalGoalDto {
                id: String::new(),
                title: "Nightly audit".into(),
                description: "Audit demo-proj".into(),
                kind: GlobalGoalKind::Evergreen,
                status: GlobalGoalStatus::Active,
                priority: 50,
                target_projects: vec!["demo-proj".into()],
                excluded_projects: vec![],
                preferred_providers: vec!["anthropic-claude".into()],
                preferred_harnesses: vec!["claude".into()],
                autonomy: GoalAutonomyMode::PreFlightVeto,
                cooldown_secs: 600,
                last_dispatched_at: None,
                dispatch_count: 0,
                completed_count: 0,
                vetoed_count: 0,
                progress_notes: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .expect("upsert goal");

        let failed_dispatch = GoalDispatchDto {
            id: "gdisp-failed-1".into(),
            goal_id: goal.id.clone(),
            goal_title: goal.title.clone(),
            project_id: "demo-proj".into(),
            title: "Audit docs".into(),
            prompt: "Audit README".into(),
            provider: "anthropic-claude".into(),
            window_id: Some("claude-seven_day".into()),
            required_harness: "claude".into(),
            required_model: None,
            rationale: "Weekly has spare quota".into(),
            status: GoalDispatchStatus::Failed,
            created_at: Utc::now(),
            execute_at: None,
            dispatched_at: None,
            resolved_at: Some(Utc::now()),
            resolution_note: Some("temporary host offline".into()),
            signal_id: None,
            work_item_id: None,
            remaining_percent_at_plan: Some(80.0),
            reset_after_secs_at_plan: Some(3600),
        };
        rt.daemon_store.upsert_goal_dispatch(&failed_dispatch).unwrap();

        // 2. Cached node resource with critical low disk (3% free < 4%) -> surfaces low_disk entry
        //    with `ask_ops_disk_cleanup` + `dismiss_inbox_entry`.
        let low_disk_node: NodeResourceSnapshot = serde_json::from_value(json!({
            "node_id": "node-inbox-u",
            "node_label": "ubuntu-wsl",
            "role": "leader",
            "online": true,
            "physical_host_id": "host-win-1",
            "logical_cpus": 16,
            "cpu_usage_percent": 25.0,
            "load_avg_1m": 1.2,
            "mem_total_mib": 32768,
            "mem_used_mib": 12000,
            "mem_used_percent": 36.6,
            "disk_path": "/",
            "disk_total_gib": 1000.0,
            "disk_used_gib": 970.0,
            "disk_available_gib": 30.0,
            "disk_used_percent": 97.0,
            "disk_available_percent": 3.0,
            "sampled_at": Utc::now().to_rfc3339(),
        }))
        .expect("deserialize test NodeResourceSnapshot");
        // Seed quota_cache so the unit test stays hermetic (never shells out to host CLIs)
        // and write resource_cache immediately before calling get_execution_inbox().
        *rt.quota_cache.write().await = Some((
            std::time::Instant::now(),
            anvil_protocol::SubscriptionQuotasSnapshot {
                fetched_at: Utc::now().to_rfc3339(),
                cached: true,
                subscriptions: vec![],
            },
        ));
        *rt.resource_cache.write().await = Some((
            std::time::Instant::now(),
            ClusterResourcesSnapshot {
                sampled_at: Utc::now().to_rfc3339(),
                shared_host_pools: vec![],
                nodes: vec![low_disk_node],
            },
        ));

        // 3. Blocker pending_reply covered by a WaitingForUser browser handoff is deduplicated.
        rt.browser
            .upsert_handoff(BrowserHandoffSessionDto {
                session_id: "brw-dedupe-1".into(),
                node_id: NodeId::from("node-inbox-u".to_string()),
                node_label: "ubuntu-wsl".into(),
                project_id: Some("demo-proj".into()),
                backend: BrowserBackendKind::CuaDriver,
                status: BrowserHandoffStatus::WaitingForUser,
                title: "Sign in to Claude".into(),
                reason: "Complete OAuth sign-in".into(),
                target_url: None,
                current_url: None,
                page_title: None,
                oauth_url: None,
                callback_port: None,
                profile: "default".into(),
                cdp_port: None,
                interactive_stream: true,
                completion_note: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await;
        rt.daemon_store
            .upsert_pending_reply(&PendingReplyItem {
                seq: 1,
                message_id: "msg-dup-blocker".into(),
                destination: "local_chat".into(),
                project_id: Some("demo-proj".into()),
                kind: "blocker".into(),
                title: Some("Sign-in needed".into()),
                content: "Blocked on brw-dedupe-1".into(),
                question: None,
                choices: vec![],
                question_prompt: None,
                created_at: Utc::now(),
                resolved: false,
            })
            .unwrap();

        let inbox = rt.get_execution_inbox().await.expect("get_execution_inbox");

        // Verify goal_failed has Retry + Dismiss
        let gf = inbox
            .entries
            .iter()
            .find(|e| e.id == "goal_failed:gdisp-failed-1")
            .expect("goal_failed entry missing");
        assert!(gf.actions.iter().any(|a| a.kind == "approve_goal_dispatch"));
        assert!(gf.actions.iter().any(|a| a.kind == "dismiss_inbox_entry"));

        // Verify low_disk is Critical and offers ask_ops_disk_cleanup + dismiss_inbox_entry
        let ld = inbox
            .entries
            .iter()
            .find(|e| e.id.starts_with("low_disk:"))
            .expect("low_disk entry missing");
        assert_eq!(ld.category, InboxCategory::AgentWaitingResources);
        assert_eq!(ld.severity, InboxSeverity::Critical);
        assert!(ld.actions.iter().any(|a| a.kind == "ask_ops_disk_cleanup"));
        assert!(ld.actions.iter().any(|a| a.kind == "dismiss_inbox_entry"));

        // Verify browser_handoff appears (with close_browser_handoff) and duplicate pending_reply is hidden
        let bh = inbox
            .entries
            .iter()
            .find(|e| e.id == "browser_handoff:brw-dedupe-1")
            .expect("browser_handoff entry missing");
        assert!(bh.actions.iter().any(|a| a.kind == "close_browser_handoff"));
        assert!(
            !inbox
                .entries
                .iter()
                .any(|e| e.id == "pending_reply:msg-dup-blocker"),
            "blocker pending_reply covered by WaitingForUser browser handoff must be deduplicated"
        );

        // Verify execute_goal_dispatch_now succeeds on Failed dispatch (no longer fails with "already `failed`")
        let retried = rt
            .execute_goal_dispatch_now("gdisp-failed-1")
            .await
            .expect("retrying a failed goal dispatch should succeed");
        assert_ne!(retried.status, GoalDispatchStatus::Failed);

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settlement_requests_pm_action_blocks_fast_dispatch_on_pm_handoff() {
        assert!(settlement_requests_pm_action(
            "**PASS (wi-19 complete; 100% of local files match restore-tested backups, ready for PM removal via `coordinate_worktrees`).**"
        ));
        assert!(settlement_requests_pm_action(
            "Verification complete — handoff to PM for final cleanup."
        ));
        assert!(!settlement_requests_pm_action(
            "All 14 regression tests passed and changes were committed locally on master."
        ));
    }

    #[tokio::test]
    async fn stale_pending_replies_and_failover_resume_eligibility() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-failover-resume-u-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg = AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-resume-u".into()),
            node_label: Some("ubuntu-wsl".into()),
            advertise_addr: Some("http://127.0.0.1:4195".into()),
            mesh_provider: MeshProviderKind::Static,
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        };
        let rt = AnvilRuntime::start(cfg).await.expect("start runtime");

        // 1. Stale pending_reply linked to a Superseded question_prompt is filtered out by
        //    list_pending_replies and healed in SQLite by reconcile_stale_pending_replies_and_emit.
        let closed_prompt = QuestionPromptDto {
            prompt_id: "qprompt-sup-1".into(),
            source: QuestionPromptSource::AnvilAgent,
            title: "Detached worktree cleanup".into(),
            summary: None,
            project_id: Some("hazy-trade".into()),
            harness: None,
            worker_id: None,
            thread_id: None,
            destination: Some("local_chat".into()),
            topic_key: None,
            fingerprint: None,
            superseded_by: Some("qprompt-newer".into()),
            questions: Vec::new(),
            status: QuestionPromptStatus::Superseded,
            answers: Vec::new(),
            resolved_by: Some("inbox_steward".into()),
            created_at: Utc::now(),
            resolved_at: Some(Utc::now()),
        };
        rt.daemon_store
            .upsert_question_prompt(&closed_prompt, Some("msg-stale-pr-1"))
            .unwrap();
        rt.daemon_store
            .upsert_pending_reply(&anvil_protocol::PendingReplyItem {
                message_id: "msg-stale-pr-1".into(),
                seq: 1,
                destination: "local_chat".into(),
                project_id: Some("hazy-trade".into()),
                kind: "question".into(),
                title: Some("Detached worktree cleanup".into()),
                content: "Old prompt".into(),
                question: Some("Which worktrees?".into()),
                choices: vec![],
                question_prompt: None,
                created_at: Utc::now(),
                resolved: false,
            })
            .unwrap();

        assert!(
            rt.daemon_store
                .list_pending_replies(None)
                .unwrap()
                .is_empty(),
            "list_pending_replies must hide entries whose paired question_prompt is already closed"
        );
        assert_eq!(rt.reconcile_stale_pending_replies_and_emit(), 1);
        assert_eq!(rt.reconcile_stale_pending_replies_and_emit(), 0);

        // 2. Failover resume picks up non-paused failover-requeued projects and skips paused /
        //    conflicted / ordinary queued projects.
        for (pid, paused, has_conflict, failover_requeued) in [
            ("proj-resume", false, false, true),
            ("proj-paused", true, false, true),
            ("proj-conflict", false, true, true),
            ("proj-normal-err", false, false, false),
        ] {
            let mut proj = Project::new(pid, pid);
            proj.properties.builder_paused = paused;
            proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
                anvil_projects::WorkspaceBinding::local(dir.to_string_lossy().to_string()),
            );
            rt.registry().register_project(proj).await.unwrap();
            let mut wi = rt
                .registry()
                .enqueue(
                    &ProjectId::new(pid),
                    NewWorkItem::new("Task", "Do work").with_priority(5),
                )
                .await
                .unwrap();
            if failover_requeued {
                wi.progress_note =
                    Some("dispatched [interrupted by leader failover; re-queued for safe recovery]".into());
                wi.push_lifecycle(
                    "requeued_failover",
                    "leadership_takeover",
                    "re-queued",
                    None,
                );
            } else {
                wi.progress_note = Some("returned to queue (builder start failed)".into());
            }
            rt.registry().store().upsert_work_item(&wi).await.unwrap();
            if has_conflict {
                rt.workspace_sync_conflicts.write().unwrap().insert(
                    format!("conflict-{pid}"),
                    anvil_protocol::WorkspaceSyncConflictDto {
                        conflict_id: format!("conflict-{pid}"),
                        project_id: pid.into(),
                        source_worker: "node-a".into(),
                        source_label: "node-a".into(),
                        source_path: "/tmp/a".into(),
                        target_worker: "node-b".into(),
                        target_label: "node-b".into(),
                        target_path: "/tmp/b".into(),
                        source_branch: None,
                        target_branch: None,
                        source_head: None,
                        target_head: None,
                        baseline_head: None,
                        baseline_tree_oid: Some("abc".into()),
                        source_tree_oid: None,
                        target_tree_oid: None,
                        reason: "conflict".into(),
                        destination_commits_ahead: 0,
                        files: Vec::new(),
                        detected_at: Utc::now(),
                    },
                );
            }
        }

        let resumable = rt.collect_failover_resumable_projects().await;
        assert_eq!(resumable, vec![ProjectId::new("proj-resume")]);

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn veto_expiry_rechecks_all_applicable_quota_windows_against_reserve_policy() {
        use anvil_protocol::{
            GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDispatchDto,
            GoalDispatchStatus, QuotaWindowDto, SubscriptionQuotaDto, SubscriptionQuotasSnapshot,
        };

        let dir = std::env::temp_dir().join(format!(
            "anvil-veto-quota-recheck-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(dir.clone()),
            node_id: Some("node-veto-quota-test".into()),
            node_label: Some("test-host".into()),
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let pid = ProjectId::new("anvil-agents");
        rt.registry()
            .register_project(Project::new(pid, "Anvil Agents"))
            .await
            .unwrap();

        let goal = rt
            .upsert_global_goal(GlobalGoalDto {
                id: "goal-veto-quota".into(),
                title: "Evergreen quota reserve check".into(),
                description: "Verify veto expiry enforces all metered reserve windows".into(),
                kind: GlobalGoalKind::Evergreen,
                status: GlobalGoalStatus::Active,
                priority: 5,
                target_projects: vec!["anvil-agents".into()],
                excluded_projects: Vec::new(),
                preferred_providers: Vec::new(),
                preferred_harnesses: Vec::new(),
                autonomy: GoalAutonomyMode::PreFlightVeto,
                cooldown_secs: 600,
                last_dispatched_at: None,
                dispatch_count: 0,
                completed_count: 0,
                vetoed_count: 0,
                progress_notes: Vec::new(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .expect("upsert goal");

        // Explicitly pin reserve floor to 20.0%.
        let mut cfg = rt.goal_director_config();
        cfg.reserve_floor_percent = 20.0;
        let _ = rt.update_goal_director_config(cfg);

        let mk_snap = |five_h_rem: f64, weekly_rem: f64| SubscriptionQuotasSnapshot {
            fetched_at: Utc::now().to_rfc3339(),
            cached: false,
            subscriptions: vec![SubscriptionQuotaDto {
                provider: "anthropic-claude".into(),
                display_name: "Anthropic Claude".into(),
                harnesses: vec!["claude".into()],
                plan: Some("max".into()),
                account: None,
                source_node: "test-host".into(),
                status: "ok".into(),
                windows: vec![
                    QuotaWindowDto {
                        id: "claude-five_hour".into(),
                        label: "5-Hour Session Limit".into(),
                        window: "5h".into(),
                        remaining_percent: five_h_rem,
                        used_percent: 100.0 - five_h_rem,
                        metered: true,
                        resets_at: Some((Utc::now() + chrono::Duration::hours(3)).to_rfc3339()),
                        reset_after_secs: Some(10_800),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    },
                    QuotaWindowDto {
                        id: "claude-seven_day".into(),
                        label: "7-Day All Models".into(),
                        window: "weekly".into(),
                        remaining_percent: weekly_rem,
                        used_percent: 100.0 - weekly_rem,
                        metered: true,
                        resets_at: Some((Utc::now() + chrono::Duration::days(2)).to_rfc3339()),
                        reset_after_secs: Some(172_800),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    },
                ],
                credits_balance: None,
                model_availability: BTreeMap::new(),
                pool_note: None,
                error: None,
                fetched_at: Utc::now().to_rfc3339(),
            }],
        };

        let mk_expired_dispatch = |id: &str, window_id: Option<&str>| GoalDispatchDto {
            id: id.into(),
            goal_id: goal.id.clone(),
            goal_title: goal.title.clone(),
            project_id: "anvil-agents".into(),
            title: format!("Dispatch {id}"),
            prompt: "Run quota-guarded audit".into(),
            provider: "anthropic-claude".into(),
            window_id: window_id.map(str::to_string),
            required_harness: "claude".into(),
            required_model: None,
            rationale: "Testing veto expiry quota recheck".into(),
            status: GoalDispatchStatus::PendingVeto,
            created_at: Utc::now() - chrono::Duration::minutes(6),
            execute_at: Some(Utc::now() - chrono::Duration::seconds(5)),
            dispatched_at: None,
            resolved_at: None,
            resolution_note: None,
            signal_id: None,
            work_item_id: None,
            remaining_percent_at_plan: Some(90.0),
            reset_after_secs_at_plan: Some(10_800),
        };

        // 1. wi-4 regression: 5h = 90%, weekly = 19%, floor = 20% with triggering window set to
        //    the healthy 5h window. Must BLOCK dispatch (Skipped) due to depleted weekly window.
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(90.0, 19.0)));
        rt.daemon_store
            .upsert_goal_dispatch(&mk_expired_dispatch(
                "gd-veto-5h90-wk19",
                Some("claude-five_hour"),
            ))
            .unwrap();
        let out = rt.process_due_pending_veto_dispatches(Utc::now()).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "gd-veto-5h90-wk19");
        assert_eq!(out[0].status, GoalDispatchStatus::Skipped);
        assert!(out[0].signal_id.is_none());
        let note = out[0].resolution_note.as_deref().unwrap_or("");
        assert!(
            note.contains("claude-seven_day") && note.contains("19.0%"),
            "expected depleted weekly window in skip note, got: {note}"
        );

        // 2. Inverse: 5h = 19%, weekly = 90%, floor = 20% with triggering window set to the
        //    healthy weekly window. Must BLOCK dispatch (Skipped) due to depleted 5h window.
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(19.0, 90.0)));
        rt.daemon_store
            .upsert_goal_dispatch(&mk_expired_dispatch(
                "gd-veto-5h19-wk90",
                Some("claude-seven_day"),
            ))
            .unwrap();
        let out = rt.process_due_pending_veto_dispatches(Utc::now()).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "gd-veto-5h19-wk90");
        assert_eq!(out[0].status, GoalDispatchStatus::Skipped);
        assert!(out[0].signal_id.is_none());
        let note = out[0].resolution_note.as_deref().unwrap_or("");
        assert!(
            note.contains("claude-five_hour")
                && note.contains("19.0%")
                && note.contains("switch to another provider"),
            "expected depleted 5h guardrail in skip note, got: {note}"
        );

        // 3. Dynamic policy change during veto countdown: weekly = 25%, 5h = 90%, floor raised to
        //    30% before veto expiry -> must re-evaluate against current 30% policy and SKIP.
        let mut raised_cfg = rt.goal_director_config();
        raised_cfg.reserve_floor_percent = 30.0;
        let _ = rt.update_goal_director_config(raised_cfg);
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(90.0, 25.0)));
        rt.daemon_store
            .upsert_goal_dispatch(&mk_expired_dispatch(
                "gd-veto-raised-floor",
                Some("claude-seven_day"),
            ))
            .unwrap();
        let out = rt.process_due_pending_veto_dispatches(Utc::now()).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, GoalDispatchStatus::Skipped);
        let note = out[0].resolution_note.as_deref().unwrap_or("");
        assert!(
            note.contains("claude-seven_day") && note.contains("30.0%"),
            "expected current 30% reserve floor in skip note, got: {note}"
        );

        // 4. All healthy: 5h = 90%, weekly = 90% with 20% floor -> must PERMIT dispatch.
        let mut reset_cfg = rt.goal_director_config();
        reset_cfg.reserve_floor_percent = 20.0;
        let _ = rt.update_goal_director_config(reset_cfg);
        *rt.quota_cache.write().await = Some((std::time::Instant::now(), mk_snap(90.0, 90.0)));
        rt.daemon_store
            .upsert_goal_dispatch(&mk_expired_dispatch(
                "gd-veto-all-healthy",
                Some("claude-seven_day"),
            ))
            .unwrap();
        let out = rt.process_due_pending_veto_dispatches(Utc::now()).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "gd-veto-all-healthy");
        assert_eq!(out[0].status, GoalDispatchStatus::Dispatched);
        assert!(
            out[0].signal_id.is_some(),
            "healthy dispatch should claim and emit a signal"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
