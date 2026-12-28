//! Single-source-of-truth Anvil agent capability catalog.
//!
//! Every tool, hook, and prompt/schema contract wired onto an Anvil `Harness` factory is declared
//! ONCE via `#[derive(AnvilToolCatalog)]`:
//! - `anvil-project-manager` references [`ProjectManagerTool`] variants imperatively when
//!   registering tools and handling hooks.
//! - `anvil-categorizer` references [`CategorizerCapability`], [`GeneralQCapability`],
//!   [`LookbackCapability`], and [`OutboundComposerCapability`] imperatively when attaching
//!   `JsonSchemaHook`, prompt contracts, and live telemetry hooks on each mini harness factory.
//! - `anvil-iso` (including the WASM Studio visualizer) iterates `HarnessFactoryId::catalog()`
//!   to render identical zero-drift Tool & Capability Boards on every AI factory building.

pub mod process_context;

/// A terminal Agent Hall update is also emitted for these dedicated responders.
/// Incomplete Human Trier runs emit ResponderFailed without usage, so their
/// terminal update remains the only token source.
pub fn specialist_responder_lane(trigger: &str, status: &str) -> Option<&'static str> {
    if trigger.starts_with("human_trier:") && matches!(status, "pass" | "findings") {
        Some("human_trier")
    } else if trigger.starts_with("artifact_producer:") {
        Some("artifact_producer")
    } else {
        None
    }
}

pub use anvil_tool_macros::AnvilToolCatalog;
pub use process_context::{
    BUILTIN_PROCESS_CONTEXTS, CAPABILITY_SUITE_STEWARD_CONTEXT_ID, CHAT_ARCHIVE_SPEC,
    ComposableContext, ComposedContextBundle, ComposedSkillRef, CompositionRole, ContextKind,
    ContextOrigin, ContextResponsibility, ContextScope, ContextTarget, PM_CONFER_SPEC,
    PROJECT_STACKS_SPEC,
    ProcessContextId, ProcessContextSpec, ResolvedComposedContext, SCHEDULE_SELF_TUNE_SPEC,
    SkippedComposedContext, auto_tools_for_process_contexts, builtin_backing_suite_steward_context,
    builtin_model_driving_contexts, builtin_process_contexts, compose_contexts_for_target,
    compose_contexts_for_target_with_model, compose_contexts_for_target_with_profile,
    find_process_context, resolve_process_contexts, sanitize_context_id,
    starter_context_templates, wildcard_match_ci,
};
use serde::{Deserialize, Serialize};

/// Whether a capability on a factory's board is an LLM-chosen tool, a deterministic runtime
/// `harness::Hook`, or a structured prompt/input contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    /// Model-chosen `harness::Tool` registered on the Harness (AI decides whether to call it).
    Tool,
    /// Deterministic `harness::Hook` or schema guard enforced by Rust runtime on every turn.
    Hook,
    /// Structured prompt/context contract injected into the Harness turn.
    Contract,
}

impl CapabilityKind {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Tool => "AI Tool (model-chosen)",
            Self::Hook => "Harness Hook (runtime guard)",
            Self::Contract => "Prompt Contract (context input)",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Tool => "AI TOOL",
            Self::Hook => "HOOK",
            Self::Contract => "CTX",
        }
    }
}

/// Authoritative identifier for every Rust `Harness` AI factory in Anvil Agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessFactoryId {
    Categorizer,
    GeneralQ,
    Lookback,
    OutboundComposer,
    SystemOps,
    GoalDirector,
    QuotaStrategist,
    EfficiencyArchitect,
    AsideAdvisor,
    HumanTrier,
    InboxSteward,
    ProjectManager,
}

impl HarnessFactoryId {
    pub const ALL_MINI: &'static [Self] = &[
        Self::Categorizer,
        Self::GeneralQ,
        Self::Lookback,
        Self::OutboundComposer,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Categorizer => "categorizer",
            Self::GeneralQ => "general_q",
            Self::Lookback => "lookback",
            Self::OutboundComposer => "outbound_composer",
            Self::SystemOps => "system_ops",
            Self::GoalDirector => "goal_director",
            Self::QuotaStrategist => "quota_strategist",
            Self::EfficiencyArchitect => "efficiency_architect",
            Self::AsideAdvisor => "aside_advisor",
            Self::HumanTrier => "human_trier",
            Self::InboxSteward => "inbox_steward",
            Self::ProjectManager => "project_manager",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "categorizer" => Some(Self::Categorizer),
            "general_q" => Some(Self::GeneralQ),
            "lookback" => Some(Self::Lookback),
            "outbound_composer" => Some(Self::OutboundComposer),
            "system_ops" => Some(Self::SystemOps),
            "goal_director" => Some(Self::GoalDirector),
            "quota_strategist" => Some(Self::QuotaStrategist),
            "efficiency_architect" => Some(Self::EfficiencyArchitect),
            "aside_advisor" => Some(Self::AsideAdvisor),
            "human_trier" => Some(Self::HumanTrier),
            "inbox_steward" => Some(Self::InboxSteward),
            "project_manager" => Some(Self::ProjectManager),
            _ => None,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Categorizer => "Categorizer AI (Cutter & Router)",
            Self::GeneralQ => "General Q AI",
            Self::Lookback => "? Lookback Clarifier AI",
            Self::OutboundComposer => "Outbound Composer AI",
            Self::SystemOps => "System Ops & Cluster AI",
            Self::GoalDirector => "Goal Director AI",
            Self::QuotaStrategist => "Quota Strategist AI",
            Self::EfficiencyArchitect => "Efficiency Architect AI (Perf & Self-Improve)",
            Self::AsideAdvisor => "Chat Aside Advisor AI (Omniscient Read-Only)",
            Self::HumanTrier => "Human Trier AI (QA Tester)",
            Self::InboxSteward => "Inbox Steward AI (Attention Curator)",
            Self::ProjectManager => "Project Manager AI",
        }
    }

    /// Compile-time capability catalog for this factory (zero visual/runtime drift).
    pub const fn catalog(self) -> &'static [ToolDescriptor] {
        match self {
            Self::Categorizer => CategorizerCapability::CATALOG,
            Self::GeneralQ => GeneralQCapability::CATALOG,
            Self::Lookback => LookbackCapability::CATALOG,
            Self::OutboundComposer => OutboundComposerCapability::CATALOG,
            Self::SystemOps => SystemOpsTool::CATALOG,
            Self::GoalDirector => GoalDirectorTool::CATALOG,
            Self::QuotaStrategist => QuotaStrategistTool::CATALOG,
            Self::EfficiencyArchitect => EfficiencyArchitectTool::CATALOG,
            Self::AsideAdvisor => AsideAdvisorTool::CATALOG,
            Self::HumanTrier => HumanTrierTool::CATALOG,
            Self::InboxSteward => InboxStewardTool::CATALOG,
            Self::ProjectManager => ProjectManagerTool::CATALOG,
        }
    }

    /// Rust enum type name shown in empty tool-slot inspect details.
    pub const fn catalog_enum_name(self) -> &'static str {
        match self {
            Self::Categorizer => "CategorizerCapability",
            Self::GeneralQ => "GeneralQCapability",
            Self::Lookback => "LookbackCapability",
            Self::OutboundComposer => "OutboundComposerCapability",
            Self::SystemOps => "SystemOpsTool",
            Self::GoalDirector => "GoalDirectorTool",
            Self::QuotaStrategist => "QuotaStrategistTool",
            Self::EfficiencyArchitect => "EfficiencyArchitectTool",
            Self::AsideAdvisor => "AsideAdvisorTool",
            Self::HumanTrier => "HumanTrierTool",
            Self::InboxSteward => "InboxStewardTool",
            Self::ProjectManager => "ProjectManagerTool",
        }
    }
}

/// High-level functional capability category on a Harness AI Factory Tool Board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolGroup {
    Stack,
    Inspect,
    Steward,
    Lease,
    Builder,
    Control,
    Context,
    Schema,
    Hook,
    Routing,
    Cluster,
    Config,
    Terminal,
    Browser,
    Goals,
    Testing,
    Inbox,
}

impl ToolGroup {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Stack => "Stack Organizer",
            Self::Inspect => "2-Stage Inspection",
            Self::Steward => "Property Steward",
            Self::Lease => "StackLease Protocol",
            Self::Builder => "Builder Dispatch",
            Self::Control => "Harness & Bus Control",
            Self::Context => "Context Contract",
            Self::Schema => "Strict Schema Hook",
            Self::Hook => "Harness Lifecycle Hook",
            Self::Routing => "Clause Parsing & Output",
            Self::Cluster => "Cluster & Mesh Nodes",
            Self::Config => "Runtime Config & Debug",
            Self::Terminal => "Ops Code & Terminal",
            Self::Browser => "Browser, CUA & Handoff",
            Self::Goals => "Global Goals & Quotas",
            Self::Testing => "Human Exploratory QA",
            Self::Inbox => "Inbox Curation & Triage",
        }
    }
}

/// Architectural target zone a capability acts upon (drives exact isometric action arcs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolTarget {
    TodoStack,
    Summary,
    PropertySteward,
    StackLease,
    BuilderThread,
    BuilderWorkspace,
    SpecialistAgent,
    OutboundBus,
    StackUnchanged,
    ModelTurn,
    ClauseChute,
    ChatOutput,
    ClusterMesh,
    RuntimeConfig,
    HostTerminal,
    BrowserHost,
    GoalLedger,
    TrierSession,
    ExecutionInbox,
}

/// Compile-time metadata record generated for every variant of an `AnvilToolCatalog` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: &'static str,
    pub label: &'static str,
    pub kind: CapabilityKind,
    pub group: ToolGroup,
    pub target: ToolTarget,
    pub row: usize,
    pub col: usize,
    pub mutates_stack: bool,
    pub description: &'static str,
}

