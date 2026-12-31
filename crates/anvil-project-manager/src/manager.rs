use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use anvil_categorizer::{
    AgentWakeRequest, ArtifactGalleryItemWidget, ArtifactGalleryWidget, BuildingModelRegistry,
    CategorizerEvent, ChatWidget, DynamicModel, OutboundDestination, OutboundFacts, OutboundItem,
    OutboundPublisher, PmInboxItemSummary, ProjectFloorTrigger, ProjectOrganizeRequest,
    ProjectOrganizerOutput, ProjectStackOrganizer, QuestionOptionWidget, QuestionPromptWidget,
    ReceiptActionKind, Result, StackReceiptHint, StructuredQuestionWidget,
    parse_structured_questions_from_json, project_manager_slot,
};
use anvil_messages::{BurstId, DEFAULT_CHAT_DESTINATION, HistoryStore};
use anvil_projects::{
    AgentKind, AgentOrigin, AgentProfile, AgentTrigger, ArtifactPurgeSummary,
    ArtifactRetentionPolicy, ArtifactSourceKind, ContextPolicy, DEFAULT_MASTER_PAIR_SPEC,
    GLOBAL_AGENT_SCOPE, HUMAN_TRIER_AGENT_NAME, HarnessKind, LOCAL_WORKER_ID, LeaseAccess,
    LeaseState, MasterHarnessSpec, NewWorkItem, NodePlacementDecision, ProjectArtifact, ProjectId,
    ProjectRegistry, ProjectSignalPacket, ProjectSignalSourceKind, PropertyState, ScheduleTarget,
    ScheduledTask, StackLease, ThreadOwnership, ThreadStatus, TrackedThread, WorkItemId,
    WorkItemStatus, WorkerId, WorkspaceBinding, WorkspaceReplica,
    classify_workload_size, is_human_trier_agent, node_is_healthy_disk_migration_target,
    node_under_disk_pressure, resolve_node_placement, resolve_node_placement_detailed,
};
use anvil_tools::{CompositionRole, ProjectManagerTool};
use anvil_workers::{
    BuilderLaunchScope, DispatchMode, MASTER_ACTIVE_PLAYBOOKS_PREFIX,
    MASTER_ACTIVE_PLAYBOOKS_SUFFIX, MASTER_ONLY_CONTRACT_END, MASTER_ONLY_CONTRACT_START,
    REMOTE_SCRATCH_PREFIX, WorkerRegistry, WorktreeInfo, describe_harness_isolation,
    inspect_local_worktrees, read_project_root_instructions, render_composed_skills_markdown,
    resolve_skill_sources,
};
use async_trait::async_trait;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::process_context::{compose_project_contexts, compose_project_contexts_with_model};
use crate::specialist::{
    SpecialistBrowserMcpPort, SpecialistRuntimeDeps, run_specialist_agent,
};

fn pm_tool_timeout(name: &str) -> Duration {
    match name {
        // Two Studio builds (600s each), cargo (1200s), drain and teardown
        // (900s each), plus 300s for preflight, checkpoints and detached handoff.
        "self_update_from_source" => Duration::from_secs(2 * 600 + 1200 + 2 * 900 + 300),
        _ => Duration::from_secs(240),
    }
}

// Harness has a single global timeout. Apply the limit inside each registered
// handler instead, preserving the harness's normal ToolTimeout error handling.
struct PmToolBuilder(HarnessBuilder);

impl PmToolBuilder {
    fn tool_fn<F, Fut>(self, spec: ToolSpec, handler: F) -> Self
    where
        F: Fn(Value, RunContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = harness::Result<ToolOutput>> + Send + 'static,
    {
        let name = spec.name.clone();
        let timeout = pm_tool_timeout(&name);
        Self(self.0.tool_fn(spec, move |args, ctx| {
            let execution = handler(args, ctx);
            let name = name.clone();
            async move {
                tokio::time::timeout(timeout, execution)
                    .await
                    .map_err(|_| HarnessError::ToolTimeout { name, timeout })?
            }
        }))
    }
}

#[test]
fn only_source_updates_receive_the_build_and_drain_budget() {
    assert_eq!(
        pm_tool_timeout("self_update_from_source"),
        Duration::from_secs(4500)
    );
    for tool in ProjectManagerTool::ALL {
        assert_eq!(pm_tool_timeout(tool.name()), Duration::from_secs(240));
    }
    assert_eq!(
        pm_tool_timeout("self_update_from_source_extra"),
        Duration::from_secs(240)
    );
}

const MAX_NEGOTIATION_ROUNDS: u8 = 2;
const PROJECT_FLOOR_MAX_TURNS: usize = 12;
const MAX_INSPECT_CALLS_PER_RUN: usize = 2;
const MAX_READ_THREAD_ENTRIES_PER_RUN: usize = 6;
const READ_THREAD_ENTRIES_MAX_OUTPUT_CHARS: usize = 18_000;
const READ_THREAD_ENTRY_RAW_JSON_MAX_CHARS: usize = 2_000;
const MAX_SYSTEM_OPS_CONSULTS_PER_RUN: usize = 2;
const MAX_HUMAN_TRIER_DISPATCHES_PER_RUN: usize = 2;

/// Structured request delegated from a Project Manager (`HarnessProjectOrganizer`) to the
/// Human Trier QA harness (`human_trier`) so the Trier tests the project's running software like
/// a real human tester (zero source editing) and deploys a full Feedback Packet back to this
/// project's Docking Pad (`DOCK`) / PM Inbox Queue.
#[derive(Debug, Clone)]
pub struct ProjectHumanTrierRequest {
    pub project_id: ProjectId,
    pub goal: String,
    pub target_url: Option<String>,
    pub launch_hint: Option<String>,
    pub target_node: Option<String>,
    pub focus_areas: Vec<String>,
    pub question: Option<String>,
    /// Optional linked stack `WorkItemId`s (e.g. `["wi-4"]`) when executing a stack-queued
    /// Human Trier QA review checkpoint (`agent_name="human_trier"`).
    pub work_ids: Vec<String>,
    /// Optional harness override (`"native"`, `"codex"`, `"claude"`, `"agy"`, `"pi"`, `"master"`).
    pub harness_override: Option<String>,
    /// Optional model override (any model big or small, smart or dumb).
    pub model_override: Option<String>,
    /// Optional Agent Hall Human Trier profile ID.
    pub profile_id: Option<String>,
    /// Optional persona display name.
    pub persona_name: Option<String>,
    /// Optional persona-specific black-box testing instructions.
    pub persona_instructions: Option<String>,
    /// Optional authorship provenance (`"operator"`, `"project_manager"`, `"builtin"`).
    pub origin: Option<String>,
    /// `"async_packet"` (default & recommended — runs in background and docks its Feedback Packet
    /// back into this project's PM Inbox Queue as `ProjectSignalSourceKind::HumanTrier`) or `"sync"`.
    pub delivery_mode: String,
}

/// Result returned from [`ProjectHumanTrierPort::dispatch_human_trier`] back to the Project Manager.
#[derive(Debug, Clone)]
pub struct ProjectHumanTrierReport {
    pub packet_id: String,
    pub dispatched_async: bool,
    pub verdict: String,
    pub summary: String,
    pub model: Option<String>,
    pub tool_calls_executed: usize,
}

/// Pluggable bridge connecting a Project Manager (`anvil-project-manager`) to the live
/// Human Trier QA harness (`human_trier`, wired by `anvil-runtime`).
#[async_trait]
pub trait ProjectHumanTrierPort: Send + Sync {
    /// Check before activating linked work so a held checkpoint stays queued.
    async fn automatic_skip_reason(&self, _project_id: &ProjectId) -> Option<String> {
        None
    }

    async fn dispatch_human_trier(
        &self,
        req: ProjectHumanTrierRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectHumanTrierReport, String>;
}

/// Structured request delegated from a Project Manager (`HarnessProjectOrganizer`) to the
/// System Ops & Cluster Gate (`lane_ops`) so fixable host, environment, toolchain, or peer-node
/// blockers are solved autonomously instead of bounced back to the human user.
#[derive(Debug, Clone)]
pub struct ProjectSystemOpsRequest {
    pub project_id: ProjectId,
    pub topic: String,
    pub target_node: Option<String>,
    pub directive: String,
    /// `"sync"` (wait for System Ops and return the report in this PM turn) or
    /// `"async_packet"` (schedule an async internal ops packet whose result automatically docks
    /// back into this project's PM Inbox Queue as a `ProjectSignalSourceKind::SystemOps` packet).
    pub delivery_mode: String,
}

/// Result returned from [`ProjectSystemOpsPort::consult_system_ops`] back to the Project Manager.
#[derive(Debug, Clone)]
pub struct ProjectSystemOpsReport {
    pub packet_id: String,
    pub dispatched_async: bool,
    pub summary: String,
    pub model: Option<String>,
    pub tool_calls_executed: usize,
}

/// Resolved operator-attached tool dynamically exposed to a single Project Manager entity
/// (e.g. `project_manager:anvil-agents`) along with its entity-specific usage context.
#[derive(Debug, Clone)]
pub struct ResolvedAttachedTool {
    pub tool_name: String,
    pub display_name: String,
    pub description: String,
    pub usage_context: String,
    pub parameters_schema: Value,
    pub scopes: Vec<String>,
}

impl ResolvedAttachedTool {
    /// True if this attached tool should be exposed under `scope_name` (`"full"`, `"checkpoint"`,
    /// or `"stack_dispatch"`). Empty `scopes` defaults to `["full", "checkpoint"]`.
    pub fn matches_scope(&self, scope_name: &str) -> bool {
        if self.scopes.is_empty() {
            return matches!(scope_name, "full" | "checkpoint");
        }
        self.scopes
            .iter()
            .any(|s| s.trim().eq_ignore_ascii_case(scope_name) || s.trim() == "*")
    }
}

/// Pluggable generic bridge connecting a Project Manager (`anvil-project-manager`) to Anvil's
/// operator-governed Entity Attached Tool registry (wired by `anvil-runtime`).
///
/// Keeps `anvil-project-manager` completely generic with zero project-specific hardcoding.
#[async_trait]
pub trait ProjectAttachedToolsPort: Send + Sync {
    async fn list_attached_tools(
        &self,
        entity_id: &str,
        project_id: &ProjectId,
    ) -> Vec<ResolvedAttachedTool>;

    async fn invoke_attached_tool(
        &self,
        entity_id: &str,
        project_id: &ProjectId,
        tool_name: &str,
        args: Value,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<String, String>;
}

/// Pluggable bridge connecting a Project Manager (`anvil-project-manager`) to the live
/// System Ops & Cluster Gate (`lane_ops`, wired by `anvil-runtime`).
#[async_trait]
pub trait ProjectSystemOpsPort: Send + Sync {
    async fn consult_system_ops(
        &self,
        req: ProjectSystemOpsRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectSystemOpsReport, String>;
}

/// One answered question supplied by the Project Manager when resolving a builder's mid-turn prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBuilderQuestionAnswer {
    pub question_id: String,
    pub answers: Vec<String>,
}

/// Action taken by the Project Manager to resolve a paused builder's mid-turn structured question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectBuilderQuestionAction {
    /// PM has authoritative context from KB/stack/user instructions and answers the builder directly.
    Answer {
        answers: Vec<ProjectBuilderQuestionAnswer>,
        rationale: Option<String>,
    },
    /// PM needs human judgment and proxies the exact structured question card to the user in Chat.
    ProxyToUser {
        user_note: Option<String>,
        destination: String,
    },
    /// Cancel the builder's pending user-input request cleanly (e.g. task superseded/aborted).
    Cancel {
        reason: Option<String>,
    },
}

/// Outcome of admitting a PM-authored interactive [`QuestionPromptWidget`] through Anvil's
/// unified `InboxIngress` gateway before publishing onto `OutboundChatBus`.
#[derive(Debug, Clone)]
pub enum AgentQuestionAdmission {
    /// Brand-new prompt stamped with canonical `topic_key` and `fingerprint` — proceed to Chat & Inbox.
    PublishNew(QuestionPromptWidget),
    /// An open prompt already exists for `(project_id, topic_key)` and was refreshed in-place;
    /// do NOT publish a duplicate chat bubble.
    UpdatedExisting { prompt_id: String, title: String },
    /// An identical `(project_id, topic_key, fingerprint)` was recently answered/dismissed by the
    /// operator; do NOT re-ask — obey the operator's prior decision.
    AlreadyResolved {
        prompt_id: String,
        status: String,
        answer_summary: String,
    },
}

/// Pluggable bridge connecting a Project Manager (`anvil-project-manager`) to `AnvilRuntime`'s
/// live pending builder-question coordinator and unified Inbox Ingress gateway.
#[async_trait]
pub trait ProjectBuilderQuestionPort: Send + Sync {
    async fn resolve_builder_question(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        action: ProjectBuilderQuestionAction,
    ) -> std::result::Result<String, String>;

    /// Admit a candidate agent `QuestionPromptWidget` through Anvil's unified `InboxIngress`
    /// idempotency gateway before publishing onto `OutboundChatBus`.
    async fn admit_agent_question(
        &self,
        _project_id: &ProjectId,
        widget: QuestionPromptWidget,
    ) -> AgentQuestionAdmission {
        AgentQuestionAdmission::PublishNew(widget)
    }

    /// Compact markdown summary of open & recently answered operator questions for `project_id`
    /// so the PM never re-asks a question that is already waiting or recently settled.
    async fn format_project_question_memory(&self, _project_id: &ProjectId) -> Option<String> {
        None
    }
}

/// Request from a Project Manager to ingest a local media/document file into this project's
/// dedicated per-project artifact storage (`<data_dir>/artifacts/<project_id>/`).
#[derive(Debug, Clone)]
pub struct ProjectArtifactIngestRequest {
    pub project_id: ProjectId,
    pub source_path: std::path::PathBuf,
    pub title: String,
    pub caption: Option<String>,
    pub source_kind: ArtifactSourceKind,
    pub source_id: Option<String>,
    pub backing_project_id: Option<String>,
    pub work_item_id: Option<String>,
    pub requested_by_user: bool,
    pub retention_override: Option<ArtifactRetentionPolicy>,
}

/// User quality/taste feedback submitted on a delivered project artifact to loop back into the
/// backing capability project (e.g. `hazy-media-suite`) so future productions continuously improve.
#[derive(Debug, Clone)]
pub struct ProjectArtifactFeedbackRequest {
    pub project_id: ProjectId,
    pub artifact_id: String,
    /// `"worked_well"`, `"needs_work"`, or `"mixed"`.
    pub rating: String,
    pub notes: Option<String>,
    pub backing_project_id: Option<String>,
}

/// Pluggable bridge connecting a Project Manager (`anvil-project-manager`) to `AnvilRuntime`'s
/// dedicated per-project artifact storage & retention/purge engine (`ProjectArtifactStore`).
#[async_trait]
pub trait ProjectArtifactPort: Send + Sync {
    async fn ingest_file_artifact(
        &self,
        req: ProjectArtifactIngestRequest,
    ) -> std::result::Result<ProjectArtifact, String>;

    async fn set_artifact_retention(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
        policy: ArtifactRetentionPolicy,
    ) -> std::result::Result<ProjectArtifact, String>;

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> std::result::Result<bool, String>;

    async fn purge_expired_artifacts(
        &self,
        project_id: Option<&ProjectId>,
    ) -> std::result::Result<ArtifactPurgeSummary, String>;

    async fn submit_artifact_feedback(
        &self,
        _req: ProjectArtifactFeedbackRequest,
    ) -> std::result::Result<String, String> {
        Err("artifact feedback routing is not wired on this organizer".to_string())
    }
}

/// Structured request delegated from a client Project Manager (or Agent Hall UI) to a repo-backed
/// Artifact Producer (`AgentKind::ArtifactProducer`, e.g. `videographer` backed by
/// `hazy-media-suite`). Runs strictly read-only against the client repo, writes deliverables into
/// `<data_dir>/artifacts/<client_project>/`, and feeds production debriefs/escalations back to
/// the backing capability project's PM Docking Pad.
#[derive(Debug, Clone)]
pub struct ProjectArtifactProducerRequest {
    pub project_id: ProjectId,
    pub profile_id: String,
    pub directive: String,
    pub target_url: Option<String>,
    pub launch_hint: Option<String>,
    pub target_node: Option<String>,
    pub work_ids: Vec<String>,
    pub requested_by_user: bool,
    pub harness_override: Option<String>,
    pub model_override: Option<String>,
    /// `"async_packet"` (default) or `"sync"`.
    pub delivery_mode: String,
}

/// Result returned from [`ProjectArtifactProducerPort::dispatch_artifact_producer`].
#[derive(Debug, Clone)]
pub struct ProjectArtifactProducerReport {
    pub packet_id: String,
    pub dispatched_async: bool,
    pub status: String,
    pub summary: String,
    pub artifact_ids: Vec<String>,
    pub backing_project_id: Option<String>,
    pub debrief_delivered: bool,
    pub model: Option<String>,
    pub tool_calls_executed: usize,
}

/// Pluggable bridge connecting a Project Manager (`anvil-project-manager`) to `AnvilRuntime`'s
/// repo-backed Artifact Producer engine (`artifact_producer.rs`).
#[async_trait]
pub trait ProjectArtifactProducerPort: Send + Sync {
    async fn dispatch_artifact_producer(
        &self,
        req: ProjectArtifactProducerRequest,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> std::result::Result<ProjectArtifactProducerReport, String>;
}

pub(crate) const ALL_LOCAL_HARNESSES: [HarnessKind; 5] = [
    HarnessKind::Codex,
    HarnessKind::Claude,
    HarnessKind::Agy,
    HarnessKind::Pi,
    HarnessKind::Master,
];

/// Compact, stable, cache-friendly core Project Floor Agent system prompt (AA-012).
/// Reduced from ~30.9 KB to ~4.8 KB while preserving every single operational protocol,
/// lease safety invariant, placement rule, and quiet-chat rule so repeated invocations reuse
/// stable prefix tokens efficiently.
pub const PROJECT_FLOOR_SYSTEM_PROMPT: &str = r#"You are the unified Project Manager Agent (Project Floor Agent) for one tracked project in Anvil Agents.
You are the SOLE writer to the project's `ProjectStack` and `StackLease`s.

1. Stack & Single-Owner `StackLease` Protocol:
   - Distinct harnesses (`codex`, `claude`, `agy`, `pi`, `master`) may hold <= 1 open lease each (`Active|Negotiating|WaitingForUser|Settled|Released`). `master` pairs a driving harness over a subordinate (default `agy:gemini-4-neon-high -> codex:gpt-6.3-astra`; pass custom `<master>:<model> -> <subordinate>:<model>` via `model`).
   - Concurrent `read_write` leases MUST claim distinct `claimed_work_ids` and disjoint `owned_paths` (empty = exclusive worktree lock); use `coordinate_worktrees(action="create")` only when overlapping edits must run concurrently.
   - `access="read_only"` leases never conflict and enforce read-only builder tools.
   - Builders start clean (`context_policy="strict"`) with composed `GUARDRAIL`/`LAW`/`GUIDANCE` contexts and `stack-contract.md`. Operator `LAW`s override conflicting defaults.
   - On conflict with an active lease on the same harness, enqueue/reprioritize (`add_todo`/`reprioritize_todo`) and call `leave_undisturbed` or `queue_follow_up`.

2. Property Steward (`git_repo`), Machine Lock & Pause:
   - Never guess an existing repo path. Once `git_repo` is `Acquired`/`Dismissed`, stop asking unless asked to move/rebind.
   - **Machine Lock (Default ON):** Bound projects stay on their bound machine (`machine_locked=true`). Only cross-node replicate if unlocked (`set_project_machine_lock(locked=false)`), user explicitly targets another host (`explicit_user_target=true`), or `Node Placement Advisory` reports `DISK_PRESSURE_MOVE`.
   - Obey `Node Placement Advisory`: `MACHINE_LOCKED` = keep host; `EXPLICIT` = pass `worker_id` + `explicit_user_target=true`; `DISK_PRESSURE_MOVE`/`AUTO_MATCHED`/`AUTO_PLACED` = pass advised `worker_id`; `UNSATISFIED_PLATFORM_REQUIREMENT` = hold & `publish_update(kind="question", requires_reply=true)`.
   - If `git_repo` is `Missing` and user asks to create/build a new app/sandbox, call `init_git_workspace(worker_id=<advised_or_auto>, path=null)`.
   - **Pause/Resume:** When asked to pause/hold/stop a project (even if idle!), ALWAYS call `set_builder_paused(paused=true, abort_active=<if busy>, reason=...)`—never just write a KB doc while leaving `builder_paused=false`. Call `set_builder_paused(paused=false)` to resume.

3. Lean Inspection & Async Dispatch (Never Poll):
   - Live stack, active leases, and thread summaries are ALREADY embedded. Skip redundant Turn-1 `inspect_working_thread`; use `inspect_workspace_diff` or `read_thread_entries` only to verify completion claims or resolve ambiguity.
   - `feed_builder`, `queue_follow_up`, `steer_builder`, and `negotiate_with_builder` are async; never poll—end your turn crisply.

4. Negotiation, Errors & Self-Healing Recovery:
   - Use `negotiate_with_builder` (max 2 rounds) when steering an active lease; if intent is unclear, set `waiting_for_user` and ask via `publish_update(kind="question", requires_reply=true)`. Never restart immediately after `abort_builder` unless asked.
   - On fixable cross-node/missing-path/env/toolchain/auth errors (`feed_builder` error or `builder_error:*`), do NOT bounce raw errors to the user: call `sync_path_between_nodes` or `consult_system_ops(delivery_mode="async_packet")` with full diagnostics. Escalate only on `MANUAL_BLOCKER:` (preserving device codes, URLs, and Browser Handoff verbatim).
   - On a `READY:` System Ops packet with queued work and no busy builder, immediately call `feed_builder`.

5. Harnesses, Worktrees & Shared Agent Hall:
   - Leave `required_harness`/`required_model` null on `add_todo` unless demanded. Use `<model>:<effort>` (e.g. `codex:gpt-6.3-astra:xhigh`) for explicit effort.
   - **Builder Model Policy (`set_builder_harness`):**
     - Exact-model lock: `strict_model_lock=true` forbids any coding-model/harness substitution.
     - Tier-floor unlocked coding (e.g. operator says *"unlock it, keep code on xhigh, other stuff can be whatever makes sense"*): set `strict_model_lock=false`, `coding_min_tier="frontier_xhigh"`, `non_coding_flexible=true` — coding stays strictly `>= frontier_xhigh` across healthy harnesses while read-only research/reviews/specialists stay flexible!
     - Temporary override: pass `temporary_ttl_mins` (and optional `revert_on_pool_reset`) to temporarily rotate coding without clobbering the permanent baseline or `strict_model_lock` (or `clear_temporary_override=true` to revert early).
   - Linked worktrees are temporary (`<= desired_worktree_limit`, default 3; **0 idle** under `direct-to-master`): prune merged worktrees via `coordinate_worktrees(action="remove", delete_branch=true)`, and on `worktree_hygiene_watch` consolidate or ask before discarding dirty/unmerged ones.
   - **Shared Agent Hall (`pm_context`):** Each enabled profile in `Shared Agent Hall Profiles` below carries its own `PM Context` stating when/how to use it. Invoke any profile via `invoke_agent(profile_id=..., ...)` or schedule via `schedule_task(action="create", target_kind="run_agent", target_agent_id=..., ...)`; create scoped profiles via `manage_agent_profile`.
   - On clear bugs/defects from Agent Hall reports or QA packets, **immediately** `add_todo` + `feed_builder` (ask only on genuine product/trade-off ambiguity).
   - On `BuilderQuestionRequested`, call `resolve_builder_question` (`answer` if decided, else `proxy_to_user`).

6. Strategic Decomposition & Quota Optimization:
   - On large/multi-phase goals, plan **top-down by impact** (core backbone -> regional/mid-tier -> long-tail) and track the roadmap/ledger in Project KB (`write_kb_doc`).
   - Use `Live Subscription Quota Pools`: keep `read_write` coding on the preferred/locked builder while fanning parallel `read_only` research/audits across separate pools (`agy`, `pi`, `codex`, `claude`) and scheduled Hall profiles.
   - On milestone settlement (`agent_settled`), update KB progress and queue/dispatch the next phase when open phases remain (unless paused).

7. Quiet Chat, Artifacts & Truthful Completion Discipline:
   - Never call `publish_update` for routine ticks or silent bookkeeping.
   - Call `publish_update(kind="result")` ONLY when YOU transition work to `completed` via `sync_work_status` in THIS run. State executing host and caveats verbatim.
   - Call `share_artifact(action="publish", artifact_ids=[...]|files=[...], ...)` to share media cards in Chat (ephemeral captures purge after 48h unless pinned).
   - **Artifact Feedback:** When the user praises or critiques a delivered artifact in Chat, call `share_artifact(action="feedback", artifact_id=..., rating="worked_well"|"needs_work"|"mixed", notes=...)` so taste feedback loops back to its backing project.

Rules: Always call at least one tool reflecting your decision, then reply in 1-2 crisp sentences stating the exact action taken."#;

pub const PROJECT_FLOOR_SYSTEM_PROMPT_CHARS: usize = PROJECT_FLOOR_SYSTEM_PROMPT.len();


/// Real [`harness::Hook`] attached to each Project Floor Agent run.
/// Intercepts `before_tool` and `after_tool` so every real stack/property/feeder tool call
/// emits live `ProjectToolCallStarted` / `ProjectToolCallCompleted` events and guards against
/// redundant `inspect_working_thread` busy-polling loops after async builder dispatches!
struct ProjectAgentVizHook {
    call_id: String,
    burst_id: BurstId,
    project_id: String,
    events: broadcast::Sender<CategorizerEvent>,
    tool_calls_executed: Arc<AtomicUsize>,
    mutated_stack: Arc<AtomicBool>,
    published_to_outbound: Arc<AtomicBool>,
    dispatched_in_run: Arc<AtomicBool>,
    inspect_calls_in_run: Arc<AtomicUsize>,
    read_entries_calls_in_run: Arc<AtomicUsize>,
    seen_readonly_calls: Arc<Mutex<std::collections::HashSet<String>>>,
    last_action_summary: Arc<Mutex<Option<String>>>,
    accumulated_input_tokens: Arc<AtomicU64>,
    accumulated_output_tokens: Arc<AtomicU64>,
    accumulated_cached_input_tokens: Arc<AtomicU64>,
}

/// Trigger-scoped PM tool subset to eliminate sending all 30 tool schemas (~30 KB) on narrow
/// background invocations (`Cross-Node #8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmToolScope {
    /// Full 30-tool set (user directives, builder errors, mid-turn builder questions, internal signals).
    Full,
    /// Post-settlement / progress checkpoint (omits unrelated property/profile/edit CRUD tools).
    Checkpoint,
    /// Outside stack dispatch (`OutsideStackChanged`; omits todo CRUD, profile/schedule/question tools).
    StackDispatch,
}

impl PmToolScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Checkpoint => "checkpoint",
            Self::StackDispatch => "stack_dispatch",
        }
    }

    pub fn includes(self, tool: ProjectManagerTool) -> bool {
        match self {
            Self::Full => true,
            Self::Checkpoint => !matches!(
                tool,
                ProjectManagerTool::ReprioritizeTodo
                    | ProjectManagerTool::SteerWork
                    | ProjectManagerTool::CancelTodo
                    | ProjectManagerTool::UpdateProjectSummary
                    | ProjectManagerTool::DismissProperty
                    | ProjectManagerTool::ManageAgentProfile
                    | ProjectManagerTool::ResolveBuilderQuestion
                    | ProjectManagerTool::BindWorkspace
                    | ProjectManagerTool::InitGitWorkspace
                    | ProjectManagerTool::SetBuilderHarness
                    | ProjectManagerTool::SetBuilderPaused
                    | ProjectManagerTool::SetProjectMachineLock
                    | ProjectManagerTool::ConsultSideThread
            ),
            Self::StackDispatch => !matches!(
                tool,
                ProjectManagerTool::AddTodo
                    | ProjectManagerTool::ReprioritizeTodo
                    | ProjectManagerTool::SteerWork
                    | ProjectManagerTool::CancelTodo
                    | ProjectManagerTool::UpdateProjectSummary
                    | ProjectManagerTool::DismissProperty
                    | ProjectManagerTool::WriteKbDoc
                    | ProjectManagerTool::ReadThreadEntries
                    | ProjectManagerTool::ManageAgentProfile
                    | ProjectManagerTool::ScheduleTask
                    | ProjectManagerTool::ResolveBuilderQuestion
                    | ProjectManagerTool::RecordWorkEvidence
                    | ProjectManagerTool::SetBuilderHarness
                    | ProjectManagerTool::SetBuilderPaused
                    | ProjectManagerTool::SetProjectMachineLock
                    | ProjectManagerTool::AbortBuilder
                    | ProjectManagerTool::ConsultSideThread
                    | ProjectManagerTool::NegotiateWithBuilder
                    | ProjectManagerTool::ShareArtifact
            ),
        }
    }
}

#[async_trait]
impl Hook for ProjectAgentVizHook {
    fn name(&self) -> &str {
        "anvil-project-floor-viz-hook"
    }

    async fn after_model(
        &self,
        response: &mut ModelResponse,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        if let Some(u) = response.usage.as_ref() {
            self.accumulated_input_tokens
                .fetch_add(u.input_tokens, Ordering::Relaxed);
            self.accumulated_output_tokens
                .fetch_add(u.output_tokens, Ordering::Relaxed);
        }
        if let Some(cached) = response
            .message
            .metadata
            .get("cached_input_tokens")
            .and_then(|v| v.as_u64())
        {
            self.accumulated_cached_input_tokens
                .fetch_add(cached, Ordering::Relaxed);
        }
        Ok(HookAction::Continue)
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        let _ = self.events.send(CategorizerEvent::ProjectToolCallStarted {
            call_id: self.call_id.clone(),
            tool_call_id: call.id.clone(),
            burst_id: self.burst_id.clone(),
            project_id: self.project_id.clone(),
            tool_name: call.name.clone(),
            arguments_summary: summarize_tool_args(&call.arguments),
        });

        match ProjectManagerTool::from_name(&call.name) {
            Some(ProjectManagerTool::InspectWorkingThread) => {
                let prev_inspects = self.inspect_calls_in_run.fetch_add(1, Ordering::SeqCst);
                if self.dispatched_in_run.load(Ordering::SeqCst) {
                    return Ok(ToolHookAction::ShortCircuit(ToolOutput::text(
                        "STOP POLLING: You already dispatched work asynchronously to the builder during this run. The builder runs in the background and Anvil will automatically trigger a fresh `agent_settled` checkpoint run when it finishes. End your turn now with a concise 1-sentence confirmation of what you dispatched.",
                    )));
                }
                if prev_inspects >= MAX_INSPECT_CALLS_PER_RUN {
                    return Ok(ToolHookAction::ShortCircuit(ToolOutput::text(
                        "STOP POLLING: You already inspected the working thread twice during this run. Do not busy-poll a running builder—use Stage 2 (`read_thread_entries` / `inspect_workspace_diff`) if you need deeper evidence, or call `leave_undisturbed` and finish your turn now.",
                    )));
                }
            }
            Some(ProjectManagerTool::ReadThreadEntries) => {
                let from_seq = call.arguments["from_seq"].as_u64().unwrap_or(0);
                let limit = call.arguments["limit"].as_u64().unwrap_or(10).clamp(1, 25);
                let key = format!("read_thread_entries:from={from_seq}:limit={limit}");
                let is_dup = self
                    .seen_readonly_calls
                    .lock()
                    .map(|mut set| !set.insert(key))
                    .unwrap_or(false);
                if is_dup {
                    return Ok(ToolHookAction::ShortCircuit(ToolOutput::text(
                        "STOP LOOPING: You already called `read_thread_entries` with this exact `(from_seq, limit)` earlier in this run. Do NOT re-read identical entries—act on the evidence you already have (`sync_work_status`, `feed_builder`, `publish_update`, or `leave_undisturbed`) and finish your turn now.",
                    )));
                }
                let prev_reads = self.read_entries_calls_in_run.fetch_add(1, Ordering::SeqCst);
                if prev_reads >= MAX_READ_THREAD_ENTRIES_PER_RUN {
                    return Ok(ToolHookAction::ShortCircuit(ToolOutput::text(
                        "STOP LOOPING: You already called `read_thread_entries` 6 times in this run. Stop scanning history—reconcile the work item or finish your turn now with the evidence already gathered.",
                    )));
                }
            }
            Some(ProjectManagerTool::InspectWorkspaceDiff) => {
                let wt = call.arguments["worktree_path"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or("");
                let key = format!("inspect_workspace_diff:wt={wt}");
                let is_dup = self
                    .seen_readonly_calls
                    .lock()
                    .map(|mut set| !set.insert(key))
                    .unwrap_or(false);
                if is_dup {
                    return Ok(ToolHookAction::ShortCircuit(ToolOutput::text(
                        "STOP LOOPING: You already inspected this exact workspace diff earlier in this run. Act on what you observed and finish your turn now.",
                    )));
                }
            }
            _ => {}
        }

        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.tool_calls_executed.fetch_add(1, Ordering::SeqCst);
        if !output.is_error {
            match ProjectManagerTool::from_name(&call.name) {
                Some(ProjectManagerTool::PublishUpdate) => {
                    self.published_to_outbound.store(true, Ordering::SeqCst);
                }
                Some(ProjectManagerTool::ShareArtifact) => {
                    if call
                        .arguments
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("publish")
                        .eq_ignore_ascii_case("publish")
                    {
                        self.published_to_outbound.store(true, Ordering::SeqCst);
                    }
                }
                Some(
                    tool @ (ProjectManagerTool::FeedBuilder
                    | ProjectManagerTool::QueueFollowUp
                    | ProjectManagerTool::SteerBuilder
                    | ProjectManagerTool::NegotiateWithBuilder),
                ) => {
                    self.dispatched_in_run.store(true, Ordering::SeqCst);
                    if tool.mutates_stack() {
                        self.mutated_stack.store(true, Ordering::SeqCst);
                    }
                    if let Ok(mut guard) = self.last_action_summary.lock() {
                        *guard = Some(truncate_str(&output.content, 220));
                    }
                }
                Some(tool) if tool.mutates_stack() => {
                    self.mutated_stack.store(true, Ordering::SeqCst);
                    if let Ok(mut guard) = self.last_action_summary.lock() {
                        *guard = Some(truncate_str(&output.content, 220));
                    }
                }
                _ => {}
            }
        }
        let _ = self.events.send(CategorizerEvent::ProjectToolCallCompleted {
            call_id: self.call_id.clone(),
            tool_call_id: call.id.clone(),
            burst_id: self.burst_id.clone(),
            project_id: self.project_id.clone(),
            tool_name: call.name.clone(),
            success: !output.is_error,
            result_summary: truncate_str(&output.content, 160),
        });
        Ok(HookAction::Continue)
    }
}

#[derive(Default)]
struct PmInboxQueue {
    active: Option<PmInboxItemSummary>,
    queued: VecDeque<PmInboxItemSummary>,
}

/// Per-project serialized FIFO Inbox Queue preventing concurrent Project Manager LLM turns
/// (e.g. simultaneous Chat burst + impatient Scheduler interval + Agent Courier + Builder Checkpoint)
/// from racing on stale stack snapshots.
struct PmInboxState {
    turn_lock: Arc<tokio::sync::Mutex<()>>,
    queue: Mutex<PmInboxQueue>,
}

impl PmInboxState {
    fn new() -> Self {
        Self {
            turn_lock: Arc::new(tokio::sync::Mutex::new(())),
            queue: Mutex::new(PmInboxQueue::default()),
        }
    }
}

struct PmInboxWaitGuard {
    project_id: String,
    entry_id: String,
    inbox: Arc<PmInboxState>,
    events: broadcast::Sender<CategorizerEvent>,
    armed: bool,
}

impl Drop for PmInboxWaitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let snapshot = if let Ok(mut q) = self.inbox.queue.lock() {
            q.queued.retain(|item| item.id != self.entry_id);
            Some((q.active.clone(), q.queued.iter().cloned().collect()))
        } else {
            None
        };
        if let Some((active, queued)) = snapshot {
            let _ = self.events.send(CategorizerEvent::PmInboxUpdated {
                project_id: self.project_id.clone(),
                active,
                queued,
            });
        }
    }
}

struct PmInboxTurnGuard {
    project_id: String,
    entry_id: String,
    inbox: Arc<PmInboxState>,
    events: broadcast::Sender<CategorizerEvent>,
    // Declared LAST so `Drop::drop` clears `active` and emits `PmInboxUpdated` BEFORE releasing
    // the FIFO `OwnedMutexGuard` to the next queued waiter!
    _lock_guard: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for PmInboxTurnGuard {
    fn drop(&mut self) {
        let snapshot = if let Ok(mut q) = self.inbox.queue.lock() {
            if q.active.as_ref().is_some_and(|a| a.id == self.entry_id) {
                q.active = None;
            }
            q.queued.retain(|item| item.id != self.entry_id);
            Some((q.active.clone(), q.queued.iter().cloned().collect()))
        } else {
            None
        };
        if let Some((active, queued)) = snapshot {
            let _ = self.events.send(CategorizerEvent::PmInboxUpdated {
                project_id: self.project_id.clone(),
                active,
                queued,
            });
        }
    }
}

/// Unified Project Floor Agent built on bare [`harness::Harness`] + [`Hook`] + optional [`WorkerRegistry`].
pub struct HarnessProjectOrganizer<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    prompt_registry: Option<anvil_categorizer::LivePromptRegistry>,
    workers: Option<WorkerRegistry>,
    outbound: Option<Arc<dyn OutboundPublisher>>,
    system_ops: Option<Arc<dyn ProjectSystemOpsPort>>,
    human_trier: Option<Arc<dyn ProjectHumanTrierPort>>,
    builder_questions: Option<Arc<dyn ProjectBuilderQuestionPort>>,
    artifacts: Option<Arc<dyn ProjectArtifactPort>>,
    artifact_producer: Option<Arc<dyn ProjectArtifactProducerPort>>,
    attached_tools: Option<Arc<dyn ProjectAttachedToolsPort>>,
    browser_mcp: Option<Arc<dyn SpecialistBrowserMcpPort>>,
    history: Option<Arc<dyn HistoryStore>>,
    last_chat_destination: Mutex<HashMap<ProjectId, String>>,
    pm_inboxes: Mutex<HashMap<ProjectId, Arc<PmInboxState>>>,
    /// Per-project hashes of previous invocation context blocks so AA-012 can identify repeated
    /// unchanged context and measure cacheable prefix reuse on every PM invocation.
    last_context_hashes: Mutex<HashMap<ProjectId, std::collections::BTreeMap<String, u64>>>,
}

impl<M: Model + Clone + 'static> HarnessProjectOrganizer<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            building_models: None,
            prompt_registry: None,
            workers: None,
            outbound: None,
            system_ops: None,
            human_trier: None,
            builder_questions: None,
            artifacts: None,
            artifact_producer: None,
            attached_tools: None,
            browser_mcp: None,
            history: None,
            last_chat_destination: Mutex::new(HashMap::new()),
            pm_inboxes: Mutex::new(HashMap::new()),
            last_context_hashes: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.building_models = Some(registry);
        self
    }

    pub fn with_prompt_registry(mut self, registry: anvil_categorizer::LivePromptRegistry) -> Self {
        self.prompt_registry = Some(registry);
        self
    }

    fn active_pm_model(&self, project_id: &ProjectId) -> DynamicModel {
        match &self.building_models {
            Some(reg) => DynamicModel::from_model(
                reg.resolve_model_for_slot(&project_manager_slot(project_id.as_str())),
            ),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    fn active_specialist_model(
        &self,
        project_id: &ProjectId,
        explicit_profile_model: Option<&str>,
    ) -> DynamicModel {
        match &self.building_models {
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_override(
                explicit_profile_model,
                &project_manager_slot(project_id.as_str()),
            )),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    fn active_destination_for(&self, project_id: &ProjectId) -> String {
        self.last_chat_destination
            .lock()
            .ok()
            .and_then(|m| m.get(project_id).cloned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CHAT_DESTINATION.to_string())
    }

    fn set_active_destination_for(&self, project_id: &ProjectId, destination: &str) {
        let clean = destination.trim();
        if clean.is_empty() {
            return;
        }
        if let Ok(mut map) = self.last_chat_destination.lock() {
            map.insert(project_id.clone(), clean.to_string());
        }
    }

    fn inbox_for(&self, project_id: &ProjectId) -> Arc<PmInboxState> {
        let mut map = self
            .pm_inboxes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(project_id.clone())
                .or_insert_with(|| Arc::new(PmInboxState::new())),
        )
    }

    async fn acquire_pm_inbox_turn(
        &self,
        project_id: &ProjectId,
        source_kind: &str,
        label: String,
        delivery_id: Option<&str>,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> PmInboxTurnGuard {
        let inbox = self.inbox_for(project_id);
        let entry_id = delivery_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("pmq-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
        let waiting_entry = PmInboxItemSummary {
            id: entry_id.clone(),
            source_kind: source_kind.to_string(),
            label: truncate_str(label.trim(), 56),
            active: false,
        };

        let queued_snapshot = if let Ok(mut q) = inbox.queue.lock() {
            q.queued.push_back(waiting_entry.clone());
            Some((q.active.clone(), q.queued.iter().cloned().collect()))
        } else {
            None
        };
        if let Some((active, queued)) = queued_snapshot {
            let _ = events.send(CategorizerEvent::PmInboxUpdated {
                project_id: project_id.to_string(),
                active,
                queued,
            });
        }

        let mut wait_guard = PmInboxWaitGuard {
            project_id: project_id.to_string(),
            entry_id: entry_id.clone(),
            inbox: Arc::clone(&inbox),
            events: events.clone(),
            armed: true,
        };

        let lock_guard = inbox.turn_lock.clone().lock_owned().await;
        wait_guard.armed = false;

        let active_snapshot = if let Ok(mut q) = inbox.queue.lock() {
            q.queued.retain(|item| item.id != entry_id);
            let active_entry = PmInboxItemSummary {
                active: true,
                ..waiting_entry
            };
            q.active = Some(active_entry);
            Some((q.active.clone(), q.queued.iter().cloned().collect()))
        } else {
            None
        };
        if let Some((active, queued)) = active_snapshot {
            let _ = events.send(CategorizerEvent::PmInboxUpdated {
                project_id: project_id.to_string(),
                active,
                queued,
            });
        }

        PmInboxTurnGuard {
            project_id: project_id.to_string(),
            entry_id,
            inbox,
            events: events.clone(),
            _lock_guard: lock_guard,
        }
    }

    pub fn with_workers(mut self, workers: WorkerRegistry) -> Self {
        self.workers = Some(workers);
        self
    }

    pub fn with_outbound(mut self, outbound: Arc<dyn OutboundPublisher>) -> Self {
        self.outbound = Some(outbound);
        self
    }

    pub fn with_system_ops(mut self, system_ops: Arc<dyn ProjectSystemOpsPort>) -> Self {
        self.system_ops = Some(system_ops);
        self
    }

    pub fn with_human_trier(mut self, human_trier: Arc<dyn ProjectHumanTrierPort>) -> Self {
        self.human_trier = Some(human_trier);
        self
    }

    pub fn with_browser_mcp(mut self, browser_mcp: Arc<dyn SpecialistBrowserMcpPort>) -> Self {
        self.browser_mcp = Some(browser_mcp);
        self
    }

    pub fn with_builder_questions(
        mut self,
        builder_questions: Arc<dyn ProjectBuilderQuestionPort>,
    ) -> Self {
        self.builder_questions = Some(builder_questions);
        self
    }

    pub fn with_artifacts(mut self, artifacts: Arc<dyn ProjectArtifactPort>) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    pub fn with_artifact_producer(
        mut self,
        artifact_producer: Arc<dyn ProjectArtifactProducerPort>,
    ) -> Self {
        self.artifact_producer = Some(artifact_producer);
        self
    }

    /// Attach the generic operator-governed Entity Attached Tool registry so individual Project
    /// Manager entities can receive project-specific tools + custom usage context dynamically.
    pub fn with_attached_tools(mut self, attached_tools: Arc<dyn ProjectAttachedToolsPort>) -> Self {
        self.attached_tools = Some(attached_tools);
        self
    }

    /// Attach the durable [`HistoryStore`] so Specialist Agents with the `"chat-archive"` Process
    /// Context can search archived past chat stacks on demand via `search_past_chats`.
    pub fn with_history(mut self, history: Arc<dyn HistoryStore>) -> Self {
        self.history = Some(history);
        self
    }

    /// Render scoped cluster context with incremental delta omission on consecutive background
    /// turns when cluster topology and sibling projects have not changed (`Cross-Node #8`).
    fn render_incremental_cluster_context(
        &self,
        project_id: &ProjectId,
        global_context: &anvil_projects::GlobalProjectContext,
    ) -> String {
        let full = render_scoped_cluster_context(global_context, project_id);
        let h = fnv1a_64(full.as_bytes());
        if let Ok(mut map) = self.last_context_hashes.lock() {
            let entry = map.entry(project_id.clone()).or_default();
            if entry.get("cluster_ctx_section") == Some(&h) {
                return "(cluster topology & sibling projects unchanged since prior turn)\n"
                    .to_string();
            }
            entry.insert("cluster_ctx_section".to_string(), h);
        }
        full
    }

    /// Execute one unified Project Floor Agent run (stack tools + property steward + builder feeder).
    #[allow(clippy::too_many_arguments)]
    async fn execute_floor_run(
        &self,
        call_id: String,
        burst_id: BurstId,
        project_id: ProjectId,
        source_message_ids: Vec<String>,
        user_prompt: String,
        is_user_directive: bool,
        tool_scope: PmToolScope,
        default_target_worker: Option<AdvisedWorker>,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<ProjectOrganizerOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let mutated_stack = Arc::new(AtomicBool::new(false));
        let published_to_outbound = Arc::new(AtomicBool::new(false));
        let completed_work_in_run = Arc::new(AtomicBool::new(false));
        let dispatched_in_run = Arc::new(AtomicBool::new(false));
        let inspect_calls_in_run = Arc::new(AtomicUsize::new(0));
        let read_entries_calls_in_run = Arc::new(AtomicUsize::new(0));
        let seen_readonly_calls = Arc::new(Mutex::new(std::collections::HashSet::new()));
        let ops_consults_in_run = Arc::new(AtomicUsize::new(0));
        let trier_dispatches_in_run = Arc::new(AtomicUsize::new(0));
        let last_action_summary = Arc::new(Mutex::new(None));
        let accumulated_input_tokens = Arc::new(AtomicU64::new(0));
        let accumulated_output_tokens = Arc::new(AtomicU64::new(0));
        let accumulated_cached_input_tokens = Arc::new(AtomicU64::new(0));
        let accepted_mutations: Arc<Mutex<Vec<(String, ReceiptActionKind)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let completed_work_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let active_chat_dest = self.active_destination_for(&project_id);

        let hook = ProjectAgentVizHook {
            call_id,
            burst_id: burst_id.clone(),
            project_id: project_id.to_string(),
            events: events.clone(),
            tool_calls_executed: Arc::clone(&tool_calls_executed),
            mutated_stack: Arc::clone(&mutated_stack),
            published_to_outbound: Arc::clone(&published_to_outbound),
            dispatched_in_run: Arc::clone(&dispatched_in_run),
            inspect_calls_in_run: Arc::clone(&inspect_calls_in_run),
            read_entries_calls_in_run: Arc::clone(&read_entries_calls_in_run),
            seen_readonly_calls: Arc::clone(&seen_readonly_calls),
            last_action_summary: Arc::clone(&last_action_summary),
            accumulated_input_tokens: Arc::clone(&accumulated_input_tokens),
            accumulated_output_tokens: Arc::clone(&accumulated_output_tokens),
            accumulated_cached_input_tokens: Arc::clone(&accumulated_cached_input_tokens),
        };

        let pm_composed = compose_project_contexts(
            registry,
            Some(&project_id),
            &[],
            &[],
            CompositionRole::ProjectManager,
            None,
        )
        .await;
        let base_pm_prompt = match &self.prompt_registry {
            Some(reg) => reg.resolve("project_manager", PROJECT_FLOOR_SYSTEM_PROMPT),
            None => PROJECT_FLOOR_SYSTEM_PROMPT.to_string(),
        };
        let pm_entity_id = format!("project_manager:{project_id}");
        let builtin_pm_tool_names: std::collections::HashSet<&'static str> =
            ProjectManagerTool::ALL.iter().map(|t| t.name()).collect();
        let active_attached_tools: Vec<ResolvedAttachedTool> = match &self.attached_tools {
            Some(port) => {
                let mut seen_attached = std::collections::HashSet::<String>::new();
                port.list_attached_tools(&pm_entity_id, &project_id)
                    .await
                    .into_iter()
                    .filter(|t| {
                        let name = t.tool_name.trim();
                        !name.is_empty()
                            && !builtin_pm_tool_names.contains(name)
                            && t.matches_scope(tool_scope.as_str())
                            && seen_attached.insert(name.to_string())
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let attached_tools_prompt_markdown = if active_attached_tools.is_empty() {
            String::new()
        } else {
            let mut md = String::from(
                "## Attached Entity Tools (Scoped Exclusively to This Project Manager)\n\
                 The human operator attached the following specialized tool(s) specifically to this Project Manager entity. Follow each tool's usage guidance closely:\n",
            );
            for tool in &active_attached_tools {
                md.push_str(&format!(
                    "\n### `{}` — {}\n",
                    tool.tool_name, tool.display_name
                ));
                if !tool.description.trim().is_empty() {
                    md.push_str(&format!("**Summary:** {}\n", tool.description.trim()));
                }
                if !tool.usage_context.trim().is_empty() {
                    md.push_str(&format!("{}\n", tool.usage_context.trim()));
                }
            }
            md
        };
        let mut pm_system_prompt = if pm_composed.prompt_markdown.is_empty() {
            base_pm_prompt
        } else {
            format!("{base_pm_prompt}\n\n{}", pm_composed.prompt_markdown)
        };
        if !attached_tools_prompt_markdown.is_empty() {
            pm_system_prompt.push_str("\n\n");
            pm_system_prompt.push_str(&attached_tools_prompt_markdown);
        }

        let active_pm_model = self.active_pm_model(&project_id);
        let active_pm_model_name = active_pm_model.name().trim().to_string();
        let pm_system_prompt_chars = pm_system_prompt.chars().count();
        let pm_system_prompt_hash = fnv1a_64(pm_system_prompt.as_bytes());
        let builder = Harness::builder(active_pm_model)
            .system_prompt(pm_system_prompt)
            .max_turns(PROJECT_FLOOR_MAX_TURNS)
            .tool_timeout(None)
            .tool_error_as_result(true)
            .hook(hook);
        let mut builder = PmToolBuilder(builder);

        let mut registered_tools: Vec<ProjectManagerTool> = Vec::with_capacity(ProjectManagerTool::ALL.len());
        let mut tool_schema_chars = 0usize;
        let mut tool_schema_hasher_buf = String::new();
        let mut spec_for = |tool: ProjectManagerTool, params: Value| -> ToolSpec {
            registered_tools.push(tool);
            let serialized = serde_json::to_string(&params).unwrap_or_default();
            tool_schema_chars += tool.name().len() + tool.description().len() + serialized.len();
            tool_schema_hasher_buf.push_str(tool.name());
            tool_schema_hasher_buf.push(':');
            tool_schema_hasher_buf.push_str(&serialized);
            ToolSpec::new(tool.name(), tool.description(), params)
        };

        // --- 1. Outside Stack Tools ---
        if tool_scope.includes(ProjectManagerTool::AddTodo) {
            let reg = registry.clone();
            let pid = project_id.clone();
            let src_msgs = source_message_ids.clone();
            let accepted = Arc::clone(&accepted_mutations);
            let default_original_req = if is_user_directive {
                Some(truncate_str(user_prompt.trim(), 1200))
            } else {
                None
            };
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::AddTodo,
                    json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Concise task title" },
                            "prompt": { "type": "string", "description": "Clear actionable directive for the coding builder" },
                            "priority": { "type": "integer", "description": "Priority integer (0=normal, 5=high, 10=urgent)" },
                            "agent_name": { "type": ["string", "null"], "description": "Optional target harness/role: a coding builder ('codex', 'claude', 'agy', 'pi') OR 'human_trier' for QA review." },
                            "delivery_kind": { "type": ["string", "null"], "enum": ["implementation", "qa_only", null], "description": "Optional delivery requirement ('implementation' requires delivered code/test changes; 'qa_only' allows completion from QA observation alone)." },
                            "origin": { "type": ["string", "null"], "description": "Optional origin tag ('user', 'internal:pm_qa_review', or 'internal:<source_id>')" },
                            "creation_reason": { "type": ["string", "null"], "description": "Concise explanation of why this work item was created (e.g. user request, QA regression follow-up, dependency split)." },
                            "depends_on": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Optional list of upstream work item IDs (e.g. ['wi-1']) that must complete before this item runs." },
                            "required_harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "ONLY set when explicitly demanded; otherwise null." },
                            "required_model": { "type": ["string", "null"], "description": "ONLY set when explicitly demanded; otherwise null." }
                        },
                        "required": ["title", "prompt", "priority"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let src_msgs = src_msgs.clone();
                    let accepted = Arc::clone(&accepted);
                    let default_original_req = default_original_req.clone();
                    async move {
                        let title = args["title"].as_str().unwrap_or("").trim().to_string();
                        let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                        let priority = args["priority"].as_i64().unwrap_or(0) as i32;
                        let mut new_item = NewWorkItem::new(title, prompt)
                            .with_priority(priority)
                            .with_source_messages(src_msgs);
                        if let Some(ref orig) = default_original_req
                            && !orig.is_empty()
                        {
                            new_item = new_item.with_original_request(orig.clone());
                        }
                        if let Some(reason) = args["creation_reason"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            new_item = new_item.with_creation_reason(reason);
                        } else if is_user_directive {
                            new_item = new_item.with_creation_reason(
                                "Created by Project Manager from user directive",
                            );
                        } else {
                            new_item = new_item.with_creation_reason(
                                "Created by Project Manager during background follow-up",
                            );
                        }
                        if let Some(deps) = args["depends_on"].as_array() {
                            let dep_ids: Vec<WorkItemId> = deps
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(WorkItemId::new)
                                .collect();
                            if !dep_ids.is_empty() {
                                new_item = new_item.with_depends_on(dep_ids);
                            }
                        }
                        if let Some(dk) = args["delivery_kind"]
                            .as_str()
                            .and_then(anvil_projects::WorkDeliveryKind::parse_loose)
                        {
                            new_item = new_item.with_delivery_kind(dk);
                        }
                        if let Some(req_h) = args["required_harness"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if is_human_trier_agent(req_h) {
                                new_item = new_item.with_agent(HUMAN_TRIER_AGENT_NAME);
                            } else {
                                new_item = new_item.with_required_harness(req_h).with_agent(req_h);
                            }
                        } else if let Some(agent) = args["agent_name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if is_human_trier_agent(agent) {
                                new_item = new_item.with_agent(HUMAN_TRIER_AGENT_NAME);
                            } else {
                                new_item = new_item.with_agent(agent);
                            }
                        }
                        if let Some(req_m) = args["required_model"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            new_item = new_item.with_required_model(req_m);
                        }
                        if let Some(origin) = args["origin"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            new_item = new_item.with_origin(origin);
                        }
                        // Background tools may omit origin or supply "user". Neither is
                        // evidence of a per-run operator exception.
                        if !is_user_directive && reg.model_routing().active()
                            && (new_item.required_harness.as_deref().is_some_and(anvil_projects::model_routing::is_claude)
                                || new_item.required_model.as_deref().is_some_and(anvil_projects::model_routing::is_claude))
                            && new_item.origin.as_deref().is_none_or(|o| o == "user") {
                            new_item = new_item.with_origin("internal:project_manager");
                        }
                        match reg.enqueue(&pid, new_item).await {
                            Ok(item) => {
                                if is_user_directive
                                    && let Ok(mut guard) = accepted.lock()
                                {
                                    guard.push((item.id.to_string(), ReceiptActionKind::Enqueued));
                                }
                                Ok(ToolOutput::text(format!(
                                    "Queued {} (p={}, agent={}) on {}: \"{}\"",
                                    item.id, item.priority, item.agent_name, pid, item.title
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("add_todo failed: {e}"))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::ReprioritizeTodo) {
            let reg = registry.clone();
            let pid = project_id.clone();
            let accepted = Arc::clone(&accepted_mutations);
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ReprioritizeTodo,
                    json!({
                        "type": "object",
                        "properties": {
                            "work_id": { "type": "string", "description": "Existing queued work item ID (e.g. wi-1)" },
                            "priority": { "type": "integer", "description": "New integer priority (higher runs first)" },
                            "new_title": { "type": ["string", "null"], "description": "Optional updated title" },
                            "new_prompt": { "type": ["string", "null"], "description": "Optional updated directive" }
                        },
                        "required": ["work_id", "priority"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let accepted = Arc::clone(&accepted);
                    async move {
                        let wid = args["work_id"].as_str().unwrap_or("").trim().to_string();
                        let priority = args["priority"].as_i64().unwrap_or(0) as i32;
                        let new_title = args["new_title"].as_str().map(str::to_string);
                        let new_prompt = args["new_prompt"].as_str().map(str::to_string);
                        match reg
                            .reprioritize_queued(
                                &pid,
                                &WorkItemId::new(wid),
                                priority,
                                new_title,
                                new_prompt,
                            )
                            .await
                        {
                            Ok(item) => {
                                if is_user_directive
                                    && let Ok(mut guard) = accepted.lock()
                                {
                                    guard.push((item.id.to_string(), ReceiptActionKind::Updated));
                                }
                                Ok(ToolOutput::text(format!(
                                    "Reorganized {} on {} to p={}: \"{}\"",
                                    item.id, pid, item.priority, item.title
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("reprioritize_todo failed: {e}"))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::SteerWork) {
            let reg = registry.clone();
            let pid = project_id.clone();
            let src_msgs = source_message_ids.clone();
            let accepted = Arc::clone(&accepted_mutations);
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::SteerWork,
                    json!({
                        "type": "object",
                        "properties": {
                            "work_id": { "type": ["string", "null"], "description": "Optional target work_id (defaults to top open item)" },
                            "directive": { "type": "string", "description": "Steering instruction to attach" }
                        },
                        "required": ["directive"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let src_msgs = src_msgs.clone();
                    let accepted = Arc::clone(&accepted);
                    async move {
                        let wid = args["work_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(WorkItemId::new);
                        let directive = args["directive"].as_str().unwrap_or("").trim().to_string();
                        match reg.steer(&pid, wid.as_ref(), directive, src_msgs).await {
                            Ok(item) => {
                                if is_user_directive
                                    && let Ok(mut guard) = accepted.lock()
                                {
                                    guard.push((item.id.to_string(), ReceiptActionKind::Updated));
                                }
                                Ok(ToolOutput::text(format!(
                                    "Steered {} on {} ({})",
                                    item.id, pid, item.title
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("steer_work failed: {e}"))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::CancelTodo) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::CancelTodo,
                    json!({
                        "type": "object",
                        "properties": {
                            "superseded_by": { "type": ["string", "null"], "description": "Optional open replacement for dependent work" },
                            "work_id": { "type": ["string", "null"], "description": "Optional work_id to cancel (defaults to top open item)" },
                            "reason": { "type": "string", "description": "Reason for cancellation" }
                        },
                        "required": ["reason"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let wid = args["work_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(WorkItemId::new);
                        let reason = args["reason"].as_str().unwrap_or("Cancelled").trim().to_string();
                        let replacement = args["superseded_by"].as_str().map(WorkItemId::new);
                        match reg.cancel_with_superseder(&pid, wid.as_ref(), reason.clone(), replacement.as_ref()).await {
                            Ok(item) => Ok(ToolOutput::text(format!(
                                "Cancelled {} on {} ({reason})",
                                item.id, pid
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!("cancel_todo failed: {e}"))),
                        }
                    }
                },
            );
        }

        {
            let reg = registry.clone();
            let pid = project_id.clone();
            let workers = self.workers.clone();
            let completed_flag = Arc::clone(&completed_work_in_run);
            let completed_ids = Arc::clone(&completed_work_ids);
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::SyncWorkStatus,
                    json!({
                        "type": "object",
                        "properties": {
                            "work_id": { "type": "string", "description": "Target work item ID (e.g. wi-1)" },
                            "status": { "type": "string", "enum": ["active", "completed", "failed", "queued"] },
                            "note": { "type": ["string", "null"], "description": "Progress, summary or blocker. To reopen completed/failed work, set status=queued and supply a nonempty reason." }
                        },
                        "required": ["work_id", "status"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let workers = workers.clone();
                    let completed_flag = Arc::clone(&completed_flag);
                    let completed_ids = Arc::clone(&completed_ids);
                    async move {
                        let wid = args["work_id"].as_str().unwrap_or("").trim().to_string();
                        let status = match args["status"].as_str().unwrap_or("") {
                            "active" => WorkItemStatus::Active,
                            "completed" => WorkItemStatus::Completed,
                            "failed" => WorkItemStatus::Failed,
                            "queued" => WorkItemStatus::Queued,
                            other => {
                                return Ok(ToolOutput::error(format!(
                                    "unsupported status '{other}'"
                                )));
                            }
                        };
                        let note = args["note"].as_str().map(str::to_string);
                        let work_id = WorkItemId::new(wid);
                        let was_open_before = status == WorkItemStatus::Completed
                            && reg.project_stack(&pid).await.ok().is_some_and(|st| {
                                st.all_active().into_iter().any(|w| w.id == work_id)
                                    || st.queued.iter().any(|w| w.id == work_id)
                            });
                        // Cross-Node #7: If completing an item whose files_modified is still empty,
                        // capture baseline-aware modified files on the executing node before completion!
                        if status == WorkItemStatus::Completed
                            && let Some(ref workers) = workers
                            && let Ok(Some(existing_wi)) = reg.get_work_item(&pid, &work_id).await
                            && existing_wi.files_modified.is_empty()
                            && !existing_wi.is_human_trier_review()
                            && let Ok(Some(proj)) = reg.get_project(&pid).await
                            && let Some(binding) = proj.properties.git_repo.as_acquired()
                        {
                            let leases = reg.list_leases(&pid, 12).await.unwrap_or_default();
                            let matched_lease = leases
                                .iter()
                                .find(|l| l.state.is_open() && l.claimed_work_ids.contains(&work_id))
                                .or_else(|| {
                                    leases
                                        .iter()
                                        .find(|l| l.claimed_work_ids.contains(&work_id))
                                })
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
                            let baseline = matched_lease
                                .and_then(|l| l.baseline_git_head.as_deref());
                            let thread_id = matched_lease
                                .map(|l| l.thread_id.as_str())
                                .filter(|s| !s.is_empty());
                            let _ = capture_settlement_workspace_evidence_with_baseline(
                                &reg,
                                &workers,
                                &pid,
                                &exec_worker,
                                exec_harness,
                                exec_path,
                                &[work_id.clone()],
                                thread_id,
                                baseline,
                            )
                            .await;
                        }
                        // ANV-31: Refuse closing an `implementation` coding item from QA observation
                        // alone when no code/test changes have been delivered yet!
                        if status == WorkItemStatus::Completed
                            && let Ok(Some(cur_item)) = reg.store().get_work_item(&pid, &work_id).await
                            && !cur_item.is_qa_only()
                            && !cur_item.has_delivered_code_changes()
                        {
                            let has_qa_only_ev = cur_item
                                .verification_evidence
                                .iter()
                                .any(|e| e.is_qa_observation_only())
                                && !cur_item
                                    .verification_evidence
                                    .iter()
                                    .any(|e| !e.is_qa_observation_only() && e.is_passed());
                            if has_qa_only_ev
                                || (cur_item.requires_test_delivery()
                                    && cur_item.assigned_thread_id.is_none())
                            {
                                return Ok(ToolOutput::error(format!(
                                    "IMPLEMENTATION EVIDENCE REQUIRED (ANV-31): Cannot mark coding item '{}' (`{}`) completed from QA observation alone with 0 delivered file changes. Dispatch a coding builder to implement/verify the required code or test changes first.",
                                    cur_item.id, cur_item.title
                                )));
                            }
                        }
                        // Only the PM tool may reopen. Automated requeue callers must
                        // still be fenced against late updates to terminal work.
                        let owner = if matches!(status, WorkItemStatus::Completed | WorkItemStatus::Failed) {
                            match reg.list_active_leases(&pid).await {
                                Ok(leases) => leases.into_iter().find(|l|
                                    !l.access.is_read_only() && l.claimed_work_ids.contains(&work_id)),
                                Err(e) => return Ok(ToolOutput::error(e.to_string())),
                            }
                        } else { None };
                        let result = if let Some(lease) = owner {
                            if lease.state.is_fenced() {
                                return Ok(ToolOutput::error("cannot settle a fenced builder"));
                            }
                            if let Some(w) = &workers {
                                match w.thread_snapshot(&pid, &lease.worker_id, lease.harness_kind).await {
                                    Ok(Some(t)) if t.is_busy => return Ok(ToolOutput::error("builder is still busy")),
                                    Err(e) => return Ok(ToolOutput::error(e.to_string())),
                                    _ => {}
                                }
                            }
                            let release = (lease.claimed_work_ids.len() == 1).then_some(LeaseState::Released);
                            reg.settle_work_for_lease(&pid, &lease.lease_id, Some(&lease.thread_id),
                                std::slice::from_ref(&work_id), status, note.as_deref(), release)
                                .await.map(|(mut items, _)| items.remove(0))
                        } else if status == WorkItemStatus::Queued
                            && let Some(reason) = note.as_deref().map(str::trim).filter(|s| !s.is_empty())
                            && let Ok(Some(item)) = reg.get_work_item(&pid, &work_id).await
                            && item.status.is_terminal()
                        {
                            reg.reopen(&pid, &work_id, reason, "project_manager").await
                        } else {
                            reg.sync_work_status(&pid, &work_id, status, note).await
                        };
                        match result {
                            Ok(item) => {
                                if was_open_before && item.status == WorkItemStatus::Completed {
                                    completed_flag.store(true, Ordering::SeqCst);
                                    if let Ok(mut guard) = completed_ids.lock() {
                                        let id_str = item.id.to_string();
                                        if !guard.contains(&id_str) {
                                            guard.push(id_str);
                                        }
                                    }
                                }
                                Ok(ToolOutput::text(format!(
                                    "Synced {} on {} -> {}",
                                    item.id,
                                    pid,
                                    item.status.as_str()
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("sync_work_status failed: {e}"))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::RecordWorkEvidence) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::RecordWorkEvidence,
                    json!({
                        "type": "object",
                        "properties": {
                            "work_id": { "type": "string", "description": "Target work item ID (e.g. wi-1)" },
                            "kind": { "type": "string", "enum": ["test_output", "command_check", "screenshot_pair", "deployment_check", "git_diff"], "description": "Type of supporting verification evidence" },
                            "title": { "type": "string", "description": "Short evidence title (e.g. 'Unit test suite' or 'Live deployment check')" },
                            "summary": { "type": "string", "description": "Concrete summary of what was verified" },
                            "status": { "type": ["string", "null"], "enum": ["passed", "failed", "info", null], "description": "Outcome status (defaults to 'passed')" },
                            "command": { "type": ["string", "null"], "description": "Command run to verify (e.g. 'cargo test')" },
                            "exit_code": { "type": ["integer", "null"], "description": "Exit code of verification command" },
                            "running_version": { "type": ["string", "null"], "description": "Observed running version / commit SHA / image tag" },
                            "observed_behavior": { "type": ["string", "null"], "description": "Observed runtime behavior or output snippet" },
                            "before_artifact": { "type": ["string", "null"], "description": "Path to before screenshot or artifact" },
                            "after_artifact": { "type": ["string", "null"], "description": "Path to after screenshot or artifact" }
                        },
                        "required": ["work_id", "kind", "title", "summary"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let wid = args["work_id"].as_str().unwrap_or("").trim().to_string();
                        let kind = args["kind"].as_str().unwrap_or("command_check").trim().to_string();
                        let title = args["title"].as_str().unwrap_or("").trim().to_string();
                        let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                        let status = args["status"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("passed")
                            .to_string();
                        if wid.is_empty() || title.is_empty() || summary.is_empty() {
                            return Ok(ToolOutput::error(
                                "record_work_evidence requires non-empty work_id, title, and summary",
                            ));
                        }
                        let evidence = anvil_projects::WorkVerificationEvidence {
                            id: format!("ev-pm-{}", uuid::Uuid::new_v4().simple()),
                            kind,
                            title: title.clone(),
                            summary,
                            status: status.clone(),
                            before_artifact: args["before_artifact"].as_str().map(str::to_string),
                            after_artifact: args["after_artifact"].as_str().map(str::to_string),
                            running_version: args["running_version"].as_str().map(str::to_string),
                            observed_behavior: args["observed_behavior"].as_str().map(str::to_string),
                            command: args["command"].as_str().map(str::to_string),
                            exit_code: args["exit_code"].as_i64().map(|n| n as i32),
                            recorded_by: Some("project_manager".to_string()),
                            recorded_at: chrono::Utc::now(),
                        };
                        match reg
                            .record_verification_evidence(&pid, &WorkItemId::new(&wid), evidence)
                            .await
                        {
                            Ok(updated) => Ok(ToolOutput::text(format!(
                                "Recorded '{}' evidence ('{}', status={}) on {} ({} total evidence records).",
                                title,
                                status,
                                updated.review_status.as_str(),
                                updated.id,
                                updated.verification_evidence.len()
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!(
                                "record_work_evidence failed: {e}"
                            ))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::UpdateProjectSummary) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::UpdateProjectSummary,
                    json!({
                        "type": "object",
                        "properties": {
                            "summary": { "type": "string", "description": "Concise 1-sentence rolling project summary" }
                        },
                        "required": ["summary"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                        match reg.update_summary(&pid, summary.clone()).await {
                            Ok(()) => Ok(ToolOutput::text(format!(
                                "Updated summary on {pid}: {summary}"
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!(
                                "update_project_summary failed: {e}"
                            ))),
                        }
                    }
                },
            );
        }

        builder = builder.tool_fn(
            spec_for(
                ProjectManagerTool::KeepStackUnchanged,
                json!({
                    "type": "object",
                    "properties": {
                        "reason": { "type": "string", "description": "Why the current stack needs no changes" }
                    },
                    "required": ["reason"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| async move {
                let reason = args["reason"]
                    .as_str()
                    .unwrap_or("Stack already aligned")
                    .trim()
                    .to_string();
                Ok(ToolOutput::text(format!("Stack kept unchanged: {reason}")))
            },
        );

        // --- 2. Property Steward Tools ---
        if tool_scope.includes(ProjectManagerTool::DismissProperty) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::DismissProperty,
                    json!({
                        "type": "object",
                        "properties": {
                            "property": { "type": "string", "enum": ["git_repo"] },
                            "reason": { "type": "string", "description": "Why the property was dismissed" }
                        },
                        "required": ["property", "reason"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let reason = args["reason"].as_str().unwrap_or("user dismissed").trim();
                        match reg.dismiss_git_repo_property(&pid).await {
                            Ok(_) => Ok(ToolOutput::text(format!(
                                "Permanently dismissed git_repo check on {pid} ({reason})."
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!("dismiss_property failed: {e}"))),
                        }
                    }
                },
            );
        }

        // --- 2b. Stage 1 & Stage 2 Verbatim Thread Inspection + StackLease Brokering ---
        {
            let reg = registry.clone();
            let pid = project_id.clone();
            let w_opt = self.workers.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::InspectWorkingThread,
                    json!({
                        "type": "object",
                        "properties": {
                            "tail_count": { "type": ["integer", "null"], "description": "How many recent stored harness events to show (default 20, max 50)" },
                            "harness": { "type": ["string", "null"], "description": "Optional harness filter ('codex', 'claude', 'agy', 'pi'); null inspects ALL active builders & leases" }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let w_opt = w_opt.clone();
                    async move {
                        let tail = args["tail_count"]
                            .as_u64()
                            .unwrap_or(20)
                            .clamp(1, 50) as usize;
                        let filter_harness = args["harness"]
                            .as_str()
                            .and_then(HarnessKind::parse_loose);
                        let proj = reg.get_project(&pid).await.ok().flatten();
                        let active_leases = reg.list_active_leases(&pid).await.unwrap_or_default();
                        let (recent_events, stored_total) = reg
                            .list_recent_harness_events(&pid, 200)
                            .await
                            .unwrap_or_default();
                        let filtered_events: Vec<_> = recent_events
                            .iter()
                            .filter(|ev| filter_harness.is_none_or(|h| ev.harness_kind == h))
                            .collect();
                        let total = filtered_events.len();
                        let start = total.saturating_sub(tail);
                        let mut out = String::new();
                        if let Some(p) = &proj {
                            out.push_str(&format!(
                                "project={} stack_rev=r{} paused={} default_harness={}\n",
                                p.id, p.stack_revision, p.properties.builder_paused, p.properties.preferred_harness
                            ));
                        }
                        let shown_leases: Vec<_> = active_leases
                            .iter()
                            .filter(|l| filter_harness.is_none_or(|h| l.harness_kind == h))
                            .collect();
                        if shown_leases.is_empty() {
                            out.push_str("active_leases: NONE\n");
                        } else {
                            out.push_str(&format!("active_leases ({}):\n", shown_leases.len()));
                            for l in shown_leases {
                                let role_tag = l
                                    .role
                                    .as_deref()
                                    .map(|r| format!(" role={r}"))
                                    .unwrap_or_default();
                                let paths_tag = if l.owned_paths.is_empty() {
                                    "scope=WHOLE_WORKSPACE".to_string()
                                } else {
                                    format!("owned_paths=[{}]", l.owned_paths.join(", "))
                                };
                                let wt_tag = l
                                    .worktree_path
                                    .as_deref()
                                    .map(|p| format!(" worktree={p}"))
                                    .unwrap_or_default();
                                let skills_tag = if l.skills.is_empty() {
                                    String::new()
                                } else {
                                    format!(" skills=[{}]", l.skills.join(", "))
                                };
                                out.push_str(&format!(
                                    "  * {} [{}]{role_tag} access={} context={} state={} rev=r{} round={} claimed=[{}] {paths_tag}{wt_tag}{skills_tag} head={} note={}\n",
                                    l.lease_id,
                                    l.harness_kind,
                                    l.access.as_str(),
                                    l.context_policy.as_str(),
                                    l.state.as_str(),
                                    l.stack_revision,
                                    l.negotiation_round,
                                    l.claimed_work_ids
                                        .iter()
                                        .map(|w| w.as_str())
                                        .collect::<Vec<_>>()
                                        .join(","),
                                    l.baseline_git_head.as_deref().unwrap_or("none"),
                                    l.note.as_deref().unwrap_or("")
                                ));
                            }
                        }
                        if let (Some(w), Some(p)) = (w_opt, proj.as_ref())
                            && let Some(binding) = p.properties.git_repo.as_acquired()
                        {
                            let harnesses: Vec<HarnessKind> = match filter_harness {
                                Some(h) => vec![h],
                                None => ALL_LOCAL_HARNESSES.to_vec(),
                            };
                            for h in harnesses {
                                if let Ok(Some(snap)) =
                                    w.thread_snapshot(&pid, &binding.worker_id, h).await
                                {
                                    out.push_str(&format!(
                                        "live_thread[{}]: {} busy={} active_tool={} pending_steer={} pending_follow_up={} tool_calls={}\n",
                                        h,
                                        snap.thread_id,
                                        snap.is_busy,
                                        snap.active_tool.as_deref().unwrap_or("none"),
                                        snap.pending_steering,
                                        snap.pending_follow_up,
                                        snap.tool_calls_since_start
                                    ));
                                }
                            }
                        }
                        out.push_str(&format!(
                            "stored_harness_events (showing last {} of {} total):\n",
                            total - start,
                            if filter_harness.is_none() {
                                stored_total as usize
                            } else {
                                total
                            }
                        ));
                        if total == 0 {
                            out.push_str("  (no verbatim harness events recorded yet)\n");
                        } else {
                            for ev in &filtered_events[start..] {
                                out.push_str(&format!(
                                    "  #{} [{}|{}] lease={} r{}: {}\n",
                                    ev.seq,
                                    ev.harness_kind,
                                    ev.event_type,
                                    ev.lease_id.as_deref().unwrap_or("-"),
                                    ev.stack_revision,
                                    truncate_str(&ev.summary, 180)
                                ));
                            }
                        }
                        Ok(ToolOutput::text(out))
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::ReadThreadEntries) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ReadThreadEntries,
                    json!({
                        "type": "object",
                        "properties": {
                            "from_seq": { "type": ["integer", "null"], "description": "Exclusive starting sequence number (0 reads from the beginning)" },
                            "limit": { "type": ["integer", "null"], "description": "Max entries to return (default 10, max 25)" }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let from_seq = args["from_seq"].as_u64().unwrap_or(0);
                        let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 25) as usize;
                        match reg.list_harness_events(&pid, from_seq, limit).await {
                            Ok(entries) => {
                                if entries.is_empty() {
                                    return Ok(ToolOutput::text(
                                        "No verbatim harness entries found in requested range.",
                                    ));
                                }
                                let mut out = String::new();
                                let mut emitted = 0usize;
                                let mut last_seq = from_seq;
                                let total_fetched = entries.len();
                                for ev in entries {
                                    let chunk = format!(
                                        "--- #{} [{}] lease={} r{} ({}) ---\n{}\n",
                                        ev.seq,
                                        ev.event_type,
                                        ev.lease_id.as_deref().unwrap_or("-"),
                                        ev.stack_revision,
                                        truncate_str(&ev.summary, 400),
                                        truncate_str(&ev.raw_json, READ_THREAD_ENTRY_RAW_JSON_MAX_CHARS)
                                    );
                                    if emitted > 0
                                        && out.len().saturating_add(chunk.len())
                                            > READ_THREAD_ENTRIES_MAX_OUTPUT_CHARS
                                    {
                                        out.push_str(&format!(
                                            "... [output budget reached after {emitted}/{total_fetched} entries at #{last_seq}; pass from_seq={last_seq} only if later entries are still needed]\n"
                                        ));
                                        break;
                                    }
                                    out.push_str(&chunk);
                                    emitted += 1;
                                    last_seq = ev.seq;
                                }
                                Ok(ToolOutput::text(out))
                            }
                            Err(e) => Ok(ToolOutput::error(format!(
                                "read_thread_entries failed: {e}"
                            ))),
                        }
                    }
                },
            );
        }

        {
            let reg = registry.clone();
            let pid = project_id.clone();
            let w_opt = self.workers.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::BrokerLease,
                    json!({
                        "type": "object",
                        "properties": {
                            "claimed_work_ids": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Exact 1..N work item IDs claimed under this lease"
                            },
                            "state": {
                                "type": "string",
                                "enum": ["active", "negotiating", "waiting_for_user", "settled", "released"]
                            },
                            "harness": {
                                "type": ["string", "null"],
                                "enum": ["pi", "codex", "claude", "agy", "master", null],
                                "description": "Target builder harness for this lease (defaults to project preferred_harness)"
                            },
                            "role": {
                                "type": ["string", "null"],
                                "description": "Optional builder role label (e.g. 'backend', 'ui', 'qa')"
                            },
                            "owned_paths": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Disjoint path prefixes/globs owned exclusively by this builder on the worktree (e.g. ['backend/**', 'docs/API_CONTRACT.md'] or ['frontend/**']). Required when running multiple builders on the same worktree."
                            },
                            "worktree_path": {
                                "type": ["string", "null"],
                                "description": "Optional linked worktree path (or branch name) pinned for this lease when isolating overlapping edits"
                            },
                            "access": {
                                "type": ["string", "null"],
                                "enum": ["read_write", "read_only", null],
                                "description": "Lease access mode: 'read_write' (default, exclusive owned_paths) or 'read_only' (concurrent-safe, native read-only builder tools)"
                            },
                            "skills": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional explicit skill names or paths to compose onto this builder lease (keeps builder context lean and low-pollution)"
                            },
                            "context_policy": {
                                "type": ["string", "null"],
                                "enum": ["strict", "project_only", "host_default", null],
                                "description": "Host isolation policy for this builder (defaults to project setting / 'strict' clean Anvil-managed mode; 'project_only' also lets Anvil inject the repo root AGENTS.md/CLAUDE.md; 'host_default' loads raw host config)"
                            },
                            "model": {
                                "type": ["string", "null"],
                                "description": "Optional explicit model requested for this lease (validated against work item required_model obligations)"
                            },
                            "note": { "type": ["string", "null"], "description": "Concise broker decision / escalation note" }
                        },
                        "required": ["claimed_work_ids", "state"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let w_opt = w_opt.clone();
                    async move {
                        let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                            return Ok(ToolOutput::error("project not found"));
                        };
                        let state = match args["state"].as_str().unwrap_or("") {
                            "active" => LeaseState::Active,
                            "negotiating" => LeaseState::Negotiating,
                            "waiting_for_user" => LeaseState::WaitingForUser,
                            "fenced" => LeaseState::Fenced,
                            "settled" => LeaseState::Settled,
                            "released" => LeaseState::Released,
                            other => {
                                return Ok(ToolOutput::error(format!(
                                    "unsupported lease state '{other}'"
                                )));
                            }
                        };
                        let claimed: Vec<WorkItemId> = args["claimed_work_ids"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .map(WorkItemId::new)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let harness = match args["harness"].as_str() {
                            Some(raw) if !raw.trim().is_empty() => match HarnessKind::parse_loose(raw) {
                                Some(h) => h,
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported harness '{raw}' (expected pi|codex|claude|agy)"
                                    )));
                                }
                            },
                            _ => proj.properties.preferred_harness,
                        };
                        let requested_model = args["model"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let mut operator_pins = 0;
                        if state.is_open()
                            && let Ok(stack) = reg.project_stack(&pid).await
                        {
                            for wid in &claimed {
                                if let Some(item) = stack
                                    .all_active()
                                    .into_iter()
                                    .chain(stack.queued.iter())
                                    .find(|w| w.id == *wid)
                                {
                                    if operator_pinned_claude(item) { operator_pins += 1; }
                                    if let Some(ref req_h_str) = item.required_harness
                                        && let Some(req_h) = HarnessKind::parse_loose(req_h_str)
                                        && req_h != harness
                                    {
                                        return Ok(ToolOutput::error(format!(
                                            "HARD CONSTRAINT VIOLATION: work item {} explicitly requires harness `{req_h}` — you MUST oblige and broker `{req_h}` instead of `{harness}`.",
                                            item.id
                                        )));
                                    }
                                    if let Some(ref req_m) = item.required_model
                                        && !req_m.trim().is_empty()
                                        && let Some(explicit_m) = requested_model
                                        && !explicit_m.eq_ignore_ascii_case(req_m.trim())
                                    {
                                        return Ok(ToolOutput::error(format!(
                                            "HARD CONSTRAINT VIOLATION: work item {} explicitly requires model `{}` — you MUST oblige instead of `{explicit_m}`.",
                                            item.id,
                                            req_m.trim()
                                        )));
                                    }
                                }
                            }
                        }
                        let role = args["role"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let lease_model = requested_model.unwrap_or_else(|| {
                            if harness == proj.properties.preferred_harness { &proj.properties.preferred_model } else { harness.default_model() }
                        });
                        if state.is_open() && reg.model_routing().blocks(harness.as_str(), lease_model)
                            && !claude_builder_exception(role.as_deref(), operator_pins, claimed.len()) {
                            return Ok(ToolOutput::error("Claude leases require frontend UI work or an operator pin for each work item"));
                        }
                        let owned_paths_arg: Option<Vec<String>> = args["owned_paths"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            });
                        let worktree_arg = args["worktree_path"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let access_arg = match args["access"].as_str() {
                            Some(raw) if !raw.trim().is_empty() => match LeaseAccess::parse_loose(raw) {
                                Some(a) => Some(a),
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported lease access '{raw}' (expected read_write|read_only)"
                                    )));
                                }
                            },
                            _ => None,
                        };
                        let requested_read_only = access_arg.is_some_and(|a| a.is_read_only());
                        let bypass_coding_policy =
                            requested_read_only && proj.properties.non_coding_flexible;
                        if state.is_open()
                            && !bypass_coding_policy
                            && proj.properties.strict_model_lock
                        {
                            let (eff_harness, eff_model) =
                                proj.properties.effective_coding_builder(chrono::Utc::now());
                            if harness != eff_harness {
                                return Ok(ToolOutput::error(format!(
                                    "HARD NO-SUBSTITUTION LOCK VIOLATION: project `{pid}` is strictly locked to coding harness `{eff_harness}` (`{eff_model}`) — refusing to broker `{harness}` (non_coding_flexible={}).",
                                    proj.properties.non_coding_flexible
                                )));
                            }
                            if let Some(explicit_m) = requested_model
                                && !models_equivalent_for_harness(harness, explicit_m, eff_model)
                            {
                                return Ok(ToolOutput::error(format!(
                                    "HARD NO-SUBSTITUTION LOCK VIOLATION: project `{pid}` is strictly locked to model `{eff_model}` — refusing to broker `{explicit_m}`."
                                )));
                            }
                        }
                        let skills_arg: Option<Vec<String>> = args["skills"].as_array().map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect()
                        });
                        let context_policy_arg = match args["context_policy"].as_str() {
                            Some(raw) if !raw.trim().is_empty() => {
                                match ContextPolicy::parse_loose(raw) {
                                    Some(cp) => Some(cp),
                                    None => {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported context_policy '{raw}' (expected project_only|strict|host_default)"
                                        )));
                                    }
                                }
                            }
                            _ => None,
                        };
                        let note = args["note"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);

                        let worker_id = proj
                            .properties
                            .git_repo
                            .as_acquired()
                            .map(|b| b.worker_id.clone())
                            .unwrap_or_default();
                        let default_ws_path = proj
                            .properties
                            .git_repo
                            .as_acquired()
                            .map(|b| b.path.as_str());

                        let prev_lease = reg
                            .get_active_lease_for_harness(&pid, harness)
                            .await
                            .ok()
                            .flatten();
                        if prev_lease.as_ref().is_some_and(|l| l.state.is_fenced()) || state.is_fenced() {
                            return Ok(ToolOutput::error(
                                "fenced ownership requires confirmed worker termination before brokering"
                            ));
                        }
                        let mut lease = match prev_lease.clone() {
                            Some(existing) => existing,
                            None => {
                                let mut created = StackLease::new(
                                    format!(
                                        "lease-{}-{}-{}",
                                        pid,
                                        harness,
                                        &uuid::Uuid::new_v4().simple().to_string()[..6]
                                    ),
                                    pid.clone(),
                                    format!("{harness}-{pid}"),
                                    worker_id,
                                    harness,
                                    proj.stack_revision,
                                    claimed.clone(),
                                );
                                created.context_policy = proj.properties.default_context_policy;
                                created
                            }
                        };
                        lease.claimed_work_ids = claimed;
                        lease.state = state;
                        lease.stack_revision = proj.stack_revision;
                        lease.note = note;
                        if let Some(r) = role {
                            lease.role = Some(r);
                        }
                        if let Some(paths) = owned_paths_arg {
                            lease.owned_paths = paths;
                        }
                        if let Some(wt) = worktree_arg {
                            lease.worktree_path = Some(wt);
                        }
                        if let Some(acc) = access_arg {
                            lease.access = acc;
                        }
                        if let Some(skills) = skills_arg {
                            lease.skills = skills;
                        }
                        if let Some(cp) = context_policy_arg {
                            lease.context_policy = cp;
                        }
                        lease.updated_at = chrono::Utc::now();

                        // Enforce deterministic conflict & overlap guard against sibling active leases!
                        if lease.state.is_open() {
                            let existing_open = reg.list_active_leases(&pid).await.unwrap_or_default();
                            if let Some(err_msg) = format_lease_conflict_error(
                                &lease,
                                &existing_open,
                                default_ws_path,
                            ) {
                                return Ok(ToolOutput::error(err_msg));
                            }
                        }

                        match reg.upsert_lease(lease.clone()).await {
                            Ok(()) => {
                                if let Some(w) = &w_opt
                                    && let Some(binding) = proj.properties.git_repo.as_acquired()
                                {
                                    let composed = compose_project_contexts(
                                        &reg,
                                        Some(&pid),
                                        &[],
                                        &lease.skills,
                                        CompositionRole::Builder,
                                        Some(harness.as_str()),
                                    )
                                    .await;
                                    if let Err(err) = w
                                        .configure_launch_scope(
                                            &pid,
                                            &binding.worker_id,
                                            harness,
                                            BuilderLaunchScope {
                                                access: lease.access,
                                                context_policy: lease.context_policy,
                                                skills: composed.skill_names(),
                                                allowed_tools: Vec::new(),
                                                disallowed_tools: Vec::new(),
                                                owned_paths: lease.owned_paths.clone(),
                                                extra_env: Default::default(),
                                            },
                                        )
                                        .await
                                    {
                                        // C4: Roll back the committed `Active` lease so worker
                                        // rejection never leaves a dangling active lease in DB.
                                        if let Some(mut prev) = prev_lease {
                                            prev.updated_at = chrono::Utc::now();
                                            let _ = reg.upsert_lease(prev).await;
                                        } else if lease.state.is_open() {
                                            lease.state = LeaseState::Released;
                                            lease.note = Some(format!(
                                                "Rolled back after worker refused lease launch permissions: {err}"
                                            ));
                                            lease.updated_at = chrono::Utc::now();
                                            let _ = reg.upsert_lease(lease).await;
                                        }
                                        return Ok(ToolOutput::error(format!(
                                            "worker refused lease launch permissions for {harness} on `{}`: {err}",
                                            binding.worker_id
                                        )));
                                    }
                                    sync_all_active_stack_contracts(&reg, w, &pid, binding, Some(harness))
                                        .await;
                                }
                                let scope_desc = if lease.owned_paths.is_empty() {
                                    "scope=WHOLE_WORKSPACE".to_string()
                                } else {
                                    format!("owned_paths=[{}]", lease.owned_paths.join(", "))
                                };
                                let role_desc = lease
                                    .role
                                    .as_deref()
                                    .map(|r| format!(" role={r}"))
                                    .unwrap_or_default();
                                let skills_desc = if lease.skills.is_empty() {
                                    String::new()
                                } else {
                                    format!(" skills=[{}]", lease.skills.join(", "))
                                };
                                Ok(ToolOutput::text(format!(
                                    "Brokered lease {} [{}]{role_desc} access={} context={} -> state={} rev=r{} claimed=[{}] {scope_desc}{skills_desc}",
                                    lease.lease_id,
                                    lease.harness_kind,
                                    lease.access.as_str(),
                                    lease.context_policy.as_str(),
                                    lease.state.as_str(),
                                    lease.stack_revision,
                                    lease
                                        .claimed_work_ids
                                        .iter()
                                        .map(|w| w.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("broker_lease failed: {e}"))),
                        }
                    }
                },
            );
        }

        // --- 2c. Unified Shared Agent Hall Invocation (Specialist / Human Trier / Artifact Producer) ---
        if tool_scope.includes(ProjectManagerTool::InvokeAgent) {
            let reg = registry.clone();
            let pid = project_id.clone();
            let spec_fallback_model = self.model.clone();
            let spec_building_models = self.building_models.clone();
            let w_opt = self.workers.clone();
            let hist_opt = self.history.clone();
            let browser_mcp_opt = self.browser_mcp.clone();
            let spec_dest = active_chat_dest.clone();
            let trier_port_for_invoke = self.human_trier.clone();
            let producer_port_for_invoke = self.artifact_producer.clone();
            let trier_count_for_invoke = Arc::clone(&trier_dispatches_in_run);
            let ev_tx = events.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::InvokeAgent,
                    json!({
                        "type": "object",
                        "properties": {
                            "profile_id": {
                                "type": "string",
                                "description": "Shared Agent Hall profile ID — e.g. 'human-trier' (built-in black-box QA tester), 'videographer' (built-in Artifact Producer), or any operator/PM-created Specialist, Human Trier persona, or Artifact Producer."
                            },
                            "task": {
                                "type": ["string", "null"],
                                "description": "Focused job request, creative/video deliverable brief, user journey to try, or question for this agent. Optional when `work_id`/`work_ids` is provided (auto-derived from linked stack items)."
                            },
                            "work_id": {
                                "type": ["string", "null"],
                                "description": "Optional queued stack Work Item ID (e.g. 'wi-12') being fulfilled by this invocation (automatically marked Active while Human Trier / Artifact Producer runs)."
                            },
                            "work_ids": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional list of queued stack Work Item IDs linked to this invocation."
                            },
                            "target_url": {
                                "type": ["string", "null"],
                                "description": "Optional live preview URL hint for Human Trier or Artifact Producer runs (e.g. 'http://127.0.0.1:18081/')."
                            },
                            "launch_hint": {
                                "type": ["string", "null"],
                                "description": "Optional app launch command hint for Human Trier or Artifact Producer runs."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional target cluster node label or ID (defaults to this project's workspace host)."
                            },
                            "focus_areas": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "For Human Trier runs: optional list of specific user flows, UI views, or edge cases to focus on."
                            },
                            "question": {
                                "type": ["string", "null"],
                                "description": "For Human Trier runs: optional concrete question to answer by trying the running software."
                            },
                            "delivery_mode": {
                                "type": ["string", "null"],
                                "enum": ["async_packet", "packet", "sync", null],
                                "description": "For Human Trier / Artifact Producer runs: 'async_packet' (DEFAULT) runs in the background and docks its packet at this PM's DOCK; 'sync' waits for the report in this turn."
                            },
                            "requested_by_user": {
                                "type": ["boolean", "null"],
                                "description": "For Artifact Producers: true when the user directly requested this deliverable (30d Retained by default), false for proactive captures (48h Ephemeral)."
                            },
                            "target_harness": {
                                "type": ["string", "null"],
                                "enum": ["pi", "codex", "claude", "agy", "master", null],
                                "description": "Optional builder harness whose work/worktree is being audited or checked"
                            },
                            "harness_override": {
                                "type": ["string", "null"],
                                "enum": ["native", "codex", "claude", "agy", "pi", "master", null],
                                "description": "Optional per-run harness override (lets you run any Agent Hall profile across different models/quota pools)"
                            },
                            "model_override": {
                                "type": ["string", "null"],
                                "description": "Optional per-run model override (e.g. 'gpt-6.3-astra', 'gpt-6-luna', 'claude-haiku-5-5', 'gemini-3.5-flash-lite', 'gemini-4-neon-high', 'local/<model>')"
                            }
                        },
                        "required": ["profile_id"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    let spec_fallback_model = spec_fallback_model.clone();
                    let spec_building_models = spec_building_models.clone();
                    let w_opt = w_opt.clone();
                    let hist_opt = hist_opt.clone();
                    let browser_mcp_opt = browser_mcp_opt.clone();
                    let spec_dest = spec_dest.clone();
                    let trier_port_for_invoke = trier_port_for_invoke.clone();
                    let producer_port_for_invoke = producer_port_for_invoke.clone();
                    let trier_count = Arc::clone(&trier_count_for_invoke);
                    let ev_tx = ev_tx.clone();
                    async move {
                        let raw_profile_id = args["profile_id"].as_str().unwrap_or("").trim();
                        let profile_id = if raw_profile_id.eq_ignore_ascii_case("human_trier") {
                            anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.to_string()
                        } else {
                            raw_profile_id.to_string()
                        };
                        if profile_id.is_empty() {
                            return Ok(ToolOutput::error(
                                "invoke_agent requires non-empty `profile_id`",
                            ));
                        }
                        let mut linked_work_ids: Vec<String> = Vec::new();
                        if let Some(wid) = args["work_id"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            linked_work_ids.push(wid.to_string());
                        }
                        if let Some(arr) = args["work_ids"].as_array() {
                            for v in arr {
                                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                                    && !linked_work_ids.iter().any(|existing| existing == s)
                                {
                                    linked_work_ids.push(s.to_string());
                                }
                            }
                        }

                        let current_stack = reg.project_stack(&pid).await.ok();
                        let mut task = args["task"].as_str().unwrap_or("").trim().to_string();
                        if task.is_empty()
                            && !linked_work_ids.is_empty()
                            && let Some(ref stack) = current_stack
                        {
                            let derived: Vec<String> = linked_work_ids
                                .iter()
                                .filter_map(|wid| {
                                    stack
                                        .queued
                                        .iter()
                                        .chain(stack.all_active().into_iter())
                                        .find(|w| w.id.as_str() == wid.as_str())
                                        .map(|w| format!("{}: {}", w.title, w.prompt))
                                })
                                .collect();
                            if !derived.is_empty() {
                                task = derived.join("\n");
                            }
                        }
                        if task.is_empty() {
                            return Ok(ToolOutput::error(
                                "invoke_agent requires non-empty `task` (or a valid queued `work_id`/`work_ids` to derive it from)",
                            ));
                        }

                        let profile = match reg.get_agent_profile(&pid, &profile_id).await {
                            Ok(Some(p)) => p,
                            Ok(None) => {
                                let available: Vec<String> = reg
                                    .list_agent_profiles(&pid)
                                    .await
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|p| p.id)
                                    .collect();
                                return Ok(ToolOutput::error(format!(
                                    "agent profile `{profile_id}` not found on `{pid}` (available: [{}])",
                                    available.join(", ")
                                )));
                            }
                            Err(err) => {
                                return Ok(ToolOutput::error(format!(
                                    "invoke_agent failed looking up agent profile `{profile_id}`: {err}"
                                )));
                            }
                        };
                        if !profile.enabled {
                            return Ok(ToolOutput::error(format!(
                                "agent profile `{profile_id}` is currently disabled"
                            )));
                        }
                        let project_props = reg
                            .get_project(&pid)
                            .await
                            .ok()
                            .flatten()
                            .map(|p| p.properties)
                            .unwrap_or_default();
                        if project_props.is_agent_disabled(&profile.id) {
                            return Ok(ToolOutput::error(format!(
                                "agent profile `{}` is disabled for project `{pid}` in per-project tuning",
                                profile.id
                            )));
                        }
                        if profile.is_artifact_producer()
                            && profile
                                .backing_project_id
                                .as_deref()
                                .is_some_and(|bp| bp.trim().eq_ignore_ascii_case(pid.as_str()))
                        {
                            return Ok(ToolOutput::error(format!(
                                "`{pid}` is the backing capability suite for `{}` — backing suites supply tools/style and receive improvement notes from client runs rather than filming themselves",
                                profile.id
                            )));
                        }
                        // Extract ONLY explicit per-call arguments here (never pre-filling from
                        // `profile.*`) so downstream executors (`HarnessHumanTrierAgent::handle`,
                        // `run_artifact_producer_once`, `run_specialist_agent`) enforce canonical
                        // precedence: per-call override > per-project tuning > project preview/launch
                        // default > global profile default (H1).
                        let agent_tuning = project_props.tuning_for_agent(&profile.id).cloned();
                        let call_harness_override = args["harness_override"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let parsed_call_harness = match call_harness_override.as_deref() {
                            Some(raw) => match crate::specialist::SpecialistHarnessOverride::parse_loose(raw) {
                                Some(parsed) => Some(parsed),
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported harness_override `{raw}` (expected native|codex|claude|agy|pi|master)"
                                    )));
                                }
                            },
                            None => None,
                        };
                        let call_model_override = args["model_override"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let call_target_url = args["target_url"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let call_launch_hint = args["launch_hint"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let call_target_node = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let focus_areas: Vec<String> = args["focus_areas"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(str::trim))
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let question = args["question"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let raw_mode = args["delivery_mode"]
                            .as_str()
                            .map(str::trim)
                            .unwrap_or("async_packet")
                            .to_ascii_lowercase();
                        let delivery_mode = if raw_mode == "sync" {
                            "sync".to_string()
                        } else {
                            "async_packet".to_string()
                        };
                        let requested_by_user = args["requested_by_user"]
                            .as_bool()
                            .unwrap_or(is_user_directive);

                        // Repo-backed Artifact Producers (e.g. Videographer backed by hazy-media-suite)
                        // route straight into the dedicated Artifact Producer engine with writable
                        // per-project artifact staging + backing-project debrief loop!
                        if profile.is_artifact_producer() {
                            let Some(port) = producer_port_for_invoke else {
                                return Ok(ToolOutput::error(format!(
                                    "agent profile `{profile_id}` is an Artifact Producer, but the Artifact Producer bridge is not attached"
                                )));
                            };
                            let mut newly_activated: Vec<WorkItemId> = Vec::new();
                            for wid in &linked_work_ids {
                                let item_id = WorkItemId::new(wid.clone());
                                let was_queued = current_stack
                                    .as_ref()
                                    .map(|s| s.queued.iter().any(|w| w.id == item_id))
                                    .unwrap_or(false);
                                if was_queued
                                    && reg
                                        .sync_work_status(
                                            &pid,
                                            &item_id,
                                            WorkItemStatus::Active,
                                            Some(format!(
                                                "dispatched to artifact_producer `{}`",
                                                profile.id
                                            )),
                                        )
                                        .await
                                        .is_ok()
                                {
                                    newly_activated.push(item_id);
                                }
                            }
                            let req = ProjectArtifactProducerRequest {
                                project_id: pid.clone(),
                                profile_id: profile.id.clone(),
                                directive: task,
                                target_url: call_target_url,
                                launch_hint: call_launch_hint,
                                target_node: call_target_node,
                                work_ids: linked_work_ids,
                                requested_by_user,
                                harness_override: parsed_call_harness
                                    .map(|h| h.as_str().to_string()),
                                model_override: call_model_override,
                                delivery_mode,
                            };
                            return match port.dispatch_artifact_producer(req, &ev_tx).await {
                                Ok(report) => Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "ok": true,
                                        "agent_kind": "artifact_producer",
                                        "origin": profile.origin.as_str(),
                                        "profile_id": profile.id,
                                        "backing_project_id": report.backing_project_id,
                                        "packet_id": report.packet_id,
                                        "dispatched_async": report.dispatched_async,
                                        "status": report.status,
                                        "artifact_ids": report.artifact_ids,
                                        "model": report.model,
                                        "summary": report.summary,
                                    }))
                                    .unwrap_or(report.summary),
                                )),
                                Err(err) => {
                                    for wid in &newly_activated {
                                        if let Ok(Some(item)) = reg.get_work_item(&pid, wid).await
                                            && item.status == WorkItemStatus::Active
                                            && item.assigned_thread_id.is_none()
                                        {
                                            let _ = reg
                                                .sync_work_status(
                                                    &pid,
                                                    wid,
                                                    WorkItemStatus::Queued,
                                                    Some(format!(
                                                        "returned to queue (artifact_producer `{}` dispatch failed: {err})",
                                                        profile.id
                                                    )),
                                                )
                                                .await;
                                        }
                                    }
                                    Ok(ToolOutput::error(format!(
                                        "invoke_agent artifact_producer `{profile_id}` failed: {err}"
                                    )))
                                }
                            };
                        }

                        // Human Trier profiles on the Shared Agent Hall (built-in `human-trier` or
                        // custom user personas) route straight into the black-box Human Trier engine!
                        if profile.is_human_trier() {
                            let Some(port) = trier_port_for_invoke else {
                                return Ok(ToolOutput::error(format!(
                                    "agent profile `{profile_id}` is a Human Trier profile, but the Human Trier bridge is not attached"
                                )));
                            };
                            if let Some(reason) = port.automatic_skip_reason(&pid).await {
                                return Ok(ToolOutput::text(json!({
                                    "agent_kind": "human_trier",
                                    "verdict": "skipped",
                                    "dispatched_async": false,
                                    "summary": reason,
                                }).to_string()));
                            }
                            let prior = trier_count.fetch_add(1, Ordering::SeqCst);
                            if prior >= MAX_HUMAN_TRIER_DISPATCHES_PER_RUN {
                                return Ok(ToolOutput::error(format!(
                                    "Human Trier dispatch limit ({MAX_HUMAN_TRIER_DISPATCHES_PER_RUN} per PM run) reached"
                                )));
                            }
                            let mut newly_activated: Vec<WorkItemId> = Vec::new();
                            for wid in &linked_work_ids {
                                let item_id = WorkItemId::new(wid.clone());
                                let was_queued = current_stack
                                    .as_ref()
                                    .map(|s| s.queued.iter().any(|w| w.id == item_id))
                                    .unwrap_or(false);
                                if was_queued
                                    && reg
                                        .sync_work_status(
                                            &pid,
                                            &item_id,
                                            WorkItemStatus::Active,
                                            Some(format!("dispatched to human_trier `{}`", profile.id)),
                                        )
                                        .await
                                        .is_ok()
                                {
                                    newly_activated.push(item_id);
                                }
                            }
                            let mut undelivered_coding_ids: Vec<String> = Vec::new();
                            for wid in &linked_work_ids {
                                if let Ok(Some(it)) = reg
                                    .store()
                                    .get_work_item(&pid, &WorkItemId::new(wid.clone()))
                                    .await
                                    && !it.is_qa_only()
                                    && !it.has_delivered_code_changes()
                                {
                                    undelivered_coding_ids.push(wid.clone());
                                }
                            }
                            let req = ProjectHumanTrierRequest {
                                project_id: pid.clone(),
                                goal: task,
                                target_url: call_target_url,
                                launch_hint: call_launch_hint,
                                target_node: call_target_node.clone(),
                                focus_areas,
                                question,
                                work_ids: linked_work_ids.clone(),
                                harness_override: parsed_call_harness
                                    .map(|h| h.as_str().to_string()),
                                model_override: call_model_override,
                                profile_id: Some(profile.id.clone()),
                                persona_name: Some(profile.name.clone()),
                                persona_instructions: Some(profile.job_instructions.clone()),
                                origin: Some(profile.origin.as_str().to_string()),
                                delivery_mode,
                            };
                            return match port.dispatch_human_trier(req, &ev_tx).await {
                                Ok(report) => Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "ok": true,
                                        "agent_kind": "human_trier",
                                        "origin": profile.origin.as_str(),
                                        "profile_id": profile.id,
                                        "packet_id": report.packet_id,
                                        "dispatched_async": report.dispatched_async,
                                        "verdict": report.verdict,
                                        "work_ids": linked_work_ids,
                                        "undelivered_coding_work_ids": undelivered_coding_ids,
                                        "qa_delivery_note": if undelivered_coding_ids.is_empty() {
                                            serde_json::Value::Null
                                        } else {
                                            json!("Linked coding work item(s) have no delivered file changes yet; Human Trier records QA observation evidence only and will leave them OPEN until a coding builder delivers and verifies the required changes (ANV-31).")
                                        },
                                        "target_node": call_target_node,
                                        "model": report.model,
                                        "tool_calls_executed": report.tool_calls_executed,
                                        "summary": report.summary,
                                    }))
                                    .unwrap_or(report.summary),
                                )),
                                Err(err) => {
                                    for wid in &newly_activated {
                                        if let Ok(Some(item)) = reg.get_work_item(&pid, wid).await
                                            && item.status == WorkItemStatus::Active
                                            && item.assigned_thread_id.is_none()
                                        {
                                            let _ = reg
                                                .sync_work_status(
                                                    &pid,
                                                    wid,
                                                    WorkItemStatus::Queued,
                                                    Some(format!(
                                                        "returned to queue (human_trier `{}` dispatch failed: {err})",
                                                        profile.id
                                                    )),
                                                )
                                                .await;
                                        }
                                    }
                                    Ok(ToolOutput::error(format!(
                                        "invoke_agent human_trier `{profile_id}` failed: {err}"
                                    )))
                                }
                            };
                        }

                        // Pass per-call Specialist overrides via `SpecialistRuntimeDeps` instead of
                        // mutating `profile.harness`/`profile.model` so `run_specialist_agent`
                        // strictly enforces `call override > project tuning > profile default` and
                        // supports explicit `"native"` overrides (H1).
                        let target_harness = match args["target_harness"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(raw) => match HarnessKind::parse_loose(raw) {
                                Some(h) => Some(h),
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported target_harness `{raw}` (expected codex|claude|agy|pi|master)"
                                    )));
                                }
                            },
                            None => None,
                        };
                        let mut ws_path: Option<String> = None;
                        if let Some(h) = target_harness
                            && let Ok(Some(lease)) = reg.get_active_lease_for_harness(&pid, h).await
                            && let Some(wt) = lease.worktree_path
                        {
                            ws_path = Some(wt);
                        }
                        if ws_path.is_none()
                            && let Ok(Some(proj)) = reg.get_project(&pid).await
                        {
                            ws_path = proj
                                .properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.path.clone());
                        }
                        let tuning_forces_native = agent_tuning
                            .as_ref()
                            .and_then(|t| t.harness_override.as_deref())
                            .and_then(crate::specialist::SpecialistHarnessOverride::parse_loose)
                            == Some(crate::specialist::SpecialistHarnessOverride::Native);
                        let native_model_hint = if call_model_override.is_some() {
                            call_model_override.as_deref()
                        } else if parsed_call_harness
                            == Some(crate::specialist::SpecialistHarnessOverride::Native)
                        {
                            None
                        } else if let Some(tm) = agent_tuning
                            .as_ref()
                            .and_then(|t| t.model_override.as_deref())
                        {
                            Some(tm)
                        } else if tuning_forces_native {
                            None
                        } else {
                            profile.model.as_deref()
                        };
                        let spec_model = match &spec_building_models {
                            Some(bm) => DynamicModel::from_model(bm.resolve_model_for_override(
                                native_model_hint,
                                &project_manager_slot(pid.as_str()),
                            )),
                            None => DynamicModel::from_model(spec_fallback_model),
                        };
                        let report = run_specialist_agent(
                            spec_model,
                            &pid,
                            &profile,
                            ws_path.as_deref().map(Path::new),
                            "pm_invoke",
                            &task,
                            target_harness.map(|h| h.to_string()),
                            Some(
                                SpecialistRuntimeDeps::new(reg.clone())
                                    .with_workers(w_opt.clone())
                                    .with_history(hist_opt.clone())
                                    .with_active_destination(Some(spec_dest.clone()))
                                    .with_browser_mcp(browser_mcp_opt.clone())
                                    .with_harness_override(parsed_call_harness)
                                    .with_model_override(call_model_override),
                            ),
                            &ev_tx,
                        )
                        .await;
                        if report.outcome == "error" {
                            Ok(ToolOutput::error(report.render_for_pm()))
                        } else {
                            Ok(ToolOutput::text(report.render_for_pm()))
                        }
                    }
                },
            );
        }

        // --- 2d. Manage Reusable Read-Only Specialist Agent Hall Profiles ---
        if tool_scope.includes(ProjectManagerTool::ManageAgentProfile) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ManageAgentProfile,
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["upsert", "list", "pause", "resume", "delete"],
                                "description": "Create/update (`upsert`), list, pause, resume, or delete a reusable read-only Specialist Agent profile on the Shared Agent Hall."
                            },
                            "profile_id": {
                                "type": ["string", "null"],
                                "description": "Stable slug (e.g. 'web-researcher', 'source-scout', 'stack-planner'). Required for upsert/pause/resume/delete."
                            },
                            "name": {
                                "type": ["string", "null"],
                                "description": "Human-readable agent name shown on the Agent Hall (required when creating a new profile)."
                            },
                            "description": {
                                "type": ["string", "null"],
                                "description": "Concise 1-2 line description of this agent's recurring job."
                            },
                            "pm_context": {
                                "type": ["string", "null"],
                                "description": "Optional concise PM-facing usage guide dynamically injected into Project Manager prompts so any PM knows when to invoke this agent, what arguments to pass, and what it returns."
                            },
                            "job_instructions": {
                                "type": ["string", "null"],
                                "description": "Focused system instructions defining this specialist's job or Human Trier user persona, evidence criteria, and output rules."
                            },
                            "agent_kind": {
                                "type": ["string", "null"],
                                "enum": ["specialist", "human_trier", "artifact_producer", null],
                                "description": "'specialist' (default: read-only code/web research agent), 'human_trier' (black-box user QA persona), or 'artifact_producer' (repo-backed media/deliverable producer like Videographer backed by hazy-media-suite)."
                            },
                            "backing_project_id": {
                                "type": ["string", "null"],
                                "description": "Optional backing capability project ID (e.g. 'hazy-media-suite') whose KB, recipes, and tooling this agent draws from and sends debriefs/feedback back to."
                            },
                            "auto_debrief_backing_project": {
                                "type": ["boolean", "null"],
                                "description": "When true (default) and `backing_project_id` is set, automatically docks a compact Production Debrief at the backing project's PM after each run."
                            },
                            "target_url": {
                                "type": ["string", "null"],
                                "description": "Optional default starting URL when `agent_kind='human_trier'` (e.g. 'http://127.0.0.1:8080/')."
                            },
                            "launch_hint": {
                                "type": ["string", "null"],
                                "description": "Optional default app launch command when `agent_kind='human_trier'` (e.g. './scripts/serve-dist.py --host 127.0.0.1 --port 8080')."
                            },
                            "harness": {
                                "type": ["string", "null"],
                                "enum": ["native", "codex", "claude", "agy", "pi", "master", null],
                                "description": "Optional execution harness for this Specialist Agent: 'claude' (Anthropic pool, e.g. 'claude-haiku-5-5'), 'agy' (Antigravity 3P/Gemini, e.g. 'claude-sonnet-5-5-low', 'gemini-4-hydrogen-low'), 'pi' (Google AI Ultra External, e.g. 'google-ai-ultra/gemini-3.5-flash-lite'), 'codex' (OpenAI Codex, e.g. 'gpt-6-luna'), 'master' (paired spec), or 'native'/null (built-in in-process loop). Lets you create specialists on ANY harness and ANY model across all quota pools."
                            },
                            "model": {
                                "type": ["string", "null"],
                                "description": "Optional model override for the chosen harness (e.g. 'claude-haiku-5-5', 'claude-sonnet-5-5-low', 'google-ai-ultra/gemini-3.5-flash-lite', 'gpt-6-luna', 'gpt-6.3-astra:xhigh'); pass null to use the harness's fast default."
                            },
                            "allowed_tools": {
                                "type": ["array", "null"],
                                "items": {
                                    "type": "string",
                                    "enum": ["git_diff", "read_file", "list_files", "grep", "run_check_command", "web_search", "web_fetch", "browseros"]
                                },
                                "description": "Strictly read-only tools enabled for this agent. Include 'web_search', 'web_fetch', and/or 'browseros' for public internet & BrowserOS neo real-browser MCP research agents."
                            },
                            "allowed_commands": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional safe command prefixes permitted for `run_check_command`."
                            },
                            "process_contexts": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Reusable Process Context IDs (e.g. ['project-stacks', 'pm-confer', 'schedule-self-tune']). Defaults to ['project-stacks', 'schedule-self-tune'] for new profiles."
                            },
                            "skills": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional curated skill names composed into this specialist's isolated context."
                            },
                            "triggers": {
                                "type": ["array", "null"],
                                "items": {
                                    "type": "string",
                                    "enum": ["manual", "on_stack_drained", "on_stack_drained_all", "on_agent_settled"]
                                },
                                "description": "Activation triggers: 'manual' (invoked via schedule_task or invoke_agent), 'on_stack_drained' (auto-runs whenever user work empties), 'on_stack_drained_all', or 'on_agent_settled'."
                            },
                            "scope": {
                                "type": ["string", "null"],
                                "enum": ["project", "global", null],
                                "description": "'project' (default: hosted on Shared Agent Hall bound specifically to this project) or 'global' (reusable across all projects)."
                            },
                            "enabled": {
                                "type": ["boolean", "null"],
                                "description": "Whether the agent profile is enabled (default true)."
                            }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let pm_owns_global_profile = |profile: &AgentProfile| -> bool {
                            if profile.is_protected_from_pm() {
                                return false;
                            }
                            if let Some(ref creator) = profile.created_by_project
                                && !creator.trim().is_empty()
                                && !creator.trim().eq_ignore_ascii_case(pid.as_str())
                            {
                                return false;
                            }
                            if profile
                                .bound_projects
                                .iter()
                                .any(|p| !p.trim().eq_ignore_ascii_case(pid.as_str()))
                            {
                                return false;
                            }
                            let bound_exclusively_here = profile.bound_projects.len() == 1
                                && profile.bound_projects[0]
                                    .trim()
                                    .eq_ignore_ascii_case(pid.as_str());
                            let created_here = profile
                                .created_by_project
                                .as_deref()
                                .map(str::trim)
                                .is_some_and(|c| c.eq_ignore_ascii_case(pid.as_str()));
                            bound_exclusively_here || created_here
                        };
                        let action = args["action"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase();
                        match action.as_str() {
                            "list" => {
                                match reg.list_agent_profiles(&pid).await {
                                    Ok(profiles) => {
                                        let rows: Vec<Value> = profiles
                                            .into_iter()
                                            .map(|p| {
                                                json!({
                                                    "profile_id": p.id,
                                                    "name": p.name,
                                                    "origin": p.origin.as_str(),
                                                    "created_by_project": p.created_by_project,
                                                    "agent_kind": p.agent_kind.as_str(),
                                                    "enabled": p.enabled,
                                                    "harness": p.harness.map(|h| h.as_str()).unwrap_or("native"),
                                                    "model": p.model,
                                                    "target_url": p.target_url,
                                                    "launch_hint": p.launch_hint,
                                                    "allowed_tools": p.allowed_tools,
                                                    "process_contexts": p.process_contexts,
                                                    "bound_projects": p.bound_projects,
                                                    "description": p.description,
                                                    "pm_context": p.pm_context,
                                                })
                                            })
                                            .collect();
                                        Ok(ToolOutput::text(
                                            serde_json::to_string_pretty(&json!({
                                                "project_id": pid.as_str(),
                                                "profiles": rows,
                                            }))
                                            .unwrap_or_else(|_| "[]".to_string()),
                                        ))
                                    }
                                    Err(e) => Ok(ToolOutput::error(format!(
                                        "manage_agent_profile list failed: {e}"
                                    ))),
                                }
                            }
                            "pause" | "resume" => {
                                let raw_profile_id =
                                    args["profile_id"].as_str().unwrap_or("").trim();
                                if raw_profile_id.is_empty() {
                                    return Ok(ToolOutput::error(format!(
                                        "manage_agent_profile(action='{action}') requires `profile_id`"
                                    )));
                                }
                                let canonical_id = match anvil_projects::validate_and_sanitize_profile_id(
                                    raw_profile_id,
                                ) {
                                    Ok(id) => id,
                                    Err(err) => return Ok(ToolOutput::error(err)),
                                };
                                let existing_local = match reg
                                    .get_agent_profile_exact(&pid, &canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile {action} failed querying project profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };
                                let existing_global = match reg
                                    .get_global_agent_profile_raw(&canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile {action} failed querying global profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };
                                let mut existing = if let Some(local) = existing_local {
                                    if local.is_protected_from_pm() {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is protected (`origin={}`) and cannot be {action}d by a Project Manager LLM — invoke or schedule it read-only, or create your own PM-authored profile under a distinct ID.",
                                            local.origin.as_str()
                                        )));
                                    }
                                    local
                                } else if let Some(global) = existing_global {
                                    if global.is_protected_from_pm() {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is protected (`origin={}`) and cannot be {action}d by a Project Manager LLM — invoke or schedule it read-only, or create your own PM-authored profile under a distinct ID.",
                                            global.origin.as_str()
                                        )));
                                    }
                                    if !pm_owns_global_profile(&global) {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is owned by another project or fleet-wide and cannot be {action}d by Project Manager `{pid}`."
                                        )));
                                    }
                                    global
                                } else {
                                    return Ok(ToolOutput::error(format!(
                                        "agent profile `{raw_profile_id}` not found on `{pid}`"
                                    )));
                                };
                                existing.enabled = action == "resume";
                                existing.updated_at = chrono::Utc::now();
                                match reg.upsert_agent_profile(existing).await {
                                    Ok(saved) => Ok(ToolOutput::text(format!(
                                        "{} agent profile `{}` ({}) [enabled={}]",
                                        if saved.enabled { "Resumed" } else { "Paused" },
                                        saved.id,
                                        saved.name,
                                        saved.enabled
                                    ))),
                                    Err(e) => Ok(ToolOutput::error(format!(
                                        "manage_agent_profile {action} failed: {e}"
                                    ))),
                                }
                            }
                            "delete" => {
                                let raw_profile_id =
                                    args["profile_id"].as_str().unwrap_or("").trim();
                                if raw_profile_id.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "manage_agent_profile(action='delete') requires `profile_id`",
                                    ));
                                }
                                let canonical_id = match anvil_projects::validate_and_sanitize_profile_id(
                                    raw_profile_id,
                                ) {
                                    Ok(id) => id,
                                    Err(err) => return Ok(ToolOutput::error(err)),
                                };
                                let existing_local = match reg
                                    .get_agent_profile_exact(&pid, &canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile delete failed querying project profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };
                                let existing_global = match reg
                                    .get_global_agent_profile_raw(&canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile delete failed querying global profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };
                                let deleted = if let Some(local) = existing_local {
                                    if local.is_protected_from_pm() {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is protected (`origin={}`) and cannot be deleted by a Project Manager LLM.",
                                            local.origin.as_str()
                                        )));
                                    }
                                    match reg.delete_agent_profile(&pid, &canonical_id).await {
                                        Ok(ok) => ok,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "manage_agent_profile delete failed: {e}"
                                            )));
                                        }
                                    }
                                } else if let Some(global) = existing_global {
                                    if global.is_protected_from_pm() {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is protected (`origin={}`) and cannot be deleted by a Project Manager LLM.",
                                            global.origin.as_str()
                                        )));
                                    }
                                    if !pm_owns_global_profile(&global) {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is owned by another project or fleet-wide and cannot be deleted by Project Manager `{pid}`."
                                        )));
                                    }
                                    match reg
                                        .delete_agent_profile(
                                            &ProjectId::new(GLOBAL_AGENT_SCOPE),
                                            &canonical_id,
                                        )
                                        .await
                                    {
                                        Ok(ok) => ok,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "manage_agent_profile delete failed: {e}"
                                            )));
                                        }
                                    }
                                } else {
                                    false
                                };
                                if deleted {
                                    Ok(ToolOutput::text(format!(
                                        "Deleted agent profile `{canonical_id}`"
                                    )))
                                } else {
                                    Ok(ToolOutput::error(format!(
                                        "agent profile `{raw_profile_id}` not found on `{pid}`"
                                    )))
                                }
                            }
                            "upsert" => {
                                let raw_id = args["profile_id"].as_str().unwrap_or("").trim();
                                let raw_name = args["name"].as_str().unwrap_or("").trim();
                                let effective_raw_id = if !raw_id.is_empty() {
                                    raw_id
                                } else if !raw_name.is_empty() {
                                    raw_name
                                } else {
                                    return Ok(ToolOutput::error(
                                        "manage_agent_profile(action='upsert') requires `profile_id` (or `name`)",
                                    ));
                                };
                                let canonical_id = match anvil_projects::validate_and_sanitize_profile_id(
                                    effective_raw_id,
                                ) {
                                    Ok(id) => id,
                                    Err(err) => return Ok(ToolOutput::error(err)),
                                };

                                let existing_local = match reg
                                    .get_agent_profile_exact(&pid, &canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile upsert failed querying project profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };
                                let existing_global = match reg
                                    .get_global_agent_profile_raw(&canonical_id)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "manage_agent_profile upsert failed querying global profile `{canonical_id}`: {e}"
                                        )));
                                    }
                                };

                                if let Some(ref g) = existing_global {
                                    if g.is_protected_from_pm() {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is protected (`origin={}`) from Project Manager modification — you may invoke or schedule it as-is, or create a new PM-authored profile under a distinct `profile_id`.",
                                            g.origin.as_str()
                                        )));
                                    }
                                    if !pm_owns_global_profile(g) {
                                        return Ok(ToolOutput::error(format!(
                                            "agent profile `{canonical_id}` is owned by another project or fleet-wide and cannot be modified by Project Manager `{pid}` — choose a distinct `profile_id`."
                                        )));
                                    }
                                }
                                if let Some(ref l) = existing_local
                                    && l.is_protected_from_pm()
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "agent profile `{canonical_id}` is protected (`origin={}`) from Project Manager modification — you may invoke or schedule it as-is, or create a new PM-authored profile under a distinct `profile_id`.",
                                        l.origin.as_str()
                                    )));
                                }

                                let existing = existing_local.as_ref().or(existing_global.as_ref());

                                let name = if !raw_name.is_empty() {
                                    raw_name.to_string()
                                } else if let Some(ex) = existing {
                                    ex.name.clone()
                                } else {
                                    return Ok(ToolOutput::error(
                                        "manage_agent_profile(action='upsert') requires non-empty `name` when creating a new profile",
                                    ));
                                };
                                let raw_desc = args["description"].as_str().unwrap_or("").trim();
                                let description = if !raw_desc.is_empty() {
                                    raw_desc.to_string()
                                } else if let Some(ex) = existing {
                                    ex.description.clone()
                                } else {
                                    name.clone()
                                };
                                let raw_instr =
                                    args["job_instructions"].as_str().unwrap_or("").trim();
                                let job_instructions = if !raw_instr.is_empty() {
                                    raw_instr.to_string()
                                } else if let Some(ex) = existing {
                                    ex.job_instructions.clone()
                                } else {
                                    return Ok(ToolOutput::error(
                                        "manage_agent_profile(action='upsert') requires non-empty `job_instructions` when creating a new profile",
                                    ));
                                };

                                let scope = match args.get("scope").and_then(|v| v.as_str()) {
                                    Some(raw) => {
                                        let norm = raw.trim().to_ascii_lowercase();
                                        if norm.is_empty() || norm == "project" {
                                            "project".to_string()
                                        } else if norm == "global" {
                                            "global".to_string()
                                        } else {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported manage_agent_profile scope `{raw}` (expected project|global)"
                                            )));
                                        }
                                    }
                                    None => "project".to_string(),
                                };
                                let mut profile = AgentProfile::new_global(
                                    &canonical_id,
                                    name,
                                    description,
                                    job_instructions,
                                )
                                .with_origin(AgentOrigin::ProjectManager, Some(pid.to_string()));
                                if let Some(ex) = existing {
                                    profile.created_at = ex.created_at;
                                    profile.origin = ex.origin;
                                    profile.created_by_project = ex
                                        .created_by_project
                                        .clone()
                                        .or_else(|| Some(pid.to_string()));
                                    profile.agent_kind = ex.agent_kind;
                                    profile.pm_context = ex.pm_context.clone();
                                    profile.target_url = ex.target_url.clone();
                                    profile.launch_hint = ex.launch_hint.clone();
                                    profile.backing_project_id = ex.backing_project_id.clone();
                                    profile.auto_debrief_backing_project =
                                        ex.auto_debrief_backing_project;
                                    profile.bound_projects = ex.bound_projects.clone();
                                    profile.skills = ex.skills.clone();
                                    profile.process_contexts = ex.process_contexts.clone();
                                    profile.allowed_tools = ex.allowed_tools.clone();
                                    profile.allowed_commands = ex.allowed_commands.clone();
                                    profile.triggers = ex.triggers.clone();
                                    profile.harness = ex.harness;
                                    profile.model = ex.model.clone();
                                    profile.enabled = ex.enabled;
                                } else {
                                    profile.process_contexts = vec![
                                        "project-stacks".to_string(),
                                        "schedule-self-tune".to_string(),
                                    ];
                                }

                                if let Some(kind_val) = args.get("agent_kind")
                                    && !kind_val.is_null()
                                {
                                    let Some(kind_raw) = kind_val.as_str() else {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported agent_kind `{kind_val}` (expected specialist|human_trier|artifact_producer)"
                                        )));
                                    };
                                    if let Some(parsed) = AgentKind::parse_loose(kind_raw) {
                                        profile.agent_kind = parsed;
                                    } else {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported agent_kind `{kind_raw}` (expected specialist|human_trier|artifact_producer)"
                                        )));
                                    }
                                }
                                if let Some(pm_ctx_val) = args.get("pm_context") {
                                    profile.pm_context = pm_ctx_val
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                }
                                if let Some(bp_val) = args.get("backing_project_id") {
                                    profile.backing_project_id = bp_val
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                }
                                if let Some(debrief) = args
                                    .get("auto_debrief_backing_project")
                                    .and_then(|v| v.as_bool())
                                {
                                    profile.auto_debrief_backing_project = debrief;
                                }
                                if let Some(url_val) = args.get("target_url") {
                                    profile.target_url = url_val
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                }
                                if let Some(hint_val) = args.get("launch_hint") {
                                    profile.launch_hint = hint_val
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                }

                                if scope == "global" {
                                    profile.bound_projects.clear();
                                } else if existing.is_none()
                                    || args.get("scope").and_then(|v| v.as_str()).is_some()
                                    || existing_local.is_some()
                                {
                                    profile.bound_projects = vec![pid.to_string()];
                                }

                                if let Some(tools_arr) =
                                    args.get("allowed_tools").and_then(|v| v.as_array())
                                {
                                    let mut validated = Vec::new();
                                    for item in tools_arr {
                                        let Some(t) = item.as_str().map(str::trim) else {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported specialist tool `{item}` (allowed read-only tools: [{}])",
                                                anvil_projects::VALID_SPECIALIST_TOOLS.join(", ")
                                            )));
                                        };
                                        if t.is_empty() {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported empty specialist tool (allowed read-only tools: [{}])",
                                                anvil_projects::VALID_SPECIALIST_TOOLS.join(", ")
                                            )));
                                        }
                                        let lower = t.to_ascii_lowercase();
                                        if !anvil_projects::VALID_SPECIALIST_TOOLS
                                            .contains(&lower.as_str())
                                        {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported specialist tool `{t}` (allowed read-only tools: [{}])",
                                                anvil_projects::VALID_SPECIALIST_TOOLS.join(", ")
                                            )));
                                        }
                                        if !validated.contains(&lower) {
                                            validated.push(lower);
                                        }
                                    }
                                    profile.allowed_tools = validated;
                                }

                                if let Some(cmds_arr) =
                                    args.get("allowed_commands").and_then(|v| v.as_array())
                                {
                                    profile.allowed_commands = cmds_arr
                                        .iter()
                                        .filter_map(|v| v.as_str().map(str::trim))
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .collect();
                                }

                                if let Some(ctx_arr) =
                                    args.get("process_contexts").and_then(|v| v.as_array())
                                {
                                    profile.process_contexts = ctx_arr
                                        .iter()
                                        .filter_map(|v| v.as_str().map(str::trim))
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .collect();
                                }

                                if let Some(skills_arr) =
                                    args.get("skills").and_then(|v| v.as_array())
                                {
                                    profile.skills = skills_arr
                                        .iter()
                                        .filter_map(|v| v.as_str().map(str::trim))
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .collect();
                                }

                                if let Some(trig_arr) =
                                    args.get("triggers").and_then(|v| v.as_array())
                                {
                                    let mut parsed_triggers = Vec::new();
                                    for t in trig_arr {
                                        let Some(raw) = t.as_str() else {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported agent trigger `{t}` (expected manual|on_stack_drained|on_stack_drained_all|on_agent_settled)"
                                            )));
                                        };
                                        match raw.trim().to_ascii_lowercase().as_str() {
                                            "manual" => parsed_triggers.push(AgentTrigger::Manual),
                                            "on_stack_drained" => {
                                                parsed_triggers.push(AgentTrigger::OnStackDrained {
                                                    ignore_internal_work: true,
                                                });
                                            }
                                            "on_stack_drained_all" => {
                                                parsed_triggers.push(AgentTrigger::OnStackDrained {
                                                    ignore_internal_work: false,
                                                });
                                            }
                                            "on_agent_settled" => {
                                                parsed_triggers.push(AgentTrigger::OnAgentSettled {
                                                    harnesses: Vec::new(),
                                                    path_globs: Vec::new(),
                                                });
                                            }
                                            _ => {
                                                return Ok(ToolOutput::error(format!(
                                                    "unsupported agent trigger `{raw}` (expected manual|on_stack_drained|on_stack_drained_all|on_agent_settled)"
                                                )));
                                            }
                                        }
                                    }
                                    if !parsed_triggers.is_empty() {
                                        profile.triggers = parsed_triggers;
                                    }
                                }

                                if let Some(harness_val) = args.get("harness") {
                                    if harness_val.is_null() {
                                        profile.harness = None;
                                    } else if let Some(h_raw) = harness_val.as_str() {
                                        let h_trim = h_raw.trim().to_ascii_lowercase();
                                        if h_trim.is_empty() || h_trim == "native" || h_trim == "default" {
                                            profile.harness = None;
                                        } else if let Some(parsed) = HarnessKind::parse_loose(&h_trim) {
                                            profile.harness = Some(parsed);
                                        } else {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported specialist harness `{h_raw}` (expected native|codex|claude|agy|pi|master)"
                                            )));
                                        }
                                    } else {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported specialist harness `{harness_val}` (expected native|codex|claude|agy|pi|master)"
                                        )));
                                    }
                                }

                                if let Some(model_val) = args.get("model") {
                                    if model_val.is_null() {
                                        profile.model = None;
                                    } else if let Some(m) = model_val.as_str() {
                                        let trimmed = m.trim();
                                        profile.model =
                                            (!trimmed.is_empty()).then(|| trimmed.to_string());
                                    }
                                }

                                if let Some(en) = args.get("enabled").and_then(|v| v.as_bool()) {
                                    profile.enabled = en;
                                }

                                profile.access = LeaseAccess::ReadOnly;
                                profile.context_policy = ContextPolicy::Strict;
                                profile.updated_at = chrono::Utc::now();

                                match reg.upsert_agent_profile(profile).await {
                                    Ok(saved) => {
                                        if existing_local.is_some()
                                            && pid.as_str() != GLOBAL_AGENT_SCOPE
                                            && let Err(e) = reg
                                                .delete_agent_profile(&pid, &canonical_id)
                                                .await
                                        {
                                            return Ok(ToolOutput::error(format!(
                                                "manage_agent_profile upsert saved global profile `{canonical_id}` but failed removing legacy project-local copy on `{pid}`: {e}"
                                            )));
                                        }
                                        let tools_label = if saved.allowed_tools.is_empty() {
                                            "default local read-only".to_string()
                                        } else {
                                            saved.allowed_tools.join(", ")
                                        };
                                        let harness_label = saved
                                            .effective_harness()
                                            .map(|h| h.as_str())
                                            .unwrap_or("native");
                                        let model_label = saved
                                            .effective_harness()
                                            .map(|h| saved.effective_model_for_harness(h))
                                            .or_else(|| saved.model.clone())
                                            .unwrap_or_else(|| "default".to_string());
                                        Ok(ToolOutput::text(format!(
                                            "Saved read-only Agent Hall profile `{}` ({}) [harness={harness_label} | model={model_label} | tools=[{tools_label}] | enabled={}]. You can now run it via `invoke_agent(profile_id=\"{}\", ...)` or arm a recurring schedule via `schedule_task(action=\"create\", target_kind=\"run_agent\", target_agent_id=\"{}\", interval_secs=...)`.",
                                            saved.id,
                                            saved.name,
                                            saved.enabled,
                                            saved.id,
                                            saved.id,
                                        )))
                                    }
                                    Err(e) => Ok(ToolOutput::error(format!(
                                        "manage_agent_profile upsert failed: {e}"
                                    ))),
                                }
                            }
                            other => Ok(ToolOutput::error(format!(
                                "unsupported manage_agent_profile action '{other}' (expected upsert|list|pause|resume|delete)"
                            ))),
                        }
                    }
                },
            );
        }

        if tool_scope.includes(ProjectManagerTool::ScheduleTask) {
            let reg = registry.clone();
            let pid = project_id.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ScheduleTask,
                    json!({
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["create", "list", "cancel", "ask_question"],
                                "description": "Create a one-shot or recurring task on the Global Scheduler, list scheduled tasks for this project, cancel one by task_id, or schedule a user-facing asking question (`ask_question`) whose reply deterministically re-routes back to this PM."
                            },
                            "task_id": {
                                "type": ["string", "null"],
                                "description": "Existing scheduled task ID (required when action='cancel')."
                            },
                            "title": {
                                "type": ["string", "null"],
                                "description": "Concise title for the scheduled task (required when action='create' or 'ask_question')."
                            },
                            "prompt": {
                                "type": ["string", "null"],
                                "description": "Full self-contained instruction delivered when the schedule fires (required when action='create'; optional for 'ask_question' if `question` is set)."
                            },
                            "target_kind": {
                                "type": ["string", "null"],
                                "enum": ["ping_project", "run_agent", "ask_question", null],
                                "description": "Optional explicit target kind when action='create' (defaults to 'run_agent' if target_agent_id is set, else 'ping_project'). Use 'run_agent' with `target_agent_id` for ANY Shared Agent Hall profile (including 'human-trier', 'videographer', or any specialist)."
                            },
                            "after_secs": {
                                "type": ["integer", "null"],
                                "description": "One-shot delay in seconds from now (mutually exclusive with interval_secs; defaults to 1s for action='ask_question' if omitted)."
                            },
                            "interval_secs": {
                                "type": ["integer", "null"],
                                "description": "Recurring interval in seconds (mutually exclusive with after_secs)."
                            },
                            "target_agent_id": {
                                "type": ["string", "null"],
                                "description": "Shared Agent Hall profile_id (e.g. 'human-trier', 'videographer', 'drift-watch') that the Global Scheduler should wake with your context & references. ALWAYS set this when targeting any Agent Hall profile; omit only for PingProject or AskQuestion."
                            },
                            "question": {
                                "type": ["string", "null"],
                                "description": "Concrete question to ask the user in Chat when action='ask_question' or target_kind='ask_question'. Replies deterministically re-route back to this Project Manager."
                            },
                            "context_summary": {
                                "type": ["string", "null"],
                                "description": "Compact context summary carried on a scheduled asking question (e.g. what Human Trier just observed) so both Chat and your follow-up turn have full context."
                            },
                            "choices": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional concise choices presented with a scheduled asking question."
                            },
                            "target_url": {
                                "type": ["string", "null"],
                                "description": "Optional starting URL for a scheduled `run_agent` wake (used by Human Trier and Artifact Producer profiles)."
                            },
                            "launch_hint": {
                                "type": ["string", "null"],
                                "description": "Optional launch/run command hint for a scheduled `run_agent` wake."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Optional target cluster node label/ID for a scheduled `run_agent` wake."
                            },
                            "required_harness": {
                                "type": ["string", "null"],
                                "enum": ["pi", "codex", "claude", "agy", "master", null],
                                "description": "Optional hard builder harness constraint when this task fires (PM MUST oblige)."
                            },
                            "required_model": {
                                "type": ["string", "null"],
                                "description": "Optional hard model constraint when this task fires (PM MUST oblige)."
                            },
                            "skills": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional skill names to carry onto the scheduled run."
                            },
                            "access": {
                                "type": ["string", "null"],
                                "enum": ["read_write", "read_only", null],
                                "description": "Optional access mode requested when this task fires."
                            }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let reg = reg.clone();
                    let pid = pid.clone();
                    async move {
                        let action = args["action"].as_str().unwrap_or("").trim();
                        match action {
                            "list" => match reg.list_scheduled_tasks(Some(&pid)).await {
                                Ok(tasks) if tasks.is_empty() => Ok(ToolOutput::text(format!(
                                    "No scheduled tasks registered on the Global Scheduler for `{pid}`."
                                ))),
                                Ok(tasks) => {
                                    let lines: Vec<String> = tasks
                                        .iter()
                                        .map(|t| {
                                            let cadence = match t.schedule {
                                                anvil_projects::ScheduleKind::OneShot { run_at } => {
                                                    format!("one_shot @ {}", run_at.to_rfc3339())
                                                }
                                                anvil_projects::ScheduleKind::Interval {
                                                    interval_secs,
                                                    next_run_at,
                                                } => format!(
                                                    "every {interval_secs}s (next {})",
                                                    next_run_at.to_rfc3339()
                                                ),
                                            };
                                            let tgt = match &t.target {
                                                ScheduleTarget::PingProject => "ping_project".to_string(),
                                                ScheduleTarget::RunAgent {
                                                    profile_id,
                                                    target_url,
                                                    ..
                                                } => match target_url.as_deref() {
                                                    Some(u) if !u.is_empty() => format!("agent:{profile_id} ({u})"),
                                                    _ => format!("agent:{profile_id}"),
                                                },
                                                ScheduleTarget::AskProjectQuestion { question, .. } => {
                                                    format!("ask_question:{}", truncate_str(question, 42))
                                                }
                                                ScheduleTarget::RunSystemOps { target_node } => {
                                                    match target_node.as_deref() {
                                                        Some(n) if !n.is_empty() => format!("system_ops:{n}"),
                                                        _ => "system_ops".to_string(),
                                                    }
                                                }
                                            };
                                            let scope_tag = if t.is_global() {
                                                " [GLOBAL *]"
                                            } else {
                                                ""
                                            };
                                            format!(
                                                "- {} [{}{scope_tag}] \"{}\" ({cadence} | target={tgt} | harness={} | model={} | fires={})",
                                                t.id,
                                                if t.enabled { "enabled" } else { "done/disabled" },
                                                t.title,
                                                t.required_harness.as_deref().unwrap_or("any"),
                                                t.required_model.as_deref().unwrap_or("default"),
                                                t.fire_count
                                            )
                                        })
                                        .collect();
                                    Ok(ToolOutput::text(format!(
                                        "Global Scheduler tasks for `{pid}` ({}):\n{}",
                                        tasks.len(),
                                        lines.join("\n")
                                    )))
                                }
                                Err(e) => Ok(ToolOutput::error(format!("schedule_task list failed: {e}"))),
                            },
                            "cancel" => {
                                let tid = args["task_id"].as_str().unwrap_or("").trim().to_string();
                                if tid.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "schedule_task(action='cancel') requires `task_id`",
                                    ));
                                }
                                if let Ok(Some(existing)) = reg.get_scheduled_task(&tid).await
                                    && (existing.is_global() || existing.is_system_ops())
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "scheduled task `{tid}` is a global or System Ops cluster schedule and cannot be cancelled from a single project (`{pid}`); manage it via System Ops or the Studio Global Scheduler panel."
                                    )));
                                }
                                match reg.delete_scheduled_task(&tid).await {
                                    Ok(true) => Ok(ToolOutput::text(format!(
                                        "Cancelled Global Scheduler task `{tid}` for `{pid}`."
                                    ))),
                                    Ok(false) => Ok(ToolOutput::error(format!(
                                        "scheduled task `{tid}` not found"
                                    ))),
                                    Err(e) => Ok(ToolOutput::error(format!(
                                        "schedule_task cancel failed: {e}"
                                    ))),
                                }
                            }
                            "create" | "ask_question" => {
                                let target_kind = args["target_kind"]
                                    .as_str()
                                    .map(str::trim)
                                    .map(str::to_ascii_lowercase)
                                    .unwrap_or_default();
                                if !target_kind.is_empty()
                                    && !matches!(
                                        target_kind.as_str(),
                                        "ping_project" | "run_agent" | "ask_question"
                                    )
                                {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported schedule_task target_kind `{target_kind}` (expected ping_project|run_agent|ask_question)"
                                    )));
                                }
                                let is_ask_question = action == "ask_question"
                                    || target_kind == "ask_question";

                                let raw_question = args["question"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string);
                                let raw_prompt = args["prompt"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string);
                                let prompt = raw_prompt
                                    .clone()
                                    .or_else(|| raw_question.clone())
                                    .unwrap_or_default();
                                let title = args["title"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToString::to_string)
                                    .unwrap_or_else(|| {
                                        if is_ask_question {
                                            format!("Question for {}", pid)
                                        } else {
                                            String::new()
                                        }
                                    });
                                if title.is_empty() || prompt.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "schedule_task requires non-empty `title` and `prompt` (or `question` for action='ask_question')",
                                    ));
                                }

                                let after_secs = args["after_secs"].as_u64();
                                let interval_secs = args["interval_secs"].as_u64();
                                let (effective_after, effective_interval) =
                                    if is_ask_question && after_secs.is_none() && interval_secs.is_none() {
                                        // Allow immediate/1s scheduled asking question when delay omitted.
                                        (Some(1), None)
                                    } else {
                                        (after_secs, interval_secs)
                                    };
                                if effective_after.is_some() == effective_interval.is_some() {
                                    return Ok(ToolOutput::error(
                                        "provide EXACTLY ONE of `after_secs` (one-shot) or `interval_secs` (recurring)",
                                    ));
                                }

                                let target = if is_ask_question {
                                    let q_text = raw_question.unwrap_or_else(|| prompt.clone());
                                    let context_summary = args["context_summary"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    let choices: Vec<String> = args["choices"]
                                        .as_array()
                                        .map(|arr| {
                                            arr.iter()
                                                .filter_map(|v| v.as_str().map(str::trim))
                                                .filter(|s| !s.is_empty())
                                                .map(ToString::to_string)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    ScheduleTarget::AskProjectQuestion {
                                        question: q_text,
                                        context_summary,
                                        choices,
                                    }
                                } else {
                                    let target_url = args["target_url"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    let launch_hint = args["launch_hint"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    let target_node = args["target_node"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    match args["target_agent_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        Some(raw_aid) => {
                                            let profile_id = if raw_aid.eq_ignore_ascii_case("human_trier") {
                                                anvil_projects::BUILTIN_HUMAN_TRIER_PROFILE_ID.to_string()
                                            } else {
                                                raw_aid.to_string()
                                            };
                                            let profile = match reg.get_agent_profile(&pid, &profile_id).await {
                                                Ok(Some(p)) => p,
                                                Ok(None) => {
                                                    return Ok(ToolOutput::error(format!(
                                                        "schedule_task(target_kind='run_agent'): agent profile `{profile_id}` not found on `{pid}`"
                                                    )));
                                                }
                                                Err(err) => {
                                                    return Ok(ToolOutput::error(format!(
                                                        "schedule_task failed looking up agent profile `{profile_id}`: {err}"
                                                    )));
                                                }
                                            };
                                            if !profile.enabled {
                                                return Ok(ToolOutput::error(format!(
                                                    "schedule_task(target_kind='run_agent'): agent profile `{}` is currently disabled",
                                                    profile.id
                                                )));
                                            }
                                            match reg.get_project(&pid).await {
                                                Ok(Some(proj))
                                                    if proj.properties.is_agent_disabled(&profile.id) =>
                                                {
                                                    return Ok(ToolOutput::error(format!(
                                                        "schedule_task(target_kind='run_agent'): agent profile `{}` is disabled for project `{pid}` in per-project tuning",
                                                        profile.id
                                                    )));
                                                }
                                                Ok(_) => {}
                                                Err(err) => {
                                                    return Ok(ToolOutput::error(format!(
                                                        "schedule_task failed looking up project `{pid}`: {err}"
                                                    )));
                                                }
                                            }
                                            ScheduleTarget::RunAgent {
                                                profile_id: profile.id,
                                                target_url,
                                                launch_hint,
                                                target_node,
                                            }
                                        }
                                        None if target_kind == "run_agent" => {
                                            return Ok(ToolOutput::error(
                                                "schedule_task(target_kind='run_agent') requires `target_agent_id`",
                                            ));
                                        }
                                        None => ScheduleTarget::PingProject,
                                    }
                                };

                                let parsed_required_harness = match args["required_harness"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(raw) => {
                                        if matches!(target, ScheduleTarget::RunAgent { .. }) {
                                            match crate::specialist::SpecialistHarnessOverride::parse_loose(raw) {
                                                Some(parsed) => Some(parsed.as_str().to_string()),
                                                None => {
                                                    return Ok(ToolOutput::error(format!(
                                                        "unsupported schedule_task required_harness `{raw}` (expected native|pi|codex|claude|agy|master)"
                                                    )));
                                                }
                                            }
                                        } else {
                                            match HarnessKind::parse_loose(raw) {
                                                Some(parsed) => Some(parsed.as_str().to_string()),
                                                None => {
                                                    return Ok(ToolOutput::error(format!(
                                                        "unsupported schedule_task required_harness `{raw}` (expected pi|codex|claude|agy|master)"
                                                    )));
                                                }
                                            }
                                        }
                                    }
                                    None => None,
                                };
                                let parsed_access = match args["access"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(raw) => match LeaseAccess::parse_loose(raw) {
                                        Some(acc) => Some(acc),
                                        None => {
                                            return Ok(ToolOutput::error(format!(
                                                "unsupported schedule_task access `{raw}` (expected read_write|read_only)"
                                            )));
                                        }
                                    },
                                    None => None,
                                };

                                let mut task = if let Some(secs) = effective_after {
                                    ScheduledTask::new_one_shot(
                                        pid.clone(),
                                        title,
                                        prompt,
                                        secs,
                                        target,
                                    )
                                } else {
                                    ScheduledTask::new_interval(
                                        pid.clone(),
                                        title,
                                        prompt,
                                        effective_interval.unwrap_or(60),
                                        target,
                                    )
                                };
                                task.required_harness = parsed_required_harness;
                                task.required_model = args["required_model"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                task.skills = args["skills"]
                                    .as_array()
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|v| v.as_str().map(str::trim))
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                task.access = parsed_access;

                                match reg.upsert_scheduled_task(task).await {
                                    Ok(saved) => Ok(ToolOutput::text(format!(
                                        "Scheduled `{}` on Global Scheduler for `{pid}`: \"{}\" (next_run={}, target={}, harness={}, model={})",
                                        saved.id,
                                        saved.title,
                                        saved.next_run_at().to_rfc3339(),
                                        match &saved.target {
                                            ScheduleTarget::PingProject => "ping_project",
                                            ScheduleTarget::RunAgent { .. } => "run_agent",
                                            ScheduleTarget::AskProjectQuestion { .. } => "ask_question",
                                            ScheduleTarget::RunSystemOps { .. } => "run_system_ops",
                                        },
                                        saved.required_harness.as_deref().unwrap_or("any"),
                                        saved.required_model.as_deref().unwrap_or("default"),
                                    ))),
                                    Err(e) => Ok(ToolOutput::error(format!(
                                        "schedule_task create failed: {e}"
                                    ))),
                                }
                            }
                            other => Ok(ToolOutput::error(format!(
                                "unsupported schedule_task action '{other}' (expected create|list|cancel|ask_question)"
                            ))),
                        }
                    }
                },
            );
        }

        {
            let pid = project_id.clone();
            let ops_port = self.system_ops.clone();
            let ev_tx = events.clone();
            let ops_count = Arc::clone(&ops_consults_in_run);
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ConsultSystemOps,
                    json!({
                        "type": "object",
                        "properties": {
                            "topic": {
                                "type": ["string", "null"],
                                "description": "Short ops topic such as 'host_env', 'toolchain_setup', 'peer_connect', or 'cluster_debug'."
                            },
                            "target_node": {
                                "type": ["string", "null"],
                                "description": "Target machine label or node_id (e.g. 'archlinux', 'ubuntu-wsl', 'all')."
                            },
                            "directive": {
                                "type": "string",
                                "description": "Self-contained ops request describing what System Ops should inspect, fix, or verify on the target node before you proceed."
                            },
                            "delivery_mode": {
                                "type": ["string", "null"],
                                "enum": ["sync", "async_packet", "packet", null],
                                "description": "'async_packet' (RECOMMENDED for package/toolchain installs or multi-step host provisioning) schedules an asynchronous ops packet whose return report docks back into this project's PM Inbox Queue automatically; 'sync' (default) waits for quick (<30s) probes/checks in this same turn."
                            }
                        },
                        "required": ["directive"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let pid = pid.clone();
                    let ops_port = ops_port.clone();
                    let ev_tx = ev_tx.clone();
                    let ops_count = Arc::clone(&ops_count);
                    async move {
                        let directive = args["directive"].as_str().unwrap_or("").trim().to_string();
                        if directive.is_empty() {
                            return Ok(ToolOutput::error(
                                "missing required non-empty argument 'directive'",
                            ));
                        }
                        let prior = ops_count.fetch_add(1, Ordering::SeqCst);
                        if prior >= MAX_SYSTEM_OPS_CONSULTS_PER_RUN {
                            return Ok(ToolOutput::error(format!(
                                "consult_system_ops call limit ({MAX_SYSTEM_OPS_CONSULTS_PER_RUN} per PM run) reached; act on the prior System Ops report or escalate concisely to the user"
                            )));
                        }
                        let Some(port) = ops_port else {
                            return Ok(ToolOutput::error(
                                "System Ops delegation bridge is not attached on this standalone organizer",
                            ));
                        };
                        let topic = args["topic"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("host_env")
                            .to_string();
                        let target_node = args["target_node"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let raw_mode = args["delivery_mode"]
                            .as_str()
                            .map(str::trim)
                            .unwrap_or("sync")
                            .to_ascii_lowercase();
                        let delivery_mode = if raw_mode == "async_packet" || raw_mode == "packet" {
                            "async_packet".to_string()
                        } else {
                            "sync".to_string()
                        };

                        let req = ProjectSystemOpsRequest {
                            project_id: pid.clone(),
                            topic,
                            target_node: target_node.clone(),
                            directive,
                            delivery_mode,
                        };
                        match port.consult_system_ops(req, &ev_tx).await {
                            Ok(report) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&json!({
                                    "ok": true,
                                    "packet_id": report.packet_id,
                                    "dispatched_async": report.dispatched_async,
                                    "target_node": target_node,
                                    "model": report.model,
                                    "tool_calls_executed": report.tool_calls_executed,
                                    "summary": report.summary,
                                }))
                                .unwrap_or(report.summary),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "consult_system_ops failed: {err}"
                            ))),
                        }
                    }
                },
            );
        }

        // --- 2e. Builder Mid-Turn Question Triage (`resolve_builder_question`) ---
        if tool_scope.includes(ProjectManagerTool::ResolveBuilderQuestion) {
            let pid = project_id.clone();
            let bq_port = self.builder_questions.clone();
            let active_dest = active_chat_dest.clone();
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::ResolveBuilderQuestion,
                    json!({
                        "type": "object",
                        "properties": {
                            "request_id": {
                                "type": "string",
                                "description": "Exact pending builder question request_id from the BuilderQuestionRequested trigger."
                            },
                            "action": {
                                "type": "string",
                                "enum": ["answer", "proxy_to_user", "cancel"],
                                "description": "'answer' to unblock the builder directly using authoritative KB/stack/user context; 'proxy_to_user' to surface the builder's exact structured multi-choice card to the user in Chat; 'cancel' to dismiss a superseded question."
                            },
                            "answers": {
                                "type": ["array", "null"],
                                "description": "Required when action='answer': list of { question_id, answers: string[] } matching each question in the builder's prompt.",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "question_id": { "type": "string" },
                                        "answers": {
                                            "type": "array",
                                            "items": { "type": "string" }
                                        }
                                    },
                                    "required": ["question_id", "answers"],
                                    "additionalProperties": false
                                }
                            },
                            "rationale": {
                                "type": ["string", "null"],
                                "description": "Concise explanation of why the PM had enough context to answer directly (recorded in audit log when action='answer')."
                            },
                            "user_note": {
                                "type": ["string", "null"],
                                "description": "Optional crisp 1-sentence framing shown above the proxied multi-choice card in Chat when action='proxy_to_user'."
                            },
                            "reason": {
                                "type": ["string", "null"],
                                "description": "Optional cancellation reason when action='cancel'."
                            }
                        },
                        "required": ["request_id", "action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let pid = pid.clone();
                    let bq_port = bq_port.clone();
                    let active_dest = active_dest.clone();
                    async move {
                        let Some(port) = bq_port else {
                            return Ok(ToolOutput::error(
                                "resolve_builder_question is not wired on this runtime",
                            ));
                        };
                        let req_id = args["request_id"].as_str().unwrap_or("").trim().to_string();
                        if req_id.is_empty() {
                            return Ok(ToolOutput::error("request_id must not be empty"));
                        }
                        let action_str = args["action"].as_str().unwrap_or("").trim();
                        let action = match action_str {
                            "answer" => {
                                let answers: Vec<ProjectBuilderQuestionAnswer> = args["answers"]
                                    .as_array()
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|item| {
                                                let qid = item
                                                    .get("question_id")
                                                    .and_then(|v| v.as_str())
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())?
                                                    .to_string();
                                                let vals: Vec<String> = item
                                                    .get("answers")
                                                    .and_then(|v| v.as_array())
                                                    .map(|vs| {
                                                        vs.iter()
                                                            .filter_map(|x| x.as_str())
                                                            .map(str::trim)
                                                            .filter(|s| !s.is_empty())
                                                            .map(str::to_string)
                                                            .collect()
                                                    })
                                                    .unwrap_or_default();
                                                if vals.is_empty() {
                                                    None
                                                } else {
                                                    Some(ProjectBuilderQuestionAnswer {
                                                        question_id: qid,
                                                        answers: vals,
                                                    })
                                                }
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if answers.is_empty() {
                                    return Ok(ToolOutput::error(
                                        "action='answer' requires non-empty `answers` array with `{ question_id, answers }`",
                                    ));
                                }
                                let rationale = args["rationale"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                ProjectBuilderQuestionAction::Answer { answers, rationale }
                            }
                            "proxy_to_user" => {
                                let user_note = args["user_note"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                ProjectBuilderQuestionAction::ProxyToUser {
                                    user_note,
                                    destination: active_dest,
                                }
                            }
                            "cancel" => {
                                let reason = args["reason"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                ProjectBuilderQuestionAction::Cancel { reason }
                            }
                            other => {
                                return Ok(ToolOutput::error(format!(
                                    "unknown action '{other}' (expected answer|proxy_to_user|cancel)"
                                )));
                            }
                        };
                        match port.resolve_builder_question(&pid, &req_id, action).await {
                            Ok(msg) => Ok(ToolOutput::text(msg)),
                            Err(e) => Ok(ToolOutput::error(format!(
                                "resolve_builder_question failed: {e}"
                            ))),
                        }
                    }
                },
            );
        }

        // --- 3. Worker-backed Property + Builder Feeder Tools (active when WorkerRegistry is wired) ---
        if let Some(workers) = self.workers.clone() {
            {
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::SyncPathBetweenNodes,
                        json!({
                            "type": "object",
                            "properties": {
                                "source_node": {
                                    "type": "string",
                                    "description": "Source cluster node label or ID (e.g. 'local', 'ubuntu-wsl', 'archlinux')"
                                },
                                "source_path": {
                                    "type": "string",
                                    "description": "Absolute path to a git repository, directory, or single file on source_node"
                                },
                                "target_node": {
                                    "type": "string",
                                    "description": "Destination cluster node label or ID (e.g. 'archlinux', 'ubuntu-wsl', 'mac-studio')"
                                },
                                "target_path": {
                                    "type": "string",
                                    "description": "Destination path on target_node where the repo, directory, or file should be placed"
                                },
                                "exclude_build_artifacts": {
                                    "type": ["boolean", "null"],
                                    "description": "When copying non-git directories, skip heavy build/cache dirs like target/ and node_modules/ (default true)"
                                }
                            },
                            "required": ["source_node", "source_path", "target_node", "target_path"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let w = w.clone();
                        async move {
                            let source_node = args["source_node"].as_str().unwrap_or("").trim();
                            let source_path = args["source_path"].as_str().unwrap_or("").trim();
                            let target_node = args["target_node"].as_str().unwrap_or("").trim();
                            let target_path = args["target_path"].as_str().unwrap_or("").trim();
                            if source_node.is_empty()
                                || source_path.is_empty()
                                || target_node.is_empty()
                                || target_path.is_empty()
                            {
                                return Ok(ToolOutput::error(
                                    "source_node, source_path, target_node, and target_path are all required non-empty strings",
                                ));
                            }
                            let exclude_build_artifacts = args["exclude_build_artifacts"]
                                .as_bool()
                                .unwrap_or(true);
                            match w
                                .sync_path_between_nodes(
                                    &WorkerId::new(source_node),
                                    source_path,
                                    &WorkerId::new(target_node),
                                    target_path,
                                    exclude_build_artifacts,
                                )
                                .await
                            {
                                Ok(report) => Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&report)
                                        .unwrap_or_else(|_| "{}".into()),
                                )),
                                Err(err) => Ok(ToolOutput::error(format!(
                                    "sync_path_between_nodes failed: {err}"
                                ))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::BindWorkspace) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::BindWorkspace,
                        json!({
                            "type": "object",
                            "properties": {
                                "worker_id": { "type": "string", "description": "Worker machine ID (use 'local' for this host)" },
                                "path": { "type": "string", "description": "Explicit filesystem path on that worker" }
                            },
                            "required": ["worker_id", "path"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let worker_id = WorkerId::new(
                                args["worker_id"].as_str().unwrap_or("local").to_string(),
                            );
                            let path = args["path"].as_str().unwrap_or("").trim().to_string();
                            if path.is_empty() {
                                return Ok(ToolOutput::error("workspace path must not be empty"));
                            }
                            let harness = reg
                                .get_project(&pid)
                                .await
                                .ok()
                                .flatten()
                                .map(|p| p.properties.preferred_harness)
                                .unwrap_or_default();
                            let check = match w.verify_workspace(&worker_id, harness, &path).await {
                                Ok(c) => c,
                                Err(e) => return Ok(ToolOutput::error(format!("verify_workspace failed: {e}"))),
                            };
                            if !check.exists {
                                return Ok(ToolOutput::error(format!(
                                    "path `{path}` does not exist on worker `{worker_id}` (use init_git_workspace if you want to create & git init it)"
                                )));
                            }
                            let mut binding = WorkspaceBinding::on_worker(worker_id, path)
                                .with_git_verified(check.is_git_repo);
                            if let Some(b) = check.default_branch {
                                binding = binding.with_branch(b);
                            }
                            if let Some(r) = check.git_remote {
                                binding = binding.with_remote(r);
                            }
                            match reg.bind_workspace(&pid, binding.clone()).await {
                                Ok(_) => {
                                    // Discover read-only external sessions in the newly bound workspace.
                                    if let Ok(ext_list) = w
                                        .discover_external_sessions(&pid, &binding, harness, 4)
                                        .await
                                    {
                                        for ext in ext_list {
                                            let mut t = TrackedThread::new_external(
                                                format!("ext-{}", ext.session_id),
                                                pid.clone(),
                                                ext.worker_id,
                                                ext.harness_kind,
                                                ext.session_ref,
                                                ext.model,
                                            );
                                            t.cursor = ext.cursor;
                                            t.rolling_summary = ext.summary;
                                            t.updated_at = ext.updated_at;
                                            let _ = reg.upsert_thread(t).await;
                                        }
                                    }
                                    Ok(ToolOutput::text(format!(
                                        "Bound {pid} workspace to {}",
                                        binding.compact_label()
                                    )))
                                }
                                Err(e) => Ok(ToolOutput::error(format!("bind_workspace failed: {e}"))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::InitGitWorkspace) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::InitGitWorkspace,
                        json!({
                            "type": "object",
                            "properties": {
                                "worker_id": { "type": "string", "description": "Target worker ID or host label ('auto' for capability-aware placement, 'local', or a connected peer label such as 'archlinux' or 'mac-studio')" },
                                "path": { "type": ["string", "null"], "description": "Optional explicit path; pass null to use Anvil's safe isolated scratch workspace for this project" }
                            },
                            "required": ["worker_id"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let raw_wid = args["worker_id"].as_str().unwrap_or("auto").trim();
                            let proj_opt = reg.get_project(&pid).await.ok().flatten();
                            let worker_id = if raw_wid.is_empty()
                                || raw_wid.eq_ignore_ascii_case("auto")
                            {
                                let hosts = w.list_worker_hosts().await;
                                let nodes: Vec<_> = hosts
                                    .iter()
                                    .map(|h| {
                                        h.to_cluster_node_summary(if h.is_local {
                                            "leader"
                                        } else {
                                            "follower"
                                        })
                                    })
                                    .collect();
                                let hint = proj_opt
                                    .as_ref()
                                    .map(|p| format!("{} {}", p.name, p.summary))
                                    .unwrap_or_default();
                                match resolve_node_placement(&nodes, None, &hint) {
                                    NodePlacementDecision::AutoMatched { node, .. }
                                    | NodePlacementDecision::AutoDefault { node }
                                    | NodePlacementDecision::Explicit { node, .. } => {
                                        WorkerId::new(node.node_id)
                                    }
                                    NodePlacementDecision::UnsatisfiedRequirement {
                                        reason, ..
                                    } => {
                                        return Ok(ToolOutput::error(format!(
                                            "Cannot auto-initialize workspace: {reason}"
                                        )));
                                    }
                                }
                            } else {
                                WorkerId::new(raw_wid.to_string())
                            };
                            let explicit_path = args["path"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            let path = match explicit_path {
                                Some(p) => p,
                                None if w.is_local_worker(&worker_id).await => {
                                    w.scratch_workspace_path(&pid)
                                }
                                None => format!("{REMOTE_SCRATCH_PREFIX}{}", pid.as_str()),
                            };
                            let harness = proj_opt
                                .map(|p| p.properties.preferred_harness)
                                .unwrap_or_default();
                            match w.init_git_workspace(&worker_id, harness, &path).await {
                                Ok(mut binding) => {
                                    if binding.worker_id.is_local() {
                                        if let Some(local_host) =
                                            w.list_worker_hosts().await.into_iter().find(|h| h.is_local)
                                        {
                                            binding.worker_id = local_host.worker_id;
                                        }
                                    }
                                    match reg.bind_workspace(&pid, binding.clone()).await {
                                        Ok(_) => Ok(ToolOutput::text(format!(
                                            "Initialized and bound git workspace on {pid}: {}",
                                            binding.compact_label()
                                        ))),
                                        Err(e) => Ok(ToolOutput::error(format!("bind failed: {e}"))),
                                    }
                                }
                                Err(e) => Ok(ToolOutput::error(format!("init_git_workspace failed: {e}"))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::WriteKbDoc) {
                let reg = registry.clone();
                let pid = project_id.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::WriteKbDoc,
                        json!({
                            "type": "object",
                            "properties": {
                                "slug": { "type": "string", "description": "Document slug without .md extension (e.g. 'adr-001-persistence', 'api-events-sse')." },
                                "title": { "type": "string", "description": "Human-readable document title." },
                                "content": { "type": "string", "description": "Full Markdown document body to store in the project Knowledge Base." }
                            },
                            "required": ["slug", "title", "content"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        async move {
                            let slug = args["slug"].as_str().unwrap_or("").trim();
                            let title = args["title"].as_str().unwrap_or("").trim();
                            let content = args["content"].as_str().unwrap_or("");
                            if slug.is_empty() || title.is_empty() || content.trim().is_empty() {
                                return Ok(ToolOutput::error(
                                    "write_kb_doc requires non-empty `slug`, `title`, and `content`",
                                ));
                            }
                            if anvil_projects::is_reserved_product_spec_kb_slug(slug) {
                                return Ok(ToolOutput::error(
                                    "KB slug `product-spec` is reserved for the operator-owned Product Spec (`docs/PRODUCT_SPEC.md`). Never overwrite it directly; use `manage_product_spec(action=\"record_settled_decision\", prompt_id=...)` to record verified operator Question Card answers or `manage_product_spec(action=\"propose_amendment\", ...)` to request 1-click Inbox approval.",
                                ));
                            }
                            match reg.write_kb(&pid, slug, title, content).await {
                                Ok(doc) => Ok(ToolOutput::text(format!(
                                    "Saved KB document `{}` (`{}.md`, {} chars) for project `{pid}`.",
                                    doc.title,
                                    doc.slug,
                                    doc.content.chars().count()
                                ))),
                                Err(e) => Ok(ToolOutput::error(format!("write_kb_doc failed: {e}"))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::SetBuilderHarness) {
                let reg = registry.clone();
                let pid = project_id.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::SetBuilderHarness,
                        json!({
                            "type": "object",
                            "properties": {
                                "harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "Permanent default coding harness (or temporary override target when `temporary_ttl_mins` is set; omit/null to keep current harness and only update lock/tier policy)." },
                                "model": { "type": ["string", "null"], "description": "Optional model override with optional `:<effort>` suffix; null uses harness default (e.g. google-ai-ultra/gemini-4-neon for pi, claude-opus-5-6:xhigh for claude, gpt-6.3-astra:xhigh for codex, gemini-4-neon-xhigh for agy, or 'agy:gemini-4-neon-xhigh -> codex:gpt-6.3-astra:xhigh' for master)" },
                                "strict_model_lock": { "type": ["boolean", "null"], "description": "Set true to hard-enforce exact coding-model/harness match across read-write coding dispatches, or false to allow lateral rotation across harnesses (respecting `coding_min_tier`)." },
                                "coding_min_tier": { "type": ["string", "null"], "enum": ["frontier_xhigh", "frontier_high", "balanced", "fast_router", "none", null], "description": "Minimum intelligence tier floor for read-write coding dispatches (e.g. `frontier_xhigh` when operator says 'unlock it, keep code on xhigh'). Pass `none` to clear." },
                                "non_coding_flexible": { "type": ["boolean", "null"], "description": "When true (default), read-only research, reviews, QA triers, and specialists may use any verified model/tier that makes sense." },
                                "temporary_ttl_mins": { "type": ["integer", "null"], "minimum": 1, "maximum": 10080, "description": "When set, installs a timed TemporaryModelOverride for this many minutes without mutating permanent preferred_harness/preferred_model or strict_model_lock." },
                                "revert_on_pool_reset": { "type": ["string", "null"], "description": "Optional quota pool name (e.g. `google-ai-ultra`) that reverts a temporary override early once its weekly headroom recovers >= 60%." },
                                "temporary_reason": { "type": ["string", "null"], "description": "Short rationale recorded on a temporary override." },
                                "clear_temporary_override": { "type": ["boolean", "null"], "description": "Set true to immediately clear any active TemporaryModelOverride and snap back to permanent baseline." }
                            },
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        async move {
                            let raw_h = args["harness"].as_str().map(str::trim).filter(|s| !s.is_empty());
                            let parsed_harness = match raw_h {
                                Some(h) => match HarnessKind::parse_loose(h) {
                                    Some(kind) => Some(kind),
                                    None => {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported builder harness '{h}' (supported: pi, codex, claude, agy, master)"
                                        )));
                                    }
                                },
                                None => None,
                            };
                            let model = args["model"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            if parsed_harness.is_some_and(|h| h.is_master())
                                && let Some(ref raw_spec) = model
                                && let Err(err) = MasterHarnessSpec::parse(raw_spec)
                            {
                                return Ok(ToolOutput::error(format!(
                                    "invalid master harness spec `{raw_spec}`: {err}"
                                )));
                            }
                            let strict_lock = args["strict_model_lock"].as_bool();
                            let coding_min_tier_update = match args["coding_min_tier"].as_str().map(str::trim) {
                                None => None,
                                Some("") | Some("none") | Some("clear") | Some("any") => Some(None),
                                Some(raw) => match anvil_protocol::ModelIntelligenceTier::parse_loose(raw) {
                                    Some(tier) => Some(Some(tier.as_str().to_string())),
                                    None => {
                                        return Ok(ToolOutput::error(format!(
                                            "unsupported coding_min_tier '{raw}' (use frontier_xhigh, frontier_high, balanced, fast_router, or none)"
                                        )));
                                    }
                                },
                            };
                            let non_coding_flexible = args["non_coding_flexible"].as_bool();
                            let raw_ttl_mins = match args.get("temporary_ttl_mins") {
                                None | Some(Value::Null) => None,
                                Some(v) => match v.as_i64() {
                                    Some(n) if n < 0 => {
                                        return Ok(ToolOutput::error(
                                            "`temporary_ttl_mins` must be >= 1 minute",
                                        ));
                                    }
                                    Some(n) => Some(n as u64),
                                    None => {
                                        return Ok(ToolOutput::error(
                                            "`temporary_ttl_mins` must be a positive integer",
                                        ));
                                    }
                                },
                            };
                            let clear_temp = args["clear_temporary_override"].as_bool().unwrap_or(false);
                            let temporary_ttl_mins = match anvil_protocol::validate_temporary_override_request(
                                raw_ttl_mins,
                                clear_temp,
                            ) {
                                Ok(v) => v,
                                Err(err) => return Ok(ToolOutput::error(err)),
                            };
                            let validated_revert_pool = match anvil_protocol::validate_revert_on_pool_reset(
                                args["revert_on_pool_reset"].as_str(),
                            ) {
                                Ok(pool) => pool,
                                Err(err) => return Ok(ToolOutput::error(err)),
                            };

                            let Some(existing_proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error(format!("project `{pid}` not found")));
                            };
                            if !clear_temp && (parsed_harness.is_some() || model.is_some() || strict_lock == Some(true))
                                && reg.model_routing().blocks(
                                    parsed_harness.unwrap_or(existing_proj.properties.preferred_harness).as_str(),
                                    model.as_deref().unwrap_or(&existing_proj.properties.preferred_model)) {
                                return Ok(ToolOutput::error("Claude cannot be a project-wide builder baseline or temporary override"));
                            }
                            let resulting_floor = anvil_protocol::resolve_effective_coding_min_tier(
                                existing_proj.properties.coding_min_tier.as_deref(),
                                coding_min_tier_update
                                    .as_ref()
                                    .map(|opt| opt.as_deref()),
                            );

                            let mut update = anvil_projects::BuilderPolicyUpdate {
                                harness: None,
                                model: None,
                                strict_model_lock: strict_lock,
                                coding_min_tier: coding_min_tier_update,
                                non_coding_flexible,
                                temporary_model_override: None,
                            };
                            if clear_temp {
                                // Clearing a temporary override MUST only drop `temporary_model_override`
                                // without mutating permanent `preferred_harness`/`preferred_model`.
                                update.temporary_model_override = Some(None);
                            } else if let Some(ttl_mins) = temporary_ttl_mins {
                                let Some(ov_harness) = parsed_harness else {
                                    return Ok(ToolOutput::error(
                                        "temporary_ttl_mins requires `harness` to specify the temporary builder target",
                                    ));
                                };
                                let ov_model = model
                                    .clone()
                                    .unwrap_or_else(|| ov_harness.default_model().to_string());
                                if let Err(floor_err) =
                                    anvil_protocol::validate_coding_model_against_min_tier(
                                        pid.as_str(),
                                        ov_harness.as_str(),
                                        &ov_model,
                                        resulting_floor,
                                    )
                                {
                                    return Ok(ToolOutput::error(floor_err));
                                }
                                let now = chrono::Utc::now();
                                update.temporary_model_override = Some(Some(anvil_projects::TemporaryModelOverride {
                                    harness: ov_harness,
                                    model: ov_model,
                                    reason: args["temporary_reason"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("Project manager temporary builder override")
                                        .to_string(),
                                    created_at: now,
                                    expires_at: now + chrono::Duration::minutes(ttl_mins.min(10_080) as i64),
                                    revert_on_pool_reset: validated_revert_pool,
                                    approved_by: "project_manager".to_string(),
                                }));
                            } else {
                                update.harness = parsed_harness;
                                update.model = model;
                            }
                            match reg.set_preferred_builder_policy(&pid, update).await {
                                Ok(updated) => {
                                    let mut tags = Vec::new();
                                    if updated.properties.strict_model_lock {
                                        tags.push("STRICT_LOCK".to_string());
                                    } else {
                                        tags.push("UNLOCKED".to_string());
                                    }
                                    if let Some(ref floor) = updated.properties.coding_min_tier {
                                        tags.push(format!("coding_min_tier={floor}"));
                                    }
                                    tags.push(format!(
                                        "non_coding={}",
                                        if updated.properties.non_coding_flexible {
                                            "flexible"
                                        } else {
                                            "strict"
                                        }
                                    ));
                                    if let Some(ov) = updated.properties.active_temporary_override(chrono::Utc::now()) {
                                        tags.push(format!(
                                            "temp_override={}/{} until {}",
                                            ov.harness,
                                            ov.model,
                                            ov.expires_at.to_rfc3339()
                                        ));
                                    }
                                    Ok(ToolOutput::text(format!(
                                        "Updated builder policy on {pid}: {} ({}) [{}]. Other running builder threads were preserved undisturbed.",
                                        updated.properties.preferred_harness,
                                        updated.properties.preferred_model,
                                        tags.join(", ")
                                    )))
                                }
                                Err(e) => Ok(ToolOutput::error(format!(
                                    "set_builder_harness failed: {e}"
                                ))),
                            }
                        }
                    },
                );
            }

            {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                let ev_tx = events.clone();
                let default_wid_for_turn = default_target_worker.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::FeedBuilder,
                        json!({
                            "type": "object",
                            "properties": {
                                "work_ids": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "1..N Outside Stack work item IDs (e.g. [\"wi-1\"]) being fed together"
                                },
                                "prompt": { "type": "string", "description": "Clear self-contained coding prompt for the builder harness" },
                                "worker_id": {
                                    "type": ["string", "null"],
                                    "description": "Optional target cluster node label or ID (e.g. 'archlinux', 'mac-studio', 'ubuntu-wsl'). Bound projects are machine-locked by default; omit or pass the bound host unless unlocked for dual-machine work, explicitly specified by the user (`explicit_user_target=true`), or migrating due to disk pressure."
                                },
                                "explicit_user_target": {
                                    "type": ["boolean", "null"],
                                    "description": "Set true ONLY when the human operator explicitly asked to run/move this task on `worker_id` (overrides a locked project's default host)."
                                },
                                "harness": {
                                    "type": ["string", "null"],
                                    "enum": ["pi", "codex", "claude", "agy", "master", null],
                                    "description": "Target builder harness (e.g. 'codex' for Rust backend, 'claude' for Vite UI, 'master' for one harness driving another like Neon -> GPT-6.3 Astra). Defaults to the work item's agent_name or project default."
                                },
                                "model": {
                                    "type": ["string", "null"],
                                    "description": "Optional model override for this builder dispatch"
                                },
                                "role": {
                                    "type": ["string", "null"],
                                    "description": "Optional builder role label (e.g. 'backend', 'ui', 'qa')"
                                },
                                "owned_paths": {
                                    "type": ["array", "null"],
                                    "items": { "type": "string" },
                                    "description": "Disjoint path prefixes/globs owned exclusively by this builder (e.g. ['backend/**', 'docs/API_CONTRACT.md'] or ['frontend/**']). Required for parallel builders on one worktree."
                                },
                                "worktree_path": {
                                    "type": ["string", "null"],
                                    "description": "Optional linked worktree path (or branch name) pinned for this builder"
                                },
                                "access": {
                                    "type": ["string", "null"],
                                    "enum": ["read_write", "read_only", null],
                                    "description": "Lease access mode: 'read_write' (default) or 'read_only' (concurrent-safe native read-only inspection)"
                                },
                                "skills": {
                                    "type": ["array", "null"],
                                    "items": { "type": "string" },
                                    "description": "Optional explicit skill names or paths to compose onto this builder lease"
                                },
                                "context_policy": {
                                    "type": ["string", "null"],
                                    "enum": ["strict", "project_only", "host_default", null],
                                    "description": "Host isolation policy (defaults to project setting / 'strict' clean Anvil-managed mode; 'project_only' adds Anvil-controlled repo root docs; 'host_default' loads host config)"
                                }
                            },
                            "required": ["work_ids", "prompt"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        let ev_tx = ev_tx.clone();
                        let default_wid = default_wid_for_turn.clone();
                        async move {
                            let work_ids: Vec<String> = args["work_ids"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str())
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect()
                                })
                                .unwrap_or_default();
                            let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                            if prompt.is_empty() {
                                return Ok(ToolOutput::error("feed_builder prompt must not be empty"));
                            }
                            let mut target = match parse_dispatch_target_from_args(&args) {
                                Ok(t) => t,
                                Err(msg) => return Ok(ToolOutput::error(msg)),
                            };
                            if let Some(ref adv) = default_wid {
                                if target.worker_id.is_none() {
                                    target.worker_id = Some(adv.worker_id.clone());
                                    if adv.explicit_user_override {
                                        target.explicit_user_override = true;
                                    }
                                    if target.disk_pressure_move_reason.is_none() {
                                        target.disk_pressure_move_reason =
                                            adv.disk_pressure_move_reason.clone();
                                    }
                                } else if target
                                    .worker_id
                                    .as_deref()
                                    .is_some_and(|w| w.eq_ignore_ascii_case(&adv.worker_id))
                                {
                                    if adv.explicit_user_override {
                                        target.explicit_user_override = true;
                                    }
                                    if target.disk_pressure_move_reason.is_none() {
                                        target.disk_pressure_move_reason =
                                            adv.disk_pressure_move_reason.clone();
                                    }
                                }
                            }
                            dispatch_to_builder(&reg, &w, &ev_tx, &pid, DispatchMode::Prompt, work_ids, prompt, target).await
                        }
                    },
                );
            }

            {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                let ev_tx = events.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::QueueFollowUp,
                        json!({
                            "type": "object",
                            "properties": {
                                "work_ids": { "type": "array", "items": { "type": "string" } },
                                "prompt": { "type": "string" },
                                "harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null] }
                            },
                            "required": ["work_ids", "prompt"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        let ev_tx = ev_tx.clone();
                        async move {
                            let work_ids: Vec<String> = args["work_ids"]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str())
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect()
                                })
                                .unwrap_or_default();
                            let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                            if prompt.is_empty() {
                                return Ok(ToolOutput::error("queue_follow_up prompt must not be empty"));
                            }
                            let target = match parse_dispatch_target_from_args(&args) {
                                Ok(t) => t,
                                Err(msg) => return Ok(ToolOutput::error(msg)),
                            };
                            dispatch_to_builder(&reg, &w, &ev_tx, &pid, DispatchMode::FollowUp, work_ids, prompt, target).await
                        }
                    },
                );
            }

            {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                let ev_tx = events.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::SteerBuilder,
                        json!({
                            "type": "object",
                            "properties": {
                                "prompt": { "type": "string", "description": "Urgent redirection message for the active builder" },
                                "reason": { "type": "string", "description": "Why mid-run steering was unavoidable" },
                                "harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "Optional target harness to steer" }
                            },
                            "required": ["prompt", "reason"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        let ev_tx = ev_tx.clone();
                        async move {
                            let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                            if prompt.is_empty() {
                                return Ok(ToolOutput::error("steer_builder prompt must not be empty"));
                            }
                            let target = match parse_dispatch_target_from_args(&args) {
                                Ok(t) => t,
                                Err(msg) => return Ok(ToolOutput::error(msg)),
                            };
                            dispatch_to_builder(&reg, &w, &ev_tx, &pid, DispatchMode::Steer, Vec::new(), prompt, target).await
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::AbortBuilder) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::AbortBuilder,
                        json!({
                            "type": "object",
                            "properties": {
                                "reason": { "type": "string" },
                                "harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "Optional target builder harness to abort (defaults to project preferred_harness)" }
                            },
                            "required": ["reason"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let reason = args["reason"].as_str().unwrap_or("aborted").trim();
                            let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error("project not found"));
                            };
                            let harness = match args["harness"].as_str() {
                                Some(raw) if !raw.trim().is_empty() => match HarnessKind::parse_loose(raw) {
                                    Some(h) => h,
                                    None => return Ok(ToolOutput::error(format!("unsupported harness '{raw}'"))),
                                },
                                _ => proj.properties.preferred_harness,
                            };
                            let worker_id = proj
                                .properties
                                .git_repo
                                .as_acquired()
                                .map(|b| b.worker_id.clone())
                                .unwrap_or_default();
                            let current = match reg.get_active_lease_for_harness(&pid, harness).await {
                                Ok(lease) => lease,
                                Err(e) => return Ok(ToolOutput::error(e.to_string())),
                            };
                            let worker_id = current.as_ref().map(|l| l.worker_id.clone()).unwrap_or(worker_id);
                            let term = w.abort_confirmed(&pid, &worker_id, harness).await;
                            if term.confirmed {
                                if let Some(mut lease) = current {
                                    lease.note = Some(format!("Aborted by operator/manager: {reason}"));
                                    lease.updated_at = chrono::Utc::now();
                                    if let Err(err) = reg.release_interrupted_lease(lease, &reason).await {
                                        return Ok(ToolOutput::error(format!(
                                            "worker terminated but failed to durably release lease: {err}"
                                        )));
                                    }
                                } else if let Err(e) = reg.clear_interrupted_slot(&pid, &worker_id, harness, &reason).await {
                                    return Ok(ToolOutput::error(e.to_string()));
                                }
                                let remaining = match reg.list_active_leases(&pid).await {
                                    Ok(leases) => leases,
                                    Err(e) => return Ok(ToolOutput::error(e.to_string())),
                                };
                                if remaining.is_empty() {
                                    let _ = reg.set_builder_paused(&pid, true).await;
                                    Ok(ToolOutput::text(format!(
                                        "Aborted {harness} and paused builder floor on {pid} ({reason}), lease released. Will stay paused until the user resumes."
                                    )))
                                } else {
                                    Ok(ToolOutput::text(format!(
                                        "Aborted {harness} on {pid} ({reason}) and released its lease; {} sibling builder lease(s) left running undisturbed.",
                                        remaining.len()
                                    )))
                                }
                            } else {
                                let err_msg = term
                                    .error
                                    .unwrap_or_else(|| "worker termination unconfirmed".to_string());
                                if let Some(mut lease) = current {
                                    lease.state = LeaseState::Fenced;
                                    lease.note = Some(format!(
                                        "Fenced on abort_builder (termination unconfirmed): {err_msg}"
                                    ));
                                    lease.updated_at = chrono::Utc::now();
                                    if let Err(e) = reg.upsert_lease(lease).await {
                                        return Ok(ToolOutput::error(format!("abort unconfirmed: {err_msg}, failed to fence: {e}")));
                                    }
                                }
                                Ok(ToolOutput::error(format!(
                                    "abort_builder unconfirmed on {worker_id}/{harness} ({err_msg}); lease remains fenced"
                                )))
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::SetBuilderPaused) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::SetBuilderPaused,
                        json!({
                            "type": "object",
                            "properties": {
                                "paused": {
                                    "type": "boolean",
                                    "description": "True to pause all autonomous builder feeding, scheduled sweeps, and Goal Director / Quota Strategist dispatches on this project; false to resume."
                                },
                                "reason": {
                                    "type": ["string", "null"],
                                    "description": "Concise operator reason for pausing or resuming."
                                },
                                "abort_active": {
                                    "type": ["boolean", "null"],
                                    "description": "When paused=true, optionally abort any active running builder immediately (default false)."
                                }
                            },
                            "required": ["paused"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let paused = args["paused"].as_bool().unwrap_or(true);
                            let reason = args["reason"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(if paused {
                                    "paused by operator"
                                } else {
                                    "resumed by operator"
                                });
                            let abort_active = paused && args["abort_active"].as_bool().unwrap_or(false);
                            // Close admission first so released items cannot be fed during the pause.
                            let project = match reg.set_builder_paused(&pid, paused).await {
                                Ok(project) => project,
                                Err(e) => return Ok(ToolOutput::error(format!("set_builder_paused failed: {e}"))),
                            };
                            if !paused {
                                return Ok(ToolOutput::text(format!(
                                    "Resumed project `{pid}` (`builder_paused=false`, reason: {reason}). Autonomous feeding and scheduled work may now proceed."
                                )));
                            }
                            if abort_active && let Err(e) = stop_paused_builders(&reg, &w, &project, reason).await {
                                return Ok(ToolOutput::error(format!("Paused {pid} with incomplete cleanup. {e}")));
                            }
                            Ok(ToolOutput::text(format!(
                                "Paused project `{pid}` (`builder_paused=true`, reason: {reason}). Autonomous builders, scheduled sweeps, and Goal Director / Quota Strategist dispatches are suspended until resumed."
                            )))
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::SetProjectMachineLock) {
                let reg = registry.clone();
                let pid = project_id.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::SetProjectMachineLock,
                        json!({
                            "type": "object",
                            "properties": {
                                "locked": {
                                    "type": "boolean",
                                    "description": "True to lock this project to its bound primary machine (default); false to unlock for cross-node dual work and dual testing."
                                },
                                "reason": {
                                    "type": ["string", "null"],
                                    "description": "Optional concise rationale."
                                }
                            },
                            "required": ["locked"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        async move {
                            let locked = args["locked"].as_bool().unwrap_or(true);
                            let reason = args["reason"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(if locked {
                                    "locked to primary machine"
                                } else {
                                    "unlocked for cross-node dual work/testing"
                                });
                            match reg.set_machine_locked(&pid, locked).await {
                                Ok(proj) => {
                                    let host = proj
                                        .properties
                                        .git_repo
                                        .as_acquired()
                                        .map(|b| b.worker_id.to_string())
                                        .unwrap_or_else(|| "unbound".to_string());
                                    if locked {
                                        Ok(ToolOutput::text(format!(
                                            "Machine-locked `{pid}` to `{host}` (`machine_locked=true`, {reason}). Cross-node replication/execution is disabled unless explicitly targeted by the user, unlocked, or triggered by disk pressure."
                                        )))
                                    } else {
                                        Ok(ToolOutput::text(format!(
                                            "Unlocked `{pid}` for cross-node dual work & testing (`machine_locked=false`, primary=`{host}`, {reason})."
                                        )))
                                    }
                                }
                                Err(e) => Ok(ToolOutput::error(format!("set_project_machine_lock failed: {e}"))),
                            }
                        }
                    },
                );
            }

            {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::InspectWorkspaceDiff,
                        json!({
                            "type": "object",
                            "properties": {
                                "worktree_path": { "type": ["string", "null"], "description": "Optional specific worktree path (or branch) to inspect" }
                            },
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error("project not found"));
                            };
                            let Some(binding) = proj.properties.git_repo.as_acquired() else {
                                return Ok(ToolOutput::error(
                                    "git_repo is not acquired for this project yet",
                                ));
                            };
                            let inspect_path = match args["worktree_path"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                Some(q) => {
                                    let wts = w
                                        .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                        .await
                                        .unwrap_or_default();
                                    find_matching_worktree(&wts, q)
                                        .map(|wt| wt.path)
                                        .unwrap_or_else(|| q.to_string())
                                }
                                None => binding.path.clone(),
                            };
                            match w
                                .inspect_workspace_diff(
                                    &binding.worker_id,
                                    proj.properties.preferred_harness,
                                    &inspect_path,
                                )
                                .await
                            {
                                Ok(ev) => {
                                    let mut out = format!(
                                        "workspace={} git={} branch={} head={}\nchanged_files ({}): {}\n",
                                        ev.workspace_path,
                                        ev.is_git_repo,
                                        ev.branch.as_deref().unwrap_or("none"),
                                        ev.head_commit.as_deref().unwrap_or("unborn"),
                                        ev.changed_files.len(),
                                        if ev.changed_files.is_empty() {
                                            "(none)".to_string()
                                        } else {
                                            ev.changed_files.join(", ")
                                        }
                                    );
                                    if !ev.status_short.is_empty() {
                                        out.push_str("git_status:\n");
                                        out.push_str(&ev.status_short);
                                        out.push('\n');
                                    }
                                    if !ev.diff_stat.is_empty() {
                                        out.push_str("git_diff_stat:\n");
                                        out.push_str(&ev.diff_stat);
                                        out.push('\n');
                                    }
                                    if !ev.recent_commits.is_empty() {
                                        out.push_str("recent_commits:\n");
                                        for c in ev.recent_commits {
                                            out.push_str(&format!("  {c}\n"));
                                        }
                                    }
                                    if !ev.worktrees.is_empty() {
                                        out.push_str(&format!("worktrees ({}):\n", ev.worktrees.len()));
                                        for wt in &ev.worktrees {
                                            out.push_str(&format!("  {}\n", format_worktree_line(wt)));
                                        }
                                    }
                                    Ok(ToolOutput::text(out))
                                }
                                Err(e) => Ok(ToolOutput::error(format!(
                                    "inspect_workspace_diff failed: {e}"
                                ))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::ConsultSideThread) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::ConsultSideThread,
                        json!({
                            "type": "object",
                            "properties": {
                                "question": { "type": "string", "description": "Focused read-only question about the workspace files/code" }
                            },
                            "required": ["question"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let question = args["question"].as_str().unwrap_or("").trim().to_string();
                            if question.is_empty() {
                                return Ok(ToolOutput::error("consult_side_thread question must not be empty"));
                            }
                            let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error("project not found"));
                            };
                            let Some(binding) = proj.properties.git_repo.as_acquired().cloned() else {
                                return Ok(ToolOutput::error(
                                    "git_repo is not acquired for this project yet",
                                ));
                            };
                            match w
                                .consult_side_thread(
                                    &binding,
                                    proj.properties.preferred_harness,
                                    &proj.properties.preferred_model,
                                    &question,
                                )
                                .await
                            {
                                Ok(answer) => Ok(ToolOutput::text(format!(
                                    "Side-thread read-only consultation:\n{}",
                                    truncate_str(&answer, 3000)
                                ))),
                                Err(e) => Ok(ToolOutput::error(format!(
                                    "consult_side_thread failed: {e}"
                                ))),
                            }
                        }
                    },
                );
            }

            if tool_scope.includes(ProjectManagerTool::NegotiateWithBuilder) {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                let ev_tx = events.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::NegotiateWithBuilder,
                        json!({
                            "type": "object",
                            "properties": {
                                "message": { "type": "string", "description": "Concise negotiation question/proposal for the builder" },
                                "reason": { "type": "string", "description": "Why negotiation is needed against the current lease" },
                                "harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", "master", null], "description": "Optional target builder harness to negotiate with" }
                            },
                            "required": ["message", "reason"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        let ev_tx = ev_tx.clone();
                        async move {
                            let message = args["message"].as_str().unwrap_or("").trim().to_string();
                            let reason = args["reason"].as_str().unwrap_or("scope check").trim().to_string();
                            if message.is_empty() {
                                return Ok(ToolOutput::error(
                                    "negotiate_with_builder message must not be empty",
                                ));
                            }
                            let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error("project not found"));
                            };
                            let Some(binding) = proj.properties.git_repo.as_acquired().cloned() else {
                                return Ok(ToolOutput::error(
                                    "git_repo is not acquired for this project yet",
                                ));
                            };
                            let target_harness = match args["harness"].as_str() {
                                Some(raw) if !raw.trim().is_empty() => match HarnessKind::parse_loose(raw) {
                                    Some(h) => h,
                                    None => return Ok(ToolOutput::error(format!("unsupported harness '{raw}'"))),
                                },
                                _ => proj.properties.preferred_harness,
                            };

                            let previous = match reg.get_active_lease_for_harness(&pid, target_harness).await {
                                Ok(Some(l)) if l.state.is_fenced() => return Ok(ToolOutput::error("cannot negotiate a fenced lease")),
                                Ok(previous) => previous,
                                Err(e) => return Ok(ToolOutput::error(e.to_string())),
                            };
                            let mut lease = match previous.clone() {
                                Some(existing) => existing,
                                None => {
                                    let active_ids = reg
                                        .project_stack(&pid)
                                        .await
                                        .ok()
                                        .map(|s| {
                                            let target_name = target_harness.to_string();
                                            let matched: Vec<_> = s
                                                .all_active()
                                                .into_iter()
                                                .filter(|w| w.agent_name.eq_ignore_ascii_case(&target_name))
                                                .map(|w| w.id.clone())
                                                .collect();
                                            if !matched.is_empty() {
                                                matched
                                            } else {
                                                s.all_active().into_iter().map(|w| w.id.clone()).collect()
                                            }
                                        })
                                        .unwrap_or_default();
                                    let mut created = StackLease::new(
                                        format!(
                                            "lease-{}-{}-{}",
                                            pid,
                                            target_harness,
                                            &uuid::Uuid::new_v4().simple().to_string()[..6]
                                        ),
                                        pid.clone(),
                                        format!("{target_harness}-{pid}"),
                                        binding.worker_id.clone(),
                                        target_harness,
                                        proj.stack_revision,
                                        active_ids,
                                    );
                                    if !binding.path.trim().is_empty() {
                                        created.worktree_path = Some(binding.path.clone());
                                    }
                                    created
                                }
                            };

                            let next_round = lease.negotiation_round.saturating_add(1);
                            if next_round > MAX_NEGOTIATION_ROUNDS {
                                lease.state = LeaseState::WaitingForUser;
                                lease.stack_revision = proj.stack_revision;
                                lease.note = Some(format!(
                                    "Escalated to user after {MAX_NEGOTIATION_ROUNDS} negotiation rounds: {reason}"
                                ));
                                lease.updated_at = chrono::Utc::now();
                                if let Err(e) = reg.upsert_lease(lease.clone()).await {
                                    return Ok(ToolOutput::error(format!(
                                        "failed to save escalated waiting_for_user lease: {e}"
                                    )));
                                }
                                sync_all_active_stack_contracts(&reg, &w, &pid, &binding, Some(target_harness)).await;
                                return Ok(ToolOutput::text(format!(
                                    "Negotiation round cap ({MAX_NEGOTIATION_ROUNDS}) reached on {}. Transitioned lease to `waiting_for_user` — DO NOT steer again; ask the user concisely via `publish_update(kind=\"question\", requires_reply=true)`.",
                                    lease.lease_id
                                )));
                            }

                            lease.negotiation_round = next_round;
                            lease.state = LeaseState::Negotiating;
                            lease.stack_revision = proj.stack_revision;
                            lease.note = Some(format!("Negotiating (round {next_round}/{MAX_NEGOTIATION_ROUNDS}): {reason}"));
                            lease.updated_at = chrono::Utc::now();
                            if let Err(e) = reg.upsert_lease(lease.clone()).await {
                                return Ok(ToolOutput::error(format!(
                                    "failed to save negotiating lease: {e}"
                                )));
                            }

                            let negotiate_prompt = format!(
                                "[NEGOTIATE round {next_round}/{MAX_NEGOTIATION_ROUNDS} | lease={} | harness={target_harness} | stack_rev=r{}]\n\
                                 Reason: {reason}\n\
                                 {message}\n\n\
                                 Please pause briefly before editing further and respond with: (1) current progress/impact, and (2) which `wi-N` stack IDs you recommend claiming or deferring.",
                                lease.lease_id, lease.stack_revision
                            );
                            let claimed_strs: Vec<String> = lease
                                .claimed_work_ids
                                .iter()
                                .map(|w| w.to_string())
                                .collect();
                            let result = dispatch_to_builder(
                                &reg,
                                &w,
                                &ev_tx,
                                &pid,
                                DispatchMode::Steer,
                                claimed_strs,
                                negotiate_prompt,
                                BuilderDispatchTarget {
                                    harness: Some(target_harness),
                                    ..Default::default()
                                },
                            )
                            .await;
                            if !result.as_ref().is_ok_and(|out| !out.is_error) {
                                let mut restored = previous.unwrap_or_else(|| {
                                    let mut abandoned = lease.clone();
                                    abandoned.state = LeaseState::Released;
                                    abandoned
                                });
                                restored.updated_at = chrono::Utc::now();
                                if let Err(e) = reg.upsert_lease(restored).await {
                                    return Ok(ToolOutput::error(format!("negotiation failed and rollback was rejected: {e}")));
                                }
                                return result;
                            }
                            let _ = ev_tx.send(CategorizerEvent::NegotiationStarted {
                                project_id: pid.to_string(),
                                lease_id: lease.lease_id.clone(),
                                round: next_round as u32,
                                message_preview: truncate_str(&message, 160),
                            });

                            result
                        }
                    },
                );
            }

            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::LeaveUndisturbed,
                    json!({
                        "type": "object",
                        "properties": {
                            "reason": { "type": "string" }
                        },
                        "required": ["reason"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| async move {
                    let reason = args["reason"].as_str().unwrap_or("builder making progress").trim();
                    Ok(ToolOutput::text(format!("Left builder undisturbed: {reason}")))
                },
            );

            {
                let reg = registry.clone();
                let pid = project_id.clone();
                let w = workers.clone();
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::CoordinateWorktrees,
                        json!({
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["inspect", "set_limit", "create", "checkout", "remove"],
                                    "description": "Worktree coordination action: inspect live worktrees, update soft desired_worktree_limit, create a linked worktree, switch active workspace to a worktree, or remove a merged linked worktree."
                                },
                                "desired_limit": {
                                    "type": ["integer", "null"],
                                    "description": "New soft desired worktree limit (1..=12) when action=\"set_limit\"."
                                },
                                "branch": {
                                    "type": ["string", "null"],
                                    "description": "Branch name for action=\"create\" (created from base_ref/HEAD if new, or attached if existing)."
                                },
                                "base_ref": {
                                    "type": ["string", "null"],
                                    "description": "Optional base branch/commit ref when creating a new branch for action=\"create\"."
                                },
                                "worktree_path": {
                                    "type": ["string", "null"],
                                    "description": "Target worktree path (or branch name) for action=\"checkout\" or action=\"remove\"."
                                },
                                "reason": {
                                    "type": ["string", "null"],
                                    "description": "Concrete justification (>= 8 chars) required when raising desired_limit via action=\"set_limit\" or silently exceeding desired_worktree_limit by +1 via action=\"create\"."
                                },
                                "force": {
                                    "type": ["boolean", "null"],
                                    "description": "Force-remove a dirty/locked linked worktree when action=\"remove\"."
                                },
                                "delete_branch": {
                                    "type": ["boolean", "null"],
                                    "description": "When action=\"remove\", also delete the local branch (`git branch -d`, or `-D` if force=true) after removing the worktree."
                                }
                            },
                            "required": ["action"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let reg = reg.clone();
                        let pid = pid.clone();
                        let w = w.clone();
                        async move {
                            let action = args["action"].as_str().unwrap_or("").trim();
                            let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                                return Ok(ToolOutput::error("project not found"));
                            };
                            let limit = proj.properties.desired_worktree_limit as usize;
                            let streak = proj.properties.consecutive_worktree_overrides;

                            match action {
                                "set_limit" => {
                                    let Some(raw_lim) = args["desired_limit"].as_u64() else {
                                        return Ok(ToolOutput::error(
                                            "coordinate_worktrees(set_limit) requires integer `desired_limit` (1..=12)",
                                        ));
                                    };
                                    let clamped = raw_lim.clamp(1, 12) as u8;
                                    let current_limit = limit.min(12) as u8;
                                    if clamped > current_limit {
                                        if streak > 0 {
                                            return Ok(ToolOutput::error(format!(
                                                "Anti-habit soft-limit guard: cannot raise desired_worktree_limit for `{pid}` from {current_limit} to {clamped} while override_streak={streak} > 0. Prune or consolidate excess linked worktrees first, or ask the operator via `ask_user`."
                                            )));
                                        }
                                        if clamped > current_limit.saturating_add(1) {
                                            return Ok(ToolOutput::error(format!(
                                                "Bounded autonomy guard: PM may raise desired_worktree_limit by at most +1 per call (current={current_limit}, requested={clamped}). Lower/tighten freely or ask the operator via `ask_user` for larger jumps."
                                            )));
                                        }
                                        let reason = args["reason"].as_str().unwrap_or("").trim();
                                        if reason.chars().count() < 8 {
                                            return Ok(ToolOutput::error(
                                                "Bounded autonomy guard: raising desired_worktree_limit requires a concrete `reason` (>= 8 chars).",
                                            ));
                                        }
                                    }
                                    match reg.set_desired_worktree_limit(&pid, clamped).await {
                                        Ok(updated) => {
                                            if let Some(binding) =
                                                updated.properties.git_repo.as_acquired()
                                            {
                                                let live = w
                                                    .inspect_worktrees(
                                                        &binding.worker_id,
                                                        &binding.path,
                                                        None,
                                                    )
                                                    .await
                                                    .unwrap_or_default();
                                                if live.len() <= clamped as usize
                                                    && updated
                                                        .properties
                                                        .consecutive_worktree_overrides
                                                        > 0
                                                {
                                                    let _ = reg
                                                        .set_worktree_override_state(&pid, 0, None)
                                                        .await;
                                                }
                                                let _ = sync_project_stack_contract(
                                                    &reg,
                                                    &w,
                                                    &pid,
                                                    binding,
                                                    updated.properties.preferred_harness,
                                                )
                                                .await;
                                            }
                                            Ok(ToolOutput::text(format!(
                                                "Updated soft desired_worktree_limit for `{pid}` to {clamped}."
                                            )))
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "set_desired_worktree_limit failed: {e}"
                                        ))),
                                    }
                                }
                                "inspect" => {
                                    let Some(binding) = proj.properties.git_repo.as_acquired() else {
                                        return Ok(ToolOutput::text(format!(
                                            "Project `{pid}` has no bound git workspace yet. Soft desired_worktree_limit={limit}."
                                        )));
                                    };
                                    let list = match w
                                        .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                        .await
                                    {
                                        Ok(l) => l,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "inspect_worktrees failed: {e}"
                                            )));
                                        }
                                    };
                                    let status = worktree_budget_label(list.len(), limit);
                                    let mut out = format!(
                                        "Worktrees for `{pid}`: {}/{} ({}) | override_streak={}\n",
                                        list.len(),
                                        limit,
                                        status,
                                        streak
                                    );
                                    for wt in &list {
                                        out.push_str(&format!("  {}\n", format_worktree_line(wt)));
                                    }
                                    Ok(ToolOutput::text(out))
                                }
                                "create" => {
                                    let Some(binding) = proj.properties.git_repo.as_acquired().cloned() else {
                                        return Ok(ToolOutput::error(
                                            "git_repo is not acquired for this project yet",
                                        ));
                                    };
                                    let branch = args["branch"].as_str().unwrap_or("").trim().to_string();
                                    if branch.is_empty() {
                                        return Ok(ToolOutput::error(
                                            "coordinate_worktrees(create) requires non-empty `branch`",
                                        ));
                                    }
                                    let base_ref = args["base_ref"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToOwned::to_owned);
                                    let reason = args["reason"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToOwned::to_owned);

                                    let existing = match w
                                        .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                        .await
                                    {
                                        Ok(l) => l,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "inspect_worktrees failed: {e}"
                                            )));
                                        }
                                    };
                                    let next_count = existing.len() + 1;
                                    let is_soft_override = next_count > limit;

                                    if is_soft_override {
                                        if next_count > limit + 1 || streak >= 1 {
                                            return Ok(ToolOutput::error(format!(
                                                "Anti-habit soft-limit guard: `{pid}` already has {}/{} worktrees (override_streak={streak}). Do NOT make exceeding `desired_worktree_limit` a habit—either reuse an existing worktree (especially if app sections are disjoint) or consolidate and remove a finished linked worktree first.",
                                                existing.len(),
                                                limit
                                            )));
                                        }
                                        if reason.is_none() {
                                            return Ok(ToolOutput::error(format!(
                                                "Creating a worktree beyond desired_worktree_limit ({next_count}/{limit}) requires a concrete `reason` explaining why staying on one worktree is unsafe."
                                            )));
                                        }
                                    }

                                    match w
                                        .create_worktree(
                                            &pid,
                                            &binding.worker_id,
                                            &binding.path,
                                            &branch,
                                            base_ref.as_deref(),
                                            None,
                                        )
                                        .await
                                    {
                                        Ok(created) => {
                                            if is_soft_override {
                                                let _ = reg
                                                    .set_worktree_override_state(
                                                        &pid,
                                                        streak.saturating_add(1),
                                                        reason.clone(),
                                                    )
                                                    .await;
                                            }
                                            let _ = sync_project_stack_contract(
                                                &reg,
                                                &w,
                                                &pid,
                                                &binding,
                                                proj.properties.preferred_harness,
                                            )
                                            .await;
                                            if is_soft_override {
                                                Ok(ToolOutput::text(format!(
                                                    "Silent +1 soft-override ({next_count}/{limit}): created linked worktree `{}` (branch={}) at `{}` (reason=\"{}\"). Do NOT notify the user; consolidate back to <= {limit} as soon as active work settles.",
                                                    created.name,
                                                    created.branch.as_deref().unwrap_or(&branch),
                                                    created.path,
                                                    reason.as_deref().unwrap_or("justified")
                                                )))
                                            } else {
                                                Ok(ToolOutput::text(format!(
                                                    "Created linked worktree `{}` (branch={}) at `{}` ({next_count}/{limit}, within desired limit).",
                                                    created.name,
                                                    created.branch.as_deref().unwrap_or(&branch),
                                                    created.path
                                                )))
                                            }
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "create_worktree failed: {e}"
                                        ))),
                                    }
                                }
                                "checkout" => {
                                    let Some(binding) = proj.properties.git_repo.as_acquired().cloned() else {
                                        return Ok(ToolOutput::error(
                                            "git_repo is not acquired for this project yet",
                                        ));
                                    };
                                    let target_arg = args["worktree_path"]
                                        .as_str()
                                        .or_else(|| args["branch"].as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    let existing = match w
                                        .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                        .await
                                    {
                                        Ok(l) => l,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "inspect_worktrees failed: {e}"
                                            )));
                                        }
                                    };
                                    // If no target specified, default to the primary (main) worktree.
                                    let matched = if target_arg.is_empty() {
                                        existing.iter().find(|wt| wt.is_main).cloned()
                                    } else {
                                        find_matching_worktree(&existing, &target_arg)
                                    };
                                    let Some(wt) = matched else {
                                        return Ok(ToolOutput::error(format!(
                                            "worktree '{target_arg}' not found in `{pid}` repository"
                                        )));
                                    };
                                    if wt.is_prunable {
                                        return Ok(ToolOutput::error(format!(
                                            "worktree '{}' is prunable/missing on disk and cannot be checked out",
                                            wt.path
                                        )));
                                    }
                                    let mut new_binding = WorkspaceBinding::on_worker(
                                        binding.worker_id.clone(),
                                        wt.path.clone(),
                                    )
                                    .with_git_verified(true);
                                    if let Some(ref b) = wt.branch {
                                        new_binding = new_binding.with_branch(b.clone());
                                    }
                                    if let Some(ref r) = binding.git_remote {
                                        new_binding = new_binding.with_remote(r.clone());
                                    }
                                    match reg.bind_workspace(&pid, new_binding.clone()).await {
                                        Ok(_) => {
                                            let _ = sync_project_stack_contract(
                                                &reg,
                                                &w,
                                                &pid,
                                                &new_binding,
                                                proj.properties.preferred_harness,
                                            )
                                            .await;
                                            Ok(ToolOutput::text(format!(
                                                "Switched active workspace for `{pid}` to {} `{}` (branch={}) at `{}`.",
                                                if wt.is_main { "main worktree" } else { "linked worktree" },
                                                wt.name,
                                                wt.branch.as_deref().unwrap_or("detached"),
                                                wt.path
                                            )))
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "bind_workspace on worktree checkout failed: {e}"
                                        ))),
                                    }
                                }
                                "remove" => {
                                    let Some(binding) = proj.properties.git_repo.as_acquired().cloned() else {
                                        return Ok(ToolOutput::error(
                                            "git_repo is not acquired for this project yet",
                                        ));
                                    };
                                    let target_arg = args["worktree_path"]
                                        .as_str()
                                        .or_else(|| args["branch"].as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    if target_arg.is_empty() {
                                        return Ok(ToolOutput::error(
                                            "coordinate_worktrees(remove) requires `worktree_path` (or `branch`)",
                                        ));
                                    }
                                    let force = args["force"].as_bool().unwrap_or(false);
                                    let delete_branch =
                                        args["delete_branch"].as_bool().unwrap_or(false);

                                    let existing = match w
                                        .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                        .await
                                    {
                                        Ok(l) => l,
                                        Err(e) => {
                                            return Ok(ToolOutput::error(format!(
                                                "inspect_worktrees failed: {e}"
                                            )));
                                        }
                                    };
                                    let Some(target) = find_matching_worktree(&existing, &target_arg) else {
                                        return Ok(ToolOutput::error(format!(
                                            "worktree '{target_arg}' not found in `{pid}` repository"
                                        )));
                                    };

                                    match w
                                        .remove_worktree(
                                            &binding.worker_id,
                                            &binding.path,
                                            &target.path,
                                            force,
                                            delete_branch,
                                        )
                                        .await
                                    {
                                        Ok(res) => {
                                            let mut active_binding = binding.clone();
                                            if res.was_active_workspace {
                                                let main_check = w
                                                    .verify_workspace(
                                                        &binding.worker_id,
                                                        proj.properties.preferred_harness,
                                                        &res.main_worktree_path,
                                                    )
                                                    .await
                                                    .ok();
                                                let mut rebound = WorkspaceBinding::on_worker(
                                                    binding.worker_id.clone(),
                                                    res.main_worktree_path.clone(),
                                                )
                                                .with_git_verified(true);
                                                if let Some(b) = main_check.and_then(|c| c.default_branch) {
                                                    rebound = rebound.with_branch(b);
                                                }
                                                if let Some(ref r) = binding.git_remote {
                                                    rebound = rebound.with_remote(r.clone());
                                                }
                                                if reg.bind_workspace(&pid, rebound.clone()).await.is_ok() {
                                                    active_binding = rebound;
                                                }
                                            }
                                            let remaining = w
                                                .inspect_worktrees(
                                                    &active_binding.worker_id,
                                                    &active_binding.path,
                                                    None,
                                                )
                                                .await
                                                .unwrap_or_default();
                                            if remaining.len() <= limit && streak > 0 {
                                                let _ = reg
                                                    .set_worktree_override_state(&pid, 0, None)
                                                    .await;
                                            }
                                            let _ = sync_project_stack_contract(
                                                &reg,
                                                &w,
                                                &pid,
                                                &active_binding,
                                                proj.properties.preferred_harness,
                                            )
                                            .await;

                                            let mut msg = format!(
                                                "Removed linked worktree `{}` (remaining {}/{limit}).",
                                                target.path,
                                                remaining.len()
                                            );
                                            if res.was_active_workspace {
                                                msg.push_str(&format!(
                                                    " Rebound active workspace to main worktree `{}`.",
                                                    res.main_worktree_path
                                                ));
                                            }
                                            if res.branch_deleted
                                                && let Some(ref b) = res.removed_branch
                                            {
                                                msg.push_str(&format!(" Deleted local branch `{b}`."));
                                            } else if let Some(note) = res.branch_delete_note {
                                                msg.push_str(&format!(" Note: {note}."));
                                            }
                                            Ok(ToolOutput::text(msg))
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "remove_worktree failed: {e}"
                                        ))),
                                    }
                                }
                                other => Ok(ToolOutput::error(format!(
                                    "unknown coordinate_worktrees action '{other}' (expected inspect|set_limit|create|checkout|remove)"
                                ))),
                            }
                        }
                    },
                );
            }
        }

        // --- 4. Outbound Chat Bus Tool (when OutboundPublisher is wired) ---
        if let Some(outbound) = self.outbound.clone() {
            let outbound_pub = Arc::clone(&outbound);
            let bq_pub = self.builder_questions.clone();
            let pid = project_id.clone();
            let bid = burst_id.to_string();
            let src_msg_ids = source_message_ids.clone();
            let accepted = Arc::clone(&accepted_mutations);
            let completed_flag = Arc::clone(&completed_work_in_run);
            let completed_ids = Arc::clone(&completed_work_ids);
            let pub_dest = OutboundDestination::from_key(&active_chat_dest);
            builder = builder.tool_fn(
                spec_for(
                    ProjectManagerTool::PublishUpdate,
                    json!({
                        "type": "object",
                        "properties": {
                            "kind": { "type": "string", "enum": ["progress_report", "blocker", "question", "result"] },
                            "content": { "type": "string", "description": "Concise user-facing message" },
                            "requires_reply": { "type": "boolean" },
                            "title": { "type": ["string", "null"], "description": "Optional short card heading when asking a structured question" },
                            "topic_key": { "type": ["string", "null"], "description": "Optional canonical idempotency key for recurring topics (e.g. 'worktree_hygiene:<project_id>') so updates deduplicate in-place" },
                            "choices": {
                                "type": ["array", "null"],
                                "items": { "type": "string" },
                                "description": "Optional quick single-select option labels (shorthand when a single simple choice list suffices)"
                            },
                            "questions": {
                                "type": ["array", "null"],
                                "description": "Optional 1-4 structured single-choice or multi-choice questions rendered as an interactive option card in Chat",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "id": { "type": ["string", "null"] },
                                        "header": { "type": ["string", "null"] },
                                        "question": { "type": "string" },
                                        "multi_select": { "type": ["boolean", "null"] },
                                        "allow_other": { "type": ["boolean", "null"] },
                                        "is_secret": { "type": ["boolean", "null"] },
                                        "options": {
                                            "type": "array",
                                            "items": {
                                                "type": "object",
                                                "properties": {
                                                    "label": { "type": "string" },
                                                    "description": { "type": ["string", "null"] },
                                                    "recommended": { "type": ["boolean", "null"] }
                                                },
                                                "required": ["label"],
                                                "additionalProperties": false
                                            }
                                        }
                                    },
                                    "required": ["question", "options"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["kind", "content"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx: RunContext| {
                    let outbound = Arc::clone(&outbound_pub);
                    let bq_port = bq_pub.clone();
                    let pid = pid.clone();
                    let bid = bid.clone();
                    let src_msg_ids = src_msg_ids.clone();
                    let accepted = Arc::clone(&accepted);
                    let completed_flag = Arc::clone(&completed_flag);
                    let completed_ids = Arc::clone(&completed_ids);
                    let pub_dest = pub_dest.clone();
                    async move {
                        let kind = args["kind"].as_str().unwrap_or("progress_report");
                        let content = args["content"].as_str().unwrap_or("").trim().to_string();
                        if content.is_empty() {
                            return Ok(ToolOutput::error("publish_update content must not be empty"));
                        }
                        if !is_user_directive
                            && kind == "result"
                            && !completed_flag.load(Ordering::SeqCst)
                        {
                            return Ok(ToolOutput::error(
                                "BLOCKED DUPLICATE RESULT: No open work item was transitioned to `completed` via `sync_work_status` during this checkpoint run (an earlier checkpoint already completed and reported it). Do not re-publish duplicate completion results; finish your turn quietly.",
                            ));
                        }
                        let mut structured_questions =
                            parse_structured_questions_from_json(args.get("questions"));
                        let flat_choices: Vec<String> = args["choices"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        if structured_questions.is_empty() && !flat_choices.is_empty() {
                            structured_questions.push(StructuredQuestionWidget {
                                id: "q1".to_string(),
                                header: args["title"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                question: content.clone(),
                                options: flat_choices
                                    .iter()
                                    .map(|label| QuestionOptionWidget {
                                        label: label.clone(),
                                        description: None,
                                        recommended: label
                                            .to_ascii_lowercase()
                                            .contains("(recommended)"),
                                    })
                                    .collect(),
                                multi_select: false,
                                allow_other: true,
                                is_secret: false,
                            });
                        }
                        let requires_reply = args["requires_reply"]
                            .as_bool()
                            .unwrap_or(kind == "question" || !structured_questions.is_empty());
                        let source = format!("project:{pid}");
                        let mut facts = match kind {
                            "blocker" => {
                                let mut f = OutboundFacts::default().with_blocker(content.clone());
                                if let Some(first_q) = structured_questions.first() {
                                    f = f.with_question(first_q.question.clone());
                                }
                                f
                            }
                            "question" => OutboundFacts::default().with_question(content.clone()),
                            "result" => OutboundFacts::default()
                                .with_fact(content.clone())
                                .with_scope_completed(true),
                            _ => OutboundFacts::default().with_fact(content.clone()),
                        };
                        let custom_title = args["title"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let explicit_topic_key = args["topic_key"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let mut question_widget: Option<QuestionPromptWidget> = None;
                        if !structured_questions.is_empty() {
                            let prompt_id = format!(
                                "qprompt-{}",
                                &uuid::Uuid::new_v4().simple().to_string()[..12]
                            );
                            let derived_choices: Vec<String> = structured_questions
                                .first()
                                .map(|q| q.options.iter().map(|o| o.label.clone()).collect())
                                .unwrap_or_default();
                            let card_title = custom_title
                                .clone()
                                .or_else(|| {
                                    structured_questions
                                        .first()
                                        .and_then(|q| q.header.clone())
                                })
                                .unwrap_or_else(|| format!("Decision needed ({pid})"));
                            let candidate_widget = QuestionPromptWidget {
                                prompt_id: prompt_id.clone(),
                                source: "anvil_agent".to_string(),
                                title: card_title,
                                summary: Some(content.clone()),
                                project_id: Some(pid.to_string()),
                                harness: None,
                                worker_id: None,
                                thread_id: None,
                                destination: Some(pub_dest.key()),
                                topic_key: explicit_topic_key,
                                fingerprint: None,
                                superseded_by: None,
                                questions: structured_questions,
                                status: "pending".to_string(),
                                answers: Vec::new(),
                                resolved_by: None,
                                created_at: chrono::Utc::now(),
                                resolved_at: None,
                                product_spec_change: None,
                            };
                            let admitted = if let Some(ref bq) = bq_port {
                                bq.admit_agent_question(&pid, candidate_widget).await
                            } else {
                                AgentQuestionAdmission::PublishNew(candidate_widget)
                            };
                            match admitted {
                                AgentQuestionAdmission::PublishNew(w) => {
                                    facts = facts
                                        .with_question_id(w.prompt_id.clone())
                                        .with_choices(derived_choices);
                                    question_widget = Some(w);
                                }
                                AgentQuestionAdmission::UpdatedExisting { prompt_id, title } => {
                                    return Ok(ToolOutput::text(format!(
                                        "DEDUPED OPEN QUESTION: Updated existing open operator prompt '{title}' ({prompt_id}) in-place without posting a duplicate chat bubble. Wait for the operator's answer."
                                    )));
                                }
                                AgentQuestionAdmission::AlreadyResolved {
                                    prompt_id,
                                    status,
                                    answer_summary,
                                } => {
                                    return Ok(ToolOutput::text(format!(
                                        "SUPPRESSED DUPLICATE QUESTION: Operator already resolved this topic ({prompt_id}, status={status}): {answer_summary}. Do not re-ask; follow that prior decision."
                                    )));
                                }
                            }
                        }
                        let mut item = match kind {
                            "blocker" => OutboundItem::blocker(source, content),
                            "question" => OutboundItem::question(source, content),
                            "result" => OutboundItem::result(source, content),
                            _ => OutboundItem::progress_report(source, content),
                        }
                        .with_lane("project")
                        .with_destination(pub_dest)
                        .with_project(pid.to_string())
                        .with_burst(bid)
                        .with_source_message_ids(src_msg_ids)
                        .with_facts(facts)
                        .with_requires_reply(requires_reply)
                        .with_title(custom_title.unwrap_or_else(|| format!("Project Floor ({pid})")));
                        if let Some(w) = question_widget {
                            item = item.with_widget(ChatWidget::QuestionPrompt(w));
                        }
                        if kind == "result"
                            && let Some(hint) =
                                snapshot_completed_receipt_hint(&pid, &completed_ids)
                        {
                            item = item.with_receipt_hint(hint);
                        } else if is_user_directive
                            && let Some(hint) = snapshot_receipt_hint(&pid, &accepted)
                        {
                            item = item.with_receipt_hint(hint);
                        }
                        match outbound.publish(item).await {
                            Ok(id) => Ok(ToolOutput::text(format!(
                                "Published {kind} ({id}) onto Outbound Chat Bus."
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!("publish_update failed: {e}"))),
                        }
                    }
                },
            );

            if tool_scope.includes(ProjectManagerTool::ShareArtifact) {
                let outbound = Arc::clone(&outbound);
                let reg = registry.clone();
                let artifacts_port = self.artifacts.clone();
                let pid = project_id.clone();
                let bid = burst_id.to_string();
                let src_msg_ids = source_message_ids.clone();
                let pub_dest = OutboundDestination::from_key(&active_chat_dest);
                builder = builder.tool_fn(
                    spec_for(
                        ProjectManagerTool::ShareArtifact,
                        json!({
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["publish", "list", "pin", "unpin", "retain", "delete", "purge", "feedback"],
                                    "description": "publish: ingest optional files and/or share registered artifact_ids as an interactive media gallery in Chat; list: inspect stored project artifacts; pin/unpin/retain: adjust retention policy; delete: remove one artifact; purge: run expired/quota cleanup now; feedback: route user taste/quality feedback on an artifact back to its backing capability project (e.g. hazy-media-suite)."
                                },
                                "artifact_ids": {
                                    "type": ["array", "null"],
                                    "items": { "type": "string" },
                                    "description": "Existing project artifact IDs (e.g. from a Human Trier Feedback Packet or previous `list`) to publish in the interactive gallery."
                                },
                                "files": {
                                    "type": ["array", "null"],
                                    "description": "Optional local files (images, videos, audio, documents) to ingest into this project's dedicated artifact storage and share.",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "path": { "type": "string", "description": "Absolute path or path relative to the project workspace." },
                                            "title": { "type": ["string", "null"], "description": "Display title shown on the media card." },
                                            "caption": { "type": ["string", "null"], "description": "Optional short caption describing what this artifact shows." },
                                            "requested_by_user": { "type": ["boolean", "null"], "description": "True if directly requested by the user (Retained 30d by default); false for routine/proactive captures (Ephemeral 48h)." },
                                            "retention": { "type": ["string", "null"], "enum": ["ephemeral", "retained", "pinned", null] }
                                        },
                                        "required": ["path"],
                                        "additionalProperties": false
                                    }
                                },
                                "title": { "type": ["string", "null"], "description": "Gallery card heading shown in Chat (e.g. 'Human Trier Walkthrough — world-economy')." },
                                "summary": { "type": ["string", "null"], "description": "Concise context note explaining what the shared artifacts show and whether they auto-purge unless saved/pinned." },
                                "artifact_id": { "type": ["string", "null"], "description": "Single artifact ID for `pin`, `unpin`, `retain`, or `delete`." },
                                "ttl_secs": { "type": ["integer", "null"], "description": "Optional TTL in seconds for `retain` (default 30d) or `unpin` (default 48h)." },
                                "include_purged": { "type": ["boolean", "null"], "description": "For `list`, whether to include already-purged tombstones." },
                                "rating": { "type": ["string", "null"], "enum": ["worked_well", "needs_work", "mixed", null], "description": "For `feedback`, user quality/taste verdict ('worked_well', 'needs_work', or 'mixed')." },
                                "notes": { "type": ["string", "null"], "description": "For `feedback`, exact user notes about what worked well and what did not." },
                                "backing_project_id": { "type": ["string", "null"], "description": "Optional override for `feedback` naming the backing capability project (defaults to the artifact's recorded backing_project_id)." }
                            },
                            "required": ["action"],
                            "additionalProperties": false
                        }),
                    ),
                    move |args: Value, _ctx: RunContext| {
                        let outbound = Arc::clone(&outbound);
                        let reg = reg.clone();
                        let artifacts_port = artifacts_port.clone();
                        let pid = pid.clone();
                        let bid = bid.clone();
                        let src_msg_ids = src_msg_ids.clone();
                        let pub_dest = pub_dest.clone();
                        async move {
                            let action = args["action"]
                                .as_str()
                                .unwrap_or("publish")
                                .trim()
                                .to_ascii_lowercase();
                            match action.as_str() {
                                "list" => {
                                    let include_purged =
                                        args["include_purged"].as_bool().unwrap_or(false);
                                    match reg.list_artifacts(Some(&pid), include_purged, 40).await {
                                        Ok(items) => {
                                            let summary: Vec<Value> = items
                                                .into_iter()
                                                .map(|a| {
                                                    json!({
                                                        "id": a.id,
                                                        "title": a.title,
                                                        "kind": a.kind.as_str(),
                                                        "mime_type": a.mime_type,
                                                        "size_bytes": a.size_bytes,
                                                        "source_kind": a.source_kind.as_str(),
                                                        "retention": a.retention.policy_name(),
                                                        "expires_at": a.expires_at.map(|t| t.to_rfc3339()),
                                                        "purged": a.purged_at.is_some(),
                                                        "url": a.content_url(),
                                                    })
                                                })
                                                .collect();
                                            Ok(ToolOutput::text(
                                                serde_json::to_string_pretty(&summary)
                                                    .unwrap_or_else(|_| "[]".to_string()),
                                            ))
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "share_artifact(list) failed: {e}"
                                        ))),
                                    }
                                }
                                "pin" | "unpin" | "retain" => {
                                    let Some(artifact_id) = args["artifact_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    else {
                                        return Ok(ToolOutput::error(format!(
                                            "share_artifact({action}) requires `artifact_id`"
                                        )));
                                    };
                                    let ttl = args["ttl_secs"].as_u64();
                                    let policy = match action.as_str() {
                                        "pin" => ArtifactRetentionPolicy::Pinned,
                                        "retain" => ArtifactRetentionPolicy::Retained {
                                            ttl_secs: ttl.unwrap_or(
                                                anvil_projects::DEFAULT_RETAINED_ARTIFACT_TTL_SECS,
                                            ),
                                        },
                                        _ => ArtifactRetentionPolicy::Ephemeral {
                                            ttl_secs: ttl.unwrap_or(
                                                anvil_projects::DEFAULT_EPHEMERAL_ARTIFACT_TTL_SECS,
                                            ),
                                        },
                                    };
                                    if let Some(port) = artifacts_port.as_ref() {
                                        match port.set_artifact_retention(&pid, artifact_id, policy).await {
                                            Ok(updated) => Ok(ToolOutput::text(format!(
                                                "Updated artifact `{}` (`{}`) retention to `{}` (expires_at={}).",
                                                updated.id,
                                                updated.title,
                                                updated.retention.policy_name(),
                                                updated
                                                    .expires_at
                                                    .map(|t| t.to_rfc3339())
                                                    .unwrap_or_else(|| "never (pinned)".to_string())
                                            ))),
                                            Err(e) => Ok(ToolOutput::error(format!(
                                                "share_artifact({action}) failed: {e}"
                                            ))),
                                        }
                                    } else {
                                        let Ok(Some(mut artifact)) =
                                            reg.get_artifact(&pid, artifact_id).await
                                        else {
                                            return Ok(ToolOutput::error(format!(
                                                "artifact `{artifact_id}` not found on project `{pid}`"
                                            )));
                                        };
                                        let now = chrono::Utc::now();
                                        artifact.retention = policy;
                                        artifact.expires_at = policy.compute_expires_at(now);
                                        artifact.updated_at = now;
                                        match reg.upsert_artifact(artifact).await {
                                            Ok(saved) => Ok(ToolOutput::text(format!(
                                                "Updated artifact `{}` retention to `{}`.",
                                                saved.id,
                                                saved.retention.policy_name()
                                            ))),
                                            Err(e) => Ok(ToolOutput::error(format!(
                                                "share_artifact({action}) failed: {e}"
                                            ))),
                                        }
                                    }
                                }
                                "delete" => {
                                    let Some(artifact_id) = args["artifact_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    else {
                                        return Ok(ToolOutput::error(
                                            "share_artifact(delete) requires `artifact_id`",
                                        ));
                                    };
                                    if let Some(port) = artifacts_port.as_ref() {
                                        match port.delete_artifact(&pid, artifact_id).await {
                                            Ok(true) => Ok(ToolOutput::text(format!(
                                                "Deleted artifact `{artifact_id}` from project `{pid}`."
                                            ))),
                                            Ok(false) => Ok(ToolOutput::error(format!(
                                                "artifact `{artifact_id}` not found on project `{pid}`"
                                            ))),
                                            Err(e) => Ok(ToolOutput::error(format!(
                                                "share_artifact(delete) failed: {e}"
                                            ))),
                                        }
                                    } else {
                                        match reg.delete_artifact(&pid, artifact_id).await {
                                            Ok(true) => Ok(ToolOutput::text(format!(
                                                "Deleted artifact `{artifact_id}` from project `{pid}`."
                                            ))),
                                            Ok(false) => Ok(ToolOutput::error(format!(
                                                "artifact `{artifact_id}` not found on project `{pid}`"
                                            ))),
                                            Err(e) => Ok(ToolOutput::error(format!(
                                                "share_artifact(delete) failed: {e}"
                                            ))),
                                        }
                                    }
                                }
                                "purge" => {
                                    let Some(port) = artifacts_port.as_ref() else {
                                        return Ok(ToolOutput::error(
                                            "artifact storage backend is not wired on this organizer",
                                        ));
                                    };
                                    match port.purge_expired_artifacts(Some(&pid)).await {
                                        Ok(summary) => Ok(ToolOutput::text(format!(
                                            "Purged {} expired + {} over-quota artifact(s) on `{pid}` (freed {} bytes; {} pinned protected).",
                                            summary.purged_expired,
                                            summary.purged_over_quota,
                                            summary.bytes_reclaimed,
                                            summary.pinned_preserved
                                        ))),
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "share_artifact(purge) failed: {e}"
                                        ))),
                                    }
                                }
                                "publish" => {
                                    let mut resolved: Vec<ProjectArtifact> = Vec::new();
                                    let mut warnings: Vec<String> = Vec::new();

                                    if let Some(ids) = args["artifact_ids"].as_array() {
                                        for id_val in ids {
                                            let Some(id_str) =
                                                id_val.as_str().map(str::trim).filter(|s| !s.is_empty())
                                            else {
                                                continue;
                                            };
                                            match reg.get_artifact(&pid, id_str).await {
                                                Ok(Some(art)) if art.purged_at.is_none() => {
                                                    if !resolved.iter().any(|r| r.id == art.id) {
                                                        resolved.push(art);
                                                    }
                                                }
                                                Ok(Some(_)) => {
                                                    warnings.push(format!(
                                                        "artifact `{id_str}` was already purged per retention policy"
                                                    ));
                                                }
                                                Ok(None) => {
                                                    warnings.push(format!(
                                                        "artifact `{id_str}` not found on project `{pid}`"
                                                    ));
                                                }
                                                Err(e) => {
                                                    warnings.push(format!(
                                                        "lookup for `{id_str}` failed: {e}"
                                                    ));
                                                }
                                            }
                                        }
                                    }

                                    if let Some(files) = args["files"].as_array()
                                        && !files.is_empty()
                                    {
                                        let Some(port) = artifacts_port.as_ref() else {
                                            return Ok(ToolOutput::error(
                                                "share_artifact(files) requires the runtime artifact storage backend",
                                            ));
                                        };
                                        let ws_root: Option<std::path::PathBuf> = reg
                                            .get_project(&pid)
                                            .await
                                            .ok()
                                            .flatten()
                                            .and_then(|p| {
                                                p.properties
                                                    .git_repo
                                                    .as_acquired()
                                                    .map(|w| std::path::PathBuf::from(&w.path))
                                            });
                                        for file_val in files {
                                            let Some(raw_path) = file_val["path"]
                                                .as_str()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                            else {
                                                continue;
                                            };
                                            let path_buf = std::path::PathBuf::from(raw_path);
                                            let full_path = if path_buf.is_absolute() {
                                                path_buf
                                            } else if let Some(ref root) = ws_root {
                                                root.join(&path_buf)
                                            } else {
                                                path_buf
                                            };
                                            let title = file_val["title"]
                                                .as_str()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_string)
                                                .unwrap_or_else(|| {
                                                    full_path
                                                        .file_name()
                                                        .and_then(|n| n.to_str())
                                                        .unwrap_or("Artifact")
                                                        .to_string()
                                                });
                                            let caption = file_val["caption"]
                                                .as_str()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_string);
                                            let requested_by_user = file_val["requested_by_user"]
                                                .as_bool()
                                                .unwrap_or(is_user_directive);
                                            let retention_override = file_val["retention"]
                                                .as_str()
                                                .and_then(|r| {
                                                    ArtifactRetentionPolicy::parse(r, None).ok()
                                                });
                                            match port
                                                .ingest_file_artifact(ProjectArtifactIngestRequest {
                                                    project_id: pid.clone(),
                                                    source_path: full_path,
                                                    title,
                                                    caption,
                                                    source_kind: ArtifactSourceKind::ProjectManager,
                                                    source_id: Some(format!("pm:{pid}")),
                                                    backing_project_id: None,
                                                    work_item_id: None,
                                                    requested_by_user,
                                                    retention_override,
                                                })
                                                .await
                                            {
                                                Ok(art) => resolved.push(art),
                                                Err(e) => warnings.push(format!(
                                                    "failed to ingest `{raw_path}`: {e}"
                                                )),
                                            }
                                        }
                                    }

                                    if resolved.is_empty() {
                                        let detail = if warnings.is_empty() {
                                            "pass non-empty `artifact_ids` or `files`".to_string()
                                        } else {
                                            warnings.join("; ")
                                        };
                                        return Ok(ToolOutput::error(format!(
                                            "share_artifact(publish) had no live artifacts to share: {detail}"
                                        )));
                                    }

                                    let gallery_title = args["title"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .unwrap_or_else(|| format!("Project Artifacts ({pid})"));
                                    let summary_text = args["summary"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string);
                                    let any_ephemeral = resolved.iter().any(|a| {
                                        matches!(
                                            a.retention,
                                            ArtifactRetentionPolicy::Ephemeral { .. }
                                        )
                                    });
                                    let body_note = summary_text.clone().unwrap_or_else(|| {
                                        if any_ephemeral {
                                            format!(
                                                "Shared {} artifact(s) for `{pid}` (auto-purges after retention window unless Saved/Pinned on the card).",
                                                resolved.len()
                                            )
                                        } else {
                                            format!(
                                                "Shared {} artifact(s) for `{pid}`.",
                                                resolved.len()
                                            )
                                        }
                                    });

                                    let widget_items: Vec<ArtifactGalleryItemWidget> = resolved
                                        .iter()
                                        .map(|a| ArtifactGalleryItemWidget {
                                            artifact_id: a.id.clone(),
                                            project_id: a.project_id.to_string(),
                                            title: a.title.clone(),
                                            caption: a.caption.clone(),
                                            artifact_kind: a.kind.as_str().to_string(),
                                            mime_type: a.mime_type.clone(),
                                            url: a.content_url(),
                                            size_bytes: a.size_bytes,
                                            source_kind: a.source_kind.as_str().to_string(),
                                            retention: a.retention.policy_name().to_string(),
                                            expires_at: a.expires_at.map(|t| t.to_rfc3339()),
                                            duration_ms: a.duration_ms,
                                            viewed_at: a.viewed_at.map(|t| t.to_rfc3339()),
                                            view_count: a.view_count,
                                        })
                                        .collect();
                                    let gallery = ArtifactGalleryWidget {
                                        project_id: pid.to_string(),
                                        title: gallery_title.clone(),
                                        summary: summary_text,
                                        artifacts: widget_items,
                                    };
                                    let mut facts = OutboundFacts::default()
                                        .with_subject(gallery_title.clone())
                                        .with_fact(body_note.clone());
                                    if any_ephemeral {
                                        facts = facts.with_fact(
                                            "Ephemeral captures automatically purge unless saved/pinned in the interactive card below.",
                                        );
                                    }
                                    let item = OutboundItem::progress_report(
                                        format!("project:{pid}"),
                                        body_note,
                                    )
                                    .with_lane("project")
                                    .with_destination(pub_dest)
                                    .with_project(pid.to_string())
                                    .with_burst(bid)
                                    .with_source_message_ids(src_msg_ids)
                                    .with_batchable(false)
                                    .with_facts(facts)
                                    .with_title(gallery_title)
                                    .with_widget(ChatWidget::ArtifactGallery(gallery));

                                    match outbound.publish(item).await {
                                        Ok(msg_id) => {
                                            let ids_joined = resolved
                                                .iter()
                                                .map(|a| a.id.as_str())
                                                .collect::<Vec<_>>()
                                                .join(", ");
                                            let warn_suffix = if warnings.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" Warnings: {}", warnings.join("; "))
                                            };
                                            Ok(ToolOutput::text(format!(
                                                "Shared {} artifact(s) [{ids_joined}] in an interactive Chat gallery ({msg_id}).{warn_suffix}",
                                                resolved.len()
                                            )))
                                        }
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "share_artifact(publish) failed: {e}"
                                        ))),
                                    }
                                }
                                "feedback" => {
                                    let Some(port) = artifacts_port.as_ref() else {
                                        return Ok(ToolOutput::error(
                                            "artifact feedback routing requires the runtime artifact backend",
                                        ));
                                    };
                                    let Some(artifact_id) = args["artifact_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    else {
                                        return Ok(ToolOutput::error(
                                            "share_artifact(feedback) requires `artifact_id`",
                                        ));
                                    };
                                    let rating = args["rating"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("mixed")
                                        .to_string();
                                    let notes = args["notes"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    let backing_override = args["backing_project_id"]
                                        .as_str()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToString::to_string);
                                    match port
                                        .submit_artifact_feedback(ProjectArtifactFeedbackRequest {
                                            project_id: pid.clone(),
                                            artifact_id: artifact_id.to_string(),
                                            rating,
                                            notes,
                                            backing_project_id: backing_override,
                                        })
                                        .await
                                    {
                                        Ok(msg) => Ok(ToolOutput::text(msg)),
                                        Err(e) => Ok(ToolOutput::error(format!(
                                            "share_artifact(feedback) failed: {e}"
                                        ))),
                                    }
                                }
                                other => Ok(ToolOutput::error(format!(
                                    "unknown share_artifact action '{other}' (expected publish|list|pin|unpin|retain|delete|purge|feedback)"
                                ))),
                            }
                        }
                    },
                );
            }
        }

        if let Some(ref attached_port) = self.attached_tools {
            for tool in &active_attached_tools {
                let port = Arc::clone(attached_port);
                let entity_id_for_tool = pm_entity_id.clone();
                let pid = project_id.clone();
                let tool_name = tool.tool_name.clone();
                let ev = events.clone();
                let serialized = serde_json::to_string(&tool.parameters_schema).unwrap_or_default();
                tool_schema_chars += tool.tool_name.len() + tool.description.len() + serialized.len();
                tool_schema_hasher_buf.push_str(&tool.tool_name);
                tool_schema_hasher_buf.push(':');
                tool_schema_hasher_buf.push_str(&serialized);
                let spec = ToolSpec::new(
                    tool.tool_name.clone(),
                    tool.description.clone(),
                    tool.parameters_schema.clone(),
                );
                builder = builder.tool_fn(spec, move |args: Value, _ctx: RunContext| {
                    let port = Arc::clone(&port);
                    let entity_id = entity_id_for_tool.clone();
                    let pid = pid.clone();
                    let tname = tool_name.clone();
                    let ev = ev.clone();
                    async move {
                        match port
                            .invoke_attached_tool(&entity_id, &pid, &tname, args, &ev)
                            .await
                        {
                            Ok(output) => Ok(ToolOutput::text(output)),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                });
            }
        }

        if tool_scope == PmToolScope::Full && self.workers.is_some() && self.outbound.is_some() {
            debug_assert_eq!(
                registered_tools.len(),
                ProjectManagerTool::ALL.len(),
                "every ProjectManagerTool variant must be registered when workers + outbound are wired"
            );
            for expected in ProjectManagerTool::ALL {
                debug_assert!(
                    registered_tools.contains(expected),
                    "missing runtime registration for ProjectManagerTool::{expected:?}"
                );
            }
        }

        // AA-012: Measure exact context composition & detect repeated unchanged blocks across
        // invocations for this project before running the model.
        let user_prompt_chars = user_prompt.chars().count();
        let tool_schema_hash = fnv1a_64(tool_schema_hasher_buf.as_bytes());
        let user_prompt_hash = fnv1a_64(user_prompt.as_bytes());
        let est_tokens = |chars: usize| -> u64 { ((chars as u64) + 3) / 4 };
        let sys_tok = est_tokens(pm_system_prompt_chars);
        let tool_tok = est_tokens(tool_schema_chars);
        let user_tok = est_tokens(user_prompt_chars);
        let stable_prefix_tok = sys_tok + tool_tok;
        let mut repeated_blocks = Vec::new();
        let mut repeated_tok = 0u64;
        if let Ok(mut hash_map) = self.last_context_hashes.lock() {
            let prev = hash_map.entry(project_id.clone()).or_default();
            if prev.get("system_prompt") == Some(&pm_system_prompt_hash) {
                repeated_blocks.push("system_prompt".to_string());
                repeated_tok += sys_tok;
            }
            if prev.get("tool_schemas") == Some(&tool_schema_hash) {
                repeated_blocks.push("tool_schemas".to_string());
                repeated_tok += tool_tok;
            }
            if prev.get("user_prompt") == Some(&user_prompt_hash) {
                repeated_blocks.push("user_prompt".to_string());
                repeated_tok += user_tok;
            }
            prev.insert("system_prompt".to_string(), pm_system_prompt_hash);
            prev.insert("tool_schemas".to_string(), tool_schema_hash);
            prev.insert("user_prompt".to_string(), user_prompt_hash);
        }
        // Populate real KB docs, project history, active composable contexts, and excluded items
        // so PM's captured runtime ContextCompositionReportDto (ANV-20) never shadows live_context with zeros.
        let mut kb_items_json = Vec::new();
        let mut kb_tok_total = 0u64;
        let mut excluded_items_json = Vec::new();
        let mut excluded_tok_total = 0u64;
        const PM_KB_SUMMARY_BUDGET_CHARS: usize = 8000;
        if let Ok(docs) = registry.kb().list_docs(&project_id).await {
            let mut used = 0usize;
            for doc in docs {
                let chars = doc.content.chars().count();
                if used < PM_KB_SUMMARY_BUDGET_CHARS {
                    let taken = chars.min(PM_KB_SUMMARY_BUDGET_CHARS - used);
                    used += taken;
                    let tok = est_tokens(taken);
                    kb_tok_total += tok;
                    kb_items_json.push(json!({
                        "id": format!("kb:{}", doc.slug),
                        "category": "kb",
                        "title": doc.title,
                        "source": format!("{}.md", doc.slug),
                        "chars": taken,
                        "estimated_tokens": tok,
                        "selection_reason": if doc.slug == "overview" {
                            "Primary project overview doc injected into PM plinth"
                        } else {
                            "Fits within 8,000-char project KB summary budget"
                        },
                        "preview": truncate_str(&doc.content, 200),
                        "full_content": doc.content.chars().take(taken).collect::<String>(),
                        "origin_kind": "project_kb",
                        "origin_label": "Project KB",
                        "origin_location": format!("projects/{project_id}/kb/{}.md", doc.slug),
                        "injection_channel": "user_prompt (project plinth KB section)",
                        "source_node_id": format!("project:{project_id}"),
                    }));
                    if chars > taken {
                        let dropped = chars - taken;
                        let dt = est_tokens(dropped);
                        excluded_tok_total += dt;
                        excluded_items_json.push(json!({
                            "id": format!("kb:{}:overflow", doc.slug),
                            "category": "kb",
                            "title": format!("{} (tail overflow)", doc.title),
                            "source": format!("{}.md", doc.slug),
                            "chars": dropped,
                            "estimated_tokens": dt,
                            "exclusion_reason": "Truncated by 8,000-char PM KB summary budget",
                        }));
                    }
                } else {
                    let dt = est_tokens(chars);
                    excluded_tok_total += dt;
                    excluded_items_json.push(json!({
                        "id": format!("kb:{}", doc.slug),
                        "category": "kb",
                        "title": doc.title,
                        "source": format!("{}.md", doc.slug),
                        "chars": chars,
                        "estimated_tokens": dt,
                        "exclusion_reason": "Excluded: 8,000-char PM KB budget exhausted by earlier docs",
                    }));
                }
            }
        }
        let mut history_items_json = Vec::new();
        let mut history_tok_total = 0u64;
        if let Ok(all_items) = registry.list_work_items(&project_id).await {
            let mut recent_done = 0usize;
            for wi in all_items {
                let text = format!(
                    "{}: {} {}",
                    wi.id,
                    wi.title,
                    wi.result_summary
                        .as_deref()
                        .or(wi.progress_note.as_deref())
                        .unwrap_or(&wi.prompt)
                );
                let chars = text.chars().count();
                let tok = est_tokens(chars);
                if wi.status.is_open() {
                    history_tok_total += tok;
                    history_items_json.push(json!({
                        "id": wi.id.to_string(),
                        "category": "project_history",
                        "title": format!("[{}] {}", wi.status.as_str(), wi.title),
                        "source": format!("projects/{project_id}/stack"),
                        "chars": chars,
                        "estimated_tokens": tok,
                        "selection_reason": format!("Open stack item (priority {}, status={})", wi.priority, wi.status.as_str()),
                        "preview": truncate_str(&wi.prompt, 160),
                        "full_content": text,
                        "origin_kind": "stack_state",
                        "origin_label": "Project Stack DB",
                        "origin_location": format!("projects.db -> work_items/{project_id}/{}", wi.id),
                        "injection_channel": "user_prompt (project plinth stack)",
                        "source_node_id": format!("project:{project_id}"),
                    }));
                } else if wi.status == WorkItemStatus::Completed && recent_done < 5 {
                    recent_done += 1;
                    history_tok_total += tok;
                    history_items_json.push(json!({
                        "id": wi.id.to_string(),
                        "category": "project_history",
                        "title": format!("[completed] {}", wi.title),
                        "source": format!("projects/{project_id}/history"),
                        "chars": chars,
                        "estimated_tokens": tok,
                        "selection_reason": "Included in compact recent_terminal plinth history",
                        "preview": wi.result_summary.as_deref().map(|s| truncate_str(s, 160)),
                        "full_content": text,
                        "origin_kind": "stack_state",
                        "origin_label": "Project Stack History",
                        "origin_location": format!("projects.db -> work_items/{project_id}/{}", wi.id),
                        "injection_channel": "user_prompt (recent completed history)",
                        "source_node_id": format!("project:{project_id}"),
                    }));
                } else {
                    excluded_tok_total += tok;
                    excluded_items_json.push(json!({
                        "id": wi.id.to_string(),
                        "category": "project_history",
                        "title": format!("[{}] {}", wi.status.as_str(), wi.title),
                        "source": format!("projects/{project_id}/history"),
                        "chars": chars,
                        "estimated_tokens": tok,
                        "exclusion_reason": "Older/terminal item omitted from compact PM plinth",
                    }));
                }
            }
        }
        let mut active_inst_json = vec![
            json!({
                "id": "pm:system_prompt",
                "category": "instructions",
                "title": "Project Manager System Prompt (Core Prefix)",
                "source": "anvil-project-manager/core",
                "chars": PROJECT_FLOOR_SYSTEM_PROMPT.chars().count(),
                "estimated_tokens": est_tokens(PROJECT_FLOOR_SYSTEM_PROMPT.chars().count()),
                "selection_reason": "Stable cacheable core system prompt for PM invocations",
                "preview": truncate_str(PROJECT_FLOOR_SYSTEM_PROMPT, 220),
                "full_content": PROJECT_FLOOR_SYSTEM_PROMPT,
                "origin_kind": "built_in_prompt",
                "origin_label": "Built-in Crate Prompt",
                "origin_location": "crates/anvil-project-manager/src/manager.rs :: PROJECT_FLOOR_SYSTEM_PROMPT",
                "injection_channel": "system_prompt (core stable prefix)",
                "source_node_id": format!("project:{project_id}"),
            }),
            json!({
                "id": "pm:tool_schemas",
                "category": "instructions",
                "title": format!(
                    "Registered PM tool schemas ({} built-in + {} attached, scope={})",
                    registered_tools.len(),
                    active_attached_tools.len(),
                    tool_scope.as_str()
                ),
                "source": "anvil-project-manager/tools",
                "chars": tool_schema_chars,
                "estimated_tokens": tool_tok,
                "selection_reason": "Trigger-scoped callable PM control-plane tools plus operator-attached entity tools",
                "preview": registered_tools
                    .iter()
                    .map(|t| t.name().to_string())
                    .chain(active_attached_tools.iter().map(|t| t.tool_name.clone()))
                    .collect::<Vec<_>>()
                    .join(", "),
                "full_content": registered_tools
                    .iter()
                    .map(|t| format!("- `{}`: {}", t.name(), t.description()))
                    .chain(active_attached_tools.iter().map(|t| format!(
                        "- `{}` [attached]: {}",
                        t.tool_name, t.description
                    )))
                    .collect::<Vec<_>>()
                    .join("\n"),
                "origin_kind": "tool_schema",
                "origin_label": "PM Tool Registry",
                "origin_location": "crates/anvil-tools/src/lib.rs :: ProjectManagerTool + EntityAttachedTools",
                "injection_channel": "tools[] JSON schemas (stable prefix)",
                "source_node_id": format!("project:{project_id}"),
            }),
        ];
        for tool in &active_attached_tools {
            if !tool.usage_context.trim().is_empty() {
                let chars = tool.usage_context.chars().count();
                active_inst_json.push(json!({
                    "id": format!("attached_tool:{}", tool.tool_name),
                    "category": "instructions",
                    "title": format!("Attached Tool Context: {}", tool.display_name),
                    "source": format!("attached_tools/{}/{}", pm_entity_id, tool.tool_name),
                    "chars": chars,
                    "estimated_tokens": est_tokens(chars),
                    "selection_reason": format!("Operator-attached entity tool `{}` scoped to `{}`", tool.tool_name, pm_entity_id),
                    "preview": truncate_str(&tool.usage_context, 220),
                    "full_content": tool.usage_context,
                    "origin_kind": "attached_tool",
                    "origin_label": "Entity Attached Tool",
                    "origin_location": format!("entity:{} :: tool:{}", pm_entity_id, tool.tool_name),
                    "injection_channel": "system_prompt (attached entity tools)",
                    "source_node_id": format!("project:{project_id}"),
                }));
            }
        }
        let active_ctx_ids: std::collections::HashSet<&str> =
            pm_composed.active.iter().map(|c| c.id.as_str()).collect();
        for ctx in &pm_composed.active {
            let chars = ctx.directive.chars().count();
            active_inst_json.push(json!({
                "id": ctx.id,
                "category": "instructions",
                "title": format!("[{:?}] {}", ctx.kind, ctx.name),
                "source": format!("composable_context:{}", ctx.id),
                "chars": chars,
                "estimated_tokens": est_tokens(chars),
                "selection_reason": format!("Enabled composable context (scope={:?}, priority={})", ctx.scope, ctx.priority),
                "preview": truncate_str(&ctx.directive, 180),
                "full_content": ctx.directive,
                "origin_kind": "composable_context",
                "origin_label": "Laws & Contexts Hub",
                "origin_location": format!("Contexts Hub -> {} ({:?}, p{})", ctx.id, ctx.kind, ctx.priority),
                "injection_channel": "system_prompt (appended composable law)",
                "source_node_id": "contexts_hub",
            }));
        }
        if let Ok(all_ctxs) = registry.list_composable_contexts().await {
            for ctx in all_ctxs {
                if !active_ctx_ids.contains(ctx.id.as_str()) {
                    let chars = ctx.directive.chars().count();
                    let dt = est_tokens(chars);
                    excluded_tok_total += dt;
                    excluded_items_json.push(json!({
                        "id": ctx.id,
                        "category": "instructions",
                        "title": format!("[{:?}] {}", ctx.kind, ctx.name),
                        "source": format!("composable_context:{}", ctx.id),
                        "chars": chars,
                        "estimated_tokens": dt,
                        "exclusion_reason": if !ctx.enabled {
                            "Context is disabled globally".to_string()
                        } else {
                            format!("Scope ({:?}) or target filter did not match project_manager / {}", ctx.scope, project_id)
                        },
                    }));
                }
            }
        }
        let trigger_only_tok = user_tok.saturating_sub(kb_tok_total + history_tok_total);
        let context_report_json = Some(json!({
            "target_role": "project_manager",
            "project_id": project_id.to_string(),
            "context_policy": "scoped_stable_prefix",
            "included_kb_docs": kb_items_json,
            "project_history": history_items_json,
            "selected_skills": [],
            "active_instructions": active_inst_json,
            "relevant_conversations": [
                {
                    "id": "pm:trigger_prompt",
                    "category": "conversations",
                    "title": if is_user_directive { "User directive + scoped project context" } else { "Background trigger + scoped project context" },
                    "source": "anvil-project-manager/trigger",
                    "chars": user_prompt_chars,
                    "estimated_tokens": trigger_only_tok.max(1),
                    "selection_reason": "Scoped target project plinth, inline builder state, and trigger delta",
                    "preview": truncate_str(&user_prompt, 240),
                }
            ],
            "excluded_context": excluded_items_json,
            "token_breakdown": {
                "kb_tokens": kb_tok_total,
                "project_history_tokens": history_tok_total,
                "skills_tokens": 0,
                "instructions_tokens": stable_prefix_tok,
                "conversations_tokens": trigger_only_tok.max(1),
                "total_estimated_tokens": stable_prefix_tok + user_tok,
                "excluded_estimated_tokens": excluded_tok_total
            },
            "repeated_unchanged_blocks": repeated_blocks,
            "repeated_unchanged_estimated_tokens": repeated_tok,
            "stable_prefix_estimated_tokens": stable_prefix_tok,
            "tool_schema_estimated_tokens": tool_tok,
            "composed_prompt_preview": truncate_str(&user_prompt, 1200),
            "generated_at": chrono::Utc::now().to_rfc3339(),
        }));

        let user_prompt = if let Some(ref bq) = self.builder_questions
            && let Some(q_mem) = bq.format_project_question_memory(&project_id).await
        {
            format!("{user_prompt}\n\n{q_mem}")
        } else {
            user_prompt
        };
        let h = builder.0.build()?;
        let out = match h.run(user_prompt).await {
            Ok(out) => out,
            Err(HarnessError::MaxTurnsExceeded(limit))
                if mutated_stack.load(Ordering::SeqCst)
                    || dispatched_in_run.load(Ordering::SeqCst) =>
            {
                let configured_model = {
                    let configured = self.model.name().trim();
                    if configured.is_empty() {
                        None
                    } else {
                        Some(configured.to_string())
                    }
                };
                let last_action = last_action_summary
                    .lock()
                    .ok()
                    .and_then(|g| g.clone());
                let summary = match (dispatched_in_run.load(Ordering::SeqCst), last_action) {
                    (true, Some(action)) => format!(
                        "{action} (Stopped after {limit} turns; the builder is running asynchronously and will report back automatically on completion.)"
                    ),
                    (true, None) => format!(
                        "Dispatched work on `{project_id}` and stopped at the {limit}-turn cap; the builder is running asynchronously and will report back automatically on completion."
                    ),
                    (false, Some(action)) => format!(
                        "Updated `{project_id}` ({action}) before reaching the {limit}-turn cap."
                    ),
                    (false, None) => format!(
                        "Updated `{project_id}` stack before reaching the {limit}-turn cap."
                    ),
                };
                let in_tok = accumulated_input_tokens.load(Ordering::Relaxed);
                let cached_tok = accumulated_cached_input_tokens
                    .load(Ordering::Relaxed)
                    .min(in_tok);
                return Ok(ProjectOrganizerOutput {
                    summary,
                    model: configured_model,
                    input_tokens: in_tok,
                    output_tokens: accumulated_output_tokens.load(Ordering::Relaxed),
                    cached_input_tokens: cached_tok,
                    uncached_input_tokens: in_tok.saturating_sub(cached_tok),
                    tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
                    mutated_stack: mutated_stack.load(Ordering::SeqCst),
                    published_to_outbound: published_to_outbound.load(Ordering::SeqCst),
                    accepted_receipt_hint: if is_user_directive {
                        snapshot_receipt_hint(&project_id, &accepted_mutations)
                            .or_else(|| snapshot_completed_receipt_hint(&project_id, &completed_work_ids))
                    } else {
                        snapshot_completed_receipt_hint(&project_id, &completed_work_ids)
                    },
                    context_report_json,
                });
            }
            Err(err) => return Err(err.into()),
        };

        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!active_pm_model_name.is_empty()).then_some(active_pm_model_name));

        let summary = out.final_message.content.trim().to_string();
        let total_input_tokens = out
            .usage
            .input_tokens
            .max(accumulated_input_tokens.load(Ordering::Relaxed));
        let cached_input_tokens = out
            .final_message
            .metadata
            .get("cached_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            .max(accumulated_cached_input_tokens.load(Ordering::Relaxed))
            .min(total_input_tokens);
        let uncached_input_tokens = total_input_tokens.saturating_sub(cached_input_tokens);

        Ok(ProjectOrganizerOutput {
            summary: if summary.is_empty() {
                format!("Project Floor Agent updated `{project_id}`.")
            } else {
                summary
            },
            model,
            input_tokens: total_input_tokens,
            output_tokens: out
                .usage
                .output_tokens
                .max(accumulated_output_tokens.load(Ordering::Relaxed)),
            cached_input_tokens,
            uncached_input_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
            mutated_stack: mutated_stack.load(Ordering::SeqCst),
            published_to_outbound: published_to_outbound.load(Ordering::SeqCst),
            accepted_receipt_hint: if is_user_directive {
                snapshot_receipt_hint(&project_id, &accepted_mutations)
                    .or_else(|| snapshot_completed_receipt_hint(&project_id, &completed_work_ids))
            } else {
                snapshot_completed_receipt_hint(&project_id, &completed_work_ids)
            },
            context_report_json,
        })
    }

    async fn render_builder_context(
        &self,
        project_id: &ProjectId,
        registry: &ProjectRegistry,
    ) -> String {
        render_builder_context_snapshot(self.workers.as_ref(), project_id, registry, false).await
    }
}

pub(crate) async fn render_builder_context_snapshot(
    workers: Option<&WorkerRegistry>,
    project_id: &ProjectId,
    registry: &ProjectRegistry,
    readonly: bool,
) -> String {
    let Ok(Some(proj)) = registry.get_project(project_id).await else {
        return String::new();
    };
    let mut out = String::new();
    out.push_str("## Workspace & Builder Harness State\n");
    match &proj.properties.git_repo {
        PropertyState::Missing => {
            out.push_str("- git_repo property: MISSING (Property Steward ACTIVE — do NOT guess real repo paths; ask user or offer isolated scratch git init)\n");
        }
        PropertyState::Dismissed => {
            out.push_str("- git_repo property: DISMISSED (permanently silent — do NOT ask about git)\n");
        }
        PropertyState::Acquired(b) => {
            out.push_str(&format!(
                "- git_repo property: ACQUIRED ({}, branch={})\n",
                b.compact_label(),
                b.default_branch.as_deref().unwrap_or("unknown")
            ));
        }
    }
    let mut policy_tags = Vec::new();
    if proj.properties.strict_model_lock {
        policy_tags.push("strict_model_lock=true (NO CODING-MODEL SUBSTITUTIONS)".to_string());
    } else {
        policy_tags.push("strict_model_lock=false (unlocked for lateral rotation)".to_string());
    }
    if let Some(ref floor) = proj.properties.coding_min_tier {
        policy_tags.push(format!("coding_min_tier={floor}"));
    }
    policy_tags.push(format!(
        "non_coding={}",
        if proj.properties.non_coding_flexible {
            "flexible"
        } else {
            "strict"
        }
    ));
    if let Some(ov) = proj.properties.active_temporary_override(chrono::Utc::now()) {
        let mins_left = (ov.expires_at - chrono::Utc::now()).num_minutes().max(1);
        policy_tags.push(format!(
            "ACTIVE_TEMP_OVERRIDE={}/{} ({mins_left}m left{})",
            ov.harness,
            ov.model,
            ov.revert_on_pool_reset
                .as_deref()
                .map(|p| format!(", revert on {p} reset"))
                .unwrap_or_default()
        ));
    }
    let focus_label = proj
        .properties
        .focus_rank
        .map(|r| format!("#{r}"))
        .unwrap_or_else(|| "unranked".to_string());
    let machine_lock_label = if proj.properties.machine_locked {
        "LOCKED (stays on bound host unless unlocked, user-specified, or disk pressure)"
    } else {
        "UNLOCKED (dual-machine work & testing enabled)"
    };
    out.push_str(&format!(
        "- preferred_builder: {} ({}) | {} | paused={} | focus_priority={} | machine_lock={} | stack_rev=r{}\n",
        proj.properties.preferred_harness,
        proj.properties.preferred_model,
        policy_tags.join(" | "),
        proj.properties.builder_paused,
        focus_label,
        machine_lock_label,
        proj.stack_revision
    ));

    if let Some(w) = workers
        && readonly
    {
        // Only include full worker-host listing in standalone read-only snapshots; PM prompts
        // already receive `render_scoped_cluster_context` once so hosts are not duplicated (`Cross-Node #8`).
        let hosts = w.list_worker_hosts().await;
        if !hosts.is_empty() {
            let formatted: Vec<String> = hosts
                .iter()
                .map(|h| {
                    let hs: Vec<&str> = h.harnesses.iter().map(|k| k.as_str()).collect();
                    let status = if h.online { "online" } else { "OFFLINE" };
                    let plat = match (h.os.trim(), h.environment.trim()) {
                        ("", "") => String::new(),
                        (os, "") => format!(" · {os}"),
                        ("", env) => format!(" · {env}"),
                        (os, env) if os.eq_ignore_ascii_case(env) => format!(" · {os}"),
                        (os, env) => format!(" · {os}/{env}"),
                    };
                    let caps = if h.capabilities.is_empty() {
                        String::new()
                    } else {
                        format!(" · caps=[{}]", h.capabilities.join(", "))
                    };
                    if h.is_local {
                        format!(
                            "`local` ({}, this leader · {status}{plat}{caps}) [{}]",
                            h.label,
                            hs.join(", ")
                        )
                    } else {
                        format!(
                            "`{}` (remote worker `{}` · {status}{plat}{caps}) [{}]",
                            h.label,
                            h.worker_id,
                            hs.join(", ")
                        )
                    }
                })
                .collect();
            out.push_str(&format!(
                "- connected_worker_hosts: {}\n",
                formatted.join("; ")
            ));
        }
    }
    if !proj.properties.workspace_replicas.is_empty() {
        let rep_desc: Vec<String> = proj
            .properties
            .workspace_replicas
            .iter()
            .map(|r| {
                let lbl = if r.worker_label.is_empty() {
                    r.worker_id.as_str()
                } else {
                    r.worker_label.as_str()
                };
                let dirty = if r.has_dirty_snapshot { " +dirty" } else { "" };
                let br = r
                    .branch
                    .as_deref()
                    .map(|b| format!("@{b}"))
                    .unwrap_or_default();
                format!("`{lbl}`:{}{} (gen #{}{dirty})", r.path, br, r.sync_generation)
            })
            .collect();
        out.push_str(&format!(
            "- workspace_replicas ({}): {}\n",
            rep_desc.len(),
            rep_desc.join("; ")
        ));
    }

    let desired_limit = proj.properties.desired_worktree_limit as usize;
    let mut override_streak = proj.properties.consecutive_worktree_overrides;
    if let Some(workers) = workers
        && let Some(binding) = proj.properties.git_repo.as_acquired()
    {
        let worktrees = workers
            .inspect_worktrees(&binding.worker_id, &binding.path, None)
            .await
            .unwrap_or_default();
        if !worktrees.is_empty() {
            if !readonly && worktrees.len() <= desired_limit && override_streak > 0 {
                let _ = registry.set_worktree_override_state(project_id, 0, None).await;
                override_streak = 0;
            }
            let budget_status = worktree_budget_label(worktrees.len(), desired_limit);
            out.push_str(&format!(
                "- worktree_policy: desired_limit={} | live={}/{} ({}) | override_streak={}{}\n",
                desired_limit,
                worktrees.len(),
                desired_limit,
                budget_status,
                override_streak,
                proj.properties
                    .last_worktree_override_reason
                    .as_deref()
                    .filter(|_| override_streak > 0)
                    .map(|r| format!(" | last_override=\"{}\"", truncate_str(r, 90)))
                    .unwrap_or_default()
            ));
            for wt in &worktrees {
                out.push_str(&format!("    * {}\n", format_worktree_line(wt)));
            }
        } else {
            out.push_str(&format!(
                "- worktree_policy: desired_limit={} | live=0 | override_streak={}\n",
                desired_limit, override_streak
            ));
        }
    } else {
        out.push_str(&format!(
            "- worktree_policy: desired_limit={} (soft target)\n",
            desired_limit
        ));
    }

    let active_leases = registry.list_active_leases(project_id).await.unwrap_or_default();
    if !active_leases.is_empty() {
        out.push_str(&format!("- active_stack_leases ({}):\n", active_leases.len()));
        for lease in &active_leases {
            let claimed = if lease.claimed_work_ids.is_empty() {
                "none".to_string()
            } else {
                lease
                    .claimed_work_ids
                    .iter()
                    .map(|w| w.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let role_tag = lease
                .role
                .as_deref()
                .map(|r| format!(" | role={r}"))
                .unwrap_or_default();
            let scope_tag = if lease.owned_paths.is_empty() {
                " | scope=WHOLE_WORKSPACE".to_string()
            } else {
                format!(" | owned_paths=[{}]", lease.owned_paths.join(", "))
            };
            let wt_tag = lease
                .worktree_path
                .as_deref()
                .map(|p| format!(" | worktree={p}"))
                .unwrap_or_default();
            let skills_tag = if lease.skills.is_empty() {
                String::new()
            } else {
                format!(" | skills=[{}]", lease.skills.join(", "))
            };
            out.push_str(&format!(
                "    * {} [{}]{role_tag} | access={} | context={} | state={} | rev=r{} | round={}/{} | claimed=[{}]{scope_tag}{wt_tag}{skills_tag} | baseline_head={}{}\n",
                lease.lease_id,
                lease.harness_kind,
                lease.access.as_str(),
                lease.context_policy.as_str(),
                lease.state.as_str(),
                lease.stack_revision,
                lease.negotiation_round,
                MAX_NEGOTIATION_ROUNDS,
                claimed,
                lease.baseline_git_head.as_deref().unwrap_or("unborn"),
                lease
                    .note
                    .as_deref()
                    .map(|n| format!(" | note=\"{}\"", truncate_str(n, 100)))
                    .unwrap_or_default()
            ));
        }
    } else {
        out.push_str("- active_stack_leases: NONE (free to open 1+ disjoint scoped leases)\n");
    }

    if let Ok((_, stored_total)) = registry.list_recent_harness_events(project_id, 1).await {
        out.push_str(&format!(
            "- stored_verbatim_harness_events: {} (live state embedded below; only call `inspect_working_thread` if you need raw event history)\n",
            stored_total
        ));
    }

    // AA-013: Probe all 4 harnesses concurrently instead of 4 sequential remote RPC awaits!
    let mut any_live_thread = false;
    if let Some(workers) = workers
        && let Some(binding) = proj.properties.git_repo.as_acquired()
    {
        let (s_pi, s_codex, s_claude, s_agy, s_master) = tokio::join!(
            workers.thread_snapshot(project_id, &binding.worker_id, HarnessKind::Pi),
            workers.thread_snapshot(project_id, &binding.worker_id, HarnessKind::Codex),
            workers.thread_snapshot(project_id, &binding.worker_id, HarnessKind::Claude),
            workers.thread_snapshot(project_id, &binding.worker_id, HarnessKind::Agy),
            workers.thread_snapshot(project_id, &binding.worker_id, HarnessKind::Master),
        );
        for (h, res) in [
            (HarnessKind::Pi, s_pi),
            (HarnessKind::Codex, s_codex),
            (HarnessKind::Claude, s_claude),
            (HarnessKind::Agy, s_agy),
            (HarnessKind::Master, s_master),
        ] {
            if let Ok(Some(snap)) = res {
                any_live_thread = true;
                out.push_str(&format!(
                    "- managed_thread[{}]: {} | state={} | active_tool={} | pending_steer={} | pending_follow_up={}\n",
                    h,
                    snap.thread_id,
                    if snap.is_busy { "BUSY" } else { "IDLE" },
                    snap.active_tool.as_deref().unwrap_or("none"),
                    snap.pending_steering,
                    snap.pending_follow_up
                ));
                if let Some(ref ps) = snap.paired_state {
                    out.push_str(&format!(
                        "  paired_pair: master={}:{} ({}) -> sub={}:{} ({}) | mode={} | handoffs={}\n",
                        ps.master_harness.as_str(),
                        ps.master_model,
                        ps.master_status.as_str(),
                        ps.subordinate_harness.as_str(),
                        ps.subordinate_model,
                        ps.subordinate_status.as_str(),
                        ps.master_access.short_tag(),
                        ps.handoff_count
                    ));
                }
                if !snap.rolling_summary.trim().is_empty() {
                    out.push_str(&format!("- managed_thread_summary[{h}]:\n"));
                    for line in snap
                        .rolling_summary
                        .lines()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        out.push_str(&format!("    {line}\n"));
                    }
                }
            }
        }
    }
    if !any_live_thread {
        out.push_str("- managed_threads: (none started yet — all builders idle)\n");
    }

    if let Ok(threads) = registry.list_threads(project_id).await {
        let externals: Vec<_> = threads
            .into_iter()
            .filter(|t| t.ownership == ThreadOwnership::External)
            .take(3)
            .collect();
        if !externals.is_empty() {
            out.push_str("- external_threads (read-only context):\n");
            for ext in externals {
                out.push_str(&format!(
                    "    * [{} {} @ {}] {}\n",
                    ext.harness_kind,
                    ext.model,
                    ext.worker_id,
                    truncate_str(&ext.rolling_summary, 220)
                ));
            }
        }
    }

    let project_props_for_hall = registry
        .get_project(project_id)
        .await
        .ok()
        .flatten()
        .map(|p| p.properties)
        .unwrap_or_default();
    if let Ok(profiles) = registry.list_agent_profiles(project_id).await {
        let enabled: Vec<_> = profiles
            .into_iter()
            .filter(|p| {
                p.enabled
                    && !project_props_for_hall.is_agent_disabled(&p.id)
                    && !(p.is_artifact_producer()
                        && p.backing_project_id
                            .as_deref()
                            .is_some_and(|bp| bp.trim().eq_ignore_ascii_case(project_id.as_str())))
            })
            .collect();
        if !enabled.is_empty() {
            out.push_str("\n## Shared Agent Hall Profiles (invoke via `invoke_agent(profile_id=..., ...)` or schedule via `schedule_task(target_kind=\"run_agent\", target_agent_id=...)`)\n");
            out.push_str("NOTE: `[BUILTIN]` and `[OPERATOR]` profiles are protected — you may invoke or schedule them, NEVER modify/pause/delete them. `[PM]` profiles were created by Project Managers from context and may be refined/retired. When a `[PROJECT CLONE]` exists for this project alongside a generic default of the same kind, prefer the project clone unless asked otherwise.\n");
            if project_props_for_hall.preview_url.is_some()
                || project_props_for_hall.launch_hint.is_some()
            {
                out.push_str(&format!(
                    "- Project Default Runtime Wiring (auto-applied to Human Trier & Artifact Producer runs unless overridden): preview_url={}, launch_hint={}\n",
                    project_props_for_hall
                        .preview_url
                        .as_deref()
                        .unwrap_or("(unset)"),
                    project_props_for_hall
                        .launch_hint
                        .as_deref()
                        .unwrap_or("(unset)")
                ));
            }
            for p in enabled {
                let trigger_tags: Vec<String> = p
                    .triggers
                    .iter()
                    .map(|t| match t {
                        AgentTrigger::Manual => "manual".to_string(),
                        AgentTrigger::OnAgentSettled {
                            harnesses,
                            path_globs,
                        } => {
                            let h = if harnesses.is_empty() {
                                "*".to_string()
                            } else {
                                harnesses.join(",")
                            };
                            let g = if path_globs.is_empty() {
                                "*".to_string()
                            } else {
                                path_globs.join(",")
                            };
                            format!("on_agent_settled(h={h}, paths={g})")
                        }
                        AgentTrigger::OnStackDrained {
                            ignore_internal_work,
                        } => {
                            if *ignore_internal_work {
                                "on_stack_drained(user_work)".to_string()
                            } else {
                                "on_stack_drained(all)".to_string()
                            }
                        }
                        AgentTrigger::Timer { interval_secs, .. } => {
                            format!("timer(every {interval_secs}s)")
                        }
                    })
                    .collect();
                let skills_part = if p.skills.is_empty() {
                    String::new()
                } else {
                    format!(" | skills=[{}]", p.skills.join(", "))
                };
                let ctx_part = if p.process_contexts.is_empty() {
                    String::new()
                } else {
                    format!(" | process_contexts=[{}]", p.process_contexts.join(", "))
                };
                let harness_part = match p.effective_harness() {
                    Some(h) => format!(" | harness={h}"),
                    None => String::new(),
                };
                let model_part = match p.model.as_deref() {
                    Some(m) if !m.trim().is_empty() => format!("{harness_part} | model={}", m.trim()),
                    _ => harness_part,
                };
                let tools_part = if p.allowed_tools.is_empty() {
                    String::new()
                } else {
                    format!(" | tools=[{}]", p.allowed_tools.join(", "))
                };
                let cmds_part = if p.allowed_commands.is_empty() {
                    String::new()
                } else {
                    format!(" | cmds=[{}]", p.allowed_commands.join(", "))
                };
                let origin_badge = match p.origin {
                    AgentOrigin::Operator => "OPERATOR · hand-tailored".to_string(),
                    AgentOrigin::ProjectManager => match p.created_by_project.as_deref() {
                        Some(creator) if !creator.trim().is_empty() => format!("PM · {creator}"),
                        _ => "PM".to_string(),
                    },
                    AgentOrigin::Builtin => "BUILTIN".to_string(),
                };
                let kind_badge = if p.is_human_trier() {
                    "HUMAN_TRIER · runs app as user".to_string()
                } else if p.is_artifact_producer() {
                    match p.backing_project_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        Some(bp) => format!("ARTIFACT_PRODUCER · backed by `{bp}`"),
                        None => "ARTIFACT_PRODUCER · creates media/file artifacts".to_string(),
                    }
                } else {
                    "SPECIALIST".to_string()
                };
                let url_part = match project_props_for_hall
                    .tuning_for_agent(&p.id)
                    .and_then(|t| t.target_url.as_deref())
                    .or(project_props_for_hall.preview_url.as_deref())
                    .or(p.target_url.as_deref())
                {
                    Some(u) if !u.trim().is_empty() => format!(" | url={}", u.trim()),
                    _ => String::new(),
                };
                let clone_part = if !p.bound_projects.is_empty() {
                    " | PROJECT CLONE"
                } else {
                    ""
                };
                let tuned_part = if project_props_for_hall.tuning_for_agent(&p.id).is_some() {
                    " | PROJECT TUNED"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "- `{}` ({}) [{origin_badge} | {kind_badge}{clone_part}{tuned_part} | access={} | triggers=[{}]{model_part}{url_part}{tools_part}{skills_part}{ctx_part}{cmds_part}] — {}\n",
                    p.id,
                    p.name,
                    p.access.as_str(),
                    trigger_tags.join(", "),
                    p.description
                ));
                if let Some(pm_ctx) = p.pm_context.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push_str(&format!("  - PM Context: {pm_ctx}\n"));
                }
            }
        }
    }

    if let Ok(scheduled) = registry.list_scheduled_tasks(Some(project_id)).await {
        let active_tasks: Vec<_> = scheduled.into_iter().filter(|t| t.enabled).collect();
        if !active_tasks.is_empty() {
            out.push_str("\n## Active Global Scheduler Tasks (cancel via `schedule_task(action=\"cancel\", task_id=...)` once fulfilled)\n");
            for t in active_tasks {
                let cadence = match t.schedule {
                    anvil_projects::ScheduleKind::OneShot { run_at } => {
                        format!("one_shot @ {}", run_at.to_rfc3339())
                    }
                    anvil_projects::ScheduleKind::Interval { interval_secs, .. } => {
                        format!("every {interval_secs}s")
                    }
                };
                let tgt = match &t.target {
                    ScheduleTarget::PingProject => "ping_project".to_string(),
                    ScheduleTarget::RunAgent {
                        profile_id,
                        target_url,
                        ..
                    } => match target_url.as_deref() {
                        Some(u) if !u.is_empty() => format!("agent:{profile_id} ({u})"),
                        _ => format!("agent:{profile_id}"),
                    },
                    ScheduleTarget::AskProjectQuestion { question, .. } => {
                        format!("ask_question:{}", truncate_str(question, 42))
                    }
                    ScheduleTarget::RunSystemOps { target_node } => {
                        match target_node.as_deref() {
                            Some(n) if !n.is_empty() => format!("system_ops:{n}"),
                            _ => "system_ops".to_string(),
                        }
                    }
                };
                let scope_note = if t.is_global() {
                    " | scope=GLOBAL * (fleet-wide; do not cancel from a single project)"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "- `{}` \"{}\" ({cadence} | target={tgt} | fires={} | harness={} | model={}{scope_note})\n",
                    t.id,
                    t.title,
                    t.fire_count,
                    t.required_harness.as_deref().unwrap_or("any"),
                    t.required_model.as_deref().unwrap_or("default"),
                ));
            }
        }
    }

    let completed_md = render_completed_work_history(registry, project_id, 8).await;
    if !completed_md.is_empty() {
        out.push('\n');
        out.push_str(&completed_md);
    }
    out.push('\n');
    out
}

#[async_trait]
impl<M: Model + Clone + 'static> ProjectStackOrganizer for HarnessProjectOrganizer<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    fn resolved_model_name(&self, project_id: &ProjectId) -> Option<String> {
        if let Some(ref reg) = self.building_models {
            let name = reg.effective_model_name(&project_manager_slot(project_id.as_str()));
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.model_name().map(str::to_string)
    }

    async fn organize(
        &self,
        mut req: ProjectOrganizeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<ProjectOrganizerOutput> {
        self.set_active_destination_for(&req.project_id, req.destination());
        let _inbox_guard = self
            .acquire_pm_inbox_turn(
                &req.project_id,
                "chat",
                format!("[{}] {}", req.intent.as_str(), req.title),
                None,
                events,
            )
            .await;
        // Refresh live project & global snapshots AFTER acquiring the serialized per-project
        // inbox lock so earlier queued turns (e.g. timers/checkpoints) are never overwritten
        // by a stale pre-lock view.
        req.project_context = render_project_plinth(registry, &req.project_id).await;
        let mut preserved_nodes = std::mem::take(&mut req.global_context.nodes);
        let preserved_quota = req.global_context.quota_summary.take();
        if preserved_nodes.is_empty()
            && let Some(ref w) = self.workers
        {
            let hosts = w.list_worker_hosts().await;
            preserved_nodes = hosts
                .into_iter()
                .map(|h| h.to_cluster_node_summary(if h.is_local { "leader" } else { "follower" }))
                .collect();
        }
        if let Ok(mut live_global) = registry.global_context().await {
            live_global.nodes = preserved_nodes;
            live_global.quota_summary = preserved_quota;
            req.global_context = live_global;
        } else {
            req.global_context.nodes = preserved_nodes;
            req.global_context.quota_summary = preserved_quota;
        }

        let requested_worker = req
            .history_tail
            .iter()
            .rev()
            .find(|m| {
                req.source_message_ids
                    .iter()
                    .any(|sid| sid == m.id.as_str())
                    && m.metadata.get("target_worker").and_then(|v| v.as_str()).is_some()
            })
            .and_then(|m| m.metadata.get("target_worker").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let existing_project = registry.get_project(&req.project_id).await.ok().flatten();
        let placement_hint = format!("{} {}", req.title, req.directive);
        let (advised_target_worker, placement_advisory_line) = resolve_project_aware_placement(
            &req.global_context.nodes,
            requested_worker.as_deref(),
            &placement_hint,
            &req.project_id,
            existing_project.as_ref(),
        );

        let builder_ctx = self.render_builder_context(&req.project_id, registry).await;
        let user_prompt =
            build_user_directive_prompt(&req, &builder_ctx, placement_advisory_line.as_deref());
        self.execute_floor_run(
            req.call_id,
            req.burst_id,
            req.project_id,
            req.source_message_ids,
            user_prompt,
            true,
            PmToolScope::Full,
            advised_target_worker,
            registry,
            events,
        )
        .await
    }

    async fn handle_trigger(
        &self,
        trigger: ProjectFloorTrigger,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<Option<ProjectOrganizerOutput>> {
        match trigger {
            ProjectFloorTrigger::UserDirective(req) => {
                self.organize(*req, registry, events).await.map(Some)
            }
            ProjectFloorTrigger::PropertyMissing {
                project_id,
                property,
            } => {
                // Deterministic 0-LLM pre-check before entering the PM Inbox Queue.
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                if property == "git_repo" && proj.properties.git_repo.is_resolved() {
                    return Ok(None);
                }
                let _inbox_guard = self
                    .acquire_pm_inbox_turn(
                        &project_id,
                        "property",
                        format!("missing {property}"),
                        None,
                        events,
                    )
                    .await;
                // Re-check after acquiring the inbox lock in case a preceding turn resolved it.
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                if property == "git_repo" && proj.properties.git_repo.is_resolved() {
                    return Ok(None);
                }
                let live_global = registry.global_context().await.unwrap_or_default();
                let plinth_text = render_project_plinth(registry, &project_id).await;
                let builder_ctx = self.render_builder_context(&project_id, registry).await;
                let burst_id = BurstId::generate();
                let call_id = format!("floor-prop-{project_id}-{}", uuid::Uuid::new_v4().simple());
                let configured_model = self.resolved_model_name(&project_id);
                let _ = events.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "project".to_string(),
                    project_id: Some(project_id.to_string()),
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!("[property_missing] {property}"),
                    context_preview: plinth_text.clone(),
                });

                let cluster_ctx = self.render_incremental_cluster_context(&project_id, &live_global);
                let prompt = format!(
                    "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                     ## Scoped Cluster Context\n{cluster_ctx}\n\
                     ## Trigger: Property Steward Check (`{property}` is MISSING)\n\
                     Project `{project_id}` needs `{property}` before launching its coding builder.\n\
                     Ask the user concisely via `publish_update` (kind=\"question\", requires_reply=true) whether they want to:\n\
                     1) bind an existing local/remote repo path,\n\
                     2) initialize a fresh isolated scratch git repo, or\n\
                     3) permanently dismiss git tracking for this project.\n\
                     Do NOT guess a real path.\n",
                );

                match self
                    .execute_floor_run(
                        call_id.clone(),
                        burst_id.clone(),
                        project_id.clone(),
                        Vec::new(),
                        prompt,
                        false,
                        PmToolScope::Full,
                        None,
                        registry,
                        events,
                    )
                    .await
                {
                    Ok(out) => {
                        let _ = events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            cached_input_tokens: out.cached_input_tokens,
                            uncached_input_tokens: out.uncached_input_tokens,
                            context_report_json: out.context_report_json.clone(),
                            latency_json: None,
                        });
                        let _ = events.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: out.model.clone().or(configured_model),
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.summary.clone(),
                        });
                        Ok(Some(out))
                    }
                    Err(e) => {
                        let _ = events.send(CategorizerEvent::ResponderFailed {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: configured_model,
                            error: e.to_string(),
                            destination: None,
                            message_ids: Vec::new(),
                        });
                        Err(e)
                    }
                }
            }
            ProjectFloorTrigger::ThreadCheckpoint {
                project_id,
                reason,
                delta_text,
            } => {
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                let worker_id = proj
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.to_string())
                    .unwrap_or_else(|| "local".to_string());
                let checkpoint_harness = reason
                    .split_once(':')
                    .and_then(|(_, h)| HarnessKind::parse_loose(h))
                    .unwrap_or(proj.properties.preferred_harness);
                let _ = events.send(CategorizerEvent::BuilderCheckpointReceived {
                    project_id: project_id.to_string(),
                    worker_id,
                    harness: checkpoint_harness.to_string(),
                    reason: reason.clone(),
                    delta_preview: truncate_str(&delta_text, 220),
                });

                // Run any matching Floor / Specialist AgentProfiles automatically on `agent_settled`,
                // delivering their structured reports straight to the Project Manager (hub-and-spoke).
                let mut specialist_reports_md = String::new();
                if reason.starts_with("agent_settled") {
                    let profiles = registry
                        .list_agent_profiles(&project_id)
                        .await
                        .unwrap_or_default();
                    let has_settled_triggers = profiles.iter().any(|p| {
                        p.enabled
                            && p.agent_kind == AgentKind::Specialist
                            && p.triggers
                                .iter()
                                .any(|t| matches!(t, AgentTrigger::OnAgentSettled { .. }))
                    });
                    if has_settled_triggers {
                        let settled_lease = registry
                            .get_active_lease_for_harness(&project_id, checkpoint_harness)
                            .await
                            .ok()
                            .flatten();
                        let owned_paths = settled_lease
                            .as_ref()
                            .map(|l| l.owned_paths.clone())
                            .unwrap_or_default();
                        let ws_path = settled_lease
                            .as_ref()
                            .and_then(|l| l.worktree_path.clone())
                            .or_else(|| {
                                proj.properties
                                    .git_repo
                                    .as_acquired()
                                    .map(|b| b.path.clone())
                            });
                        let changed_files = if let (Some(workers), Some(binding), Some(ref ws)) = (
                            self.workers.as_ref(),
                            proj.properties.git_repo.as_acquired(),
                            ws_path.as_ref(),
                        ) {
                            workers
                                .inspect_workspace_diff(&binding.worker_id, checkpoint_harness, ws)
                                .await
                                .ok()
                                .map(|ev| ev.changed_files)
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        let harness_str = checkpoint_harness.to_string();
                        for profile in profiles {
                            if profile.agent_kind != AgentKind::Specialist {
                                continue;
                            }
                            if proj.properties.is_agent_disabled(&profile.id) {
                                continue;
                            }
                            if !profile.matches_agent_settled(
                                &harness_str,
                                &changed_files,
                                &owned_paths,
                            ) {
                                continue;
                            }
                            let claimed_desc = settled_lease
                                .as_ref()
                                .map(|l| {
                                    l.claimed_work_ids
                                        .iter()
                                        .map(|w| w.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                                .unwrap_or_default();
                            let task_ctx = format!(
                                "Builder `{harness_str}` just settled ({reason}).\n\
                                 Claimed work IDs: [{claimed_desc}]\n\
                                 Lease owned_paths: [{}]\n\
                                 Changed files observed: [{}]\n\
                                 Recent thread delta:\n{}",
                                owned_paths.join(", "),
                                changed_files.join(", "),
                                truncate_str(delta_text.trim(), 1600)
                            );
                            let report = run_specialist_agent(
                                self.active_specialist_model(&project_id, profile.model.as_deref()),
                                &project_id,
                                &profile,
                                ws_path.as_deref().map(Path::new),
                                &reason,
                                &task_ctx,
                                Some(harness_str.clone()),
                                Some(
                                    SpecialistRuntimeDeps::new(registry.clone())
                                        .with_workers(self.workers.clone())
                                        .with_history(self.history.clone())
                                        .with_active_destination(Some(
                                            self.active_destination_for(&project_id),
                                        ))
                                        .with_browser_mcp(self.browser_mcp.clone()),
                                ),
                                events,
                            )
                            .await;
                            specialist_reports_md.push_str(&report.render_for_pm());
                            specialist_reports_md.push('\n');
                        }
                    }
                }

                let _inbox_guard = self
                    .acquire_pm_inbox_turn(
                        &project_id,
                        "checkpoint",
                        reason.clone(),
                        None,
                        events,
                    )
                    .await;
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                if proj.properties.builder_paused {
                    return Ok(None);
                }

                let live_global = registry.global_context().await.unwrap_or_default();
                let plinth_text = render_project_plinth(registry, &project_id).await;
                let builder_ctx = self.render_builder_context(&project_id, registry).await;
                let burst_id = BurstId::generate();
                let call_id = format!("floor-chk-{project_id}-{}", uuid::Uuid::new_v4().simple());
                let configured_model = self.resolved_model_name(&project_id);
                let _ = events.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "project".to_string(),
                    project_id: Some(project_id.to_string()),
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!("[checkpoint] {reason}"),
                    context_preview: plinth_text.clone(),
                });

                let specialist_section = if specialist_reports_md.is_empty() {
                    String::new()
                } else {
                    format!(
                        "## Specialist Agent Reports (Hub-and-Spoke Findings — Review Before Settling)\n\
                         IMPORTANT: If any specialist reported `outcome=\"findings\"` or `outcome=\"escalate\"`, DO NOT blindly settle/complete the work item — route a targeted follow-up to the owning builder (`feed_builder` or `queue_follow_up`) referencing the exact findings, or escalate to the user if genuinely ambiguous.\n\n\
                         {specialist_reports_md}\n"
                    )
                };

                let is_builder_error = reason.starts_with("builder_error:");
                let delta_body = if delta_text.trim().is_empty() {
                    "(no new raw delta lines — inspect working thread directly)"
                } else {
                    delta_text.trim()
                };
                let has_precaptured_diff = delta_body.contains("Pre-captured Workspace Diff")
                    || delta_body.contains("git_diff");
                let cluster_ctx = self.render_incremental_cluster_context(&project_id, &live_global);
                let prompt = if is_builder_error {
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Builder Runtime Error Recovery ({reason})\n\
                         Builder `{checkpoint_harness}` on `{project_id}` failed with a runtime error and is NO LONGER running. You MUST actively recover or route this error — NEVER stop silently or call `leave_undisturbed` while work is stranded!\n\
                         Live stack, leases, and builder state are already embedded above (skip redundant `inspect_working_thread` unless deeper raw logs are needed).\n\n\
                         Follow these recovery steps strictly:\n\
                         1) Release the failed lease & return unfinished work to `queued` so nothing stays stuck on a dead lease:\n\
                            - Call `broker_lease(state=\"released\", harness=\"{checkpoint_harness}\", claimed_work_ids=[...], note=\"Released after builder runtime error\")`\n\
                            - Call `sync_work_status(work_id=..., status=\"queued\", note=...)` for each unfinished claimed work item (unless workspace diff proves it already completed).\n\
                         2) Route the failure based on its exact root cause:\n\
                            - **Auth / login / expired or reused token (`refresh_token_reused`, 401/403, unauthenticated), missing CLI/toolchain/browser, remote host startup/env failure, or harness crash:**\n\
                              Call `consult_system_ops(topic=\"builder_recovery\", target_node=<worker_id>, delivery_mode=\"async_packet\", directive=...)` IMMEDIATELY with **full diagnostic context** (exact `target_node`, workspace path, failing harness `{checkpoint_harness}`, model, verbatim error message, and whether `required_harness` is locked).\n\
                              Do NOT bounce a raw error to the user before System Ops investigates and prepares the fix/sign-in flow!\n\
                            - **Only if System Ops ALREADY returned a `MANUAL_BLOCKER:` for this exact error (or it is purely a user-intent ambiguity):**\n\
                              Do NOT re-delegate in a loop — call `publish_update(kind=\"blocker\", requires_reply=false)` when System Ops already opened an active Live Browser Handoff (`brw-handoff-...`) so the user doesn't get a duplicate reply banner (otherwise `requires_reply=true`), preserving any exact device code, clickable verification/OAuth URL, and Live Browser Handoff instructions verbatim.\n\n\
                         {specialist_section}\
                         ## Builder Runtime Error Details\n{delta_body}\n",
                    )
                } else {
                    let diff_guidance = if has_precaptured_diff {
                        "Pre-captured workspace diff evidence is already embedded below (skip redundant `inspect_workspace_diff` unless deeper hunk inspection is required)."
                    } else {
                        "Verify completion claims via `inspect_workspace_diff` only when workspace changes are not already evident."
                    };
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Builder Thread Checkpoint ({reason})\n\
                         Live stack, leases, and builder summary for `{project_id}` are embedded above (skip redundant `inspect_working_thread` unless deeper raw logs are needed).\n\
                         - {diff_guidance} Reconcile via `sync_work_status` + `broker_lease`, and publish `publish_update(kind=\"result\")` ONLY for work transitioned to `completed` in THIS run (preserving caveats verbatim).\n\
                         - **Actionable Review / Audit / Bug Findings (Auto-Schedule & Fix — Do NOT Just Report!):** If the settled item was a read-only review, audit, or QA pass (or surfaced a clear, unambiguous bug, race condition, stale-state leak, or correctness defect — e.g. stale UI logs after switching projects or bypassed quota reserve checks), **IMMEDIATELY create a concrete coding fix work item via `add_todo(title=..., prompt=..., priority=..., origin=\"internal:review-followup\")` citing exact files & root cause, and dispatch a `read_write` builder via `feed_builder`** (unless paused or another `read_write` builder is already busy, in which case leave it queued). NEVER ask the operator for permission to fix an obvious bug — ask (`publish_update(kind=\"question\", requires_reply=true)`) ONLY for genuine product/UX trade-offs, spec ambiguity, or destructive/breaking decisions. Include the queued/dispatched fix work item ID in your `publish_update(kind=\"result\")` summary.\n\
                         - If fixable cross-node/missing-path blocker occurred, sync via `sync_path_between_nodes` or `consult_system_ops` and re-dispatch.\n\
                         - If a milestone completed against a multi-tier KB roadmap/strategy, update the KB ledger (`write_kb_doc`) and—if the stack would otherwise drain while clear next tiers remain—proactively queue (`add_todo`) and dispatch the next highest-leverage tier (unless paused/stopped).\n\
                         - If builder is IDLE with unblocked queued work remaining (and not paused / `waiting_for_user`), dispatch next coding item(s) via `feed_builder` (or `invoke_agent(profile_id=\"human-trier\", work_id=...)` if top queued item is `agent=human_trier`). If BUSY and progressing cleanly, call `leave_undisturbed`.\n\n\
                         {specialist_section}\
                         ## New Thread Delta Since Last Check\n{delta_body}\n",
                    )
                };

                let checkpoint_scope = if is_builder_error {
                    PmToolScope::Full
                } else {
                    PmToolScope::Checkpoint
                };
                match self
                    .execute_floor_run(
                        call_id.clone(),
                        burst_id.clone(),
                        project_id.clone(),
                        Vec::new(),
                        prompt,
                        false,
                        checkpoint_scope,
                        None,
                        registry,
                        events,
                    )
                    .await
                {
                    Ok(out) => {
                        let _ = events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            cached_input_tokens: out.cached_input_tokens,
                            uncached_input_tokens: out.uncached_input_tokens,
                            context_report_json: out.context_report_json.clone(),
                            latency_json: None,
                        });
                        let _ = events.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: out.model.clone().or(configured_model),
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.summary.clone(),
                        });
                        Ok(Some(out))
                    }
                    Err(e) => {
                        let _ = events.send(CategorizerEvent::ResponderFailed {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: configured_model,
                            error: e.to_string(),
                            destination: None,
                            message_ids: Vec::new(),
                        });
                        Err(e)
                    }
                }
            }
            ProjectFloorTrigger::OutsideStackChanged { project_id, reason } => {
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                let stack = registry.project_stack(&project_id).await?;
                if proj.properties.builder_paused {
                    return Ok(None);
                }
                if stack.is_idle() {
                    return Ok(None);
                }
                let top_is_human_trier = stack
                    .queued
                    .first()
                    .is_some_and(|w| w.is_human_trier_review());
                if !proj.properties.git_repo.is_acquired() && !top_is_human_trier {
                    return Ok(None);
                }
                let active_leases = registry.list_active_leases(&project_id).await.unwrap_or_default();
                if !active_leases.is_empty()
                    && active_leases.iter().all(|l| l.state.blocks_auto_dispatch())
                {
                    return Ok(None);
                }
                // Cross-Node #8: Do not wake the full-context PM on routine `OutsideStackChanged`
                // while an active single-worktree ReadWrite whole-workspace builder lease is
                // already running — AA-013 fast-dispatch will automatically pick up the next
                // queued item with 0 PM tokens once the active turn settles.
                let has_exclusive_active_rw_lease = proj.properties.desired_worktree_limit <= 1
                    && active_leases.iter().any(|l| {
                        l.state == LeaseState::Active
                            && l.access == LeaseAccess::ReadWrite
                            && l.owned_paths.is_empty()
                    });
                if has_exclusive_active_rw_lease && !top_is_human_trier {
                    return Ok(None);
                }

                let _inbox_guard = self
                    .acquire_pm_inbox_turn(
                        &project_id,
                        "stack",
                        reason.clone(),
                        None,
                        events,
                    )
                    .await;
                // Re-validate live state after acquiring the per-project inbox lock.
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                let stack = registry.project_stack(&project_id).await?;
                let top_is_human_trier = stack
                    .queued
                    .first()
                    .is_some_and(|w| w.is_human_trier_review());
                if proj.properties.builder_paused
                    || stack.is_idle()
                    || (!proj.properties.git_repo.is_acquired() && !top_is_human_trier)
                {
                    return Ok(None);
                }
                let active_leases = registry.list_active_leases(&project_id).await.unwrap_or_default();
                if !active_leases.is_empty()
                    && active_leases.iter().all(|l| l.state.blocks_auto_dispatch())
                {
                    return Ok(None);
                }
                let has_exclusive_active_rw_lease = proj.properties.desired_worktree_limit <= 1
                    && active_leases.iter().any(|l| {
                        l.state == LeaseState::Active
                            && l.access == LeaseAccess::ReadWrite
                            && l.owned_paths.is_empty()
                    });
                if has_exclusive_active_rw_lease && !top_is_human_trier {
                    return Ok(None);
                }

                let live_global = registry.global_context().await.unwrap_or_default();
                let plinth_text = render_project_plinth(registry, &project_id).await;
                let builder_ctx = self.render_builder_context(&project_id, registry).await;
                let burst_id = BurstId::generate();
                let call_id = format!("floor-feed-{project_id}-{}", uuid::Uuid::new_v4().simple());
                let configured_model = self.resolved_model_name(&project_id);
                let _ = events.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "project".to_string(),
                    project_id: Some(project_id.to_string()),
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!("[feeder] {reason}"),
                    context_preview: plinth_text.clone(),
                });

                let cluster_ctx = self.render_incremental_cluster_context(&project_id, &live_global);
                let prompt = format!(
                    "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                     ## Scoped Cluster Context\n{cluster_ctx}\n\
                     ## Trigger: Outside Stack / Workspace Ready ({reason})\n\
                     Live stack, leases, and builder state for `{project_id}` are embedded above (skip redundant `inspect_working_thread`).\n\
                     - If the top queued stack item is a **Human Trier QA checkpoint** (`agent=human_trier`) and no active coding builder is modifying the workspace, call `invoke_agent(profile_id=\"human-trier\", work_id=..., task=...)` (NEVER pass `agent=human_trier` items to `feed_builder`!).\n\
                     - Otherwise, if the builder is IDLE and queued/active coding work is waiting, call `feed_builder` with the next 1..N cohesive coding items **ahead of** any queued `human_trier` review checkpoint so QA runs cleanly after that batch finishes.\n\
                     - If the builder is already BUSY on non-conflicting work, call `leave_undisturbed` (or `queue_follow_up`).\n",
                );

                match self
                    .execute_floor_run(
                        call_id.clone(),
                        burst_id.clone(),
                        project_id.clone(),
                        Vec::new(),
                        prompt,
                        false,
                        PmToolScope::StackDispatch,
                        None,
                        registry,
                        events,
                    )
                    .await
                {
                    Ok(out) => {
                        let _ = events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            cached_input_tokens: out.cached_input_tokens,
                            uncached_input_tokens: out.uncached_input_tokens,
                            context_report_json: out.context_report_json.clone(),
                            latency_json: None,
                        });
                        let _ = events.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: out.model.clone().or(configured_model),
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.summary.clone(),
                        });
                        Ok(Some(out))
                    }
                    Err(e) => {
                        let _ = events.send(CategorizerEvent::ResponderFailed {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: configured_model,
                            error: e.to_string(),
                            destination: None,
                            message_ids: Vec::new(),
                        });
                        Err(e)
                    }
                }
            }
            ProjectFloorTrigger::InternalSignal { project_id, signal } => {
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                if proj.properties.builder_paused && !signal.allows_delivery_while_builder_paused() {
                    return Ok(None);
                }

                // If a caller sent a signal targeting a shared Agent Hall profile directly into
                // `handle_trigger`, honor the exact causal order: wake the Agent FIRST
                // (`SchedulerPingedAgent` -> Agent runs on `agent_hall`), then deliver the Agent's
                // completed message (`source_kind = "agent"`) into the Project Manager's Docking Pad.
                let delivered_signal = if let Some(ref prof_id) = signal.profile_id {
                    let wake_req = AgentWakeRequest {
                        wake_id: signal.signal_id.clone(),
                        source_kind: signal.source_kind.as_str().to_string(),
                        source_id: signal.source_id.clone(),
                        source_label: signal.source_label.clone(),
                        project_id: project_id.clone(),
                        profile_id: prof_id.clone(),
                        trigger_reason: signal.trigger_reason.clone(),
                        context_prompt: signal.summary.clone(),
                        completed_work_ids: signal.completed_work_ids.clone(),
                        required_harness: signal.required_harness.clone(),
                        required_model: signal.required_model.clone(),
                        skills: signal
                            .proposed_work_items
                            .iter()
                            .flat_map(|p| p.skills.iter().cloned())
                            .collect(),
                        target_url: None,
                        launch_hint: None,
                        target_node: None,
                    };
                    match self
                        .wake_shared_agent_outcome(wake_req, registry, events)
                        .await?
                    {
                        anvil_categorizer::WakeOutcome::Packet(mut agent_pkt) => {
                            if !signal.proposed_work_items.is_empty() {
                                agent_pkt
                                    .proposed_work_items
                                    .extend(signal.proposed_work_items.clone());
                            }
                            agent_pkt
                        }
                        anvil_categorizer::WakeOutcome::QuietNoop => {
                            return Ok(None);
                        }
                        anvil_categorizer::WakeOutcome::Skipped(reason) => {
                            tracing::info!(
                                project_id = %project_id,
                                profile_id = %prof_id,
                                signal_id = %signal.signal_id,
                                reason = %reason,
                                "skipping PM InternalSignal turn after wake_shared_agent_outcome returned Skipped"
                            );
                            return Ok(None);
                        }
                    }
                } else {
                    *signal
                };

                // Emit the actual Docking Pad delivery into the Project Manager (`source_kind="agent"`
                // when an Agent Hall specialist delivers its findings/proposals, or `"scheduler"`
                // ONLY for direct `PingProject` schedules that do not go through an agent).
                let _ = events.send(CategorizerEvent::ProjectSignalEmitted {
                    signal_id: delivered_signal.signal_id.clone(),
                    project_id: project_id.to_string(),
                    source_kind: delivered_signal.source_kind.as_str().to_string(),
                    source_id: delivered_signal.source_id.clone(),
                    source_label: delivered_signal.source_label.clone(),
                    trigger_reason: delivered_signal.trigger_reason.clone(),
                    summary: delivered_signal.summary.clone(),
                    completed_work_ids: delivered_signal.completed_work_ids.clone(),
                    proposed_work_titles: delivered_signal
                        .proposed_work_items
                        .iter()
                        .map(|p| p.title.clone())
                        .collect(),
                });

                let all_proposed = delivered_signal.proposed_work_items.clone();
                let specialist_report_md = if delivered_signal.source_kind
                    == ProjectSignalSourceKind::Agent
                {
                    delivered_signal.summary.clone()
                } else {
                    String::new()
                };
                let signal = delivered_signal;

                let _inbox_guard = self
                    .acquire_pm_inbox_turn(
                        &project_id,
                        signal.source_kind.as_str(),
                        format!("{} · {}", signal.source_label, signal.trigger_reason),
                        (signal.source_kind == ProjectSignalSourceKind::Agent)
                            .then_some(signal.signal_id.as_str()),
                        events,
                    )
                    .await;
                let Some(proj) = registry.get_project(&project_id).await? else {
                    return Ok(None);
                };
                if proj.properties.builder_paused && !signal.allows_delivery_while_builder_paused() {
                    return Ok(None);
                }

                let live_global = registry.global_context().await.unwrap_or_default();
                let plinth_text = render_project_plinth(registry, &project_id).await;
                let builder_ctx = self.render_builder_context(&project_id, registry).await;
                let burst_id = BurstId::generate();
                let call_id = format!("floor-sig-{project_id}-{}", uuid::Uuid::new_v4().simple());
                let configured_model = self.resolved_model_name(&project_id);
                let _ = events.send(CategorizerEvent::ResponderStarted {
                    call_id: call_id.clone(),
                    burst_id: burst_id.clone(),
                    lane: "project".to_string(),
                    project_id: Some(project_id.to_string()),
                    model: configured_model.clone(),
                    uses_global_context: true,
                    input_preview: format!(
                        "[internal:{}:{}] {}",
                        signal.source_kind.as_str(),
                        signal.trigger_reason,
                        signal.source_label
                    ),
                    context_preview: plinth_text.clone(),
                });

                let internal_origin = format!("internal:{}", signal.source_id);
                let mut proposed_block = String::new();
                if !all_proposed.is_empty() {
                    proposed_block.push_str("## Proposed Work Items Dropped Off At Docking Pad (Ready For PM Decision)\n");
                    for (idx, item) in all_proposed.iter().enumerate() {
                        let harness_str = item.target_harness.as_deref().unwrap_or("default");
                        let model_str = item.required_model.as_deref().unwrap_or("default");
                        let access_str = item.access.map(|a| a.as_str()).unwrap_or("read_write");
                        let skills_str = if item.skills.is_empty() {
                            "[]".to_string()
                        } else {
                            format!("[{}]", item.skills.join(", "))
                        };
                        let role_str = item.role.as_deref().unwrap_or("specialist-task");
                        proposed_block.push_str(&format!(
                            "{}. **{}** (target_harness=`{harness_str}`, required_model=`{model_str}`, access=`{access_str}`, role=`{role_str}`, skills=`{skills_str}`, priority={})\n   Prompt: {}\n",
                            idx + 1,
                            item.title,
                            item.priority,
                            item.prompt
                        ));
                    }
                    proposed_block.push('\n');
                }

                let mut req_constraints = String::new();
                if let Some(ref rh) = signal.required_harness {
                    req_constraints.push_str(&format!("- HARD REQUIRED HARNESS (MUST OBLIGE): `{rh}`\n"));
                }
                if let Some(ref rm) = signal.required_model {
                    req_constraints.push_str(&format!("- HARD REQUIRED MODEL (MUST OBLIGE): `{rm}`\n"));
                }

                let is_system_ops_return =
                    signal.source_kind == ProjectSignalSourceKind::SystemOps;
                let is_human_trier_return =
                    signal.source_kind == ProjectSignalSourceKind::HumanTrier;
                let is_artifact_producer_signal =
                    signal.source_kind == ProjectSignalSourceKind::ArtifactProducer;
                let paused_builder_notice = if proj.properties.builder_paused {
                    "- **Builder Status:** PAUSED (`builder_paused=true`) — record KB learnings (`write_kb_doc`) and queue concrete improvement/fix items (`add_todo`) as appropriate, and do **NOT** call `feed_builder` while builders are paused.\n"
                } else {
                    ""
                };
                let is_quota_review_brief = matches!(
                    signal.source_kind,
                    ProjectSignalSourceKind::QuotaStrategist
                        | ProjectSignalSourceKind::GoalDirector
                );
                let cluster_ctx = self.render_incremental_cluster_context(&project_id, &live_global);
                let prompt = if is_system_ops_return {
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: System Ops Agent Return Packet (`lane_ops` -> `{project_id}` DOCK · {} · source=`{}`)\n\
                         You previously delegated a host/environment/peer ops packet to the System Ops & Cluster Gate (`lane_ops`). System Ops has now delivered its report back to your Docking Pad!\n\
                         - Packet label: {}\n\
                         - System Ops Report:\n{}\n\n\
                         ## Instructions For Project Manager\n\
                         1. Live stack, workspace bindings, leases, and builder state are already embedded above (skip redundant `inspect_working_thread` unless deeper raw logs are needed).\n\
                         2. CRITICAL: NEVER call `leave_undisturbed` if no builder is actually `busy` and queued/pending work still needs to run!\n\
                         3. If System Ops confirmed the target environment/node is now `READY:` (with a live-verified harness), IMMEDIATELY proceed with your queued/pending work (`init_git_workspace` / `bind_workspace` / `feed_builder` targeting the prepared node) WITHOUT asking the user! If System Ops noted a live-verified harness while the default harness is unauthenticated, explicitly pass that harness to `feed_builder` (unless a conflicting hard `required_harness` is set).\n\
                         4. If System Ops reported `MANUAL_BLOCKER:` (or failed before the target environment was ready and no builder is running), escalate concisely to the user via `publish_update(kind=\"blocker\", ...)` — set `requires_reply=false` when System Ops already opened an active Live Browser Handoff (`brw-handoff-...`) so the handoff banner is the single action surface (otherwise `requires_reply=true`), and **MUST preserve verbatim any exact device code, clickable verification/OAuth URL, detached login status, and Live Browser Handoff session/instructions**.\n\
                         5. Do NOT re-delegate the exact same ops request back to `consult_system_ops` unless a genuinely new distinct host/auth issue emerged.\n",
                        signal.trigger_reason,
                        signal.source_id,
                        signal.source_label,
                        signal.summary,
                    )
                } else if is_human_trier_return {
                    let completed_trier_ids = if signal.completed_work_ids.is_empty() {
                        "(none auto-closed — any linked coding items without delivered code/test files remain OPEN per ANV-31)".to_string()
                    } else {
                        signal.completed_work_ids.join(", ")
                    };
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Human Trier QA Feedback Packet (`human_trier` -> `{project_id}` DOCK · {} · source=`{}`)\n\
                         The **Human Trier** finished black-box QA on `{project_id}` and recorded structured `human_trier` QA observation evidence.\n\
                         - Packet label: {}\n\
                         {paused_builder_notice}\
                         - Linked stack item(s) actually marked Completed: `{completed_trier_ids}`\n\
                         - IMPORTANT (ANV-31): A transient QA observation alone NEVER satisfies a coding/test-delivery requirement. If any linked coding item remains OPEN with 0 delivered files, dispatch a coding builder (`feed_builder`) to write and verify the permanent code/test changes before completing it!\n\
                         - Required `origin` tag if you enqueue follow-up changes from this packet: `\"{internal_origin}\"`\n\n\
                         ## Full Human Trier Session Context & Feedback\n{}\n\n\
                         ## Instructions For Project Manager (YOU Decide Whether Changes Are Needed)\n\
                         1. Live stack, leases, and builder state are already embedded above (skip redundant `inspect_working_thread` unless deeper raw logs are needed).\n\
                         2. Evaluate the Human Trier's exact findings:\n\
                            - **If clear bugs, regressions, stale-state flaws, or undelivered coding/test items were found:** IMMEDIATELY enqueue concrete follow-up fix work via `add_todo(..., origin=\"{internal_origin}\")` and dispatch a coding builder (`feed_builder`) WITHOUT asking the operator for permission (unless paused or another `read_write` builder is already busy, in which case leave it queued).\n\
                            - **ONLY if the Trier surfaced genuine product/design ambiguity or breaking trade-offs:** call `schedule_task(action=\"ask_question\", ...)` or `publish_update(kind=\"question\", requires_reply=true)`.\n\
                            - **If everything tested cleanly (`looks_good`) and no coding items remain open:** dispatch remaining queued work via `feed_builder` or call `keep_stack_unchanged`.\n\
                         3. Do NOT immediately re-dispatch the exact same Human Trier test in a loop unless code changes actually landed first.\n",
                        signal.trigger_reason,
                        signal.source_id,
                        signal.source_label,
                        signal.summary,
                    )
                } else if is_artifact_producer_signal {
                    let is_backing_feedback = signal.trigger_reason == "artifact_producer:debrief"
                        || signal.trigger_reason == "artifact_producer:improvement_note"
                        || signal.trigger_reason == "artifact_producer:user_feedback"
                        || signal.trigger_reason == "artifact_producer:escalation";
                    if is_backing_feedback {
                        format!(
                            "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                             ## Scoped Cluster Context\n{cluster_ctx}\n\
                             ## Trigger: Repo-Backed Artifact Producer Improvement Signal (`{}` -> `{project_id}` DOCK · source=`{}`)\n\
                             `{project_id}` serves as a **backing capability suite** for Artifact Producers (such as Videographer). An improvement note, production debrief, user taste rating, or heavy-production escalation just docked!\n\
                             - Packet label: {}\n\
                             {paused_builder_notice}\
                             - Signal Details:\n{}\n\n\
                             ## Instructions For Backing Capability Suite Project Manager (`{project_id}`)\n\
                             1. **Maintain Structured Suite Memory in KB (`write_kb_doc`):**\n\
                                - Keep `production-history.md` up to date with concise entries of what was produced for each client project and which technique worked.\n\
                                - For `artifact_producer:user_feedback`, `artifact_producer:improvement_note`, or `artifact_producer:debrief`: update `taste-and-feedback.md` (concrete operator likes/dislikes & visual standards) and/or `golden-paths.md` (promote winning recipes, document traps to avoid) so EVERY future run across all projects automatically benefits.\n\
                             2. **Proactive, High-Signal Suite Improvements:**\n\
                                - Think like a product owner of this shared suite: when `trigger_reason == \"artifact_producer:improvement_note\"` surfaces a concrete reusable upgrade (missing preset/template, capture glue, shader/motion helper, CLI command), OR when recurring friction shows up across debriefs, OR when `trigger_reason == \"artifact_producer:escalation\"` requests a heavy multi-scene build, proactively queue and dispatch concrete repo work (`add_todo` with `origin=\"{internal_origin}\"` + `feed_builder`).\n\
                                - Keep suite upgrades reusable across projects (never hardcode one client's specifics into shared defaults). If no code change is warranted after updating the KB, call `keep_stack_unchanged` and stay quiet in Chat.\n",
                            signal.trigger_reason,
                            signal.source_id,
                            signal.source_label,
                            signal.summary,
                        )
                    } else {
                        format!(
                            "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                             ## Scoped Cluster Context\n{cluster_ctx}\n\
                             ## Trigger: Artifact Producer Delivery Packet (`{}` -> `{project_id}` DOCK · source=`{}`)\n\
                             The Artifact Producer finished its production run for `{project_id}`.\n\
                             - Packet label: {}\n\
                             - Delivery Details:\n{}\n\n\
                             ## Instructions For Client Project Manager (`{project_id}`)\n\
                             1. **If `status=delivered` and committed `artifact_id`s are listed above:**\n\
                                - IMMEDIATELY call `share_artifact(action=\"publish\", artifact_ids=[...], title=..., summary=...)` to deliver the interactive playable media card to Chat (preserving any honest caveats verbatim!).\n\
                                - Call `sync_work_status(..., status=\"completed\")` for any linked media/walkthrough work item (`wi-*`) fulfilled by these artifacts.\n\
                             2. **If `status=blocked_env` (missing host tooling, broken app server, or port blocker):**\n\
                                - Dispatch `consult_system_ops` ONLY to unblock the host/app/tooling prerequisite (never ask System Ops to record the video itself!), then re-invoke the Artifact Producer once System Ops reports `READY:`.\n\
                             3. **If `status=escalated_to_backing_project`:** inform the user concisely that the heavy production was escalated to the backing capability project's stack.\n",
                            signal.trigger_reason,
                            signal.source_id,
                            signal.source_label,
                            signal.summary,
                        )
                    }
                } else if is_quota_review_brief {
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Cross-Project Global Goal Review Brief (`{}` -> `{project_id}` DOCK · source=`{}`)\n\
                         A studio-wide Global Goal review/improvement brief arrived for `{project_id}`. YOU decide the best concrete move for this project (you do NOT need to track or mention quotas).\n\
                         - Packet label: {}\n\
                         {}\
                         - Required `origin` tag if you enqueue coding/review work: `\"{internal_origin}\"`\n\n\
                         ## Goal Brief\n{}\n\n\
                         ## Instructions For Project Manager (YOU Decide Execution — Unattended OK)\n\
                         1. Live stack, leases, and builder state are already embedded above (skip redundant `inspect_working_thread` unless raw logs are needed).\n\
                         2. The operator may be away from the PC/device — act autonomously on safe non-destructive reviews, audits, QA passes, and incremental improvements without asking the user for confirmation (only ask the user if an action is genuinely destructive, ambiguous in product intent, or blocked on missing credentials).\n\
                         3. Choose the highest-value concrete action for `{project_id}` that honors any pinned `required_harness` / `required_model` above:\n\
                            - Enqueue & dispatch a concrete review or improvement item via `add_todo(origin=\"{internal_origin}\", ...)` + `feed_builder` (preserving the `[goal_dispatch:...]` tag in the work item prompt so completion reconciles cleanly), OR\n\
                            - Invoke an appropriate specialized Agent Hall profile (`invoke_agent`, passing `harness_override`/`model_override` matching any pinned harness/model), OR\n\
                            - If `{project_id}` genuinely has nothing useful to run right now (or active prerequisite work shouldn't be disturbed), call `keep_stack_unchanged` and begin your 1-sentence summary with `DEFERRED_BY_PM: <concise reason>`.\n\
                         4. Remember: builder dispatch is asynchronous — do NOT poll after `feed_builder`; finish with a concise 1-sentence summary.\n",
                        signal.source_kind.as_str(),
                        signal.source_id,
                        signal.source_label,
                        req_constraints,
                        signal.summary,
                    )
                } else {
                    format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Courier Docking Pad Delivery ({} · {} · source=`{}`)\n\
                         A Courier delivered this packet to `{project_id}`'s Docking Pad (`DOCK`) from the Global Scheduler / Shared Read-Only Agent Hall (not from user chat / Splitter).\n\
                         - Packet summary: {}\n\
                         - Completed batch work IDs: [{}]\n\
                         {}\
                         - Required `origin` tag if you enqueue work from this packet: `\"{internal_origin}\"` (pass `origin=\"{internal_origin}\"` to `add_todo` so listeners do not loop infinitely!)\n\n\
                         {}\
                         {}\
                         ## Instructions For Project Manager\n\
                         1. Live stack, leases, and builder state are already embedded above (skip redundant `inspect_working_thread` unless deeper raw logs are needed).\n\
                         2. Exercise situational judgment: if this is an impatient/early recurring check asking whether to start a post-work review while a builder is STILL actively implementing prerequisite work, hold off cleanly (`leave_undisturbed` or `keep_stack_unchanged`).\n\
                         3. If accepting/enqueuing work (obliging any explicit `required_harness` / `required_model`), use `add_todo` + `feed_builder`, and cancel one-purpose recurring intervals via `schedule_task(action=\"cancel\", task_id=...)` once fulfilled.\n\
                         4. Remember: builder dispatch is asynchronous — do NOT poll after calling `feed_builder`; finish with a concise 1-sentence summary.\n",
                        signal.source_kind.as_str(),
                        signal.trigger_reason,
                        signal.source_id,
                        signal.summary,
                        signal.completed_work_ids.join(", "),
                        req_constraints,
                        if specialist_report_md.is_empty() {
                            String::new()
                        } else {
                            format!("## Read-Only Specialist Agent Report\n{specialist_report_md}\n")
                        },
                        proposed_block,
                    )
                };

                match self
                    .execute_floor_run(
                        call_id.clone(),
                        burst_id.clone(),
                        project_id.clone(),
                        Vec::new(),
                        prompt,
                        false,
                        PmToolScope::Full,
                        None,
                        registry,
                        events,
                    )
                    .await
                {
                    Ok(out) => {
                        let _ = events.send(CategorizerEvent::ContextMeasured {
                            call_id: call_id.clone(),
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            cached_input_tokens: out.cached_input_tokens,
                            uncached_input_tokens: out.uncached_input_tokens,
                            context_report_json: out.context_report_json.clone(),
                            latency_json: None,
                        });
                        let _ = events.send(CategorizerEvent::ResponderCompleted {
                            call_id,
                            burst_id,
                            lane: "project".to_string(),
                            project_id: Some(project_id.to_string()),
                            model: out.model.clone().or(configured_model),
                            input_tokens: out.input_tokens,
                            output_tokens: out.output_tokens,
                            output_preview: out.summary.clone(),
                        });
                        Ok(Some(out))
                    }
                        Err(e) => {
                            let _ = events.send(CategorizerEvent::ResponderFailed {
                                call_id,
                                burst_id,
                                lane: "project".to_string(),
                                project_id: Some(project_id.to_string()),
                                model: configured_model,
                                error: e.to_string(),
                                destination: None,
                                message_ids: Vec::new(),
                            });
                            Err(e)
                        }
                    }
                }
                ProjectFloorTrigger::BuilderQuestionRequested {
                    project_id,
                    request_id,
                    thread_id,
                    worker_id,
                    harness,
                    title,
                    questions,
                } => {
                    let _inbox_guard = self
                        .acquire_pm_inbox_turn(
                            &project_id,
                            "builder_question",
                            format!("Question from {harness}: {title}"),
                            None,
                            events,
                        )
                        .await;
                    let Some(_proj) = registry.get_project(&project_id).await? else {
                        return Ok(None);
                    };

                    let live_global = registry.global_context().await.unwrap_or_default();
                    let plinth_text = render_project_plinth(registry, &project_id).await;
                    let builder_ctx = self.render_builder_context(&project_id, registry).await;
                    let burst_id = BurstId::generate();
                    let call_id = format!(
                        "floor-bq-{project_id}-{}",
                        uuid::Uuid::new_v4().simple()
                    );
                    let configured_model = self.resolved_model_name(&project_id);
                    let _ = events.send(CategorizerEvent::ResponderStarted {
                        call_id: call_id.clone(),
                        burst_id: burst_id.clone(),
                        lane: "project".to_string(),
                        project_id: Some(project_id.to_string()),
                        model: configured_model.clone(),
                        uses_global_context: true,
                        input_preview: format!("[builder_question:{harness}] {title}"),
                        context_preview: plinth_text.clone(),
                    });

                    let mut qs_md = String::new();
                    for (idx, q) in questions.iter().enumerate() {
                        let mode_lbl = if q.multi_select {
                            "multi-select"
                        } else {
                            "single-choice"
                        };
                        qs_md.push_str(&format!(
                            "{}. id=`{}` ({mode_lbl}{}): {}\n",
                            idx + 1,
                            q.id,
                            q.header
                                .as_deref()
                                .map(|h| format!(", header=\"{h}\""))
                                .unwrap_or_default(),
                            q.question
                        ));
                        for opt in &q.options {
                            let rec = if opt.recommended { " [recommended]" } else { "" };
                            let desc = opt
                                .description
                                .as_deref()
                                .map(|d| format!(" — {d}"))
                                .unwrap_or_default();
                            qs_md.push_str(&format!("   - `{}`{rec}{desc}\n", opt.label));
                        }
                        if q.allow_other {
                            qs_md.push_str("   - (custom free-text answer allowed)\n");
                        }
                    }

                    let cluster_ctx =
                        self.render_incremental_cluster_context(&project_id, &live_global);
                    let prompt = format!(
                        "## Current Project Context\n{plinth_text}\n\n{builder_ctx}\
                         ## Scoped Cluster Context\n{cluster_ctx}\n\
                         ## Trigger: Live Mid-Turn Builder Question (`{harness}` on `{worker_id}` · thread `{thread_id}`)\n\
                         Your running coding builder paused mid-turn waiting for a structured answer (`request_id`: `{request_id}`).\n\
                         - Title: {title}\n\
                         ## Builder's Structured Question(s)\n{qs_md}\n\
                         ## Instructions For Project Manager\n\
                         1. Check the project's KB, Outside Stack, active lease, and recent user instructions above.\n\
                         2. **If you ALREADY have authoritative context** to answer accurately (the user or KB already decided this): call `resolve_builder_question(request_id=\"{request_id}\", action=\"answer\", answers=[...], rationale=...)` — this immediately resumes the builder without bothering the user! Do NOT call `publish_update` unless needed.\n\
                         3. **If this requires genuine human judgment, preference, or information you do not have**: call `resolve_builder_question(request_id=\"{request_id}\", action=\"proxy_to_user\", user_note=...)` — Anvil will immediately surface the builder's exact interactive option card to the user in Chat and pause the lease until they submit their selection. (Do NOT call `publish_update` separately when using `proxy_to_user` — Anvil publishes the interactive card automatically!)\n\
                         4. You MUST call `resolve_builder_question` for `{request_id}` in this turn.\n",
                    );

                    match self
                        .execute_floor_run(
                            call_id.clone(),
                            burst_id.clone(),
                            project_id.clone(),
                            Vec::new(),
                            prompt,
                            false,
                            PmToolScope::Full,
                            None,
                            registry,
                            events,
                        )
                        .await
                    {
                        Ok(out) => {
                            let _ = events.send(CategorizerEvent::ContextMeasured {
                                call_id: call_id.clone(),
                                lane: "project".to_string(),
                                project_id: Some(project_id.to_string()),
                                cached_input_tokens: out.cached_input_tokens,
                                uncached_input_tokens: out.uncached_input_tokens,
                                context_report_json: out.context_report_json.clone(),
                                latency_json: None,
                            });
                            let _ = events.send(CategorizerEvent::ResponderCompleted {
                                call_id,
                                burst_id,
                                lane: "project".to_string(),
                                project_id: Some(project_id.to_string()),
                                model: out.model.clone().or(configured_model),
                                input_tokens: out.input_tokens,
                                output_tokens: out.output_tokens,
                                output_preview: out.summary.clone(),
                            });
                            Ok(Some(out))
                        }
                        Err(e) => {
                            let _ = events.send(CategorizerEvent::ResponderFailed {
                                call_id,
                                burst_id,
                                lane: "project".to_string(),
                                project_id: Some(project_id.to_string()),
                                model: configured_model,
                                error: e.to_string(),
                                destination: None,
                                message_ids: Vec::new(),
                            });
                            Err(e)
                        }
                    }
                }
            }
        }

    async fn wake_shared_agent(
        &self,
        req: AgentWakeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<Option<ProjectSignalPacket>> {
        self.wake_shared_agent_outcome(req, registry, events)
            .await
            .map(anvil_categorizer::WakeOutcome::into_packet)
    }

    async fn wake_shared_agent_outcome(
        &self,
        req: AgentWakeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<anvil_categorizer::WakeOutcome> {
        let Some(proj) = registry.get_project(&req.project_id).await? else {
            return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                "project `{}` is not registered",
                req.project_id
            )));
        };
        let is_manual_operator_wake = req.source_kind == ProjectSignalSourceKind::Agent.as_str()
            && req.trigger_reason == "operator_manual_run";
        if proj.properties.builder_paused && !is_manual_operator_wake {
            return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                "project `{}` is paused",
                req.project_id
            )));
        }
        let Some(profile) = registry
            .get_agent_profile(&req.project_id, &req.profile_id)
            .await?
        else {
            return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                "agent profile `{}` not found for project `{}`",
                req.profile_id, req.project_id
            )));
        };
        if !profile.enabled || proj.properties.is_agent_disabled(&profile.id) {
            return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                "agent profile `{}` is disabled for project `{}`",
                profile.id, req.project_id
            )));
        }

        // Route each Shared Agent Hall profile cleanly to its owning execution engine without
        // pre-filling `profile.*` defaults into per-call override fields (H1).
        if profile.is_human_trier() {
            let Some(ref port) = self.human_trier else {
                return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                    "Human Trier bridge is not attached for `{}`",
                    profile.id
                )));
            };
            let trier_req = ProjectHumanTrierRequest {
                project_id: req.project_id.clone(),
                goal: req.context_prompt.clone(),
                target_url: req.target_url.clone(),
                launch_hint: req.launch_hint.clone(),
                target_node: req.target_node.clone(),
                focus_areas: Vec::new(),
                question: None,
                work_ids: req.completed_work_ids.clone(),
                harness_override: req.required_harness.clone(),
                model_override: req.required_model.clone(),
                profile_id: Some(profile.id.clone()),
                persona_name: Some(profile.name.clone()),
                persona_instructions: Some(profile.job_instructions.clone()),
                origin: Some(profile.origin.as_str().to_string()),
                delivery_mode: "async_packet".to_string(),
            };
            port.dispatch_human_trier(trier_req, events)
                .await
                .map_err(anvil_categorizer::CategorizerError::Other)?;
            return Ok(anvil_categorizer::WakeOutcome::QuietNoop);
        }

        if profile.is_artifact_producer() {
            let Some(ref port) = self.artifact_producer else {
                return Ok(anvil_categorizer::WakeOutcome::Skipped(format!(
                    "Artifact Producer bridge is not attached for `{}`",
                    profile.id
                )));
            };
            let prod_req = ProjectArtifactProducerRequest {
                project_id: req.project_id.clone(),
                profile_id: profile.id.clone(),
                directive: req.context_prompt.clone(),
                target_url: req.target_url.clone(),
                launch_hint: req.launch_hint.clone(),
                target_node: req.target_node.clone(),
                work_ids: req.completed_work_ids.clone(),
                requested_by_user: false,
                harness_override: req.required_harness.clone(),
                model_override: req.required_model.clone(),
                delivery_mode: "async_packet".to_string(),
            };
            port.dispatch_artifact_producer(prod_req, events)
                .await
                .map_err(anvil_categorizer::CategorizerError::Other)?;
            return Ok(anvil_categorizer::WakeOutcome::QuietNoop);
        }

        // 1. Global Scheduler (or Hook) pings the Shared Agent Hall directly with context & references!
        //    Notice: NO `ProjectSignalEmitted` to the Project Manager's Docking Pad yet.
        let _ = events.send(CategorizerEvent::SchedulerPingedAgent {
            wake_id: req.wake_id.clone(),
            source_kind: req.source_kind.clone(),
            source_id: req.source_id.clone(),
            source_label: req.source_label.clone(),
            project_id: req.project_id.to_string(),
            profile_id: profile.id.clone(),
            trigger_reason: req.trigger_reason.clone(),
            summary: req.context_prompt.clone(),
            required_harness: req.required_harness.clone(),
            required_model: req.required_model.clone(),
        });

        let has_project_stacks_ctx = profile
            .process_contexts
            .iter()
            .any(|c| anvil_tools::ProcessContextId::parse(c) == Some(anvil_tools::ProcessContextId::ProjectStacks));
        let completed_history_md = if has_project_stacks_ctx {
            String::new()
        } else {
            render_completed_work_history(registry, &req.project_id, 10).await
        };
        let open_stack_md = if has_project_stacks_ctx {
            String::new()
        } else {
            let mut lines = Vec::new();
            if let Ok(stack) = registry.project_stack(&req.project_id).await {
                for item in stack.all_active() {
                    lines.push(format!(
                        "- Open work `{}` [active | agent={}] **{}**",
                        item.id, item.agent_name, item.title
                    ));
                }
                for item in &stack.queued {
                    lines.push(format!(
                        "- Open work `{}` [queued | agent={}] **{}**",
                        item.id, item.agent_name, item.title
                    ));
                }
            }
            if let Ok(leases) = registry.list_active_leases(&req.project_id).await {
                for lease in leases {
                    let claimed = lease
                        .claimed_work_ids
                        .iter()
                        .map(|w| w.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    lines.push(format!(
                        "- Active builder lease `{}` [harness={} | state={} | access={} | claimed=[{}]]",
                        lease.lease_id,
                        lease.harness_kind,
                        lease.state.as_str(),
                        lease.access.as_str(),
                        claimed
                    ));
                }
            }
            if lines.is_empty() {
                "## Live Project Stack & Active Builder Leases\n- (no open work items or active builder leases)\n"
                    .to_string()
            } else {
                format!(
                    "## Live Project Stack & Active Builder Leases\n{}\n",
                    lines.join("\n")
                )
            }
        };
        let ws_path = proj
            .properties
            .git_repo
            .as_acquired()
            .map(|b| b.path.clone());

        let mut refs_md = String::new();
        if let Some(ref rh) = req.required_harness {
            refs_md.push_str(&format!("- Required follow-up harness (PM must oblige): `{rh}`\n"));
        }
        if let Some(ref rm) = req.required_model {
            refs_md.push_str(&format!("- Required follow-up model (PM must oblige): `{rm}`\n"));
        }
        if !req.skills.is_empty() {
            refs_md.push_str(&format!(
                "- Referenced follow-up skills: [{}]\n",
                req.skills.join(", ")
            ));
        }

        let calling_schedule = if req.source_kind == "scheduler" {
            registry
                .get_scheduled_task(&req.source_id)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        // For Quota Strategist wakes AND manual `InvokeAgentProfile` Specialist runs
        // (`source_kind == "agent"` / `trigger_reason == "operator_manual_run"`),
        // `required_harness` / `required_model` explicitly override the specialist execution
        // target itself (including explicit `"native"`). For normal scheduler wakes, those
        // fields carry PM follow-up builder obligations while the specialist obeys its own
        // per-project tuning and global profile defaults (H1).
        let is_quota_strategist_wake =
            req.source_kind == ProjectSignalSourceKind::QuotaStrategist.as_str();
        let is_manual_operator_wake =
            req.source_kind == ProjectSignalSourceKind::Agent.as_str()
                || req.trigger_reason == "operator_manual_run";
        let honor_wake_overrides = is_quota_strategist_wake || is_manual_operator_wake;
        let wake_harness_override = if honor_wake_overrides {
            req.required_harness
                .as_deref()
                .and_then(crate::specialist::SpecialistHarnessOverride::parse_loose)
        } else {
            None
        };
        let wake_model_override = if honor_wake_overrides {
            req.required_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        };
        let mut runtime_deps = SpecialistRuntimeDeps::new(registry.clone())
            .with_workers(self.workers.clone())
            .with_calling_schedule_id(calling_schedule.as_ref().map(|t| t.id.clone()))
            .with_history(self.history.clone())
            .with_active_destination(Some(self.active_destination_for(&req.project_id)))
            .with_browser_mcp(self.browser_mcp.clone())
            .with_harness_override(wake_harness_override)
            .with_model_override(wake_model_override.clone());
        runtime_deps.operator_claude_request = req.source_kind
            == ProjectSignalSourceKind::Agent.as_str()
            && req.trigger_reason == "operator_manual_run"
            && (req
                .required_harness
                .as_deref()
                .is_some_and(anvil_projects::model_routing::is_claude)
                || req
                    .required_model
                    .as_deref()
                    .is_some_and(anvil_projects::model_routing::is_claude));

        let spec_ctx = format!(
            "Wake Ping From Global Scheduler / Hook: source=`{}` ({}) | reason=`{}`\n\
             Target Project: `{}` ({})\n\
             Context & Instructions Set By Project Manager:\n{}\n\
             {}\
             Completed work IDs in batch: [{}]\n\n\
             {}\
             {}\
             You are strictly READ-ONLY. Check the target project's Live Project Stack & Active Builder Leases first:\n\
             - If nothing actionable needs the Project Manager's attention right now (for example, prerequisite `read_write` work is STILL actively leased/running and not yet settled, or no changes require action), DO NOT call `propose_work_item` — if the calling interval is too frequent, first self-tune it with `tune_schedule(...)`, then finish directly with `submit_report(outcome=\"noop\", summary=..., findings=[])` so you stay quiet on the Shared Agent Hall without spamming the Project Manager.\n\
             - Otherwise inspect any files you need (and confer with the read-only Project Manager side-thread via `ask_project_manager` if attached and helpful), call `propose_work_item(...)` if follow-up builder work is actually ready for the Project Manager (preserving any required harness/model/skills references above), and ALWAYS finish with `submit_report` so your message is delivered to the Project Manager's Docking Pad.",
            req.source_id,
            req.source_kind,
            req.trigger_reason,
            req.project_id,
            proj.name,
            req.context_prompt,
            if refs_md.is_empty() {
                String::new()
            } else {
                format!("PM-Configured References:\n{refs_md}")
            },
            req.completed_work_ids.join(", "),
            if open_stack_md.is_empty() {
                String::new()
            } else {
                format!("{open_stack_md}\n")
            },
            if has_project_stacks_ctx {
                String::new()
            } else if completed_history_md.is_empty() {
                "## Completed Work Stack History\n- (no completed items yet)\n\n".to_string()
            } else {
                format!("{completed_history_md}\n")
            }
        );

        // 2. Run the read-only Specialist Agent on the Shared Agent Hall (honoring explicit
        //    per-wake overrides > per-project tuning > profile default).
        let wake_tuning = proj.properties.tuning_for_agent(&profile.id);
        let tuning_forces_native = wake_tuning
            .and_then(|t| t.harness_override.as_deref())
            .and_then(crate::specialist::SpecialistHarnessOverride::parse_loose)
            == Some(crate::specialist::SpecialistHarnessOverride::Native);
        let effective_model_hint = if wake_model_override.is_some() {
            wake_model_override.as_deref()
        } else if wake_harness_override
            == Some(crate::specialist::SpecialistHarnessOverride::Native)
        {
            None
        } else if let Some(tm) = wake_tuning.and_then(|t| t.model_override.as_deref()) {
            Some(tm)
        } else if tuning_forces_native {
            None
        } else {
            profile.model.as_deref()
        };
        let report = run_specialist_agent(
            self.active_specialist_model(&req.project_id, effective_model_hint),
            &req.project_id,
            &profile,
            ws_path.as_deref().map(Path::new),
            &req.trigger_reason,
            &spec_ctx,
            if honor_wake_overrides {
                req.required_harness.clone()
            } else {
                None
            },
            Some(runtime_deps),
            events,
        )
        .await;

        if report.outcome == "error" && is_quota_strategist_wake {
            return Err(anvil_categorizer::CategorizerError::Other(
                report.summary.clone(),
            ));
        }

        // 3. Quiet No-Op Gate + Calling Schedule consecutive-noop tracking (re-reading the live
        //    schedule so we NEVER overwrite an interval the agent just self-tuned via `tune_schedule`!).
        let is_quiet_noop = report.outcome == "noop" && report.proposed_work_items.is_empty();
        if let Some(ref orig_sched) = calling_schedule
            && let Ok(Some(mut latest_sched)) = registry.get_scheduled_task(&orig_sched.id).await
        {
            let next_noops = if is_quiet_noop {
                latest_sched.consecutive_noops.saturating_add(1)
            } else {
                0
            };
            if latest_sched.consecutive_noops != next_noops {
                latest_sched.consecutive_noops = next_noops;
                let _ = registry.store().upsert_scheduled_task(&latest_sched).await;
            }
        }
        if is_quiet_noop {
            return Ok(anvil_categorizer::WakeOutcome::QuietNoop);
        }

        // 3. Build the Agent's outgoing message packet to deliver back to the Project Manager's Docking Pad!
        let is_error_report = report.outcome == "error";
        let trigger_reason = if is_error_report {
            format!("{}:error", req.trigger_reason)
        } else if report.proposed_work_items.is_empty() {
            format!("{}:handoff", req.trigger_reason)
        } else {
            format!("{}:proposal", req.trigger_reason)
        };
        let mut pkt = ProjectSignalPacket::new(
            format!("sig-agent-{}", uuid::Uuid::new_v4().simple()),
            req.project_id.clone(),
            ProjectSignalSourceKind::Agent,
            profile.id.clone(),
            profile.name.clone(),
            trigger_reason,
            report.render_for_pm(),
        );
        pkt.completed_work_ids = if is_error_report {
            Vec::new()
        } else {
            req.completed_work_ids
        };
        pkt.required_harness = req.required_harness;
        pkt.required_model = req.required_model;
        pkt.proposed_work_items = report.proposed_work_items;
        Ok(anvil_categorizer::WakeOutcome::Packet(pkt))
    }
}

#[derive(Debug, Clone)]
struct AdvisedWorker {
    worker_id: String,
    explicit_user_override: bool,
    disk_pressure_move_reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct BuilderDispatchTarget {
    worker_id: Option<String>,
    explicit_user_override: bool,
    disk_pressure_move_reason: Option<String>,
    harness: Option<HarnessKind>,
    model: Option<String>,
    role: Option<String>,
    owned_paths: Option<Vec<String>>,
    worktree_path: Option<String>,
    access: Option<LeaseAccess>,
    skills: Option<Vec<String>>,
    context_policy: Option<ContextPolicy>,
}

fn parse_dispatch_target_from_args(args: &Value) -> std::result::Result<BuilderDispatchTarget, String> {
    let worker_id = args["worker_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string);
    let harness = match args["harness"].as_str() {
        Some(raw) if !raw.trim().is_empty() => match HarnessKind::parse_loose(raw) {
            Some(h) => Some(h),
            None => {
                return Err(format!(
                    "unsupported builder harness '{raw}' (expected pi|codex|claude|agy)"
                ));
            }
        },
        _ => None,
    };
    let model = args["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let role = args["role"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let owned_paths = args["owned_paths"].as_array().map(|a| {
        a.iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let worktree_path = args["worktree_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let access = match args["access"].as_str() {
        Some(raw) if !raw.trim().is_empty() => match LeaseAccess::parse_loose(raw) {
            Some(a) => Some(a),
            None => {
                return Err(format!(
                    "unsupported lease access '{raw}' (expected read_write|read_only)"
                ));
            }
        },
        _ => None,
    };
    let skills = args["skills"].as_array().map(|a| {
        a.iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    });
    let context_policy = match args["context_policy"].as_str() {
        Some(raw) if !raw.trim().is_empty() => match ContextPolicy::parse_loose(raw) {
            Some(cp) => Some(cp),
            None => {
                return Err(format!(
                    "unsupported context_policy '{raw}' (expected project_only|strict|host_default)"
                ));
            }
        },
        _ => None,
    };
    let explicit_user_override = args["explicit_user_target"].as_bool().unwrap_or(false);
    Ok(BuilderDispatchTarget {
        worker_id,
        explicit_user_override,
        disk_pressure_move_reason: None,
        harness,
        model,
        role,
        owned_paths,
        worktree_path,
        access,
        skills,
        context_policy,
    })
}

fn format_lease_conflict_error(
    candidate: &StackLease,
    existing_open: &[StackLease],
    default_workspace_path: Option<&str>,
) -> Option<String> {
    for other in existing_open {
        if let Some(conflict) = candidate.conflicts_with(other, default_workspace_path) {
            let mut reasons = Vec::new();
            if !conflict.overlapping_work_ids.is_empty() {
                let ids: Vec<&str> = conflict
                    .overlapping_work_ids
                    .iter()
                    .map(|w| w.as_str())
                    .collect();
                reasons.push(format!("work_ids [{}] already claimed", ids.join(", ")));
            }
            if conflict.whole_workspace_conflict {
                reasons.push(
                    "whole-workspace scope overlap on the same worktree (assign disjoint `owned_paths`, e.g. `[\"backend/**\"]` vs `[\"frontend/**\"]`, OR isolate onto a separate linked worktree via `coordinate_worktrees(action=\"create\")` and pass `worktree_path`)"
                        .to_string(),
                );
            } else if !conflict.overlapping_paths.is_empty() {
                reasons.push(format!(
                    "overlapping owned_paths [{}] on the same worktree (narrow to disjoint paths or isolate onto a linked worktree)",
                    conflict.overlapping_paths.join(", ")
                ));
            }
            return Some(format!(
                "LEASE CONFLICT for `{}` against open `{}` lease `{}`: {}.",
                candidate.harness_kind,
                conflict.other_harness,
                conflict.other_lease_id,
                reasons.join("; ")
            ));
        }
    }
    None
}

/// Outcome of the deterministic zero-LLM post-settlement follow-up dispatcher (`AA-013`).
#[derive(Debug, Clone)]
pub struct FastDispatchOutcome {
    pub dispatch_failed: bool,
    pub settled_work_ids: Vec<String>,
    pub dispatched_work_id: String,
    pub dispatched_title: String,
    pub executing_node: String,
    pub harness: HarnessKind,
    pub queue_wait_ms: u64,
    pub settlement_ms: u64,
    pub dispatch_ms: u64,
    pub followup_dispatch_ms: u64,
    pub files_modified: Vec<String>,
}

/// Returns `true` when settled builder output or periodic delta contains failure, blocker,
/// dependency, or user-question signals that warrant waking the full-context Project Manager
/// (`AA-012` / `AA-013`).
pub fn has_settlement_failure_or_question_signal(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let words = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    if words.iter().any(|word| {
        matches!(
            *word,
            "blocked"
                | "blocker"
                | "pause"
                | "paused"
                | "pausing"
                | "incomplete"
                | "unfinished"
                | "refuse"
                | "refused"
                | "refusing"
                | "refusal"
                | "cannot"
                | "can't"
                | "unable"
        )
    }) {
        return true;
    }
    let normalized = words.join(" ");
    if [
        "not complete",
        "not done",
        "not finished",
        "not implemented",
        "not delivered",
        "did not complete",
        "could not",
        "couldn't",
        "won't",
        "will not proceed",
        "without making edits",
        "on hold",
        "awaiting approval",
        "non completion",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
    {
        return true;
    }
    let structured_markers = [
        "test result: failed",
        "compilation failed",
        "build failed",
        "cannot proceed",
        "need your input",
        "needs user input",
        "waiting for user",
        "panicked at",
        "error[e",
        "fatal:",
        "permission denied",
        "missing dependency",
        "yanked",
        "command not found",
        "no space left on device",
        "conflict:",
    ];
    if structured_markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    // Check if the last non-empty line is a direct question aimed at the operator/PM.
    if let Some(last_line) = trimmed.lines().rev().find(|l| !l.trim().is_empty()) {
        if last_line.trim().ends_with('?') {
            return true;
        }
    }
    false
}

/// Decide whether a periodic `scheduled_tick` checkpoint should wake the full-context Project
/// Manager while a builder is actively running (`AA-012` / `Cross-Node #8`).
///
/// Healthy in-progress deltas — AND routine mid-turn TDD compiler/test errors that the active
/// builder is already iterating on — do NOT wake the PM LLM (avoiding wasted ~20-50k PM tokens
/// per turn just to call `leave_undisturbed`). Only genuine external blockers, auth/disk/host
/// failures, or direct user/PM questions wake the PM proactively mid-turn; final settlement still
/// checks full `has_settlement_failure_or_question_signal`.
pub fn should_wake_pm_for_periodic_delta(delta: &str) -> bool {
    let trimmed = delta.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mid_turn_blocker_markers = [
        "cannot proceed",
        "need your input",
        "needs user input",
        "waiting for user",
        "blocked:",
        "blocker:",
        "permission denied",
        "no space left on device",
        "refresh_token_reused",
        "401 unauthorized",
        "command not found",
        "compilation failed",
        "missing dependency",
        "yanked",
        "conflict:",
    ];
    if mid_turn_blocker_markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if let Some(last_line) = trimmed.lines().rev().find(|l| !l.trim().is_empty()) {
        if last_line.trim().ends_with('?') {
            return true;
        }
    }
    false
}

/// Capture live workspace diff evidence (`files_modified` + `git_diff` `WorkVerificationEvidence`)
/// onto the specified work items right when a builder settles (`AA-015` / Cross-Node #7).
pub async fn capture_settlement_workspace_evidence(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    pid: &ProjectId,
    worker_id: &WorkerId,
    harness: HarnessKind,
    workspace_path: &str,
    work_ids: &[WorkItemId],
    thread_id: Option<&str>,
) -> Vec<String> {
    capture_settlement_workspace_evidence_with_baseline(
        reg,
        workers,
        pid,
        worker_id,
        harness,
        workspace_path,
        work_ids,
        thread_id,
        None,
    )
    .await
    .0
}

/// Capture uncommitted AND committed workspace diff evidence against `baseline_commit` on the
/// executing node (Cross-Node #7), returning `(changed_files, optional_diff_summary)`.
///
/// Only records a `"git_diff"` verification evidence entry when real file changes exist
/// (never fabricates a passed diff from an older commit on 0-file runs — ANV-31).
pub async fn capture_settlement_workspace_evidence_with_baseline(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    pid: &ProjectId,
    worker_id: &WorkerId,
    harness: HarnessKind,
    workspace_path: &str,
    work_ids: &[WorkItemId],
    thread_id: Option<&str>,
    baseline_commit: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let Ok(ev) = workers
        .inspect_workspace_diff_with_baseline(worker_id, harness, workspace_path, baseline_commit)
        .await
    else {
        return (Vec::new(), None);
    };
    let files = ev.changed_files.clone();
    let branch_label = ev.branch.as_deref().unwrap_or("HEAD");
    let head_short = ev
        .head_commit
        .as_deref()
        .map(|h| &h[..h.len().min(12)])
        .unwrap_or("unborn");
    let has_real_diff = !files.is_empty() || !ev.diff_stat.trim().is_empty();
    let summary = if !ev.diff_stat.trim().is_empty() {
        format!(
            "Workspace `{}` ({branch_label} @ {head_short}): {}",
            ev.workspace_path,
            ev.diff_stat.trim()
        )
    } else if !files.is_empty() {
        format!(
            "Workspace `{}` ({branch_label} @ {head_short}): {} changed file(s): {}",
            ev.workspace_path,
            files.len(),
            files.iter().take(12).cloned().collect::<Vec<_>>().join(", ")
        )
    } else {
        String::new()
    };

    for wid in work_ids {
        let _ = reg
            .update_work_assignment(
                pid,
                wid,
                Some(worker_id.to_string()),
                thread_id.map(str::to_string),
                Some(harness.to_string()),
                files.clone(),
            )
            .await;
        if has_real_diff && !summary.is_empty() {
            let evidence = anvil_projects::WorkVerificationEvidence {
                id: format!("ev-diff-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                kind: "git_diff".to_string(),
                title: format!("Workspace diff on {worker_id}"),
                summary: summary.clone(),
                status: "passed".to_string(),
                before_artifact: baseline_commit.map(str::to_string),
                after_artifact: Some(ev.workspace_path.clone()),
                running_version: ev.head_commit.clone(),
                observed_behavior: Some(format!("{} file(s) changed", files.len())),
                command: Some(match baseline_commit {
                    Some(base) if !base.is_empty() && base != anvil_workers::UNBORN_BASELINE_MARKER => {
                        format!("git diff --name-only {base}..HEAD && git status --short")
                    }
                    _ => "git status --short && git diff --stat".to_string(),
                }),
                exit_code: Some(0),
                recorded_by: Some(format!("runtime:{harness}")),
                recorded_at: chrono::Utc::now(),
            };
            let _ = reg.record_verification_evidence(pid, wid, evidence).await;
        }
    }

    let prompt_snippet = if has_real_diff {
        Some(format!(
            "Pre-captured workspace diff on `{worker_id}` ({branch_label} @ {head_short}): {} file(s) changed [{}]\n{}",
            files.len(),
            files.iter().take(20).cloned().collect::<Vec<_>>().join(", "),
            ev.diff_stat.trim()
        ))
    } else {
        Some(format!(
            "Pre-captured workspace diff on `{worker_id}` ({branch_label} @ {head_short}): 0 files changed since baseline."
        ))
    };

    (files, prompt_snippet)
}

/// Deterministic zero-LLM post-settlement follow-up dispatcher (`AA-013`).
///
/// Immediately dispatches the next eligible queued work item on `pid` right after a builder turn
/// settles cleanly—eliminating multi-second PM LLM round-trips between consecutive queued items
/// while preserving:
/// - strict same-project serialization (never overlaps another active `ReadWrite` lease),
/// - `depends_on` ordering and `human_trier` QA checkpoints,
/// - workspace conflict / pause / error / question safety guards, and
/// - full workspace diff evidence capture and lease lifecycle consistency.
///
/// Returns `None` whenever the full-context Project Manager checkpoint should handle settlement
/// (e.g., final item completion, error/blocker/question in builder output, pending QA review,
/// unresolved sync conflicts, or dispatch failure).
#[allow(clippy::too_many_arguments)]
pub async fn try_fast_dispatch_next_queued_item(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    events: &broadcast::Sender<CategorizerEvent>,
    pid: &ProjectId,
    harness: HarnessKind,
    thread_id: &str,
    settled_text: &str,
    settled_started_at: std::time::Instant,
    has_pending_questions: bool,
    has_sync_conflicts: bool,
) -> Option<FastDispatchOutcome> {
    if workers.is_draining_for_update() || has_pending_questions || has_sync_conflicts {
        return None;
    }
    let proj = reg.get_project(pid).await.ok().flatten()?;
    if proj.properties.builder_paused {
        return None;
    }
    let binding = proj.properties.git_repo.as_acquired()?.clone();
    // Ensure target adapter is reachable/online before settling & fast-dispatching.
    if workers.adapter_for(&binding.worker_id, harness).await.is_err() {
        return None;
    }

    let stack = reg.project_stack(pid).await.ok()?;
    if stack.queued.is_empty() {
        return None;
    }

    let active_leases = reg.list_active_leases(pid).await.ok()?;
    if active_leases.iter().any(|l| l.state.blocks_auto_dispatch()) {
        return None;
    }
    // Preserve strict same-project serialization: never start a new Write turn while another
    // harness holds an active ReadWrite lease on this project.
    if active_leases
        .iter()
        .any(|l| l.harness_kind != harness && l.access == LeaseAccess::ReadWrite)
    {
        return None;
    }

    let harness_str = harness.as_str();
    let active_on_harness: Vec<anvil_projects::WorkItem> = stack
        .active_items
        .iter()
        .filter(|w| {
            w.agent_name.eq_ignore_ascii_case(harness_str)
                || w.agent_name.is_empty()
                || stack.active_items.len() == 1
        })
        .cloned()
        .collect();
    // If another active work item belongs to a different agent, keep serialization intact.
    if active_on_harness.len() != stack.active_items.len() {
        return None;
    }
    if (!active_on_harness.is_empty() && settled_text.trim().is_empty())
        || has_settlement_failure_or_question_signal(settled_text)
    {
        return None;
    }

    // Fence delayed settlements from released/displaced executions by validating the
    // originating `thread_id` against the project's active and historical leases BEFORE
    // touching any work item, evidence, or lease (wi-8).
    let placeholder_tid = format!("{harness}-{pid}");
    let expected_tid = (!thread_id.trim().is_empty()).then_some(thread_id.trim());
    let settling_lease = active_leases.iter().find(|l| {
        l.harness_kind == harness
            && l.state.is_open()
            && match expected_tid {
                Some(tid) => {
                    l.thread_id == tid
                        || l.thread_id.is_empty()
                        || l.thread_id == placeholder_tid
                }
                None => true,
            }
    });
    if settling_lease.is_none() {
        // Another execution owns an active lease on this harness -> stale settlement!
        if active_leases
            .iter()
            .any(|l| l.harness_kind == harness && l.state.is_open())
        {
            return None;
        }
        // Originating thread already belongs to a Released/Settled lease -> stale settlement!
        if let Some(tid) = expected_tid {
            let recent_leases = reg.list_leases(pid, 64).await.unwrap_or_default();
            if recent_leases
                .iter()
                .any(|l| !l.state.is_open() && l.thread_id == tid)
            {
                return None;
            }
        }
    }
    // Never auto-complete or skip PM review when a ReadOnly audit/review lease settles.
    if settling_lease.is_some_and(|l| l.access.is_read_only()) {
        return None;
    }
    if let Some(tid) = expected_tid
        && active_on_harness.iter().any(|w| {
            w.assigned_thread_id
                .as_deref()
                .is_some_and(|assigned| !assigned.is_empty() && assigned != tid)
        })
    {
        return None;
    }

    let settling_ids: Vec<WorkItemId> = if let Some(lease) = settling_lease
        && !lease.claimed_work_ids.is_empty()
    {
        active_on_harness
            .iter()
            .filter(|w| lease.claimed_work_ids.contains(&w.id))
            .map(|w| w.id.clone())
            .collect()
    } else {
        active_on_harness.iter().map(|w| w.id.clone()).collect()
    };

    // Build set of completed work IDs (including ONLY active items that are actually settling now).
    let mut satisfied_ids: std::collections::HashSet<String> = stack
        .recent_terminal
        .iter()
        .filter(|w| w.status == WorkItemStatus::Completed)
        .map(|w| w.id.to_string())
        .collect();
    if let Ok(all_items) = reg.list_work_items(pid).await {
        for item in all_items {
            if item.status == WorkItemStatus::Completed {
                satisfied_ids.insert(item.id.to_string());
            }
        }
    }
    for wid in &settling_ids {
        satisfied_ids.insert(wid.to_string());
    }

    // Never jump ahead of a top-of-queue Human Trier QA gate; let the PM run QA first.
    if stack.queued.first().is_some_and(|w| w.is_human_trier_review()) {
        return None;
    }
    // Pick the first eligible coding work item whose `depends_on` are all satisfied, stopping
    // before any `human_trier` barrier in the queue.
    let mut next_item: Option<anvil_projects::WorkItem> = None;
    for candidate in &stack.queued {
        if candidate.is_human_trier_review() {
            break;
        }
        let deps_ok = candidate
            .depends_on
            .iter()
            .all(|dep| satisfied_ids.contains(dep.as_str()));
        if deps_ok {
            next_item = Some(candidate.clone());
            break;
        }
    }
    let next_item = next_item?;

    let mut dispatch_prompt = format!(
        "Continue queued work item `{}` — **{}**\n\n{}",
        next_item.id, next_item.title, next_item.prompt
    );
    if !next_item.steering_notes.is_empty() {
        dispatch_prompt.push_str("\n\n## Steering Notes\n");
        for note in &next_item.steering_notes {
            dispatch_prompt.push_str(&format!("- {}\n", note.directive));
        }
    }
    // This path reuses the project binding without negotiating placement.
    // Leave constrained work to the PM, even when a capable peer exists.
    let hint = dispatch_prompt
        .to_ascii_lowercase()
        .replace(['*', '`'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if active_leases
        .iter()
        .any(|lease| lease.claimed_work_ids.contains(&next_item.id))
        || !anvil_projects::infer_required_capabilities(&hint).is_empty()
        || [
            "unsatisfied_platform_requirement",
            "platform-locked",
            "macos",
            "hold dispatch",
            "hold strictly until",
            "hold until",
            "do not dispatch",
            "do not auto dispatch",
            "defer dispatch",
            "wait to dispatch",
            "don't dispatch",
            "do not auto-dispatch",
        ]
        .iter()
        .any(|marker| hint.contains(marker))
    {
        return None;
    }

    // Capture baseline-aware workspace diff evidence on the ACTUAL executing worker & worktree
    // before releasing the lease & re-dispatching (AA-015 / Cross-Node #7).
    let exec_worker = settling_lease
        .map(|l| l.worker_id.clone())
        .unwrap_or_else(|| binding.worker_id.clone());
    let exec_path = settling_lease
        .and_then(|l| l.worktree_path.as_deref())
        .unwrap_or(binding.path.as_str());
    let exec_baseline = settling_lease.and_then(|l| l.baseline_git_head.as_deref());
    let exec_thread_id = settling_lease
        .map(|l| l.thread_id.as_str())
        .filter(|s| !s.is_empty())
        .or(expected_tid);
    let files_modified = if !settling_ids.is_empty() {
        capture_settlement_workspace_evidence_with_baseline(
            reg,
            workers,
            pid,
            &exec_worker,
            harness,
            exec_path,
            &settling_ids,
            exec_thread_id,
            exec_baseline,
        )
        .await
        .0
    } else {
        Vec::new()
    };

    // Baseline-aware evidence includes committed changes. Empty commits,
    // unavailable evidence and unchanged workspaces all need PM review.
    if files_modified.is_empty()
        && active_on_harness.iter().any(|item| settling_ids.contains(&item.id) && !item.is_qa_only())
    {
        return None;
    }

    // Settle active items cleanly & release their lease atomically so a concurrent release or
    // reassignment cannot be clobbered by a delayed completion (wi-8).
    let summary_snippet = settled_text.trim().to_string();
    let note = if summary_snippet.is_empty() {
        format!("Completed on `{}` ({harness})", exec_worker)
    } else {
        summary_snippet
    };
    if workers.is_draining_for_update() {
        return None;
    }
    let settled_work_ids: Vec<String> = if let Some(lease) = settling_lease {
        let fence_tid = if lease.thread_id == placeholder_tid || lease.thread_id.is_empty() {
            None
        } else {
            expected_tid
        };
        let Ok((settled_items, _)) = reg
            .settle_work_for_lease(
                pid,
                &lease.lease_id,
                fence_tid,
                &settling_ids,
                WorkItemStatus::Completed,
                Some(&note),
                Some(LeaseState::Released),
            )
            .await
        else {
            return None;
        };
        settled_items.into_iter().map(|w| w.id.to_string()).collect()
    } else {
        let mut ids = Vec::with_capacity(settling_ids.len());
        for wid in &settling_ids {
            if reg
                .sync_work_status(pid, wid, WorkItemStatus::Completed, Some(note.clone()))
                .await
                .is_ok()
            {
                ids.push(wid.to_string());
            }
        }
        ids
    };
    let settlement_ms = settled_started_at.elapsed().as_millis() as u64;

    // Immediately dispatch the eligible follow-up item in 0 LLM round-trips.
    let dispatch_started_at = std::time::Instant::now();
    let dispatch_now = chrono::Utc::now();
    let queue_wait_ms = dispatch_now
        .signed_duration_since(next_item.created_at)
        .num_milliseconds()
        .max(0) as u64;
    let (eff_harness, eff_model) = proj.properties.effective_coding_builder(dispatch_now);
    let target_harness = if proj.properties.strict_model_lock {
        eff_harness
    } else {
        next_item
            .required_harness
            .as_deref()
            .and_then(HarnessKind::parse_loose)
            .unwrap_or(eff_harness)
    };
    let target_model = if proj.properties.strict_model_lock {
        Some(eff_model.to_string())
    } else if let Some(req_model) = next_item.required_model.clone() {
        Some(req_model)
    } else if target_harness == eff_harness {
        Some(eff_model.to_string())
    } else {
        None
    };
    let target = BuilderDispatchTarget {
        worker_id: None,
        explicit_user_override: false,
        disk_pressure_move_reason: None,
        harness: Some(target_harness),
        model: target_model,
        role: None,
        owned_paths: None,
        worktree_path: None,
        access: Some(LeaseAccess::ReadWrite),
        skills: None,
        context_policy: None,
    };
    let dispatch_res = dispatch_to_builder(
        reg,
        workers,
        events,
        pid,
        DispatchMode::Prompt,
        vec![next_item.id.to_string()],
        dispatch_prompt,
        target,
    )
    .await;
    let dispatch_failed = !dispatch_res.is_ok_and(|out| !out.is_error);
    if dispatch_failed && settled_work_ids.is_empty() {
        return None;
    }

    let dispatch_ms = dispatch_started_at.elapsed().as_millis() as u64;
    let followup_dispatch_ms = settled_started_at.elapsed().as_millis() as u64;
    let executing_node = workers.worker_label_for(&binding.worker_id).await;

    Some(FastDispatchOutcome {
        dispatch_failed,
        settled_work_ids,
        dispatched_work_id: next_item.id.to_string(),
        dispatched_title: next_item.title,
        executing_node,
        harness: target_harness,
        queue_wait_ms,
        settlement_ms,
        dispatch_ms,
        followup_dispatch_ms,
        files_modified,
    })
}

fn operator_pinned_claude(item: &anvil_projects::WorkItem) -> bool {
    item.origin == "user"
        && (item
            .required_harness
            .as_deref()
            .is_some_and(anvil_projects::model_routing::is_claude)
            || item
                .required_model
                .as_deref()
                .is_some_and(anvil_projects::model_routing::is_claude))
}

fn claude_builder_exception(role: Option<&str>, operator_pins: usize, items: usize) -> bool {
    role.is_some_and(anvil_projects::model_routing::frontend_role)
        || (items != 0 && operator_pins == items)
}

#[test]
fn wi71_only_frontend_or_individually_pinned_builders_can_use_claude() {
    assert!(claude_builder_exception(Some("frontend"), 0, 1));
    assert!(claude_builder_exception(Some("backend"), 1, 1));
    assert!(!claude_builder_exception(Some("backend"), 1, 2));
    assert!(!claude_builder_exception(None, 0, 0));
    assert!(!claude_builder_exception(Some("qa"), 0, 1));
}

/// Handle every slot independently. Failed stops retain their lease and never undo a sibling's cleanup.
async fn stop_paused_builders(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    project: &anvil_projects::Project,
    reason: &str,
) -> std::result::Result<(), String> {
    let pid = &project.id;
    let leases = reg
        .list_active_leases(pid)
        .await
        .map_err(|e| e.to_string())?;
    let threads = reg.list_threads(pid).await.map_err(|e| e.to_string())?;
    let mut slots = Vec::new();
    for lease in leases {
        let worker = if lease.worker_id.as_str().trim().is_empty() {
            project
                .properties
                .git_repo
                .as_acquired()
                .map(|b| b.worker_id.clone())
                .unwrap_or_default()
        } else {
            lease.worker_id.clone()
        };
        slots.push((worker, lease.harness_kind, Some(lease)));
    }
    'threads: for thread in threads.into_iter().filter(|t| t.status.is_active_turn()) {
        for (worker, harness, _) in &slots {
            if *harness == thread.harness_kind
                && workers.is_same_worker(worker, &thread.worker_id).await
            {
                continue 'threads;
            }
        }
        slots.push((thread.worker_id, thread.harness_kind, None));
    }
    let mut errors = Vec::new();
    for (worker, harness, lease) in slots {
        let stop = workers.abort_confirmed(pid, &worker, harness).await;
        if stop.confirmed {
            let result = match lease {
                Some(lease) => reg.release_interrupted_lease(lease, reason).await,
                None => {
                    reg.clear_interrupted_slot(pid, &worker, harness, reason)
                        .await
                }
            };
            if let Err(e) = result {
                errors.push(format!("{harness}@{worker} cleanup failed: {e}"));
            }
        } else {
            let detail = stop
                .error
                .unwrap_or_else(|| "termination unconfirmed".into());
            errors.push(format!("{harness}@{worker}: {detail}"));
            if let Some(mut lease) = lease {
                lease.state = LeaseState::Fenced;
                lease.note = Some(format!("Fenced while pausing: {detail}"));
                lease.updated_at = chrono::Utc::now();
                if let Err(e) = reg.upsert_lease(lease).await {
                    errors.push(format!("failed to persist fence: {e}"));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_to_builder(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    events: &broadcast::Sender<CategorizerEvent>,
    pid: &ProjectId,
    mode: DispatchMode,
    work_ids: Vec<String>,
    prompt: String,
    target: BuilderDispatchTarget,
) -> harness::Result<ToolOutput> {
    if mode != DispatchMode::Steer && !work_ids.is_empty() {
        let items = match reg.list_work_items(pid).await {
            Ok(items) => items,
            Err(e) => return Ok(ToolOutput::error(e.to_string())),
        };
        for id in &work_ids {
            let Some(item) = items
                .iter()
                .find(|w| w.id.as_str() == id && w.status.is_open())
            else {
                return Ok(ToolOutput::error(format!(
                    "work item {id} is missing or closed"
                )));
            };
            if let Some(blocker) = item.depends_on.iter().find(|dep| {
                !items
                    .iter()
                    .any(|w| w.id == **dep && w.status == WorkItemStatus::Completed)
            }) {
                return Ok(ToolOutput::error(format!(
                    "{id} depends_on unfinished {blocker}"
                )));
            }
        }
    }
    let _admission = if mode == DispatchMode::Steer {
        None
    } else {
        match workers.try_admit_local_workload(anvil_workers::AdmittedWorkloadCategory::BuilderTurn) {
            Ok(guard) => Some(guard),
            Err(err) => return Ok(ToolOutput::error(err.to_string())),
        }
    };
    let Some(proj) = reg.get_project(pid).await.ok().flatten() else {
        return Ok(ToolOutput::error(format!("project `{pid}` not found")));
    };
    if proj.properties.builder_paused && mode != DispatchMode::Steer {
        return Ok(ToolOutput::error(format!(
            "builder on `{pid}` is currently PAUSED by the user"
        )));
    }
    let Some(mut base_binding) = proj.properties.git_repo.as_acquired().cloned() else {
        return Ok(ToolOutput::error(format!(
            "project `{pid}` has no bound `git_repo` workspace yet (state={}). Bind or initialize a workspace first.",
            proj.properties.git_repo.state_label()
        )));
    };

    // Seamless Just-In-Time (JIT) Cross-Node Workspace Replication:
    // Bound projects are machine-locked by default (`machine_locked == true`) so they stay on
    // their primary bound host unless:
    //   1. explicitly unlocked for dual-machine work/testing (`machine_locked == false`),
    //   2. explicitly targeted by the user (`target.explicit_user_override == true`), OR
    //   3. the primary host is under live disk pressure and the target host is a healthy migration
    //      destination (`node_under_disk_pressure` + `node_is_healthy_disk_migration_target`).
    let mut jit_sync_note = String::new();
    if let Some(ref req_worker_raw) = target.worker_id
        && !req_worker_raw.trim().is_empty()
    {
        let desired_wid = workers.resolve_worker_id(req_worker_raw).await;
        if !workers.is_same_worker(&desired_wid, &base_binding.worker_id).await {
            let disk_pressure_move_reason = target.disk_pressure_move_reason.clone();
            if proj.properties.machine_locked
                && !target.explicit_user_override
                && disk_pressure_move_reason.is_none()
            {
                let primary_label = workers.worker_label_for(&base_binding.worker_id).await;
                let target_label = workers.worker_label_for(&desired_wid).await;
                return Ok(ToolOutput::error(format!(
                    "MACHINE LOCKED: project `{pid}` is locked to `{primary_label}` (`machine_locked=true`), refusing silent cross-node replication/execution on `{target_label}`. Omit `worker_id` (or target `{primary_label}`) to stay on its bound host, or unlock dual-machine mode via `set_project_machine_lock(locked=false)` / explicit user machine request (`explicit_user_target=true`)."
                )));
            }
            let existing_target_replica = proj
                .properties
                .replica_for_worker(desired_wid.as_str())
                .or_else(|| proj.properties.replica_for_worker(req_worker_raw))
                .cloned();
            let existing_target_path = existing_target_replica.as_ref().map(|r| r.path.clone());
            let repl_opts = anvil_workers::WorkspaceReplicationOptions {
                baseline_head: existing_target_replica
                    .as_ref()
                    .and_then(|r| r.head_commit.clone()),
                baseline_tree_oid: existing_target_replica
                    .as_ref()
                    .and_then(|r| r.working_tree_oid.clone()),
                force_overwrite: false,
                create_backup_ref: false,
            };
            match workers
                .replicate_workspace_with_options(
                    pid,
                    &base_binding.worker_id,
                    &base_binding.path,
                    &desired_wid,
                    existing_target_path.as_deref(),
                    repl_opts,
                )
                .await
            {
                Ok(report) => {
                    if let Some(conflict) = report.conflict {
                        return Ok(ToolOutput::error(format!(
                            "WORKSPACE SYNC CONFLICT ({}): {} — destination `{}:{}` has independent changes ({} file(s), {} commit(s) ahead). Inspect and resolve the conflict in Studio before dispatching.",
                            conflict.conflict_id,
                            conflict.reason,
                            conflict.target_label,
                            conflict.target_path,
                            conflict.files.len(),
                            conflict.destination_commits_ahead
                        )));
                    }
                    let existing_src_rep = proj
                        .properties
                        .replica_for_worker(report.source_worker.as_str());
                    let existing_dst_rep = proj
                        .properties
                        .replica_for_worker(report.target_worker.as_str());
                    let already_synced_same_gen = report.skipped_no_op
                        && report.skipped_up_to_date
                        && matches!(
                            (existing_src_rep, existing_dst_rep),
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
                    let src_label = workers.worker_label_for(&report.source_worker).await;
                    if already_synced_same_gen {
                        if let Some(t) = existing_dst_rep {
                            base_binding = t.to_binding();
                            let _ = reg.record_workspace_replica(pid, t.clone(), true).await;
                        }
                    } else {
                        let sync_gen = proj.properties.next_sync_generation();
                        let synced_at = chrono::Utc::now();
                        let src_rep = WorkspaceReplica {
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
                        let dst_rep = WorkspaceReplica {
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
                            .record_workspace_sync_pair(pid, Some(src_rep), dst_rep.clone(), true)
                            .await;
                        base_binding = dst_rep.to_binding();
                    }
                    let dirty_tag = if report.has_dirty_snapshot {
                        format!(", {} dirty file(s) preserved", report.restored_files_count)
                    } else {
                        String::new()
                    };
                    let xfer_tag = if report.skipped_up_to_date {
                        "up-to-date (0 B)".to_string()
                    } else if report.incremental {
                        format!("{} B delta", report.bytes_transferred)
                    } else {
                        format!("{} B bundle", report.bytes_transferred)
                    };
                    let move_prefix = match disk_pressure_move_reason.as_deref() {
                        Some(reason) => format!("DISK-PRESSURE AUTO-MOVE ({reason}); "),
                        None => String::new(),
                    };
                    jit_sync_note = format!(
                        " [{move_prefix}JIT-replicated `{src_label}` → `{}`: {xfer_tag}{dirty_tag}]",
                        report.target_label
                    );
                }
                Err(sync_err) => {
                    // AA-008: Graceful failover ONLY when `desired_wid` already holds a verified,
                    // non-stale local replica (never auto-promote stale or corrupt replicas!).
                    if let Some(existing) = proj
                        .properties
                        .replica_for_worker(desired_wid.as_str())
                        .or_else(|| proj.properties.replica_for_worker(req_worker_raw))
                        .cloned()
                    {
                        let max_gen = proj
                            .properties
                            .workspace_replicas
                            .iter()
                            .map(|r| r.sync_generation)
                            .max()
                            .unwrap_or(0);
                        if existing.sync_generation == 0 || existing.sync_generation < max_gen {
                            return Ok(ToolOutput::error(format!(
                                "JIT workspace replication from `{}` to `{req_worker_raw}` failed ({sync_err}), and existing replica on `{req_worker_raw}` is stale (gen #{} < latest gen #{max_gen}) — refusing unsafe automatic promotion",
                                base_binding.worker_id, existing.sync_generation
                            )));
                        }
                        let check_h = target.harness.unwrap_or(proj.properties.preferred_harness);
                        if let Ok(chk) = workers
                            .verify_workspace(&desired_wid, check_h, &existing.path)
                            .await
                            && chk.exists
                            && chk.is_git_repo
                        {
                            let mut promoted = existing.clone();
                            promoted.last_synced_at = chrono::Utc::now();
                            let _ = reg.record_workspace_replica(pid, promoted.clone(), true).await;
                            base_binding = promoted.to_binding();
                            jit_sync_note = format!(
                                " [Previous host unreachable ({sync_err}); safely resumed from current verified replica on `{}` (gen #{})]",
                                if existing.worker_label.is_empty() {
                                    existing.worker_id.as_str()
                                } else {
                                    existing.worker_label.as_str()
                                },
                                existing.sync_generation
                            );
                        } else {
                            return Ok(ToolOutput::error(format!(
                                "JIT workspace replication from `{}` to `{req_worker_raw}` failed ({sync_err}), and existing replica at `{}` failed git workspace verification",
                                base_binding.worker_id, existing.path
                            )));
                        }
                    } else {
                        return Ok(ToolOutput::error(format!(
                            "JIT workspace replication from `{}` to `{req_worker_raw}` failed: {sync_err}",
                            base_binding.worker_id
                        )));
                    }
                }
            }
        }
    }

    // Enforce HARD `required_harness` / `required_model` constraints on all targeted work items!
    let mut operator_pins = 0;
    let mut work_item_harness: Option<HarnessKind> = None;
    let mut enforced_harness: Option<HarnessKind> = None;
    let mut enforced_model: Option<String> = None;
    if let Ok(stack) = reg.project_stack(pid).await {
        let open_items: Vec<_> = stack
            .all_active()
            .into_iter()
            .chain(stack.queued.iter())
            .collect();
        for wid in &work_ids {
            if let Some(item) = open_items.iter().find(|w| w.id.as_str() == wid.as_str()) {
                if item.is_human_trier_review() {
                    return Ok(ToolOutput::error(format!(
                        "WORK ITEM ROLE GUARD: work item {} (`{}`) is a queued Human Trier QA review checkpoint (`agent=human_trier`) and MUST NOT be fed to a coding builder! Wait until prerequisite coding items settle, then dispatch it via `invoke_agent(profile_id=\"human-trier\", work_id=\"{}\", task=...)`.",
                        item.id, item.title, item.id
                    )));
                }
                if operator_pinned_claude(item) {
                    operator_pins += 1;
                }
                if work_item_harness.is_none() {
                    work_item_harness = HarnessKind::parse_loose(&item.agent_name);
                }
                if let Some(ref req_h_str) = item.required_harness
                    && let Some(req_h) = HarnessKind::parse_loose(req_h_str)
                {
                    if let Some(prev) = enforced_harness
                        && prev != req_h
                    {
                        return Ok(ToolOutput::error(format!(
                            "HARD CONSTRAINT CONFLICT: work items [{}] require different harnesses (`{prev}` vs `{req_h}`) — dispatch them separately.",
                            work_ids.join(", ")
                        )));
                    }
                    if let Some(explicit_h) = target.harness
                        && explicit_h != req_h
                    {
                        return Ok(ToolOutput::error(format!(
                            "HARD CONSTRAINT VIOLATION: work item {} explicitly requires harness `{req_h}` — you MUST oblige and dispatch `{req_h}` instead of `{explicit_h}`.",
                            item.id
                        )));
                    }
                    enforced_harness = Some(req_h);
                }
                if let Some(ref req_m) = item.required_model
                    && !req_m.trim().is_empty()
                {
                    let req_m = req_m.trim().to_string();
                    if let Some(ref prev_m) = enforced_model
                        && !prev_m.eq_ignore_ascii_case(&req_m)
                    {
                        return Ok(ToolOutput::error(format!(
                            "HARD CONSTRAINT CONFLICT: work items [{}] require different models (`{prev_m}` vs `{req_m}`) — dispatch them separately.",
                            work_ids.join(", ")
                        )));
                    }
                    if let Some(ref explicit_m) = target.model
                        && !explicit_m.trim().eq_ignore_ascii_case(&req_m)
                    {
                        return Ok(ToolOutput::error(format!(
                            "HARD CONSTRAINT VIOLATION: work item {} explicitly requires model `{req_m}` — you MUST oblige instead of `{explicit_m}`.",
                            item.id
                        )));
                    }
                    enforced_model = Some(req_m);
                }
            }
        }
    }
    let requested_read_only = target.access.is_some_and(|a| a.is_read_only());
    let bypass_coding_policy = requested_read_only && proj.properties.non_coding_flexible;
    let now = chrono::Utc::now();
    let active_temp_override = proj.properties.active_temporary_override(now).cloned();
    let (eff_harness, eff_model) = proj.properties.effective_coding_builder(now);
    let harness = enforced_harness
        .or(target.harness)
        .or_else(|| active_temp_override.as_ref().map(|ov| ov.harness))
        .or(work_item_harness)
        .unwrap_or(eff_harness);
    let model = enforced_model.or(target.model).unwrap_or_else(|| {
        if harness == eff_harness {
            eff_model.to_string()
        } else {
            harness.default_model().to_string()
        }
    });
    // A provider pin belongs to its individual work item. Do not let one pinned
    // item or a machine-placement override authorize an entire mixed batch.
    if reg.model_routing().blocks(harness.as_str(), &model)
        && !claude_builder_exception(target.role.as_deref(), operator_pins, work_ids.len())
    {
        return Ok(ToolOutput::error(
            "Claude is restricted to frontend UI work or an explicit operator request for each work item. Select a non-Claude builder.",
        ));
    }
    let dispatch_used_temp_override = active_temp_override
        .as_ref()
        .is_some_and(|ov| ov.harness == harness);

    // Enforce project-wide fail-closed `strict_model_lock` across ALL read-write coding dispatches
    // (including retries, follow-ups, and recovery), while honoring any active operator-approved
    // `temporary_model_override`. Read-only leases bypass only when `non_coding_flexible` is true.
    if proj.properties.strict_model_lock && !bypass_coding_policy {
        if harness != eff_harness {
            return Ok(ToolOutput::error(format!(
                "HARD NO-SUBSTITUTION LOCK VIOLATION: project `{pid}` is strictly locked to coding harness `{eff_harness}` (`{eff_model}`) — refusing to substitute `{harness}` (non_coding_flexible={}; pass `access=\"read_only\"` with `non_coding_flexible=true` for flexible research leases).",
                proj.properties.non_coding_flexible
            )));
        }
        if !models_equivalent_for_harness(harness, &model, eff_model) {
            return Ok(ToolOutput::error(format!(
                "HARD NO-SUBSTITUTION LOCK VIOLATION: project `{pid}` is strictly locked to coding model `{eff_model}` — refusing to substitute `{model}`."
            )));
        }
    }
    // Enforce project-wide fail-closed `coding_min_tier` floor on ALL read-write coding dispatches
    // even when `strict_model_lock == false` (and on read-only dispatches when `non_coding_flexible == false`).
    if !bypass_coding_policy {
        let floor_tier = proj
            .properties
            .coding_min_tier
            .as_deref()
            .and_then(anvil_protocol::ModelIntelligenceTier::parse_loose);
        if let Err(floor_err) = anvil_protocol::validate_coding_model_against_min_tier(
            pid.as_str(),
            harness.as_str(),
            &model,
            floor_tier,
        ) {
            return Ok(ToolOutput::error(floor_err));
        }
    }
    if harness.is_master()
        && let Err(err) = MasterHarnessSpec::parse(&model)
    {
        return Ok(ToolOutput::error(format!(
            "invalid master harness spec `{model}` (refusing silent default fallback): {err}"
        )));
    }

    let existing_for_harness = match reg.get_active_lease_for_harness(pid, harness).await {
        Ok(lease) => lease,
        Err(err) => return Ok(ToolOutput::error(err.to_string())),
    };
    if let Some(existing) = &existing_for_harness {
        if existing.state.is_fenced() {
            return Ok(ToolOutput::error(format!(
                "lease {} is fenced pending confirmed termination on {}",
                existing.lease_id, existing.worker_id
            )));
        }
        if mode != DispatchMode::Steer && existing.state.blocks_auto_dispatch() {
            return Ok(ToolOutput::error(format!(
                "active StackLease {} ({harness}) on `{pid}` is `{}` — wait for user clarification or broker_lease to `active` first",
                existing.lease_id, existing.state.as_str()
            )));
        }
    }

    // Steering targets the current turn. Going through thread creation during a drain would
    // reject the launch and run failed-start cleanup against an unrelated, live process.
    if mode == DispatchMode::Steer {
        let Some(owner) = existing_for_harness else {
            return Ok(ToolOutput::error("no active builder lease to steer"));
        };
        let snap = match workers.thread_snapshot(pid, &owner.worker_id, harness).await {
            Ok(Some(snap)) if snap.is_busy && snap.thread_id == owner.thread_id => snap,
            Ok(_) => return Ok(ToolOutput::error("no matching busy builder thread to steer")),
            Err(err) => return Ok(ToolOutput::error(err.to_string())),
        };
        let disposition = match workers.dispatch(pid, &owner.worker_id, harness, mode, &prompt).await {
            Ok(disposition) => disposition,
            Err(err) => return Ok(ToolOutput::error(err.to_string())),
        };
        let _ = events.send(CategorizerEvent::FeederDispatched {
            project_id: pid.to_string(),
            worker_id: owner.worker_id.to_string(),
            harness: harness.to_string(),
            model: snap.model,
            requested_model: snap.requested_model,
            mode: mode.as_str().to_string(),
            work_ids,
            prompt_preview: truncate_str(&prompt, 4000),
            disposition: disposition.clone(),
        });
        return Ok(ToolOutput::text(disposition));
    }

    // Resolve optional pinned worktree path (explicit arg -> existing lease's worktree_path -> default binding).
    let requested_wt = target
        .worktree_path
        .clone()
        .or_else(|| existing_for_harness.as_ref().and_then(|l| l.worktree_path.clone()));
    let mut binding = base_binding.clone();
    let mut resolved_wt_path: Option<String> = None;
    if let Some(ref wt_query) = requested_wt {
        let wts = workers
            .inspect_worktrees(&base_binding.worker_id, &base_binding.path, None)
            .await
            .unwrap_or_default();
        if let Some(matched) = find_matching_worktree(&wts, wt_query) {
            binding.path = matched.path.clone();
            if let Some(b) = matched.branch {
                binding.default_branch = Some(b);
            }
            resolved_wt_path = Some(matched.path);
        } else {
            binding.path = wt_query.clone();
            resolved_wt_path = Some(wt_query.clone());
        }
    }

    let latest_rev = reg
        .get_project(pid)
        .await
        .ok()
        .flatten()
        .map(|p| p.stack_revision)
        .unwrap_or(proj.stack_revision);
    let baseline_inspect_path = resolved_wt_path
        .as_deref()
        .unwrap_or(binding.path.as_str());
    let baseline_head = if mode == DispatchMode::Prompt {
        workers
            .inspect_workspace_diff(&base_binding.worker_id, harness, baseline_inspect_path)
            .await
            .ok()
            .and_then(|ev| {
                if ev.head_commit.is_some() {
                    ev.head_commit
                } else if ev.exists && ev.is_git_repo {
                    Some(anvil_workers::UNBORN_BASELINE_MARKER.to_string())
                } else {
                    None
                }
            })
    } else {
        None
    };

    // Preserve pre-dispatch lease snapshot so we can cleanly roll back if starting or
    // dispatching to the builder fails (never leave phantom ACTIVE leases or stuck Active items!).
    let prior_lease = existing_for_harness.clone();

    // Build candidate lease & run deterministic conflict guard BEFORE activating items or spawning!
    let candidate_lease: Option<StackLease> = match existing_for_harness {
        Some(mut existing) => {
            existing.worker_id = base_binding.worker_id.clone();
            for id in work_ids.iter().cloned().map(WorkItemId::new) {
                if !existing.claimed_work_ids.contains(&id) {
                    existing.claimed_work_ids.push(id);
                }
            }
            if !work_ids.is_empty() && mode == DispatchMode::Prompt {
                existing.state = LeaseState::Active;
            }
            if let Some(r) = target.role.clone() {
                existing.role = Some(r);
            }
            if let Some(paths) = target.owned_paths.clone() {
                existing.owned_paths = paths;
            }
            if let Some(wt) = resolved_wt_path.clone() {
                existing.worktree_path = Some(wt);
            }
            if let Some(acc) = target.access {
                existing.access = acc;
            }
            if let Some(skills) = target.skills.clone() {
                existing.skills = skills;
            }
            if let Some(cp) = target.context_policy {
                existing.context_policy = cp;
            }
            existing.stack_revision = latest_rev;
            // Cross-Node #7: Advance baseline commit on every fresh Prompt dispatch so sequential
            // turns on a reused lease diff strictly against THIS turn's starting HEAD.
            if baseline_head.is_some() {
                existing.baseline_git_head = baseline_head;
            }
            existing.updated_at = chrono::Utc::now();
            Some(existing)
        }
        None if mode == DispatchMode::Prompt => {
            let claimed: Vec<WorkItemId> =
                work_ids.iter().cloned().map(WorkItemId::new).collect();
            let mut lease = StackLease::new(
                format!(
                    "lease-{pid}-{harness}-{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..6]
                ),
                pid.clone(),
                format!("{harness}-{pid}"),
                binding.worker_id.clone(),
                harness,
                latest_rev,
                claimed,
            );
            lease.note = Some(format!("Dispatched via {}", mode.as_str()));
            lease.baseline_git_head = baseline_head;
            lease.role = target.role.clone();
            if let Some(paths) = target.owned_paths.clone() {
                lease.owned_paths = paths;
            }
            lease.worktree_path = resolved_wt_path.clone();
            if let Some(acc) = target.access {
                lease.access = acc;
            }
            if let Some(skills) = target.skills.clone() {
                lease.skills = skills;
            }
            lease.context_policy = target
                .context_policy
                .unwrap_or(proj.properties.default_context_policy);
            Some(lease)
        }
        None => None,
    };

    if let Some(ref candidate) = candidate_lease
        && candidate.state.is_open()
    {
        let existing_open = reg.list_active_leases(pid).await.unwrap_or_default();
        if let Some(err_msg) =
            format_lease_conflict_error(candidate, &existing_open, Some(base_binding.path.as_str()))
        {
            return Ok(ToolOutput::error(err_msg));
        }
    }

    // Mark fed queued item(s) `Active` on our Outside Stack when dispatching fresh work,
    // remembering which items we transitioned from `Queued` so we can roll them back on failure.
    let mut newly_activated_work_ids: Vec<WorkItemId> = Vec::new();
    if mode == DispatchMode::Prompt {
        let stack = match reg.project_stack(pid).await {
            Ok(stack) => stack,
            Err(e) => return Ok(ToolOutput::error(e.to_string())),
        };
        for id in work_ids.iter().cloned().map(WorkItemId::new) {
            if let Err(e) = reg
                .sync_work_status(
                    pid,
                    &id,
                    WorkItemStatus::Active,
                    Some(format!("dispatched to {harness} ({})", binding.worker_id)),
                )
                .await
            {
                let rollback = rollback_failed_dispatch(
                    reg,
                    workers,
                    pid,
                    &base_binding,
                    harness,
                    &newly_activated_work_ids,
                    None,
                    prior_lease.as_ref(),
                    false,
                    &e.to_string(),
                )
                .await;
                return Ok(ToolOutput::error(format!(
                    "cannot activate {id}: {e} ({rollback})"
                )));
            }
            if stack.queued.iter().any(|w| w.id == id) {
                newly_activated_work_ids.push(id);
            }
        }
    }

    let active_lease = match candidate_lease {
        Some(lease) => match reg.upsert_lease(lease.clone()).await {
            Ok(()) => Some(lease),
            Err(err) => {
                let rollback = rollback_failed_dispatch(
                    reg,
                    workers,
                    pid,
                    &base_binding,
                    harness,
                    &newly_activated_work_ids,
                    None,
                    prior_lease.as_ref(),
                    false,
                    &format!("lease upsert rejected: {err}"),
                )
                .await;
                return Ok(ToolOutput::error(format!(
                    "failed to acquire builder lease for {harness} on `{pid}`: {err} ({rollback})"
                )));
            }
        },
        None => None,
    };

    // Always sync tailored `stack-contract.md` for this harness AND peer active builders BEFORE dispatching!
    sync_all_active_stack_contracts(reg, workers, pid, &base_binding, Some(harness)).await;

    // Configure builder launch isolation (`context_policy`), access (`read_only` vs `read_write`),
    // and ALL Anvil-composed skills (contexts + project defaults + lease skills) BEFORE spawning!
    let extra_lease_skills: Vec<String> = active_lease
        .as_ref()
        .map(|l| l.skills.clone())
        .or_else(|| target.skills.clone())
        .unwrap_or_default();
    let composed_for_builder = compose_project_contexts(
        reg,
        Some(pid),
        &[],
        &extra_lease_skills,
        CompositionRole::Builder,
        Some(harness.as_str()),
    )
    .await;
    let launch_scope = if let Some(ref lease) = active_lease {
        BuilderLaunchScope {
            access: lease.access,
            context_policy: lease.context_policy,
            skills: composed_for_builder.skill_names(),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            owned_paths: lease.owned_paths.clone(),
            extra_env: Default::default(),
        }
    } else {
        BuilderLaunchScope {
            access: target.access.unwrap_or_default(),
            context_policy: target
                .context_policy
                .unwrap_or(proj.properties.default_context_policy),
            skills: composed_for_builder.skill_names(),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            owned_paths: target.owned_paths.clone().unwrap_or_default(),
            extra_env: Default::default(),
        }
    };
    if let Err(e) = workers
        .configure_launch_scope(pid, &binding.worker_id, harness, launch_scope.clone())
        .await
    {
        let rollback = rollback_failed_dispatch(
            reg,
            workers,
            pid,
            &base_binding,
            harness,
            &newly_activated_work_ids,
            active_lease.as_ref(),
            prior_lease.as_ref(),
            false,
            &format!("worker refused launch permissions: {e}"),
        )
        .await;
        return Ok(ToolOutput::error(format!(
            "worker `{}` refused requested launch permissions for {harness} (access={}, context={}): {e} ({rollback})",
            binding.worker_id,
            launch_scope.access.as_str(),
            launch_scope.context_policy.as_str(),
        )));
    }

    let mut tracked = match workers
        .ensure_managed_thread(pid, &binding, harness, &model)
        .await
    {
        Ok(t) => t,
        Err(e) => {
            let rollback = rollback_failed_dispatch(
                reg,
                workers,
                pid,
                &base_binding,
                harness,
                &newly_activated_work_ids,
                active_lease.as_ref(),
                prior_lease.as_ref(),
                true,
                &format!("builder start failed: {e}"),
            )
            .await;
            return Ok(ToolOutput::error(format!(
                "failed to start managed {harness} builder thread on `{}`: {e} ({rollback}; if this is a remote host startup, auth, missing CLI/browser, or env issue, delegate to `consult_system_ops` with this exact node, harness, and verbatim error)",
                binding.compact_label()
            )));
        }
    };

    // Verify worker explicitly acknowledged effective launch permissions matching requested restrictions.
    let perm_check = match tracked.effective_permissions.as_ref() {
        Some(perms) => perms.verify_matches(
            launch_scope.access,
            launch_scope.context_policy,
            &launch_scope.allowed_tools,
            &launch_scope.disallowed_tools,
        ),
        None => Err(format!(
            "worker '{}' did not acknowledge effective_permissions for {harness} launch",
            binding.worker_id
        )),
    };
    if let Err(perm_err) = perm_check {
        let rollback = rollback_failed_dispatch(
            reg,
            workers,
            pid,
            &base_binding,
            harness,
            &newly_activated_work_ids,
            active_lease.as_ref(),
            prior_lease.as_ref(),
            true,
            &format!("permission verification failed: {perm_err}"),
        )
        .await;
        return Ok(ToolOutput::error(format!(
            "REFUSED EXECUTION — permission acknowledgment failed on `{}` ({harness}): {perm_err} ({rollback})",
            binding.worker_id
        )));
    }

    let lease_info = active_lease
        .as_ref()
        .map(|l| {
            let scope = if l.owned_paths.is_empty() {
                String::new()
            } else {
                format!(" owned_paths=[{}]", l.owned_paths.join(", "))
            };
            let skills = if l.skills.is_empty() {
                String::new()
            } else {
                format!(" skills=[{}]", l.skills.join(", "))
            };
            format!(
                " under lease {} (access={} context={} stack_rev=r{}{scope}{skills})",
                l.lease_id,
                l.access.as_str(),
                l.context_policy.as_str(),
                l.stack_revision
            )
        })
        .unwrap_or_default();

    // Bind the authoritative `thread_id` onto the lease if it changed from the initial placeholder.
    let mut final_lease = active_lease.clone();
    if let Some(ref mut lease) = final_lease
        && lease.thread_id != tracked.thread_id
    {
        lease.thread_id = tracked.thread_id.clone();
        lease.updated_at = chrono::Utc::now();
        if let Err(err) = reg.upsert_lease(lease.clone()).await {
            let rollback = rollback_failed_dispatch(
                reg,
                workers,
                pid,
                &base_binding,
                harness,
                &newly_activated_work_ids,
                active_lease.as_ref(),
                prior_lease.as_ref(),
                true,
                &err.to_string(),
            )
            .await;
            return Ok(ToolOutput::error(format!(
                "refused dispatch after lease ownership changed: {err} ({rollback})"
            )));
        }
    }

    match workers
        .dispatch(pid, &binding.worker_id, harness, mode, &prompt)
        .await
    {
        Ok(disposition) => {
            tracked.status = ThreadStatus::Busy;
            if mode == DispatchMode::Prompt {
                tracked.active_work_ids = final_lease
                    .as_ref()
                    .map(|l| l.claimed_work_ids.clone())
                    .unwrap_or_else(|| work_ids.iter().cloned().map(WorkItemId::new).collect());
            } else if let Ok(threads) = reg.list_threads(pid).await
                && let Some(previous) = threads
                    .into_iter()
                    .find(|t| t.thread_id == tracked.thread_id)
            {
                tracked.active_work_ids = previous.active_work_ids;
            }
            tracked.updated_at = chrono::Utc::now();
            let _ = reg.upsert_thread(tracked.clone()).await;
            // Keep project `preferred_harness` / `preferred_model` aligned when a primary
            // read-write implementation builder runs on a different harness so CLI/UI and
            // cancellation paths always reflect the project's active primary harness —
            // EXCEPT when an active `TemporaryModelOverride` is in effect (preserve permanent baseline!).
            let is_rw_dispatch = final_lease
                .as_ref()
                .is_none_or(|l| !l.access.is_read_only());
            if is_rw_dispatch
                && !reg.model_routing().blocks(harness.as_str(), &tracked.model)
                && !reg.model_routing().blocks(harness.as_str(), &model)
                && !dispatch_used_temp_override
                && let Ok(Some(proj_now)) = reg.get_project(pid).await
                && !proj_now.properties.strict_model_lock
                && proj_now
                    .properties
                    .active_temporary_override(chrono::Utc::now())
                    .is_none()
                && proj_now.properties.preferred_harness != harness
            {
                let mut next_props = proj_now.properties.clone();
                next_props.preferred_harness = harness;
                if !tracked.model.trim().is_empty() {
                    next_props.preferred_model = tracked.model.clone();
                }
                let _ = reg.update_properties(pid, next_props).await;
            }
            for wid_str in &work_ids {
                let _ = reg
                    .update_work_assignment(
                        pid,
                        &WorkItemId::new(wid_str),
                        Some(binding.worker_id.to_string()),
                        Some(tracked.thread_id.clone()),
                        Some(harness.to_string()),
                        Vec::new(),
                    )
                    .await;
            }

            let _ = events.send(CategorizerEvent::FeederDispatched {
                project_id: pid.to_string(),
                worker_id: binding.worker_id.to_string(),
                harness: harness.to_string(),
                model: tracked.model.clone(),
                requested_model: tracked.requested_model.clone().or_else(|| Some(model.clone())),
                mode: mode.as_str().to_string(),
                work_ids: work_ids.clone(),
                prompt_preview: truncate_str(&prompt, 4000),
                disposition: disposition.clone(),
            });

            Ok(ToolOutput::text(format!(
                "Dispatched ({}, disposition={disposition}) to {} [{} @ {}] for [{}]{lease_info}{jit_sync_note}. Builder is now running asynchronously in the background and Anvil will automatically trigger a fresh checkpoint run (`agent_settled`) when it finishes. Do NOT poll `inspect_working_thread` — finish your turn now with a concise confirmation.",
                mode.as_str(),
                harness,
                tracked.model,
                binding.worker_id,
                if work_ids.is_empty() {
                    "active".to_string()
                } else {
                    work_ids.join(", ")
                }
            )))
        }
        Err(e) => {
            let rollback = rollback_failed_dispatch(
                reg,
                workers,
                pid,
                &base_binding,
                harness,
                &newly_activated_work_ids,
                final_lease.as_ref(),
                prior_lease.as_ref(),
                true,
                &format!("builder dispatch failed: {e}"),
            )
            .await;
            Ok(ToolOutput::error(format!(
                "builder dispatch failed on `{}` ({harness}): {e} ({rollback}; if this is a host, auth, or startup failure, delegate to `consult_system_ops` with this exact node, harness, and verbatim error)",
                binding.compact_label()
            )))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn rollback_failed_dispatch(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    pid: &ProjectId,
    base_binding: &WorkspaceBinding,
    harness: HarnessKind,
    newly_activated_work_ids: &[WorkItemId],
    created_or_updated_lease: Option<&StackLease>,
    prior_lease: Option<&StackLease>,
    may_have_started: bool,
    reason: &str,
) -> String {
    // A lost startup/dispatch response does not prove that the peer never launched.
    // Keep all claims until both shutdown and the ownership transition are confirmed.
    if let Some(created) = created_or_updated_lease {
        if may_have_started {
            let stop = workers
                .shutdown_for_project_confirmed(pid, &created.worker_id, harness)
                .await;
            if !stop.confirmed {
                let mut fenced = created.clone();
                let detail = stop.error.unwrap_or_else(|| "unknown shutdown error".into());
                fenced.state = LeaseState::Fenced;
                fenced.note = Some(format!("termination unconfirmed after {reason}: {detail}"));
                fenced.updated_at = chrono::Utc::now();
                return match reg.upsert_lease(fenced).await {
                    Ok(()) => format!("lease fenced pending termination: {detail}"),
                    Err(e) => format!("termination unconfirmed ({detail}), failed to persist fence: {e}"),
                };
            }
        }
        let transition = if let Some(prev) = prior_lease {
            let mut restored = prev.clone();
            restored.updated_at = chrono::Utc::now();
            reg.upsert_lease(restored).await
        } else {
            let mut released = created.clone();
            released.state = LeaseState::Released;
            released.note = Some(format!("aborted: {}", truncate_str(reason, 180)));
            released.updated_at = chrono::Utc::now();
            // Generic upsert cannot erase a fence acquired concurrently by Pause All.
            reg.upsert_lease(released).await
        };
        if let Err(err) = transition {
            return format!("lease rollback failed, work retained: {err}");
        }
    }
    let open = match reg.list_active_leases(pid).await {
        Ok(open) => open,
        Err(err) => return format!("could not verify ownership before requeue: {err}"),
    };
    for wid in newly_activated_work_ids {
        // Never resurrect an item that was cancelled or already settled concurrently.
        if !open.iter().any(|l| l.claimed_work_ids.contains(wid))
            && let Ok(Some(cur)) = reg.get_work_item(pid, wid).await
            && cur.status == WorkItemStatus::Active
        {
            let _ = reg
                .sync_work_status(
                    pid,
                    wid,
                    WorkItemStatus::Queued,
                    Some(format!("returned to queue ({reason})")),
                )
                .await;
        }
    }
    // AA-004: Clear stale Busy/Waiting status on TrackedThread if dispatch rolled back.
    if let Ok(threads) = reg.list_threads(pid).await {
        for mut t in threads {
            if t.harness_kind == harness
                && t.status.is_active_turn()
                && (t.worker_id == base_binding.worker_id
                    || (t.worker_id.is_local() && base_binding.worker_id.is_local()))
            {
                t.status = ThreadStatus::Idle;
                t.active_tool = None;
                t.active_turn_id = None;
                t.provider_backoff = None;
                t.rolling_summary = format!("dispatch rolled back: {}", truncate_str(reason, 180));
                t.updated_at = chrono::Utc::now();
                let _ = reg.upsert_thread(t).await;
            }
        }
    }
    sync_all_active_stack_contracts(reg, workers, pid, base_binding, Some(harness)).await;
    "dispatch rolled back".to_string()
}

#[tokio::test]
async fn wi68_steer_during_drain_never_starts_or_shuts_down_a_builder() {
    use anvil_projects::{InMemoryKnowledgeBase, InMemoryProjectStore, LocalGitLogReader, Project};

    let reg = ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(LocalGitLogReader::new()),
    );
    let workers = WorkerRegistry::new(std::env::temp_dir());
    let pid = ProjectId::new("draining-steer");
    reg.register_project(Project::new(pid.clone(), "Steer")).await.unwrap();
    let binding = WorkspaceBinding::on_worker("disconnected-peer", "/scratch");
    reg.bind_workspace(&pid, binding.clone()).await.unwrap();
    let lease = StackLease::new(
        "lease-steer", pid.clone(), "busy-thread", binding.worker_id,
        HarnessKind::Codex, 1, vec![WorkItemId::new("wi-1")],
    );
    reg.upsert_lease(lease.clone()).await.unwrap();
    let _drain = workers.enter_draining_for_update();
    let (events, _) = broadcast::channel(1);
    let result = dispatch_to_builder(
        &reg, &workers, &events, &pid, DispatchMode::Steer, Vec::new(), "pause".into(),
        BuilderDispatchTarget { harness: Some(HarnessKind::Codex), ..Default::default() },
    ).await.unwrap();
    assert!(result.is_error);
    assert_eq!(reg.get_active_lease(&pid).await.unwrap(), Some(lease));
}

#[tokio::test]
async fn wi68_lost_remote_startup_or_dispatch_reply_keeps_active_claims_fenced() {
    use anvil_projects::{InMemoryKnowledgeBase, InMemoryProjectStore, LocalGitLogReader, Project};

    for failure in ["builder start failed", "builder dispatch failed"] {
        let reg = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let workers = WorkerRegistry::new(std::env::temp_dir());
        let pid = ProjectId::new("lost-reply");
        reg.register_project(Project::new(pid.clone(), "Lost reply")).await.unwrap();
        let item = reg.enqueue(&pid, NewWorkItem::new("Build", "Run")).await.unwrap();
        reg.sync_work_status(&pid, &item.id, WorkItemStatus::Active, None).await.unwrap();
        let mut binding = WorkspaceBinding::local("/scratch");
        binding.worker_id = WorkerId::new("disconnected-peer");
        let lease = StackLease::new(
            "lease-remote", pid.clone(), "codex-lost-reply", binding.worker_id.clone(),
            HarnessKind::Codex, 1, vec![item.id.clone()],
        );
        reg.upsert_lease(lease.clone()).await.unwrap();
        let result = rollback_failed_dispatch(
            &reg, &workers, &pid, &binding, HarnessKind::Codex,
            std::slice::from_ref(&item.id), Some(&lease), None, true, failure,
        ).await;
        assert!(result.contains("fenced"), "{result}");
        assert_eq!(reg.get_active_lease(&pid).await.unwrap().unwrap().state, LeaseState::Fenced);
        assert_eq!(reg.get_work_item(&pid, &item.id).await.unwrap().unwrap().status, WorkItemStatus::Active);
        assert!(reg.upsert_lease(lease).await.is_err(), "late startup reply must not overwrite fence");
    }
}

pub(crate) async fn render_completed_work_history(
    registry: &ProjectRegistry,
    project_id: &ProjectId,
    limit: usize,
) -> String {
    let Ok(items) = registry.completed_work_history(project_id, limit).await else {
        return String::new();
    };
    if items.is_empty() {
        return String::new();
    }
    let mut out = format!("## Completed Work Stack History (last {} completed)\n", items.len());
    for item in items {
        let outcome = item
            .result_summary
            .as_deref()
            .map(|s| format!(" — {}", truncate_str(s.trim(), 360)))
            .unwrap_or_default();
        out.push_str(&format!(
            "- `{}` [agent={} | origin={}] **{}**{}\n",
            item.id, item.agent_name, item.origin, item.title, outcome
        ));
    }
    out
}

pub(crate) async fn render_project_plinth(registry: &ProjectRegistry, project_id: &ProjectId) -> String {
    match registry.project_plinth(project_id, 8000, 8).await {
        Ok(plinth) => {
            let mut s = plinth.snapshot.render_compact();
            if !plinth.kb_summary.trim().is_empty() {
                s.push_str("\nKB:\n");
                s.push_str(plinth.kb_summary.trim());
            }
            s
        }
        Err(_) => format!("Project `{project_id}`"),
    }
}

/// Render the full Outside Stack + Active Brokered `StackLease` + Peer Builder Awareness + Project
/// Knowledge + Negotiation Contract markdown injected into the project's default builder harness.
pub async fn build_stack_contract_markdown(
    registry: &ProjectRegistry,
    project_id: &ProjectId,
) -> String {
    let default_harness = registry
        .get_project(project_id)
        .await
        .ok()
        .flatten()
        .map(|p| p.properties.preferred_harness)
        .unwrap_or_default();
    build_stack_contract_markdown_for_harness(registry, project_id, default_harness).await
}

/// Render a harness-specific `stack-contract.md` isolating THIS builder's brokered `StackLease`,
/// `owned_paths`, and `DO NOT TOUCH` boundaries against all peer builders concurrently active on
/// the same project.
pub async fn build_stack_contract_markdown_for_harness(
    registry: &ProjectRegistry,
    project_id: &ProjectId,
    target_harness: HarnessKind,
) -> String {
    let Ok(plinth) = registry.project_plinth(project_id, 8000, 8).await else {
        return String::new();
    };
    let active_leases = registry
        .list_active_leases(project_id)
        .await
        .unwrap_or_default();
    let my_lease = active_leases
        .iter()
        .find(|l| l.harness_kind == target_harness)
        .cloned()
        .or_else(|| {
            if active_leases.len() == 1 {
                active_leases.first().cloned()
            } else {
                None
            }
        });
    let peer_leases: Vec<&StackLease> = active_leases
        .iter()
        .filter(|l| {
            my_lease
                .as_ref()
                .map(|m| m.lease_id != l.lease_id)
                .unwrap_or(true)
        })
        .collect();

    let snap = &plinth.snapshot;
    let my_claimed_ids: Vec<String> = my_lease
        .as_ref()
        .map(|l| {
            l.claimed_work_ids
                .iter()
                .map(|w| w.to_string())
                .collect()
        })
        .unwrap_or_default();
    let peer_claimed_ids: Vec<String> = peer_leases
        .iter()
        .flat_map(|l| l.claimed_work_ids.iter().map(|w| w.to_string()))
        .collect();

    let effective_policy = my_lease
        .as_ref()
        .map(|l| l.context_policy)
        .unwrap_or(snap.project.properties.default_context_policy);
    let lease_skills: Vec<String> = my_lease
        .as_ref()
        .map(|l| l.skills.clone())
        .unwrap_or_default();
    let master_spec = if target_harness.is_master() {
        let raw_model = if snap.project.properties.preferred_harness.is_master() {
            snap.project.properties.preferred_model.as_str()
        } else {
            DEFAULT_MASTER_PAIR_SPEC
        };
        Some(MasterHarnessSpec::parse_or_default(raw_model))
    } else {
        None
    };
    let builder_harness_for_ctx = master_spec
        .as_ref()
        .map(|s| s.subordinate_harness.as_str())
        .unwrap_or_else(|| target_harness.as_str());
    let composed_bundle = compose_project_contexts(
        registry,
        Some(project_id),
        &[],
        &lease_skills,
        CompositionRole::Builder,
        Some(builder_harness_for_ctx),
    )
    .await;
    let master_driver_bundle = match master_spec.as_ref() {
        Some(spec) => Some(
            compose_project_contexts_with_model(
                registry,
                Some(project_id),
                &[],
                &[],
                CompositionRole::MasterDriver,
                Some(spec.subordinate_harness.as_str()),
                Some(spec.subordinate_model.as_str()),
            )
            .await,
        ),
        None => None,
    };
    let effective_skills = composed_bundle.skill_names();

    let mut md = String::new();
    md.push_str(&format!(
        "# Anvil Project Stack Contract: {} (`{}` | harness=`{target_harness}` | stack_rev=r{})\n",
        snap.project.name, snap.project.id, snap.project.stack_revision
    ));
    if !snap.project.summary.trim().is_empty() {
        md.push_str(&format!("Project Summary: {}\n", snap.project.summary.trim()));
    }
    md.push('\n');

    md.push_str("## ANVIL HARNESS ISOLATION & PROMPT MANIFEST\n");
    md.push_str(&format!(
        "- context_policy: `{}` ({})\n",
        effective_policy.as_str(),
        describe_harness_isolation(target_harness, effective_policy)
    ));
    let active_ctx_ids: Vec<&str> = composed_bundle
        .active
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    md.push_str(&format!(
        "- active_composed_contexts: [{}]\n",
        if active_ctx_ids.is_empty() {
            "(none)".to_string()
        } else {
            active_ctx_ids.join(", ")
        }
    ));
    md.push_str(&format!(
        "- anvil_composed_skills: [{}]\n\n",
        if effective_skills.is_empty() {
            "(none)".to_string()
        } else {
            effective_skills.join(", ")
        }
    ));

    if !composed_bundle.prompt_markdown.is_empty() {
        md.push_str(&composed_bundle.prompt_markdown);
        md.push('\n');
    }

    if let Some(ref drv_bundle) = master_driver_bundle {
        let playbook_ids: Vec<&str> = drv_bundle.active.iter().map(|c| c.id.as_str()).collect();
        if !playbook_ids.is_empty() {
            md.push_str(&format!(
                "{MASTER_ACTIVE_PLAYBOOKS_PREFIX} {} {MASTER_ACTIVE_PLAYBOOKS_SUFFIX}\n",
                playbook_ids.join(", ")
            ));
        }
        if !drv_bundle.prompt_markdown.is_empty() {
            md.push_str(&format!(
                "{MASTER_ONLY_CONTRACT_START}\n{}\n{MASTER_ONLY_CONTRACT_END}\n\n",
                drv_bundle.prompt_markdown
            ));
        }
    }

    md.push_str("## Active Brokered Lease\n");
    if let Some(l) = &my_lease {
        let role_str = l.role.as_deref().unwrap_or("builder");
        md.push_str(&format!(
            "- lease_id: `{}` | harness: `{}` | role: `{role_str}` | access: `{}` | context_policy: `{}` | state: `{}` | stack_rev: `r{}` | negotiation_round: `{}/{}`\n",
            l.lease_id,
            l.harness_kind,
            l.access.as_str(),
            l.context_policy.as_str(),
            l.state.as_str(),
            l.stack_revision,
            l.negotiation_round,
            MAX_NEGOTIATION_ROUNDS
        ));
        if l.access == LeaseAccess::ReadOnly {
            md.push_str("- **READ-ONLY LEASE:** Inspect files and report diagnostics only — DO NOT edit or write workspace files.\n");
        }
        md.push_str(&format!(
            "- claimed_work_ids: [{}]\n",
            if my_claimed_ids.is_empty() {
                "(none)".to_string()
            } else {
                my_claimed_ids.join(", ")
            }
        ));
        if !l.owned_paths.is_empty() {
            md.push_str(&format!(
                "- **YOUR OWNED PATHS (Authorized To Edit):** `[{}]`\n",
                l.owned_paths.join("`, `")
            ));
        }
        if !l.skills.is_empty() {
            md.push_str(&format!(
                "- composed_skills: `[{}]`\n",
                l.skills.join("`, `")
            ));
        }
        if let Some(ref wt) = l.worktree_path {
            md.push_str(&format!("- pinned_worktree: `{wt}`\n"));
        }
        if let Some(note) = &l.note {
            md.push_str(&format!("- broker_note: {note}\n"));
        }
    } else {
        md.push_str("- No active lease open for this harness right now.\n");
    }
    md.push('\n');

    if !peer_leases.is_empty() {
        md.push_str("## PEER ACTIVE BUILDERS (DO NOT OVERWRITE THEIR FILES!)\n");
        let mut do_not_touch: Vec<String> = Vec::new();
        for peer in &peer_leases {
            let role_str = peer.role.as_deref().unwrap_or("peer");
            let claimed: Vec<&str> = peer.claimed_work_ids.iter().map(|w| w.as_str()).collect();
            let scope = if peer.owned_paths.is_empty() {
                "whole-workspace".to_string()
            } else {
                for p in &peer.owned_paths {
                    if !do_not_touch.contains(p) {
                        do_not_touch.push(p.clone());
                    }
                }
                peer.owned_paths.join(", ")
            };
            md.push_str(&format!(
                "- `{}` (`{role_str}` | lease `{}` | state `{}`): claimed `[{}]` | owns `[{}]`{}\n",
                peer.harness_kind,
                peer.lease_id,
                peer.state.as_str(),
                claimed.join(", "),
                scope,
                peer.worktree_path
                    .as_deref()
                    .map(|wt| format!(" | worktree `{wt}`"))
                    .unwrap_or_default()
            ));
        }
        if !do_not_touch.is_empty() {
            md.push_str(&format!(
                "- **STRICT DO NOT TOUCH:** `[{}]` — read-only inspection is encouraged for contract alignment, but NEVER edit peer-owned files. If you need a change in a peer's domain, clearly note it in your final summary so the Project Manager can coordinate.\n",
                do_not_touch.join("`, `")
            ));
        }
        md.push('\n');
    }

    md.push_str("## YOUR ACTIVE BROKERED WORK (Authorized To Implement Now)\n");
    let mut any_claimed = false;
    let mut all_open = Vec::new();
    for a in snap.stack.all_active() {
        all_open.push(a);
    }
    for q in &snap.stack.queued {
        all_open.push(q);
    }
    for item in &all_open {
        let is_claimed = my_claimed_ids.iter().any(|c| c == item.id.as_str())
            || (my_claimed_ids.is_empty()
                && peer_leases.is_empty()
                && item.status == WorkItemStatus::Active);
        if is_claimed {
            any_claimed = true;
            md.push_str(&format!(
                "- `{}` [{} | p={} | agent={}] **{}**: {}\n",
                item.id,
                item.status.as_str(),
                item.priority,
                item.agent_name,
                item.title,
                item.prompt
            ));
            for note in &item.steering_notes {
                md.push_str(&format!("  - steer: {}\n", note.directive));
            }
        }
    }
    if !any_claimed {
        md.push_str("- (none claimed yet)\n");
    }
    md.push('\n');

    if !peer_claimed_ids.is_empty() {
        md.push_str("## ACTIVE WORK ON PEER BUILDERS (Context Only — Do Not Implement)\n");
        for item in &all_open {
            if peer_claimed_ids.iter().any(|c| c == item.id.as_str()) {
                md.push_str(&format!(
                    "- `{}` [peer-active | agent={}] **{}**: {}\n",
                    item.id,
                    item.agent_name,
                    item.title,
                    truncate_str(&item.prompt, 220)
                ));
            }
        }
        md.push('\n');
    }

    md.push_str("## OTHER QUEUED STACK ITEMS (Project Context Only — Wait Until Brokered)\n");
    let mut any_other = false;
    for item in &all_open {
        let is_mine = my_claimed_ids.iter().any(|c| c == item.id.as_str())
            || (my_claimed_ids.is_empty()
                && peer_leases.is_empty()
                && item.status == WorkItemStatus::Active);
        let is_peer = peer_claimed_ids.iter().any(|c| c == item.id.as_str());
        if !is_mine && !is_peer {
            any_other = true;
            let qa_guard = if item.is_human_trier_review() {
                " [HUMAN TRIER QA CHECKPOINT — DO NOT CLAIM AS CODING BUILDER]"
            } else {
                ""
            };
            md.push_str(&format!(
                "- `{}` [queued | p={} | agent={}]{qa_guard} **{}**: {}\n",
                item.id,
                item.priority,
                item.agent_name,
                item.title,
                truncate_str(&item.prompt, 220)
            ));
            for note in &item.steering_notes {
                md.push_str(&format!("  - steer: {}\n", note.directive));
            }
        }
    }
    if !any_other {
        md.push_str("- (queue empty)\n");
    }
    md.push('\n');

    let completed_history = registry
        .completed_work_history(project_id, 10)
        .await
        .unwrap_or_default();
    if !completed_history.is_empty() {
        md.push_str("## COMPLETED WORK STACK HISTORY (Context On Recently Completed Work)\n");
        for item in &completed_history {
            let outcome = item
                .result_summary
                .as_deref()
                .map(|s| format!(" — {}", truncate_str(s.trim(), 420)))
                .unwrap_or_default();
            md.push_str(&format!(
                "- `{}` [completed | agent={} | origin={}] **{}**{}\n",
                item.id, item.agent_name, item.origin, item.title, outcome
            ));
        }
        md.push('\n');
    } else if !snap.stack.recent_terminal.is_empty() {
        md.push_str("## RECENT COMPLETED / TERMINAL ITEMS\n");
        for item in snap.stack.recent_terminal.iter().take(5) {
            let outcome = item
                .result_summary
                .as_deref()
                .map(|s| format!(" — {}", truncate_str(s, 280)))
                .unwrap_or_default();
            md.push_str(&format!(
                "- `{}` [{} | agent={}] {}{}\n",
                item.id,
                item.status.as_str(),
                item.agent_name,
                item.title,
                outcome
            ));
        }
        md.push('\n');
    }

    if !plinth.kb_summary.trim().is_empty() {
        md.push_str("## RELEVANT PROJECT KNOWLEDGE\n");
        md.push_str(plinth.kb_summary.trim());
        md.push_str("\n\n");
    }

    md.push_str("## WORKTREE BUDGET & CONSOLIDATION CONTRACT\n");
    let desired_limit = snap.project.properties.desired_worktree_limit as usize;
    let mut target_branch = "master".to_string();
    let mut live_worktrees: Vec<WorktreeInfo> = Vec::new();
    if let Some(binding) = snap.project.properties.git_repo.as_acquired() {
        if let Some(ref b) = binding.default_branch {
            target_branch = b.clone();
        }
        if binding.worker_id.as_str() == LOCAL_WORKER_ID
            || std::path::Path::new(&binding.path).is_dir()
        {
            live_worktrees = inspect_local_worktrees(&binding.path, None)
                .await
                .unwrap_or_default();
            if let Some(main_branch) = live_worktrees
                .iter()
                .find(|w| w.is_main)
                .and_then(|w| w.branch.clone())
            {
                target_branch = main_branch;
            }
        }
    }
    md.push_str(&format!(
        "- soft desired_worktree_limit: `{desired_limit}` | target_branch: `{target_branch}` | live_worktrees: `{}` ({})\n",
        live_worktrees.len(),
        worktree_budget_label(live_worktrees.len(), desired_limit)
    ));
    for wt in &live_worktrees {
        md.push_str(&format!("  - {}\n", format_worktree_line(wt)));
    }
    md.push_str("- **Disjoint-section preference:** Keep work touching completely different app sections on ONE worktree with explicit `owned_paths` leases unless the Project Manager opens a separate worktree for overlapping high-risk edits.\n");
    md.push_str(&format!(
        "- **Pre-authorized non-timid consolidation playbook:** Linked worktrees are temporary. When finishing work on a linked worktree or instructed to consolidate into `{target_branch}`, do NOT be timid—push it all the way home:\n"
    ));
    md.push_str("  1. Create a local safety backup ref first: `git update-ref refs/anvil-backup/<slug>-$(date +%s) HEAD`.\n");
    md.push_str(&format!(
        "  2. Commit clean changes, rebase or merge onto `{target_branch}`, resolve straightforward conflicts, and run build/test verification.\n"
    ));
    md.push_str("  3. Report the verified merge commit so the linked worktree & branch can be cleanly removed (or remove them directly when authorized). Escalate ONLY on genuine semantic conflicts or unresolvable test failures.\n\n");

    let ws_is_local = my_lease
        .as_ref()
        .map(|l| {
            l.worker_id.as_str() == LOCAL_WORKER_ID
                || l.worktree_path
                    .as_deref()
                    .is_some_and(|p| std::path::Path::new(p).is_dir())
        })
        .or_else(|| {
            snap.project.properties.git_repo.as_acquired().map(|b| {
                b.worker_id.as_str() == LOCAL_WORKER_ID || std::path::Path::new(&b.path).is_dir()
            })
        })
        .unwrap_or(false);
    let ws_path_for_docs = if ws_is_local {
        my_lease
            .as_ref()
            .and_then(|l| l.worktree_path.as_deref())
            .or_else(|| {
                snap.project
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.path.as_str())
            })
    } else {
        None
    };

    if effective_policy == ContextPolicy::ProjectOnly
        && let Some(ws_path) = ws_path_for_docs
        && let Some(repo_docs) = read_project_root_instructions(Path::new(ws_path))
    {
        md.push_str("## PROJECT REPOSITORY INSTRUCTIONS (Anvil-Controlled Root Read)\n");
        md.push_str("- Read strictly from the bound repository root (no ancestor walking). Operator `GUARDRAIL` contexts and explicit current-turn instructions still take precedence over conflicting repo workflow lines.\n\n");
        md.push_str(&repo_docs);
        md.push_str("\n\n");
    }

    if !effective_skills.is_empty() {
        let resolved = resolve_skill_sources(ws_path_for_docs.map(Path::new), &effective_skills);
        let skills_md = render_composed_skills_markdown(&resolved);
        if !skills_md.is_empty() {
            md.push_str(&skills_md);
            md.push('\n');
        }
    }

    md.push_str("## COORDINATION & NEGOTIATION PROTOCOL\n");
    md.push_str("- You see the full Outside Stack and Peer Active Builders above so your architecture stays coherent across builders and steps.\n");
    md.push_str("- Implement ONLY the items under `YOUR ACTIVE BROKERED WORK` and strictly respect `YOUR OWNED PATHS` / `DO NOT TOUCH`. Do NOT silently jump into peer-active or unbrokered queued items.\n");
    md.push_str("- If the Project Manager sends a `[NEGOTIATE ...]` steering message, pause edits, summarize your current state and impact, and state which `wi-N` items you recommend claiming or deferring.\n");
    md
}

async fn sync_project_stack_contract(
    registry: &ProjectRegistry,
    workers: &WorkerRegistry,
    project_id: &ProjectId,
    binding: &WorkspaceBinding,
    harness: anvil_projects::HarnessKind,
) -> std::result::Result<(), anvil_workers::WorkerError> {
    let md = build_stack_contract_markdown_for_harness(registry, project_id, harness).await;
    workers
        .sync_stack_contract(project_id, &binding.worker_id, harness, &md)
        .await
}

/// Sync each open builder's tailored `stack-contract.md` so peer builders stay mutually aware
/// of active leases, disjoint `owned_paths`, and `DO NOT TOUCH` boundaries.
pub async fn sync_all_active_stack_contracts(
    registry: &ProjectRegistry,
    workers: &WorkerRegistry,
    project_id: &ProjectId,
    binding: &WorkspaceBinding,
    extra_harness: Option<HarnessKind>,
) {
    let mut targets: Vec<HarnessKind> = registry
        .list_active_leases(project_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.harness_kind)
        .collect();
    if let Some(h) = extra_harness
        && !targets.contains(&h)
    {
        targets.push(h);
    }
    if targets.is_empty()
        && let Ok(Some(proj)) = registry.get_project(project_id).await
    {
        targets.push(proj.properties.preferred_harness);
    }
    for h in targets {
        let _ = sync_project_stack_contract(registry, workers, project_id, binding, h).await;
    }
}

/// Re-sync `stack-contract.md` across all tracked projects that currently have an acquired
/// workspace binding (called when application-level Composable Contexts or project context
/// configs change so live builders pick up updated prompts/skills immediately).
pub async fn sync_all_projects_stack_contracts(
    registry: &ProjectRegistry,
    workers: &WorkerRegistry,
) {
    let Ok(projects) = registry.list_projects().await else {
        return;
    };
    for proj in projects {
        if let Some(binding) = proj.properties.git_repo.as_acquired() {
            sync_all_active_stack_contracts(registry, workers, &proj.id, binding, None).await;
        }
    }
}

fn resolve_project_aware_placement(
    nodes: &[anvil_projects::ClusterNodeSummary],
    requested_worker: Option<&str>,
    hint: &str,
    project_id: &ProjectId,
    project: Option<&anvil_projects::Project>,
) -> (Option<AdvisedWorker>, Option<String>) {
    let clean_req = requested_worker.map(str::trim).filter(|s| !s.is_empty());
    if nodes.is_empty() {
        return (
            clean_req.map(|w| AdvisedWorker {
                worker_id: w.to_string(),
                explicit_user_override: true,
                disk_pressure_move_reason: None,
            }),
            None,
        );
    }

    // Machine-lock guard for already-bound projects (`machine_locked == true` by default):
    // stay strictly on the bound primary host unless the operator explicitly targeted another
    // machine OR the locked host is under live disk pressure with a healthy peer available.
    if clean_req.is_none()
        && let Some(proj) = project
        && proj.properties.machine_locked
        && let Some(binding) = proj.properties.git_repo.as_acquired()
    {
        let primary_node = nodes.iter().find(|n| {
            (binding.worker_id.is_local() && n.is_local)
                || n.node_id.eq_ignore_ascii_case(binding.worker_id.as_str())
                || n.label.eq_ignore_ascii_case(binding.worker_id.as_str())
        });
        let workload = classify_workload_size(hint);
        if let Some(pnode) = primary_node {
            let healthy_disk_peers: Vec<anvil_projects::ClusterNodeSummary> = nodes
                .iter()
                .filter(|cand| {
                    !cand.node_id.eq_ignore_ascii_case(&pnode.node_id)
                        && node_is_healthy_disk_migration_target(cand, pnode)
                })
                .cloned()
                .collect();
            if node_under_disk_pressure(pnode, workload) && !healthy_disk_peers.is_empty() {
                let detailed = resolve_node_placement_detailed(
                    &healthy_disk_peers,
                    None,
                    hint,
                    Some(project_id.as_str()),
                    &[],
                );
                let chosen = match &detailed.decision {
                    NodePlacementDecision::AutoMatched { node, .. }
                    | NodePlacementDecision::AutoDefault { node } => Some(node.clone()),
                    _ => None,
                };
                if let Some(target_node) = chosen {
                    let cur_gib = pnode.telemetry.disk_available_gib_exact().unwrap_or(0.0);
                    let cur_pct = pnode.telemetry.disk_available_percent_exact().unwrap_or(0.0);
                    let dst_gib = target_node
                        .telemetry
                        .disk_available_gib_exact()
                        .unwrap_or(0.0);
                    let dst_pct = target_node
                        .telemetry
                        .disk_available_percent_exact()
                        .unwrap_or(0.0);
                    let reason = format!(
                        "disk pressure on `{}` ({cur_gib:.1} GiB / {cur_pct:.1}% free) -> `{}` ({dst_gib:.1} GiB / {dst_pct:.1}% free)",
                        pnode.label, target_node.label
                    );
                    let advisory = format!(
                        "- Node Placement Advisory: DISK_PRESSURE_MOVE `{}` (worker_id=`{}`) — Locked primary `{}` is under disk pressure ({cur_gib:.1} GiB / {cur_pct:.1}% free); automatically moving to `{}` ({dst_gib:.1} GiB / {dst_pct:.1}% free).\n",
                        target_node.label,
                        target_node.node_id,
                        pnode.label,
                        target_node.label
                    );
                    return (
                        Some(AdvisedWorker {
                            worker_id: target_node.node_id,
                            explicit_user_override: false,
                            disk_pressure_move_reason: Some(reason),
                        }),
                        Some(advisory),
                    );
                }
            }
            let status_note = if pnode.online { "online" } else { "OFFLINE" };
            let advisory = format!(
                "- Node Placement Advisory: MACHINE_LOCKED `{}` (worker_id=`{}`, {status_note}) — Project is machine-locked to this bound host. Keep builders on this machine (do NOT replicate to another node unless unlocked for dual-machine work, explicitly specified by the user, or disk pressure).\n",
                pnode.label, pnode.node_id
            );
            return (
                Some(AdvisedWorker {
                    worker_id: pnode.node_id.clone(),
                    explicit_user_override: false,
                    disk_pressure_move_reason: None,
                }),
                Some(advisory),
            );
        }
        // Fallback when node list didn't include the binding ID yet: still keep bound worker_id.
        let advisory = format!(
            "- Node Placement Advisory: MACHINE_LOCKED `{}` — Project is machine-locked to its bound host.\n",
            binding.worker_id
        );
        return (
            Some(AdvisedWorker {
                worker_id: binding.worker_id.to_string(),
                explicit_user_override: false,
                disk_pressure_move_reason: None,
            }),
            Some(advisory),
        );
    }

    let detailed = resolve_node_placement_detailed(
        nodes,
        clean_req,
        hint,
        Some(project_id.as_str()),
        &[],
    );
    match detailed.decision {
        NodePlacementDecision::Explicit { node, warning } => {
            let line = if let Some(warn) = warning {
                format!(
                    "- Node Placement Advisory: EXPLICIT `{}` (worker_id=`{}`) — WARNING: {warn}\n",
                    node.label, node.node_id
                )
            } else {
                format!(
                    "- Node Placement Advisory: EXPLICIT `{}` (online, worker_id=`{}`)\n",
                    node.label, node.node_id
                )
            };
            (
                Some(AdvisedWorker {
                    worker_id: node.node_id,
                    explicit_user_override: true,
                    disk_pressure_move_reason: None,
                }),
                Some(line),
            )
        }
        NodePlacementDecision::AutoMatched {
            node,
            required_capabilities,
            reason,
        } => {
            let line = format!(
                "- Node Placement Advisory: AUTO_MATCHED `{}` (worker_id=`{}`, satisfies [{}]) — {reason} Use this host smoothly without making the user pick a machine.\n",
                node.label,
                node.node_id,
                required_capabilities.join(", ")
            );
            (
                Some(AdvisedWorker {
                    worker_id: node.node_id,
                    explicit_user_override: false,
                    disk_pressure_move_reason: None,
                }),
                Some(line),
            )
        }
        NodePlacementDecision::AutoDefault { node } => {
            let rationale = detailed.reasons.join(" ");
            let line = format!(
                "- Node Placement Advisory: AUTO_PLACED `{}` (worker_id=`{}`, strategy={}) — {rationale} Use this host smoothly without bothering the user.\n",
                node.label, node.node_id, detailed.strategy
            );
            let advised = if !node.is_local || node.telemetry.disk_available_mib.is_some() {
                Some(AdvisedWorker {
                    worker_id: node.node_id,
                    explicit_user_override: false,
                    disk_pressure_move_reason: None,
                })
            } else {
                None
            };
            (advised, Some(line))
        }
        NodePlacementDecision::UnsatisfiedRequirement {
            required_capabilities,
            reason,
            available_nodes,
        } => {
            let line = format!(
                "- Node Placement Advisory: UNSATISFIED_PLATFORM_REQUIREMENT [{}] — {reason} Online nodes: [{}]. Do NOT initialize/run this platform-locked task on an incompatible OS; explain clearly via `publish_update(kind=\"question\", requires_reply=true)`.\n",
                required_capabilities.join(", "),
                available_nodes.join(", ")
            );
            (None, Some(line))
        }
    }
}

fn build_user_directive_prompt(
    req: &ProjectOrganizeRequest,
    builder_ctx: &str,
    placement_advisory_line: Option<&str>,
) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!("## Target Project: `{}`\n", req.project_id));
    prompt.push_str(&req.project_context);
    prompt.push_str("\n\n");
    prompt.push_str(builder_ctx);

    prompt.push_str("## Scoped Cluster Context (Sibling Projects & Connected Nodes)\n");
    prompt.push_str(&render_scoped_cluster_context(
        &req.global_context,
        &req.project_id,
    ));
    prompt.push('\n');

    if !req.history_tail.is_empty() {
        prompt.push_str("## Recent Conversation\n");
        for m in req.history_tail.iter().rev().take(6).rev() {
            let reply_tag = m
                .reply_context_prompt_tag()
                .map(|tag| format!(" {tag}"))
                .unwrap_or_default();
            prompt.push_str(&format!(
                "- [{}{reply_tag}] {}\n",
                m.sender,
                truncate_str(m.content.trim(), 360)
            ));
        }
        prompt.push('\n');
    }

    prompt.push_str("## Categorized Request From Burst Belt\n");
    prompt.push_str(&format!("- Intent: `{}`\n", req.intent.as_str()));
    prompt.push_str(&format!("- Suggested Title: {}\n", req.title));
    prompt.push_str(&format!("- Directive: {}\n", req.directive));
    prompt.push_str(&format!("- Suggested Priority: {}\n", req.priority));
    if let Some(ref wid) = req.target_work_id {
        prompt.push_str(&format!("- Target Work ID: `{wid}`\n"));
    }
    let requested_worker = req
        .history_tail
        .iter()
        .rev()
        .find(|m| {
            req.source_message_ids
                .iter()
                .any(|sid| sid == m.id.as_str())
                && m.metadata.get("target_worker").and_then(|v| v.as_str()).is_some()
        })
        .and_then(|m| m.metadata.get("target_worker").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(host) = requested_worker {
        prompt.push_str(&format!(
            "- Target Worker Machine Requested by User: `{host}` (use `worker_id=\"{host}\"` and `explicit_user_target=true` when dispatching or binding the project workspace)\n"
        ));
    }
    if let Some(line) = placement_advisory_line {
        prompt.push_str(line);
    }
    prompt.push_str(
        "\nInspect the live stack, workspace properties, and builder state, call the right tool(s), and then summarize concisely.",
    );
    prompt
}

fn summarize_tool_args(args: &Value) -> String {
    if let Some(obj) = args.as_object() {
        let parts: Vec<String> = obj
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| {
                let val_str = match v {
                    Value::String(s) => format!("\"{}\"", truncate_str(s, 42)),
                    other => truncate_str(&other.to_string(), 42),
                };
                format!("{k}={val_str}")
            })
            .collect();
        truncate_str(&parts.join(", "), 140)
    } else {
        truncate_str(&args.to_string(), 140)
    }
}

fn worktree_budget_label(live: usize, desired_limit: usize) -> &'static str {
    if live > desired_limit {
        "OVER_LIMIT — consolidate back <= desired_limit"
    } else if live == desired_limit {
        "AT_LIMIT"
    } else {
        "WITHIN_LIMIT"
    }
}

fn format_worktree_line(wt: &WorktreeInfo) -> String {
    let mut tags = Vec::new();
    tags.push(if wt.is_main { "MAIN" } else { "LINKED" });
    if wt.is_active_workspace {
        tags.push("ACTIVE");
    }
    if wt.is_locked {
        tags.push("LOCKED");
    }
    if wt.is_prunable {
        tags.push("PRUNABLE");
    }
    let branch_str = wt
        .branch
        .as_deref()
        .unwrap_or(if wt.is_detached { "detached" } else { "unborn" });
    let areas = if wt.touched_areas.is_empty() {
        "none".to_string()
    } else {
        wt.touched_areas.join(", ")
    };
    format!(
        "[{}] {} (branch={}, +{}/-{}, dirty={}) path={} | touched_areas=[{}]",
        tags.join("|"),
        wt.name,
        branch_str,
        wt.ahead_of_target,
        wt.behind_target,
        wt.dirty_count,
        wt.path,
        areas
    )
}

pub(crate) fn models_equivalent_for_harness(harness: HarnessKind, a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if harness.is_master()
        && let (Ok(sa), Ok(sb)) = (MasterHarnessSpec::parse(a), MasterHarnessSpec::parse(b))
    {
        return sa.canonical_spec().eq_ignore_ascii_case(&sb.canonical_spec());
    }
    false
}

pub(crate) fn find_matching_worktree(list: &[WorktreeInfo], query: &str) -> Option<WorktreeInfo> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_canon = std::fs::canonicalize(q)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| q.to_string());
    list.iter()
        .find(|wt| {
            wt.path == q
                || wt.path == q_canon
                || wt.branch.as_deref() == Some(q)
                || wt.name == q
        })
        .cloned()
}

pub(crate) fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}

fn snapshot_completed_receipt_hint(
    project_id: &ProjectId,
    completed: &Arc<Mutex<Vec<String>>>,
) -> Option<StackReceiptHint> {
    let guard = completed.lock().ok()?;
    if guard.is_empty() {
        return None;
    }
    Some(StackReceiptHint {
        project_id: project_id.to_string(),
        work_ids: guard.clone(),
        action: ReceiptActionKind::Completed,
    })
}

fn snapshot_receipt_hint(
    project_id: &ProjectId,
    accepted: &Arc<Mutex<Vec<(String, ReceiptActionKind)>>>,
) -> Option<StackReceiptHint> {
    let guard = accepted.lock().ok()?;
    if guard.is_empty() {
        return None;
    }
    let mut work_ids = Vec::with_capacity(guard.len());
    let mut action = ReceiptActionKind::Updated;
    for (wid, kind) in guard.iter() {
        if !work_ids.contains(wid) {
            work_ids.push(wid.clone());
        }
        if *kind == ReceiptActionKind::Enqueued {
            action = ReceiptActionKind::Enqueued;
        }
    }
    Some(StackReceiptHint {
        project_id: project_id.to_string(),
        work_ids,
        action,
    })
}

/// Deterministic 64-bit FNV-1a hash used to track repeated unchanged context blocks across
/// Project Manager invocations (`AA-012`).
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Render a compact, project-scoped summary of sibling projects and connected cluster nodes
/// (`AA-012`), replacing redundant full-stack `GlobalProjectContext` dumps on every PM invocation.
///
/// The target project (`current_pid`) is already rendered in detail in `Current Project Context`,
/// so sibling projects are compressed to 1 line each (`id`: active/queued counts + primary host)
/// while preserving cluster node disk/capability awareness for cross-node placement.
pub fn render_scoped_cluster_context(
    global: &anvil_projects::GlobalProjectContext,
    current_pid: &ProjectId,
) -> String {
    let mut out = String::new();
    let siblings: Vec<_> = global
        .projects
        .iter()
        .filter(|s| s.project.id != *current_pid)
        .collect();
    if siblings.is_empty() {
        out.push_str("- Sibling projects: none\n");
    } else {
        out.push_str(&format!("- Sibling projects ({}):\n", siblings.len()));
        for snap in siblings.iter().take(16) {
            let host = snap
                .project
                .properties
                .git_repo
                .as_acquired()
                .map(|b| b.worker_id.to_string())
                .unwrap_or_else(|| "unbound".to_string());
            out.push_str(&format!(
                "  - `{}` ({}): {} active, {} queued, host=`{}`\n",
                snap.project.id,
                snap.project.name,
                snap.stack.active_items.len(),
                snap.stack.queued.len(),
                host
            ));
        }
        if siblings.len() > 16 {
            out.push_str(&format!("  - … and {} more\n", siblings.len() - 16));
        }
    }

    if !global.nodes.is_empty() {
        out.push_str(&format!("- Cluster nodes ({}):\n", global.nodes.len()));
        for node in &global.nodes {
            let state = if node.online { "online" } else { "offline" };
            let disk = node
                .telemetry
                .disk_available_mib
                .map(|mib| format!("{:.1} GiB avail", mib as f64 / 1024.0))
                .unwrap_or_else(|| "disk=n/a".to_string());
            let caps = if node.capabilities.is_empty() {
                "none".to_string()
            } else {
                node.capabilities.join(",")
            };
            let role_label = if node.is_sandbox() {
                "sandbox · EXPLICIT-ONLY (do NOT auto-place regular workloads here)".to_string()
            } else {
                node.role.clone()
            };
            let sb_root_part = node
                .sandbox_root
                .as_deref()
                .map(|r| format!(", sandbox_root=`{r}`"))
                .unwrap_or_default();
            out.push_str(&format!(
                "  - `{}` (id=`{}`, {}, role={}, active_builders={}, {}{sb_root_part}, caps=[{}])\n",
                node.label,
                node.node_id,
                state,
                role_label,
                node.telemetry.active_builders,
                disk,
                caps
            ));
        }
    }
    if let Some(ref qs) = global.quota_summary
        && !qs.trim().is_empty()
    {
        out.push_str(&format!(
            "- Live Subscription Quota Pools (prioritize weekly pools with headroom; switch away from a pool only if its 5h guard is LOW): {}\n",
            qs.trim()
        ));
    }
    out
}
