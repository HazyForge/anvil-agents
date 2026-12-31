//! Abstraction #2 for Anvil Agents:
//! - `Project`, `ProjectStack`, `ProjectSnapshot`, and `GlobalProjectContext`
//! - Swappable `ProjectStore` DB adapter (`InMemoryProjectStore`, optional `SqliteProjectStore`)
//! - Swappable `KnowledgeBase` adapter (`MarkdownKb` local `.md` files + `InMemoryKnowledgeBase`)
//! - Swappable `GitLogReader` adapter (`LocalGitLogReader` + `NoopGitLogReader`)
//! - Globally readable [`ProjectRegistry`] + capability-scoped [`AgentProjectHandle`] for coding agents

pub mod error;
pub mod git;
pub mod kb;
pub mod model_routing;
pub mod ports;
pub mod product_spec;
pub mod registry;
pub mod store;
pub mod types;

pub use anvil_tools::ComposableContext;
pub use error::{ProjectError, Result};
pub use git::{LocalGitLogReader, NoopGitLogReader};
pub use kb::{InMemoryKnowledgeBase, MarkdownKb};
pub use ports::{GitLogReader, KnowledgeBase, ProjectStore};
pub use product_spec::{
    CANONICAL_PRODUCT_SPEC_REL_PATH, MAX_PRODUCT_SPEC_INJECT_CHARS, MAX_PRODUCT_SPEC_WRITE_CHARS,
    PRODUCT_SPEC_KB_SLUG, PRODUCT_SPEC_SEARCH_REL_PATHS, ProductSpecError, ProductSpecMutation,
    ProductSpecSourceKind, ResolvedProductSpec, append_settled_decision_markdown,
    apply_approved_spec_amendment, extract_section_excerpt, is_reserved_product_spec_kb_slug,
    mutate_project_product_spec, parse_product_spec_sections, read_repo_product_spec,
    render_product_spec_prompt_section, resolve_project_product_spec,
    starter_product_spec_template, write_project_product_spec,
};
pub use registry::{AgentProjectHandle, BuilderPolicyUpdate, ProjectRegistry};
pub use store::InMemoryProjectStore;
#[cfg(feature = "postgres")]
pub use store::PostgresProjectStore;
#[cfg(feature = "sqlite")]
pub use store::SqliteProjectStore;
pub use types::{
    AgentKind, AgentOrigin, AgentProfile, AgentTrigger, ArtifactKind, ArtifactPurgeSummary,
    ArtifactRetentionPolicy, ArtifactSourceKind, BUILTIN_HUMAN_TRIER_PROFILE_ID,
    BUILTIN_MASTER_PAIR_PRESETS, BUILTIN_VIDEOGRAPHER_PROFILE_ID, ClusterNodeSummary,
    ContextPolicy, DEFAULT_AGY_MODEL, DEFAULT_BUILDER_MODEL, DEFAULT_CLAUDE_MODEL,
    DEFAULT_DESIRED_WORKTREE_LIMIT,
    DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS, DEFAULT_MASTER_PAIR_SPEC,
    DEFAULT_MAX_ARTIFACT_BYTES_PER_PROJECT, DEFAULT_MAX_UNPINNED_ARTIFACTS_PER_PROJECT,
    DEFAULT_RETAINED_ARTIFACT_TTL_SECS, DetailedNodePlacement, EffectiveLaunchPermissions,
    GLOBAL_AGENT_SCOPE, GLOBAL_SCHEDULE_SCOPE, GitCommitSummary, GitRepoSnapshot,
    GlobalProjectContext, HUMAN_TRIER_AGENT_NAME, HarnessEventRecord, HarnessKind, KbDoc,
    LOCAL_WORKER_ID, LeaseAccess, LeaseConflict, LeaseState, MasterAccessMode, MasterHarnessSpec,
    MasterPairPreset, NewHarnessEvent, NewWorkItem, NodePlacementDecision, NodePlacementTelemetry,
    PairedHarnessState, Project, ProjectAgentTuning, ProjectArtifact,
    ProjectArtifactRetentionConfig, ProjectEvent,
    ProjectId, ProjectPlinthContext, ProjectProperties, ProjectSignalPacket,
    ProjectSignalSourceKind, ProjectSnapshot, ProjectStack, PropertyState, ProposedWorkItem,
    ProviderBackoffState, ResolvedAgentInvocation, SYSTEM_OPS_SCHEDULE_SCOPE, ScheduleKind,
    ScheduleTarget, ScheduledTask,
    ScoredNodeCandidate, SpecialistAgentReport, SpecialistCommandOutcome, StackLease, SteeringNote,
    TemporaryModelOverride, ThreadOwnership, ThreadStatus, TrackedThread, VALID_SPECIALIST_TOOLS,
    WorkDeliveryKind,
    WorkItem, WorkItemId,
    WorkItemStatus, WorkLifecycleEntry, WorkReviewStatus, WorkVerificationEvidence, WorkerId,
    WorkloadSizeClass, WorkspaceBinding, WorkspaceReplica, builtin_agent_hall_profiles,
    classify_workload_size, default_specialist_model_for_harness, infer_artifact_mime,
    infer_required_capabilities, infer_specialist_harness_from_model, infer_work_delivery_kind,
    is_human_trier_agent, is_valid_reasoning_effort, lease_scope_paths_overlap,
    node_is_healthy_disk_migration_target, node_under_disk_pressure,
    normalize_agy_model_and_effort, normalize_claude_model_and_effort, normalize_lease_scope_path,
    normalize_worktree_path,
    resolve_node_placement, resolve_node_placement_detailed,
    resolve_project_agent_tuning, sanitize_profile_id, split_model_and_effort,
    validate_and_sanitize_profile_id,
};