/// Authoritative catalog of every tool registered on the unified Project Manager Agent.
///
/// Reference variants imperatively anywhere in Rust (e.g. `ProjectManagerTool::BrokerLease.name()`),
/// or iterate `ProjectManagerTool::ALL` / `ProjectManagerTool::CATALOG` for UI & drift checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum ProjectManagerTool {
    // Row 0 — Outside Stack Organizer
    #[tool(
        name = "add_todo",
        label = "+todo",
        group = Stack,
        target = TodoStack,
        row = 0,
        col = 0,
        mutates_stack = true,
        desc = "Enqueue a new work item onto this project's Outside Stack, optionally tagging a target builder harness (`codex`, `claude`, `agy`, `pi`)."
    )]
    AddTodo,
    #[tool(
        name = "reprioritize_todo",
        label = "repri",
        group = Stack,
        target = TodoStack,
        row = 0,
        col = 1,
        mutates_stack = true,
        desc = "Reorganize an existing queued todo item's priority, title, or prompt on this project's Outside Stack."
    )]
    ReprioritizeTodo,
    #[tool(
        name = "steer_work",
        label = "steerW",
        group = Stack,
        target = TodoStack,
        row = 0,
        col = 2,
        mutates_stack = true,
        desc = "Attach a steering note to the active or specified open work item on the Outside Stack."
    )]
    SteerWork,
    #[tool(
        name = "cancel_todo",
        label = "cancel",
        group = Stack,
        target = TodoStack,
        row = 0,
        col = 3,
        mutates_stack = true,
        desc = "Cancel an obsolete or dropped active/queued work item on this project's stack."
    )]
    CancelTodo,
    #[tool(
        name = "sync_work_status",
        label = "sync",
        group = Stack,
        target = TodoStack,
        row = 0,
        col = 4,
        mutates_stack = true,
        desc = "Sync a work item's execution status (`active`, `completed`, `failed`, or `queued`) and crisp progress/result note from observed builder activity."
    )]
    SyncWorkStatus,
    #[tool(
        name = "update_project_summary",
        label = "sum",
        group = Stack,
        target = Summary,
        row = 0,
        col = 5,
        mutates_stack = true,
        desc = "Update this project's concise rolling summary readable across global context."
    )]
    UpdateProjectSummary,

    // Row 1 — 2-Stage Thread/Workspace Inspection & Property Steward
    #[tool(
        name = "inspect_working_thread",
        label = "insp1",
        group = Inspect,
        target = BuilderThread,
        row = 1,
        col = 0,
        mutates_stack = false,
        desc = "STAGE 1 (always call first, zero builder disturbance): Inspect ALL open StackLeases (per harness, role, owned_paths), live managed builder threads across harnesses, and recent verbatim harness events."
    )]
    InspectWorkingThread,
    #[tool(
        name = "read_thread_entries",
        label = "read2",
        group = Inspect,
        target = BuilderThread,
        row = 1,
        col = 1,
        mutates_stack = false,
        desc = "STAGE 2 (deeper verbatim scan): Read full stored JSONL entries (full bash stdout, tool args, assistant replies) starting after `from_seq`."
    )]
    ReadThreadEntries,
    #[tool(
        name = "inspect_workspace_diff",
        label = "diff2",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 2,
        mutates_stack = false,
        desc = "STAGE 2 (real git evidence): Inspect `git status --short`, `git diff --stat`, changed files, branch, and recent commits in this project's bound workspace without disturbing the builder."
    )]
    InspectWorkspaceDiff,
    #[tool(
        name = "consult_side_thread",
        label = "side2",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 3,
        mutates_stack = false,
        desc = "STAGE 2 (read-only ephemeral side consultation): Run a separate read-only query against the bound workspace via this project's configured builder harness (`pi`, `codex`, or `claude`) without disturbing the active builder thread."
    )]
    ConsultSideThread,
    #[tool(
        name = "bind_workspace",
        label = "bind",
        group = Steward,
        target = PropertySteward,
        row = 1,
        col = 4,
        mutates_stack = true,
        desc = "Bind this project's `git_repo` property to an explicit worker-addressed directory path provided by the user. Permanently satisfies the Property Steward for `git_repo`."
    )]
    BindWorkspace,
    #[tool(
        name = "init_git_workspace",
        label = "initG",
        group = Steward,
        target = PropertySteward,
        row = 1,
        col = 5,
        mutates_stack = true,
        desc = "Create and `git init` an isolated scratch (or explicitly named) git workspace on a worker, then acquire the project's `git_repo` property."
    )]
    InitGitWorkspace,

    // Row 2 — 3-Party StackLease Protocol & Builder Dispatch
    #[tool(
        name = "broker_lease",
        label = "lease",
        group = Lease,
        target = StackLease,
        row = 2,
        col = 0,
        mutates_stack = true,
        desc = "Commit explicit brokered `claimed_work_ids`, `StackLease` state, optional target `harness`, `role`, disjoint `owned_paths`, and optional `worktree_path`. Enforces deterministic overlap protection so concurrent builders never overwrite each other."
    )]
    BrokerLease,
    #[tool(
        name = "negotiate_with_builder",
        label = "negot",
        group = Lease,
        target = StackLease,
        row = 2,
        col = 1,
        mutates_stack = true,
        desc = "Negotiate scope or direction changes with the active builder under the current `StackLease` (bounded to max 2 rounds; automatically escalates to `waiting_for_user` if round > 2)."
    )]
    NegotiateWithBuilder,
    #[tool(
        name = "feed_builder",
        label = "feed",
        group = Builder,
        target = BuilderThread,
        row = 2,
        col = 2,
        mutates_stack = true,
        desc = "Dispatch 1 or a cohesive bundle of Outside Stack work items to a specific builder harness (`codex`, `claude`, `agy`, or `pi`) with optional `role`, disjoint `owned_paths`, and `worktree_path`. Enforces lease conflict protection and syncs peer contracts."
    )]
    FeedBuilder,
    #[tool(
        name = "queue_follow_up",
        label = "fup",
        group = Builder,
        target = BuilderThread,
        row = 2,
        col = 3,
        mutates_stack = true,
        desc = "Queue a follow-up prompt on the builder thread to run ONLY AFTER its current turn naturally finishes (zero mid-turn disturbance)."
    )]
    QueueFollowUp,
    #[tool(
        name = "steer_builder",
        label = "steerB",
        group = Builder,
        target = BuilderThread,
        row = 2,
        col = 4,
        mutates_stack = true,
        desc = "Interrupt/redirect the currently running builder thread mid-turn. Use ONLY when a cancellation or direct conflict makes current active work wasted."
    )]
    SteerBuilder,
    #[tool(
        name = "abort_builder",
        label = "abort",
        group = Builder,
        target = BuilderThread,
        row = 2,
        col = 5,
        mutates_stack = true,
        desc = "Abort the currently running turn on this project's managed builder thread."
    )]
    AbortBuilder,

    // Row 3 — Harness Switcher, Outbound Chat Bus & Guard Controls
    #[tool(
        name = "set_builder_harness",
        label = "switch",
        group = Control,
        target = BuilderThread,
        row = 3,
        col = 0,
        mutates_stack = true,
        desc = "Set this project's default coding builder harness (`pi`, `codex`, `claude`, or `agy`) and optional model without shutting down other running builder harnesses."
    )]
    SetBuilderHarness,
    #[tool(
        name = "leave_undisturbed",
        label = "wait",
        group = Control,
        target = BuilderThread,
        row = 3,
        col = 1,
        mutates_stack = false,
        desc = "Explicitly leave the running builder thread undisturbed while it finishes its current turn."
    )]
    LeaveUndisturbed,
    #[tool(
        name = "publish_update",
        label = "chat",
        group = Control,
        target = OutboundBus,
        row = 3,
        col = 2,
        mutates_stack = false,
        desc = "Publish a concise progress report, blocker, property question, or result onto the shared Outbound Chat Bus."
    )]
    PublishUpdate,
    #[tool(
        name = "dismiss_property",
        label = "dism",
        group = Steward,
        target = PropertySteward,
        row = 3,
        col = 3,
        mutates_stack = true,
        desc = "Permanently dismiss an acquirable project property (e.g. `git_repo`) when the user asks Anvil to stop asking about it."
    )]
    DismissProperty,
    #[tool(
        name = "keep_stack_unchanged",
        label = "keep",
        group = Control,
        target = StackUnchanged,
        row = 3,
        col = 4,
        mutates_stack = false,
        desc = "Explicitly record that the project's Outside Stack is already organized and no stack mutation is needed."
    )]
    KeepStackUnchanged,
    #[tool(
        name = "coordinate_worktrees",
        label = "wt",
        group = Steward,
        target = BuilderWorkspace,
        row = 3,
        col = 5,
        mutates_stack = true,
        desc = "Inspect or coordinate git worktrees against the project's soft `desired_worktree_limit`: list live worktrees with ahead/behind & touched app sections, update the soft limit, create/checkout a linked worktree when justified, or decisively remove a merged worktree & branch."
    )]
    CoordinateWorktrees,
    #[tool(
        name = "invoke_agent",
        label = "agent",
        group = Control,
        target = SpecialistAgent,
        row = 4,
        col = 0,
        mutates_stack = false,
        desc = "Invoke any Shared Agent Hall profile by `profile_id` — Read-Only Specialists, black-box Human Trier QA agents (`human-trier` or custom user personas), or repo-backed Artifact Producers (`videographer`, etc.) — scoped to this project; delivers structured findings, QA Feedback Packets, or verified artifacts back to the Project Manager."
    )]
    InvokeAgent,
    #[tool(
        name = "schedule_task",
        label = "sched",
        group = Control,
        target = SpecialistAgent,
        row = 4,
        col = 1,
        mutates_stack = true,
        desc = "Create, list, or cancel durable one-shot (`after_secs`) or recurring (`interval_secs`) tasks on the Global Scheduler for this project — including pinging this project's Docking Pad (`ping_project`), waking any Shared Agent Hall profile (`run_agent`: Specialist, Human Trier, or Artifact Producer), or scheduling a user-facing Asking Question (`ask_question`) whose reply deterministically re-routes back to this Project Manager."
    )]
    ScheduleTask,
    #[tool(
        name = "consult_system_ops",
        label = "ops",
        group = Cluster,
        target = ClusterMesh,
        row = 4,
        col = 2,
        mutates_stack = false,
        desc = "Delegate an internal host, environment, toolchain, or peer-node ops packet directly to the System Ops & Cluster Gate (`lane_ops`) — either `sync` (wait for System Ops' live report so you can continue immediately) or `async_packet` (schedule an async packet whose return report docks back at this project's PM Inbox Queue automatically)."
    )]
    ConsultSystemOps,
    #[tool(
        name = "sync_path_between_nodes",
        label = "sync",
        group = Cluster,
        target = ClusterMesh,
        row = 4,
        col = 3,
        mutates_stack = false,
        desc = "Copy or sync any path (git repository via incremental git bundle + dirty snapshot, or arbitrary directory/file via pure-Rust tar.gz) Just-In-Time from any cluster node to any other node over Anvil's authenticated wire."
    )]
    SyncPathBetweenNodes,
    #[tool(
        name = "resolve_builder_question",
        label = "ansQ",
        group = Control,
        target = BuilderWorkspace,
        row = 4,
        col = 4,
        mutates_stack = false,
        desc = "Resolve a paused coding builder's mid-turn structured question (`request_id`): answer it directly from authoritative project KB/stack/user context (`action='answer'`), proxy the exact interactive multi-choice card to the user in Chat (`action='proxy_to_user'`), or cancel it (`action='cancel'`)."
    )]
    ResolveBuilderQuestion,
    #[tool(
        name = "record_work_evidence",
        label = "evid",
        group = Testing,
        target = TodoStack,
        row = 5,
        col = 0,
        mutates_stack = true,
        desc = "Attach structured verification evidence (`test_output`, `command_check`, `screenshot_pair`, `deployment_check`, or `git_diff`) with command/exit_code, before/after artifact paths, running_version, and observed_behavior to a work item (`ANV-23`)."
    )]
    RecordWorkEvidence,
    #[tool(
        name = "write_kb_doc",
        label = "kb",
        group = Steward,
        target = PropertySteward,
        row = 5,
        col = 1,
        mutates_stack = false,
        desc = "Create or update a persistent Markdown document (e.g. tiered strategy roadmap, coverage ledger, ADR, API spec, or architecture note) in this project's Knowledge Base (`slug`, `title`, `content`)."
    )]
    WriteKbDoc,
    #[tool(
        name = "manage_agent_profile",
        label = "mkAgt",
        group = Control,
        target = SpecialistAgent,
        row = 5,
        col = 2,
        mutates_stack = true,
        desc = "Create, update, list, pause, resume, or delete a reusable Shared Agent Hall profile (`specialist`, `human_trier`, or `artifact_producer`) on ANY harness (`claude`, `agy`, `pi`, `codex`, `master`, or `native`) and ANY model, with optional `pm_context` guidance for PMs, opt-in public web & browser tools (`web_search`/`web_fetch`/`browseros`), repo inspection tools, process contexts (`project-stacks`/`schedule-self-tune`), and triggers (`on_stack_drained`). Pair with `schedule_task(target_kind='run_agent')` for continuous background research, QA, or monitoring across all quota pools."
    )]
    ManageAgentProfile,
    #[tool(
        name = "share_artifact",
        label = "art",
        group = Control,
        target = OutboundBus,
        row = 5,
        col = 3,
        mutates_stack = false,
        desc = "Manage and share project media artifacts (images, videos, walkthrough recordings, documents) stored in the project's dedicated artifact storage: `publish` an interactive media gallery card directly into Chat (either existing stored `artifact_ids` or newly created local file paths), `list` stored artifacts with retention/expiry status, `pin`/`unpin` when the user asks to save an artifact permanently, or `purge` expired unpinned artifacts."
    )]
    ShareArtifact,
    #[tool(
        name = "set_builder_paused",
        label = "pause",
        group = Control,
        target = BuilderWorkspace,
        row = 5,
        col = 4,
        mutates_stack = true,
        desc = "Explicitly pause (`paused=true`) or resume (`paused=false`) autonomous builder feeding, scheduled sweeps, and Goal Director / Quota Strategist dispatches on this project. ALWAYS call this when the operator asks to pause or hold a project (even if no builder is currently running)."
    )]
    SetBuilderPaused,
    #[tool(
        name = "set_project_machine_lock",
        label = "mLock",
        group = Steward,
        target = ClusterMesh,
        row = 5,
        col = 5,
        mutates_stack = true,
        desc = "Lock (`locked=true`, default) or unlock (`locked=false`) this project to its primary bound machine. Locked projects stay strictly on their bound machine unless explicitly targeted by the user or relocated automatically due to disk pressure; unlocking enables cross-node dual work and dual testing."
    )]
    SetProjectMachineLock,
}

/// Authoritative capability catalog for the Cutter & Categorizer mini harness factory
/// (`HarnessCategorizer` in `anvil-categorizer`).
///
/// Single-turn structured-output harness: 0 LLM-chosen tools right now; deterministic
/// `JsonSchemaHook` + prompt context + strict parser. Any `kind = Tool` added here renders
/// automatically on its isometric Tool Board and lights up via `MiniFactoryCapabilityHook`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum CategorizerCapability {
    #[tool(
        name = "ctx_global_history",
        label = "ctx+H",
        kind = Contract,
        group = Context,
        target = ModelTurn,
        row = 0,
        col = 0,
        desc = "Injects live GlobalProjectContext, recent History Tail, and the sealed MessageBurst into the categorizer prompt."
    )]
    ContextInjector,
    #[tool(
        name = "anvil_cut_burst",
        label = "schema",
        kind = Hook,
        group = Schema,
        target = ModelTurn,
        row = 0,
        col = 1,
        desc = "JsonSchemaHook(\"anvil_cut_burst\"): deterministic harness::Hook::before_model enforcing strict schemars StrictCutBurst JSON output."
    )]
    JsonSchemaGuard,
    #[tool(
        name = "parse_cut_burst",
        label = "parse",
        kind = Hook,
        group = Routing,
        target = ClauseChute,
        row = 0,
        col = 2,
        desc = "Validates and converts the StrictCutBurst JSON response into typed CutBurst clauses for the deterministic Router."
    )]
    StrictClauseParser,
}

/// Authoritative capability catalog for the General `Q` mini harness factory
/// (`HarnessResponder::answer_general` in `anvil-categorizer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum GeneralQCapability {
    #[tool(
        name = "global_project_context",
        label = "globCtx",
        kind = Contract,
        group = Context,
        target = ModelTurn,
        row = 0,
        col = 0,
        desc = "Injects live GlobalProjectContext (all tracked projects, summaries, active & queued stacks) plus recent chat history."
    )]
    GlobalContextPrompt,
    #[tool(
        name = "general_q_turn",
        label = "qHook",
        kind = Hook,
        group = Hook,
        target = ChatOutput,
        row = 0,
        col = 1,
        desc = "Deterministic harness::Hook observing the single-turn General Q model call (strictly read-only, zero project mutations)."
    )]
    GeneralQTurnHook,
}

/// Authoritative capability catalog for the `?` Lookback Clarifier mini harness factory
/// (`HarnessResponder::draft_clarification` in `anvil-categorizer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum LookbackCapability {
    #[tool(
        name = "ambiguity_context",
        label = "ambCtx",
        kind = Contract,
        group = Context,
        target = ModelTurn,
        row = 0,
        col = 0,
        desc = "Injects ambiguity reason, user directive summary, live GlobalProjectContext, and recent conversation history."
    )]
    AmbiguityContextPrompt,
    #[tool(
        name = "clarify_turn",
        label = "askHook",
        kind = Hook,
        group = Hook,
        target = ChatOutput,
        row = 0,
        col = 1,
        desc = "Deterministic harness::Hook observing the single-turn clarifying question call before any project state is mutated."
    )]
    ClarifyTurnHook,
}

/// Authoritative capability catalog for the Outbound Chat Bus Composer mini harness factory
/// (`HarnessOutboundComposer` in `anvil-categorizer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum OutboundComposerCapability {
    #[tool(
        name = "batch_items_prompt",
        label = "2+ctx",
        kind = Contract,
        group = Context,
        target = ModelTurn,
        row = 0,
        col = 0,
        desc = "Bundles 2+ compatible OutboundItems (preserving project/work IDs, blockers, and asks) plus recent local Chat context."
    )]
    BatchItemsPrompt,
    #[tool(
        name = "compose_turn",
        label = "cmpHook",
        kind = Hook,
        group = Hook,
        target = OutboundBus,
        row = 0,
        col = 1,
        desc = "Deterministic harness::Hook observing the single-turn composer call (bypassed on 1-item passthrough; falls back to originals on error)."
    )]
    ComposeTurnHook,
}

/// Authoritative tool catalog for the System Ops & Cluster primitive agent gate (`lane_ops`).
///
/// Handles chat messages about Anvil Agents internal configurations, daemon/mesh debugging,
/// connecting or diagnosing peer nodes (e.g. Arch Linux, macOS for iOS builds, WSL), and
/// managing node capability tags and smooth auto-placement rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum SystemOpsTool {
    // Row 0 — Cluster Nodes, Mesh Discovery & Peer Connection Diagnostics
    #[tool(
        name = "inspect_cluster_nodes",
        label = "nodes",
        group = Cluster,
        target = ClusterMesh,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect the local daemon and all cluster peer nodes: online/offline status, leadership term, advertise URLs, OS/environment, capabilities (ios, macos, linux, wsl, gpu), installed harnesses, and project host bindings."
    )]
    InspectClusterNodes,
    #[tool(
        name = "discover_mesh_peers",
        label = "mesh",
        group = Cluster,
        target = ClusterMesh,
        row = 0,
        col = 1,
        mutates_stack = false,
        desc = "Run live mesh overlay discovery (NetBird, Tailscale, Static) and probe discovered peers' /v1/health endpoints to see which machines are running anvil-agentd."
    )]
    DiscoverMeshPeers,
    #[tool(
        name = "diagnose_node_connection",
        label = "diag",
        group = Cluster,
        target = ClusterMesh,
        row = 0,
        col = 2,
        mutates_stack = false,
        desc = "Actively probe a peer URL, IP, or node label (/v1/health, peer auth token check, heartbeat state, remote worker adapter registration) to diagnose why a daemon isn't connecting or visible."
    )]
    DiagnoseNodeConnection,
    #[tool(
        name = "connect_peer_node",
        label = "join",
        group = Cluster,
        target = ClusterMesh,
        row = 0,
        col = 3,
        mutates_stack = true,
        desc = "Register a peer daemon endpoint URL, verify reachability, trigger an immediate leader heartbeat and remote worker registration, and persist the peer so it appears in Chat immediately."
    )]
    ConnectPeerNode,

    // Row 1 — Internal Runtime Config, Capabilities & Node Onboarding
    #[tool(
        name = "inspect_runtime_config",
        label = "cfg",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 0,
        mutates_stack = false,
        desc = "Inspect internal daemon configuration: burst window timings, checkpoint interval, deterministic telemetry watch thresholds, LLM provider/model/auth status, failover policy, data dir, harness session persistence flags, and paired devices."
    )]
    InspectRuntimeConfig,
    #[tool(
        name = "update_runtime_config",
        label = "setCfg",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 1,
        mutates_stack = true,
        desc = "Live-update internal runtime settings: burst window (quiet_window_ms, max_window_ms, max_messages), checkpoint_interval_secs, harness external session persistence, or deterministic telemetry threshold watcher settings (quota/disk/RAM/CPU warn %, hysteresis, cooldown)."
    )]
    UpdateRuntimeConfig,
    #[tool(
        name = "manage_node_capabilities",
        label = "caps",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 2,
        mutates_stack = true,
        desc = "Add or remove custom capability tags on this node (e.g. ios, xcode, gpu, archlinux) or evaluate which cluster node auto-matches a target workload's platform constraints."
    )]
    ManageNodeCapabilities,
    #[tool(
        name = "generate_node_join_guide",
        label = "onboard",
        group = Cluster,
        target = ClusterMesh,
        row = 1,
        col = 3,
        mutates_stack = false,
        desc = "Generate an exact, secret-safe `anvil-agentd run` / systemd-unit onboarding command to connect a remote machine (e.g. Arch Linux, macOS for iOS builds) to this cluster."
    )]
    GenerateNodeJoinGuide,

    // Row 2 — Streaming Host & Peer Ops Code Execution, Browser/CUA Provisioning & Live Handoff
    #[tool(
        name = "run_ops_code",
        label = "code",
        group = Terminal,
        target = HostTerminal,
        row = 2,
        col = 0,
        mutates_stack = true,
        desc = "Execute a self-contained script (`python`, `bash`, `sh`, `node`, `ruby`, or `powershell`) on the local daemon, a specific peer node (e.g. `archlinux`, `mac`), or `all` online nodes, streaming stdout/stderr live across the cluster."
    )]
    RunOpsCode,
    #[tool(
        name = "install_browser_stack",
        label = "brwInst",
        group = Browser,
        target = BrowserHost,
        row = 2,
        col = 1,
        mutates_stack = true,
        desc = "Idempotently install Chromium, Linux virtual display/AT-SPI (`Xvfb`), and `trycua/cua` (`cua-driver`) onto the local daemon, a specific peer node (e.g. `archlinux`), or `all` online nodes, streaming live install output and refreshing `browser`/`chromium`/`cua`/`cua-driver` capabilities."
    )]
    InstallBrowserStack,
    #[tool(
        name = "run_browser_cua",
        label = "cua",
        group = Browser,
        target = BrowserHost,
        row = 2,
        col = 2,
        mutates_stack = true,
        desc = "Run a hybrid browser & desktop Computer-Use Agent task on a cluster node: prefers signed-in BrowserOS neo when local/reachable, or drives `cua-driver` MCP + managed Chromium/Xvfb on remote/headless peers (with automatic Live Browser Handoff when login, MFA, or CAPTCHA requires the human user)."
    )]
    RunBrowserCua,
    #[tool(
        name = "browser_handoff",
        label = "handoff",
        group = Browser,
        target = BrowserHost,
        row = 2,
        col = 3,
        mutates_stack = true,
        desc = "Open, inspect, relay a localhost OAuth callback to, or close an interactive Live Browser Handoff session in Studio/Mobile so the human user can complete sign-ins, OAuth consents (like `pi /login` or `codex login`), MFA, or CAPTCHAs safely on any node."
    )]
    BrowserHandoff,

    // Row 3 — Peer-to-Peer Wire Transfer & Application-Level Contexts
    #[tool(
        name = "sync_path_between_nodes",
        label = "sync",
        group = Cluster,
        target = ClusterMesh,
        row = 3,
        col = 0,
        mutates_stack = true,
        desc = "Copy or sync any path (git repository via incremental git bundle + dirty snapshot, or arbitrary directory/file via pure-Rust tar.gz) Just-In-Time from any cluster node to any other node over Anvil's authenticated wire."
    )]
    SyncPathBetweenNodes,
    #[tool(
        name = "manage_composable_contexts",
        label = "ctx",
        group = Config,
        target = RuntimeConfig,
        row = 3,
        col = 1,
        mutates_stack = true,
        desc = "List, create/update, toggle, delete, or preview application-level Composable Contexts (Laws/Processes, Guardrails/Cautions, Guidance + bundled Skills) and per-project context/isolation policies."
    )]
    ManageComposableContexts,
    #[tool(
        name = "inspect_subscription_quotas",
        label = "quota",
        group = Config,
        target = RuntimeConfig,
        row = 3,
        col = 2,
        mutates_stack = false,
        desc = "Read-only: inspect live remaining quota percentages, reset windows, plan tiers, and credits across all configured AI subscription pools (Antigravity Gemini, Antigravity Claude & GPT, Google AI Ultra External Harnesses, OpenAI Codex, Anthropic Claude) across the cluster."
    )]
    InspectSubscriptionQuotas,
    #[tool(
        name = "inspect_node_resources",
        label = "res",
        group = Cluster,
        target = ClusterMesh,
        row = 3,
        col = 3,
        mutates_stack = false,
        desc = "Read-only: inspect live CPU %, 1m/5m/15m load averages, RAM, swap, disk usage, and active builder counts across the local node and all online cluster peers."
    )]
    InspectNodeResources,
    // Row 4 — Global Scheduler, Inter-Agent Router & Privileged Prompt Control
    #[tool(
        name = "manage_schedules",
        label = "sched",
        group = Config,
        target = RuntimeConfig,
        row = 4,
        col = 0,
        mutates_stack = true,
        desc = "List, create/update, toggle, manually fire, or delete durable Global Scheduler tasks — including wildcard `*` (All Projects) recurring timers with optional project exclusions."
    )]
    ManageSchedules,
    #[tool(
        name = "list_agent_directory",
        label = "adir",
        group = Inspect,
        target = ClusterMesh,
        row = 4,
        col = 1,
        mutates_stack = false,
        desc = "Inspect the live Agent Entity Directory (all control-plane buildings, Efficiency Architect, PMs, builders, Agent Hall & custom entities with privileges and live telemetry)."
    )]
    ListAgentDirectory,
    #[tool(
        name = "route_agent_message",
        label = "route",
        group = Routing,
        target = ClusterMesh,
        row = 4,
        col = 2,
        mutates_stack = false,
        desc = "Send a message or diagnostic handoff through the central hybrid Inter-Agent Router (e.g. consult `efficiency_architect`, `quota_strategist`, or auto-route by capability)."
    )]
    RouteAgentMessage,
    #[tool(
        name = "patch_agent_prompt",
        label = "pmpt",
        group = Config,
        target = RuntimeConfig,
        row = 4,
        col = 3,
        mutates_stack = true,
        desc = "Privileged (`mutate_agent_prompts`): hot-patch another agent's system prompt under AutonomyEngine bounds (evidence + cooldown + reversible history; operator-pinned prompts stage for approval)."
    )]
    PatchAgentPrompt,
}

/// Authoritative tool catalog for the Goal Director AI (`goal_director`).
///
/// Owns studio-wide / cross-project Global Goals (finite milestones and ongoing evergreen
/// objectives). Quota pacing curves, absorption tuning, and QA/research/review dispatching live in
/// the dedicated [`QuotaStrategistTool`] / `quota_strategist` agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum GoalDirectorTool {
    #[tool(
        name = "inspect_global_goals",
        label = "goal",
        group = Inspect,
        target = GoalLedger,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect all Global Goals, progress notes, and recent Quota Strategist dispatch history."
    )]
    InspectGlobalGoals,
    #[tool(
        name = "upsert_global_goal",
        label = "+add",
        group = Goals,
        target = GoalLedger,
        row = 0,
        col = 1,
        mutates_stack = true,
        desc = "Create or update a cross-project Global Goal (milestone or evergreen, priority, target projects or *, preferred providers/harnesses, autonomy mode, cooldown)."
    )]
    UpsertGlobalGoal,
    #[tool(
        name = "update_global_goal_status",
        label = "stat",
        group = Goals,
        target = GoalLedger,
        row = 0,
        col = 2,
        mutates_stack = true,
        desc = "Pause, resume, mark achieved, archive, or append a progress reflection note to an existing Global Goal."
    )]
    UpdateGlobalGoalStatus,
    #[tool(
        name = "delete_global_goal",
        label = "del",
        group = Goals,
        target = GoalLedger,
        row = 0,
        col = 3,
        mutates_stack = true,
        desc = "Delete an existing Global Goal by ID."
    )]
    DeleteGlobalGoal,
}

/// Authoritative tool catalog for the dedicated Quota Strategist AI (`quota_strategist`).
///
/// Single dedicated owner of weekly quota maximization: evaluates configurable pacing modes
/// (`reset_ratio_ramp` cram curve vs. `steady_daily` focused daily targets), per-project absorption
/// tiers (`standard` granular reviews, `high` deep audits, `unlimited` token sinks like
/// `world-economy`), soft priority shares, and stages pre-flight dispatches across live QA passes
/// (`human-trier` / custom Human Trier profiles), read-only research specialists, and plain-English
/// PM review briefs so other agents never have to learn quota math.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStrategistTool {
    // Row 0 — Live Pacing, Goals, Projects & Fleet Model Inspection (4 cols)
    #[tool(
        name = "inspect_quota_pacing",
        label = "pace",
        group = Inspect,
        target = ClusterMesh,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect live weekly subscription quotas, remaining-to-time ratios, pacing urgency bands, over-burn conserve alerts, recommended entropy postures, effective reserve floors, low 5h guardrails, and today's top model usage."
    )]
    InspectQuotaPacing,
    #[tool(
        name = "inspect_global_goals",
        label = "goal",
        group = Inspect,
        target = GoalLedger,
        row = 0,
        col = 1,
        mutates_stack = false,
        desc = "Read active Global Goals, recent progress notes, compact pending/recent dispatches, and current Quota Strategist policy."
    )]
    InspectGlobalGoals,
    #[tool(
        name = "inspect_projects_and_agents",
        label = "proj",
        group = Inspect,
        target = ClusterMesh,
        row = 0,
        col = 2,
        mutates_stack = false,
        desc = "Inspect tracked projects, coding idle vs specialist eligibility, per-project absorption tiers & emphasis notes, builder harness/model, available Agent Hall profiles (Human Triers, research specialists), and node health."
    )]
    InspectProjectsAndAgents,
    #[tool(
        name = "inspect_fleet_models",
        label = "fltm",
        group = Inspect,
        target = RuntimeConfig,
        row = 0,
        col = 3,
        mutates_stack = false,
        desc = "Inspect EVERY model assignment across the entire application: all control-plane LLM buildings (with current model, quota pool, intelligence tier, and slot minimum floor), all project coding builders, all Agent Hall profiles, and live configured provider backends on this host."
    )]
    InspectFleetModels,

    // Row 1 — Dispatch Staging, Veto Management & Strategy Tuning (3 cols)
    #[tool(
        name = "stage_quota_dispatch",
        label = "plan",
        group = Builder,
        target = TodoStack,
        row = 1,
        col = 0,
        mutates_stack = true,
        desc = "Stage a quota-backed dispatch (qa_pass via Human Trier, specialist_run via Agent Hall specialist, or pm_review_brief to a project's PM) pinned to an expiring weekly pool with a pre-flight veto countdown."
    )]
    StageQuotaDispatch,
    #[tool(
        name = "manage_quota_dispatch",
        label = "veto",
        group = Control,
        target = OutboundBus,
        row = 1,
        col = 1,
        mutates_stack = true,
        desc = "Veto/cancel a pending pre-flight Quota Strategist dispatch (e.g. when the user says stop/cancel) or execute it immediately without waiting for the countdown."
    )]
    ManageQuotaDispatch,
    #[tool(
        name = "update_quota_strategy",
        label = "tune",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 2,
        mutates_stack = true,
        desc = "Tune Quota Strategist pacing mode (reset_ratio_ramp vs steady_daily), cram window, reserve floor taper, daily target, entropy ceiling, soft project shares, per-project absorption tiers/emphasis, or defer the next evaluation."
    )]
    UpdateQuotaStrategy,
    #[tool(
        name = "set_project_focus_order",
        label = "focus",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 3,
        mutates_stack = true,
        desc = "Order tracked projects by operator importance (`#1` = top priority focus project, `#2` = next, ...). Updates durable `focus_rank` across UI surfaces, Quota Strategist dispatch ranking, and default soft quota shares."
    )]
    SetProjectFocusOrder,

    // Row 2 — Model Expertise Knowledge Base & Empirical Verification (4 cols)
    #[tool(
        name = "read_model_expertise_kb",
        label = "rdKB",
        group = Inspect,
        target = RuntimeConfig,
        row = 2,
        col = 0,
        mutates_stack = false,
        desc = "Read Quota Strategist's durable Model Expertise Knowledge Base: operator intelligence philosophy, living operational playbook, per-model strengths/caching/quota profiles, slot intelligence-floor policies, empirical proofs, and recent fleet model changes."
    )]
    ReadModelExpertiseKb,
    #[tool(
        name = "update_model_expertise_kb",
        label = "edKB",
        group = Config,
        target = RuntimeConfig,
        row = 2,
        col = 1,
        mutates_stack = true,
        desc = "Persist newly learned empirical model/provider operational knowledge into the Model Expertise Knowledge Base (upsert model profile entries, update living playbook notes, or refine slot notes)."
    )]
    UpdateModelExpertiseKb,
    #[tool(
        name = "prove_model_for_role",
        label = "prov",
        group = Testing,
        target = RuntimeConfig,
        row = 2,
        col = 2,
        mutates_stack = false,
        desc = "Run a real, direct single-provider empirical probe (ZERO silent fallback) testing a candidate model on a specific role (tool calling, strict JSON schema, Decisions/Jev System One routing, prose constraints, or coding-builder reasoning — optionally side-by-side against the incumbent) and record a durable ModelProofRecordDto required before promoting the model."
    )]
    ProveModelForRole,
    #[tool(
        name = "harvest_production_model_proofs",
        label = "evid",
        group = Inspect,
        target = RuntimeConfig,
        row = 2,
        col = 3,
        mutates_stack = false,
        desc = "Analyze recent real execution spans in daemon.db per (model, role) to compute observed completion rate, latency, and cache hit rate, recording verified production_telemetry proofs for reliable models (>=3 completed runs, >=85% success rate)."
    )]
    HarvestProductionModelProofs,

    // Row 3 — Fleet-Wide Model Control & Operator Escalation (4 cols)
    #[tool(
        name = "update_building_model",
        label = "bldM",
        group = Config,
        target = RuntimeConfig,
        row = 3,
        col = 0,
        mutates_stack = true,
        desc = "Update ANY control-plane LLM building's model across any configured provider (pi/, agy/, codex/, openai/, claude-cli/, gemini/, anthropic/, openai-decisions/, decisions/, jev/, local/). Runtime enforces slot intelligence floors — lateral frontier swaps succeed autonomously; downgrading a high-intelligence slot requires operator approval."
    )]
    UpdateBuildingModel,
    #[tool(
        name = "update_project_builder_model",
        label = "prjM",
        group = Builder,
        target = RuntimeConfig,
        row = 3,
        col = 1,
        mutates_stack = true,
        desc = "Update ANY project's coding builder preferred harness & model (e.g. lateral frontier swap codex/master -> pi + google-ai-ultra/gemini-4-neon or agy + claude-opus-5-5-high). Runtime hard-blocks blind downgrades to non-frontier/weak models unless operator_approved=true."
    )]
    UpdateProjectBuilderModel,
    #[tool(
        name = "update_agent_profile_model",
        label = "agtM",
        group = Control,
        target = SpecialistAgent,
        row = 3,
        col = 2,
        mutates_stack = true,
        desc = "Update ANY Agent Hall profile's harness, model, and reasoning effort (research specialists, Human Triers, Artifact Producers) while preserving intelligence floors."
    )]
    UpdateAgentProfileModel,
    #[tool(
        name = "ask_operator_model_decision",
        label = "askM",
        group = Control,
        target = ExecutionInbox,
        row = 3,
        col = 3,
        mutates_stack = true,
        desc = "Send a structured interactive question card to Chat & Execution Inbox asking the operator to approve or choose between model/provider options whenever conserving quota involves an intelligence trade-off or flagship builder change."
    )]
    AskOperatorModelDecision,

    // Row 4 — Incoming Reset Quota Drain Campaigns (2 cols)
    #[tool(
        name = "upsert_quota_drain",
        label = "drn+",
        group = Control,
        target = RuntimeConfig,
        row = 4,
        col = 0,
        mutates_stack = true,
        desc = "Arm or update an active incoming-reset Quota Drain Campaign for a subscription pool (e.g. Codex resetting at Dec 25 21:00 UTC). Overrides effective reset deadline, lowers drain floor, starts draining immediately via Quota Strategist dispatches (priorities or directed burn), and auto-completes at reset without changing project builder assignments."
    )]
    UpsertQuotaDrain,
    #[tool(
        name = "manage_quota_drain",
        label = "drnX",
        group = Control,
        target = RuntimeConfig,
        row = 4,
        col = 1,
        mutates_stack = true,
        desc = "List active/recent Quota Drain Campaigns or cancel/delete an active drain campaign early."
    )]
    ManageQuotaDrain,
}

/// Authoritative tool catalog for the Human Trier AI (`human_trier`).
///
/// Acts as a real human black-box software tester with strictly human-facing tools (browser,
/// multimodal visual inspection, desktop/GUI CUA, running the app/CLI/HTTP checks, reading
/// user-facing docs, Live Browser Handoff, non-blocking PM consult) — NEVER editing code —
/// and deploys a full context-rich Feedback Packet straight back to the target Project Manager's
/// Docking Pad (`DOCK`) so the PM decides whether changes are needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum HumanTrierTool {
    // Row 0 — Human Eyes & Hands (Browser, Multimodal Vision & GUI CUA)
    #[tool(
        name = "open_target_app",
        label = "open",
        group = Browser,
        target = BrowserHost,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Open a target web app URL in the browser on the target node (preferring signed-in BrowserOS neo locally or managed Chromium + Xvfb on any cluster peer) at desktop/tablet/mobile viewport dimensions and return an immediate live screenshot."
    )]
    OpenTargetApp,
    #[tool(
        name = "look_at_screen",
        label = "look",
        group = Browser,
        target = BrowserHost,
        row = 0,
        col = 1,
        mutates_stack = false,
        desc = "Inspect the live rendered screen like a human tester: capture a multimodal screenshot plus visible text, interactive element coordinates, broken images, browser console errors, and failed network resources."
    )]
    LookAtScreen,
    #[tool(
        name = "interact_ui",
        label = "act",
        group = Browser,
        target = BrowserHost,
        row = 0,
        col = 2,
        mutates_stack = false,
        desc = "Perform real human UI actions (`click`, `double_click`, `right_click`, `type_text`, `key_press`, `scroll`, `navigate`, `back`, `forward`, `reload`, `resize_viewport`, `wait_ms`) and return the updated live screenshot."
    )]
    InteractUi,
    #[tool(
        name = "run_desktop_cua",
        label = "cua",
        group = Browser,
        target = BrowserHost,
        row = 0,
        col = 3,
        mutates_stack = false,
        desc = "Drive native desktop apps or multi-step hybrid Computer-Use flows via signed-in BrowserOS neo or `cua-driver` MCP on local or remote cluster peers (with automatic Live Browser Handoff on auth/MFA/CAPTCHA)."
    )]
    RunDesktopCua,

    // Row 1 — Running Software Like a User (App/CLI/HTTP, User Docs, Handoff & Read-Only PM Confer)
    #[tool(
        name = "run_app_as_user",
        label = "run",
        group = Terminal,
        target = HostTerminal,
        row = 1,
        col = 0,
        mutates_stack = false,
        desc = "Launch or test the software as a human user on the project's host node (start a local preview server, run a CLI binary with flags/inputs, probe HTTP endpoints, inspect user-visible stdout/stderr/logs — strictly forbids source code edits)."
    )]
    RunAppAsUser,
    #[tool(
        name = "read_user_docs",
        label = "docs",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 1,
        mutates_stack = false,
        desc = "Read ONLY user-facing documentation and launch manifests (`README*`, `CHANGELOG*`, `docs/**/*.md`, `package.json`, `Cargo.toml`, `Makefile`, `justfile`) to learn how a real human launches and uses the software (never implementation source code)."
    )]
    ReadUserDocs,
    #[tool(
        name = "request_human_handoff",
        label = "hand",
        group = Browser,
        target = BrowserHost,
        row = 1,
        col = 2,
        mutates_stack = false,
        desc = "Open a Live Browser Handoff session in Studio/Mobile whenever a real sign-in, OAuth consent, MFA, or CAPTCHA requires the human user (never attempts to bypass CAPTCHAs or guess credentials)."
    )]
    RequestHumanHandoff,
    #[tool(
        name = "ask_project_manager",
        label = "askPM",
        group = Control,
        target = SpecialistAgent,
        row = 1,
        col = 3,
        mutates_stack = false,
        desc = "Confer non-blockingly with a read-only Project Manager side-thread to ask how to launch the app, what URL/port to test, what recently changed, or whether an observed behavior matches the KB/design."
    )]
    AskProjectManager,

    // Row 2 — Session Observations, Feedback Packet Deployment & Follow-Up Scheduling
    #[tool(
        name = "log_observation",
        label = "note",
        group = Testing,
        target = TrierSession,
        row = 2,
        col = 0,
        mutates_stack = false,
        desc = "Record a structured human-tester observation (`pass`, `bug`, `visual`, `ux_friction`, `error`, `performance`, `question`) with severity, exact repro steps, expected vs actual behavior, and evidence."
    )]
    LogObservation,
    #[tool(
        name = "deploy_feedback_packet",
        label = "pack!",
        group = Testing,
        target = TodoStack,
        row = 2,
        col = 1,
        mutates_stack = true,
        desc = "Deploy the complete structured Human Trier Feedback Packet (verdict, summary, full chronological trace of every step tried, all observations, and open questions) straight to the target Project Manager's Docking Pad (`DOCK`) so the PM decides if changes are needed."
    )]
    DeployFeedbackPacket,
    #[tool(
        name = "schedule_with_pm",
        label = "sched",
        group = Testing,
        target = SpecialistAgent,
        row = 2,
        col = 2,
        mutates_stack = true,
        desc = "Optionally schedule a follow-up check with the Project Manager (`ping_project`) or a follow-up Human Trier re-test (`run_agent`) on the Global Scheduler."
    )]
    ScheduleWithPm,
}

/// Authoritative catalog of every tool registered on the event-driven Inbox Steward AI
/// (`inbox_steward`), curating operator attention items with semantic dedup, answer-triggered
/// sibling cleanup, bundling, reprioritization, and Inbox Law enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, AnvilToolCatalog)]
#[serde(rename_all = "snake_case")]
pub enum InboxStewardTool {
    // Row 0 — Inspection & Semantic Deduplication
    #[tool(
        name = "inspect_open_inbox",
        label = "scan",
        group = Inspect,
        target = ExecutionInbox,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect a priority-ordered window of the open Execution Inbox, recent answers, curations and laws. Use inspected_open_count, total_open_count, remaining_open_count and truncated to scope your summary. Only uncurated entries within the window are listed."
    )]
    InspectOpenInbox,
    #[tool(
        name = "supersede_entries",
        label = "merge",
        group = Inbox,
        target = ExecutionInbox,
        row = 0,
        col = 1,
        mutates_stack = true,
        desc = "Collapse semantic duplicate entries into one canonical entry (`keep_id`), marking `drop_ids` superseded (and transitioning duplicate open question prompts to `superseded`)."
    )]
    SupersedeEntries,
    #[tool(
        name = "resolve_from_answer",
        label = "reslv",
        group = Inbox,
        target = ExecutionInbox,
        row = 0,
        col = 2,
        mutates_stack = true,
        desc = "Automatically resolve an open duplicate or redundant question/pending-reply that was already settled by a recent operator answer."
    )]
    ResolveFromAnswer,
    #[tool(
        name = "bundle_entries",
        label = "bundl",
        group = Inbox,
        target = ExecutionInbox,
        row = 0,
        col = 3,
        mutates_stack = true,
        desc = "Group 2+ noisy related entries (such as per-project completed reviews or repeated failures) into one collapsible triage bundle with batch actions."
    )]
    BundleEntries,

    // Row 1 — Prioritization, Law-Governed Snooze & Opt-In Auto-Approval
    #[tool(
        name = "reprioritize_entry",
        label = "prior",
        group = Inbox,
        target = ExecutionInbox,
        row = 1,
        col = 0,
        mutates_stack = true,
        desc = "Refine an entry's severity, title, or summary for operator clarity while preserving exact URLs, device codes, project IDs, and choices verbatim."
    )]
    ReprioritizeEntry,
    #[tool(
        name = "snooze_or_suppress_entry",
        label = "snooz",
        group = Inbox,
        target = ExecutionInbox,
        row = 1,
        col = 1,
        mutates_stack = true,
        desc = "Snooze or suppress a low-signal entry backed by an explicit reason/Inbox Law (runtime hard-blocks suppressing browser handoffs, sync conflicts, or cluster reconciliation)."
    )]
    SnoozeOrSuppressEntry,
    #[tool(
        name = "auto_approve_review_work",
        label = "apprv",
        group = Inbox,
        target = ExecutionInbox,
        row = 1,
        col = 2,
        mutates_stack = true,
        desc = "Opt-in only (requires `allow_auto_approve_reviews` or explicit matching Inbox Law + non-empty verification evidence): approve a low-risk verified completed work item."
    )]
    AutoApproveReviewWork,
    #[tool(
        name = "verify_entry_live_state",
        label = "verfy",
        group = Inspect,
        target = ExecutionInbox,
        row = 1,
        col = 3,
        mutates_stack = false,
        desc = "Verify an inbox entry against live project work stacks, verification evidence, recent git commits, and recent operator chat/answers to determine if an issue is obsolete or still active."
    )]
    VerifyEntryLiveState,

    // Row 2 — Live Stale Cleanup & Plain-English Operator Briefs
    #[tool(
        name = "dismiss_stale_entry",
        label = "stale",
        group = Inbox,
        target = ExecutionInbox,
        row = 2,
        col = 0,
        mutates_stack = true,
        desc = "Auditably clear an entry verified to be obsolete or superseded (e.g. old failure or crash after newer completed work, or already-settled issue) with concrete live evidence. Reversible via Restore."
    )]
    DismissStaleEntry,
    #[tool(
        name = "publish_operator_brief",
        label = "brief",
        group = Inbox,
        target = ExecutionInbox,
        row = 2,
        col = 1,
        mutates_stack = true,
        desc = "Attach a grounded plain-English executive brief (headline, what was done, why it matters, verified results, risks, attention level, what's next) to an inbox entry while keeping technical details expandable."
    )]
    PublishOperatorBrief,
}

/// Canonical capability catalog for the dedicated **Efficiency Architect AI** (`efficiency_architect`,
/// backed by `anvil-agents`), owning fleet-wide token/cache/latency diagnostics, privileged
/// hot-prompt patching under `AutonomyEngine`, self-improvement work docking onto `anvil-agents`,
/// inter-agent Switchboard collaboration with System Ops, and custom entity creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, AnvilToolCatalog)]
pub enum EfficiencyArchitectTool {
    // Row 0 — Fleet Telemetry, Context & Directory Diagnostics (4 cols)
    #[tool(
        name = "inspect_fleet_efficiency",
        label = "effcy",
        group = Inspect,
        target = ClusterMesh,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect fleet-wide token burn, cache-hit percentages, recent errors, slow spans, active prompt overrides, and recent inter-agent traffic across all entities."
    )]
    InspectFleetEfficiency,
    #[tool(
        name = "inspect_agent_context",
        label = "ctxin",
        group = Context,
        target = RuntimeConfig,
        row = 0,
        col = 1,
        mutates_stack = false,
        desc = "Inspect the exact pre-execution context composition, token breakdown, included/excluded items, and active system prompts for any building/role/project."
    )]
    InspectAgentContext,
    #[tool(
        name = "list_agent_directory",
        label = "adir",
        group = Inspect,
        target = ClusterMesh,
        row = 0,
        col = 2,
        mutates_stack = false,
        desc = "Read the live Agent Entity Directory (every control-plane building, PM, builder, Agent Hall profile, and custom entity with capabilities, privileges, and status)."
    )]
    ListAgentDirectory,
    #[tool(
        name = "route_agent_message",
        label = "route",
        group = Routing,
        target = ClusterMesh,
        row = 0,
        col = 3,
        mutates_stack = false,
        desc = "Send a message or diagnostic consultation through the central hybrid Inter-Agent Router (direct by entity_id or auto-routed by capability_query) to collaborate with System Ops or any other entity."
    )]
    RouteAgentMessage,

    // Row 1 — Privileged Prompt Hot-Patching, Self-Improvement & Entity Forge (3 cols)
    #[tool(
        name = "patch_agent_prompt",
        label = "pmpt",
        group = Config,
        target = RuntimeConfig,
        row = 1,
        col = 0,
        mutates_stack = true,
        desc = "Privileged (`mutate_agent_prompts`): hot-patch another agent's system prompt under AutonomyEngine bounds (evidence + cooldown + reversible history; operator-pinned prompts stage for human approval)."
    )]
    PatchAgentPrompt,
    #[tool(
        name = "dock_anvil_self_improvement",
        label = "imprv",
        group = Stack,
        target = TodoStack,
        row = 1,
        col = 1,
        mutates_stack = true,
        desc = "Privileged (`dispatch_self_improvement`): dock a verified self-improvement packet onto the backing `anvil-agents` Project Manager stack when a glaring code/harness bug or inefficiency requires a code fix."
    )]
    DockAnvilSelfImprovement,
    #[tool(
        name = "create_custom_entity",
        label = "forge",
        group = Control,
        target = SpecialistAgent,
        row = 1,
        col = 2,
        mutates_stack = true,
        desc = "Privileged (`forge_custom_entities`): create a new reusable custom Agent Hall entity with scoped instructions, tools, model, and backing project (cannot self-grant privileged mutation flags)."
    )]
    CreateCustomEntity,
}

/// Canonical capability catalog for the dedicated **Chat Aside Advisor AI** (`aside_advisor`),
/// a strictly read-only omniscient side-discussion advisor embedded in Desktop, Mobile, and Studio
/// chat with full visibility into live cluster state, quotas, inbox/conflicts, prompts, and
/// codebase/git inspection across `anvil-agents` and every tracked project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, AnvilToolCatalog)]
pub enum AsideAdvisorTool {
    // Row 0 — Live Cluster, Quotas, Inbox & Project State (4 cols)
    #[tool(
        name = "inspect_cluster_state",
        label = "clstr",
        group = Inspect,
        target = ClusterMesh,
        row = 0,
        col = 0,
        mutates_stack = false,
        desc = "Inspect all tracked projects (builder harness/model, strict_model_lock, coding_min_tier, temporary overrides, active/queued work), cluster nodes, building models, and recent execution spans."
    )]
    InspectClusterState,
    #[tool(
        name = "inspect_quotas_and_goals",
        label = "quota",
        group = Inspect,
        target = RuntimeConfig,
        row = 0,
        col = 1,
        mutates_stack = false,
        desc = "Inspect live subscription quotas, weekly pace insights, burn velocity, Model Expertise KB proofs & recent changes, Global Goals, and quota dispatches."
    )]
    InspectQuotasAndGoals,
    #[tool(
        name = "inspect_inbox_and_questions",
        label = "inbox",
        group = Inspect,
        target = ExecutionInbox,
        row = 0,
        col = 2,
        mutates_stack = false,
        desc = "Inspect Execution Inbox entries, open Question Prompts (full options/summary/harness), pending replies, Workspace Sync Conflicts (conflicting files), and recent inter-agent messages."
    )]
    InspectInboxAndQuestions,
    #[tool(
        name = "inspect_project_context",
        label = "proj",
        group = Context,
        target = TodoStack,
        row = 0,
        col = 3,
        mutates_stack = false,
        desc = "Inspect one tracked project's full work stack, leases, KB docs (list or read a specific doc), Agent Hall profiles, and pre-execution context composition."
    )]
    InspectProjectContext,

    // Row 1 — Read-Only Codebase, File, Git & System Prompt Inspection (4 cols)
    #[tool(
        name = "search_codebase",
        label = "rgrep",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 0,
        mutates_stack = false,
        desc = "Fast read-only ripgrep/text search across `anvil-agents` or any tracked project's local workspace (returns matching file paths, line numbers, and snippets)."
    )]
    SearchCodebase,
    #[tool(
        name = "read_code_file",
        label = "readf",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 1,
        mutates_stack = false,
        desc = "Read exact line ranges (up to 250 lines) from any file inside `anvil-agents` or a tracked project's workspace (path-jailed strictly inside the workspace root)."
    )]
    ReadCodeFile,
    #[tool(
        name = "inspect_git_state",
        label = "gitst",
        group = Inspect,
        target = BuilderWorkspace,
        row = 1,
        col = 2,
        mutates_stack = false,
        desc = "Strictly read-only git inspection (`status`, `log`, `diff_stat`, `diff_file`, `branches`, `worktrees`) on `anvil-agents` or any tracked project's workspace."
    )]
    InspectGitState,
    #[tool(
        name = "inspect_system_prompts",
        label = "pmpts",
        group = Context,
        target = RuntimeConfig,
        row = 1,
        col = 3,
        mutates_stack = false,
        desc = "Read the live canonical or overridden system prompt text for any Anvil agent/building so you can explain exact agent instructions verbatim."
    )]
    InspectSystemPrompts,

    // Row 2 — Deep Read-Only Runtime Database & Limbo Diagnostics
    #[tool(
        name = "inspect_runtime_database",
        label = "rtdb",
        group = Inspect,
        target = RuntimeConfig,
        row = 2,
        col = 0,
        mutates_stack = false,
        desc = "Deep read-only inspection of Anvil's live PostgreSQL/SQLite control-plane database (`limbo_audit`, `project_diagnostics`, `daemon_events`, `harness_events`, `execution_spans`, `leases`, `threads`, `work_items`, `checkpoints`, `placements`, `interventions`, `history_messages`, `table_counts`) cross-referenced with live running builder processes."
    )]
    InspectRuntimeDatabase,
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn assert_catalog_well_formed(catalog: &[ToolDescriptor]) {
        let mut names = HashSet::new();
        let mut slots = HashSet::new();
        for def in catalog {
            assert!(names.insert(def.name), "duplicate capability name {}", def.name);
            assert!(
                slots.insert((def.row, def.col)),
                "overlapping deck slot ({}, {}) for {}",
                def.row,
                def.col,
                def.name
            );
        }
    }

    #[test]
    fn catalog_has_unique_names_labels_and_grid_slots() {
        assert_eq!(ProjectManagerTool::ALL.len(), ProjectManagerTool::CATALOG.len());
        assert_eq!(ProjectManagerTool::ALL.len(), 35);
        assert_catalog_well_formed(ProjectManagerTool::CATALOG);

        for tool in ProjectManagerTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(ProjectManagerTool::from_name(tool.name()), Some(*tool));
        }

        // Imperative ergonomic lookups work cleanly.
        assert_eq!(ProjectManagerTool::BrokerLease.name(), "broker_lease");
        assert_eq!(ProjectManagerTool::BrokerLease.target(), ToolTarget::StackLease);
        assert!(ProjectManagerTool::BrokerLease.mutates_stack());
        assert!(!ProjectManagerTool::InspectWorkingThread.mutates_stack());
        assert_eq!(
            ProjectManagerTool::ResolveBuilderQuestion.name(),
            "resolve_builder_question"
        );
    }

    #[test]
    fn mini_factory_catalogs_are_valid_and_honestly_zero_tools() {
        assert_eq!(CategorizerCapability::ALL.len(), 3);
        assert_eq!(GeneralQCapability::ALL.len(), 2);
        assert_eq!(LookbackCapability::ALL.len(), 2);
        assert_eq!(OutboundComposerCapability::ALL.len(), 2);

        assert_eq!(
            CategorizerCapability::JsonSchemaGuard.name(),
            "anvil_cut_burst"
        );
        assert_eq!(
            CategorizerCapability::JsonSchemaGuard.kind(),
            CapabilityKind::Hook
        );

        for factory in HarnessFactoryId::ALL_MINI {
            let catalog = factory.catalog();
            assert!(!catalog.is_empty());
            assert_catalog_well_formed(catalog);
            assert_eq!(
                HarnessFactoryId::parse(factory.as_str()),
                Some(*factory)
            );
            let tool_count = catalog
                .iter()
                .filter(|d| d.kind == CapabilityKind::Tool)
                .count();
            assert_eq!(
                tool_count, 0,
                "mini factory {:?} should honestly report 0 LLM tools right now",
                factory
            );
        }
    }

    #[test]
    fn system_ops_catalog_has_twenty_real_tools_and_valid_slots() {
        assert_eq!(SystemOpsTool::ALL.len(), SystemOpsTool::CATALOG.len());
        assert_eq!(SystemOpsTool::ALL.len(), 20);
        assert_catalog_well_formed(SystemOpsTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("system_ops"),
            Some(HarnessFactoryId::SystemOps)
        );
        assert_eq!(HarnessFactoryId::SystemOps.catalog().len(), 20);
        for tool in SystemOpsTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(SystemOpsTool::from_name(tool.name()), Some(*tool));
        }
        assert!(SystemOpsTool::ConnectPeerNode.mutates_stack());
        assert!(SystemOpsTool::RunOpsCode.mutates_stack());
        assert!(SystemOpsTool::InstallBrowserStack.mutates_stack());
        assert!(SystemOpsTool::RunBrowserCua.mutates_stack());
        assert!(SystemOpsTool::BrowserHandoff.mutates_stack());
        assert!(SystemOpsTool::SyncPathBetweenNodes.mutates_stack());
        assert!(SystemOpsTool::ManageComposableContexts.mutates_stack());
        assert!(SystemOpsTool::ManageSchedules.mutates_stack());
        assert!(SystemOpsTool::PatchAgentPrompt.mutates_stack());
        assert!(!SystemOpsTool::ListAgentDirectory.mutates_stack());
        assert!(!SystemOpsTool::RouteAgentMessage.mutates_stack());
        assert!(!SystemOpsTool::InspectClusterNodes.mutates_stack());
    }

    #[test]
    fn efficiency_architect_catalog_has_seven_real_tools_and_valid_slots() {
        assert_eq!(
            EfficiencyArchitectTool::ALL.len(),
            EfficiencyArchitectTool::CATALOG.len()
        );
        assert_eq!(EfficiencyArchitectTool::ALL.len(), 7);
        assert_catalog_well_formed(EfficiencyArchitectTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("efficiency_architect"),
            Some(HarnessFactoryId::EfficiencyArchitect)
        );
        assert_eq!(HarnessFactoryId::EfficiencyArchitect.catalog().len(), 7);
        for tool in EfficiencyArchitectTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(EfficiencyArchitectTool::from_name(tool.name()), Some(*tool));
        }
        assert!(EfficiencyArchitectTool::PatchAgentPrompt.mutates_stack());
        assert!(EfficiencyArchitectTool::DockAnvilSelfImprovement.mutates_stack());
        assert!(EfficiencyArchitectTool::CreateCustomEntity.mutates_stack());
        assert!(!EfficiencyArchitectTool::InspectFleetEfficiency.mutates_stack());
        assert!(!EfficiencyArchitectTool::RouteAgentMessage.mutates_stack());
    }

    #[test]
    fn goal_director_catalog_has_four_goal_tools_and_valid_slots() {
        assert_eq!(GoalDirectorTool::ALL.len(), GoalDirectorTool::CATALOG.len());
        assert_eq!(GoalDirectorTool::ALL.len(), 4);
        assert_catalog_well_formed(GoalDirectorTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("goal_director"),
            Some(HarnessFactoryId::GoalDirector)
        );
        assert_eq!(HarnessFactoryId::GoalDirector.catalog().len(), 4);
        for tool in GoalDirectorTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(GoalDirectorTool::from_name(tool.name()), Some(*tool));
        }
        assert!(GoalDirectorTool::UpsertGlobalGoal.mutates_stack());
        assert!(!GoalDirectorTool::InspectGlobalGoals.mutates_stack());
    }

    #[test]
    fn quota_strategist_catalog_has_fifteen_real_tools_and_valid_slots() {
        assert_eq!(
            QuotaStrategistTool::ALL.len(),
            QuotaStrategistTool::CATALOG.len()
        );
        assert_eq!(QuotaStrategistTool::ALL.len(), 18);
        assert_catalog_well_formed(QuotaStrategistTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("quota_strategist"),
            Some(HarnessFactoryId::QuotaStrategist)
        );
        assert_eq!(HarnessFactoryId::QuotaStrategist.catalog().len(), 18);
        for tool in QuotaStrategistTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(QuotaStrategistTool::from_name(tool.name()), Some(*tool));
        }
        assert!(QuotaStrategistTool::StageQuotaDispatch.mutates_stack());
        assert!(QuotaStrategistTool::ManageQuotaDispatch.mutates_stack());
        assert!(QuotaStrategistTool::UpdateQuotaStrategy.mutates_stack());
        assert!(QuotaStrategistTool::UpdateBuildingModel.mutates_stack());
        assert!(QuotaStrategistTool::UpdateProjectBuilderModel.mutates_stack());
        assert!(QuotaStrategistTool::UpdateAgentProfileModel.mutates_stack());
        assert!(QuotaStrategistTool::AskOperatorModelDecision.mutates_stack());
        assert!(QuotaStrategistTool::UpsertQuotaDrain.mutates_stack());
        assert!(QuotaStrategistTool::ManageQuotaDrain.mutates_stack());
        assert!(!QuotaStrategistTool::InspectQuotaPacing.mutates_stack());
        assert!(!QuotaStrategistTool::InspectFleetModels.mutates_stack());
        assert!(!QuotaStrategistTool::ReadModelExpertiseKb.mutates_stack());
        assert!(!QuotaStrategistTool::ProveModelForRole.mutates_stack());
        assert!(!QuotaStrategistTool::HarvestProductionModelProofs.mutates_stack());
    }

    #[test]
    fn human_trier_catalog_has_eleven_real_tools_and_valid_slots() {
        assert_eq!(HumanTrierTool::ALL.len(), HumanTrierTool::CATALOG.len());
        assert_eq!(HumanTrierTool::ALL.len(), 11);
        assert_catalog_well_formed(HumanTrierTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("human_trier"),
            Some(HarnessFactoryId::HumanTrier)
        );
        assert_eq!(HarnessFactoryId::HumanTrier.catalog().len(), 11);
        for tool in HumanTrierTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(HumanTrierTool::from_name(tool.name()), Some(*tool));
        }
        assert!(HumanTrierTool::DeployFeedbackPacket.mutates_stack());
        assert!(HumanTrierTool::ScheduleWithPm.mutates_stack());
        assert!(!HumanTrierTool::OpenTargetApp.mutates_stack());
        assert!(!HumanTrierTool::LookAtScreen.mutates_stack());
        assert!(!HumanTrierTool::RunAppAsUser.mutates_stack());
    }

    #[test]
    fn inbox_steward_catalog_has_ten_real_tools_and_valid_slots() {
        assert_eq!(InboxStewardTool::ALL.len(), InboxStewardTool::CATALOG.len());
        assert_eq!(InboxStewardTool::ALL.len(), 10);
        assert_catalog_well_formed(InboxStewardTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("inbox_steward"),
            Some(HarnessFactoryId::InboxSteward)
        );
        assert_eq!(HarnessFactoryId::InboxSteward.catalog().len(), 10);
        for tool in InboxStewardTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(InboxStewardTool::from_name(tool.name()), Some(*tool));
        }
        assert!(!InboxStewardTool::InspectOpenInbox.mutates_stack());
        assert!(!InboxStewardTool::VerifyEntryLiveState.mutates_stack());
        assert!(InboxStewardTool::SupersedeEntries.mutates_stack());
        assert!(InboxStewardTool::ResolveFromAnswer.mutates_stack());
        assert!(InboxStewardTool::BundleEntries.mutates_stack());
        assert!(InboxStewardTool::AutoApproveReviewWork.mutates_stack());
        assert!(InboxStewardTool::DismissStaleEntry.mutates_stack());
        assert!(InboxStewardTool::PublishOperatorBrief.mutates_stack());
    }

    #[test]
    fn aside_advisor_catalog_has_nine_readonly_tools_and_valid_slots() {
        assert_eq!(AsideAdvisorTool::ALL.len(), AsideAdvisorTool::CATALOG.len());
        assert_eq!(AsideAdvisorTool::ALL.len(), 9);
        assert_catalog_well_formed(AsideAdvisorTool::CATALOG);
        assert_eq!(
            HarnessFactoryId::parse("aside_advisor"),
            Some(HarnessFactoryId::AsideAdvisor)
        );
        assert_eq!(HarnessFactoryId::AsideAdvisor.catalog().len(), 9);
        for tool in AsideAdvisorTool::ALL {
            assert_eq!(tool.kind(), CapabilityKind::Tool);
            assert_eq!(AsideAdvisorTool::from_name(tool.name()), Some(*tool));
            assert!(
                !tool.mutates_stack(),
                "AsideAdvisorTool::{tool:?} must remain strictly read-only"
            );
        }
        assert_eq!(
            AsideAdvisorTool::InspectRuntimeDatabase.name(),
            "inspect_runtime_database"
        );
    }
}
