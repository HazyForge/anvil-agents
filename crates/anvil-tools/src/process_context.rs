use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Canonical identifier for a built-in reusable Process Context that can be attached
/// to any Floor / Specialist Agent (or future Harness agent).
///
/// A Process Context is a composable capability bundle:
/// - It injects a reusable directive explaining a process or coordination option to the LLM.
/// - It may inject live runtime context (e.g., full project Outside Stack & leases).
/// - It may optionally declare `auto_tools` (`0..N`) that automatically register onto the
///   LLM's `harness::Harness` whenever the Process Context is attached — zero manual tool wiring!
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessContextId {
    /// Injects the target project's complete live Outside Stack (active items, prompts,
    /// steering notes, queued priorities, active builder leases, completed history, and KB index).
    /// Brings **0 tools** — pure context & reading guidance.
    ProjectStacks,
    /// Informs the agent that it may confer directly with a non-blocking read-only Project Manager
    /// side-thread (holding the PM's live context & KB) whenever extra clarification helps.
    /// Automatically registers `ask_project_manager`.
    PmConfer,
    /// Informs a scheduled agent about its calling interval/noop cadence and automatically
    /// registers `tune_schedule` (strictly scoped to the calling schedule) so it can self-improve.
    ScheduleSelfTune,
    /// Exposes older persisted chat stacks as searchable global context without polluting the
    /// active chat tail, and automatically registers `search_past_chats`.
    ChatArchive,
}

impl ProcessContextId {
    pub const ALL: &'static [Self] = &[
        Self::ProjectStacks,
        Self::PmConfer,
        Self::ScheduleSelfTune,
        Self::ChatArchive,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectStacks => "project-stacks",
            Self::PmConfer => "pm-confer",
            Self::ScheduleSelfTune => "schedule-self-tune",
            Self::ChatArchive => "chat-archive",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project-stacks" | "project_stacks" | "stacks" => Some(Self::ProjectStacks),
            "pm-confer" | "pm_confer" | "ask-pm" | "ask_pm" => Some(Self::PmConfer),
            "schedule-self-tune" | "schedule_self_tune" | "self-tune" => {
                Some(Self::ScheduleSelfTune)
            }
            "chat-archive" | "chat_archive" | "past-chats" | "past_chats" => {
                Some(Self::ChatArchive)
            }
            _ => None,
        }
    }

    pub const fn spec(self) -> &'static ProcessContextSpec {
        match self {
            Self::ProjectStacks => &PROJECT_STACKS_SPEC,
            Self::PmConfer => &PM_CONFER_SPEC,
            Self::ScheduleSelfTune => &SCHEDULE_SELF_TUNE_SPEC,
            Self::ChatArchive => &CHAT_ARCHIVE_SPEC,
        }
    }
}

/// Static canonical specification of one built-in reusable Process Context capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProcessContextSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub directive: &'static str,
    /// Tools automatically registered onto the LLM `Harness` whenever this Process Context
    /// is attached (may be empty for pure-context directives).
    pub auto_tools: &'static [&'static str],
    /// Whether this Process Context also injects live project runtime state when invoked.
    pub injects_live_context: bool,
}

pub const PROJECT_STACKS_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "project-stacks",
    name: "Project Stacks Context",
    short_label: "STACKS",
    description: "Provides the target project's complete live Outside Stack (active work items, prompts, steering notes, queued priorities, active builder leases, completed work history, and KB index) without registering extra tools.",
    directive: "You have live read-only visibility into the target project's full Outside Stack, active builder leases, steering notes, completed work history, and KB index injected below. Use these stacks to understand what is currently running, queued, steered, or already completed before making recommendations.",
    auto_tools: &[],
    injects_live_context: true,
};

pub const PM_CONFER_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "pm-confer",
    name: "Project Manager Side-Thread Confer",
    short_label: "PM·CONFER",
    description: "Informs the agent it has the option to confer directly with a simultaneous, non-blocking read-only Project Manager side-thread (holding the PM's live context & KB) whenever additional clarification is helpful. Auto-registers `ask_project_manager`.",
    directive: "You have the **option** to confer directly with the target project's Project Manager whenever additional product context, KB design decisions, stack priorities, or builder history would meaningfully sharpen your judgment. Calling `ask_project_manager(question=...)` spins up an independent **read-only Project Manager side-thread** carrying the PM's live context and read-only KB/thread inspection tools, so it **never blocks** the working Project Manager or any active builders. Only confer when extra information is actually helpful; after conferring, still finish via your normal reporting tools (`propose_work_item` / `submit_report`).",
    auto_tools: &["ask_project_manager"],
    injects_live_context: false,
};

pub const SCHEDULE_SELF_TUNE_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "schedule-self-tune",
    name: "Self-Improving Schedule Cadence",
    short_label: "SELF·TUNE",
    description: "Gives a scheduled agent visibility into its calling Global Scheduler interval & consecutive no-op count and auto-registers the scoped `tune_schedule` tool so it can calm down impatient polling.",
    directive: "When woken by a recurring Global Scheduler interval, inspect your calling cadence (`interval_secs`, `fire_count`, `consecutive_noops`). If you are being pinged too aggressively while a builder is still actively running or nothing meaningful has changed yet, proactively call `tune_schedule(action=\"update_interval\", interval_secs=<calmer interval>, reason=...)` to improve your own cadence before finishing.",
    auto_tools: &["tune_schedule"],
    injects_live_context: true,
};

pub const CHAT_ARCHIVE_SPEC: ProcessContextSpec = ProcessContextSpec {
    id: "chat-archive",
    name: "Searchable Past Chats Archive",
    short_label: "CHAT·ARCHIVE",
    description: "Exposes older persisted chat stacks as an indexed, on-demand searchable archive (without polluting the active chat tail) and auto-registers `search_past_chats`.",
    directive: "Older persisted chat stacks stay outside the active chat tail to prevent context clutter, but remain durably searchable as global context. Whenever prior decisions, preferences, or context from an earlier chat would help, call `search_past_chats(query=..., chat_id?, limit?)` to retrieve ranked snippets from archived chats.",
    auto_tools: &["search_past_chats"],
    injects_live_context: true,
};

pub const BUILTIN_PROCESS_CONTEXTS: &[ProcessContextSpec] = &[
    PROJECT_STACKS_SPEC,
    PM_CONFER_SPEC,
    SCHEDULE_SELF_TUNE_SPEC,
    CHAT_ARCHIVE_SPEC,
];

/// Return all built-in reusable Process Context specifications.
pub const fn builtin_process_contexts() -> &'static [ProcessContextSpec] {
    BUILTIN_PROCESS_CONTEXTS
}

/// Resolve a Process Context identifier (case-insensitive) to its canonical specification.
pub fn find_process_context(id: &str) -> Option<&'static ProcessContextSpec> {
    ProcessContextId::parse(id).map(ProcessContextId::spec)
}

/// Resolve a list of Process Context IDs into deduplicated canonical specs, preserving order.
pub fn resolve_process_contexts(ids: &[String]) -> Vec<&'static ProcessContextSpec> {
    let mut out: Vec<&'static ProcessContextSpec> = Vec::new();
    for raw in ids {
        if let Some(spec) = find_process_context(raw)
            && !out.iter().any(|existing| existing.id == spec.id)
        {
            out.push(spec);
        }
    }
    out
}

/// Compute the deduplicated list of tools automatically registered by a set of Process Context IDs.
pub fn auto_tools_for_process_contexts(ids: &[String]) -> Vec<&'static str> {
    let mut tools: Vec<&'static str> = Vec::new();
    for spec in resolve_process_contexts(ids) {
        for &tool in spec.auto_tools {
            if !tools.contains(&tool) {
                tools.push(tool);
            }
        }
    }
    tools
}

// ===========================================================================
// Unified User-Composable Contexts, Laws, Guardrails & Balancing Engine
// ===========================================================================

/// Semantic role of a named composable Context piece.
///
/// The kind governs how multiple composed pieces balance one another at runtime:
/// - `Guardrail` qualifies `Law` (safety/uncertainty stops never cancel routine execution,
///   but always win when genuine uncertainty or risk triggers them).
/// - `Law` defines standing application-level process/delivery/engineering rules and refines
///   or overrides conflicting built-in Anvil defaults.
/// - `Guidance` supplies conventions, domain context, or style preferences.
/// - `Capability` marks built-in live/tool-providing Process Contexts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Guardrail,
    #[default]
    Law,
    Guidance,
    Capability,
}

impl ContextKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guardrail => "guardrail",
            Self::Law => "law",
            Self::Guidance => "guidance",
            Self::Capability => "capability",
        }
    }

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Guardrail => "GUARDRAIL",
            Self::Law => "LAW / PROCESS",
            Self::Guidance => "GUIDANCE",
            Self::Capability => "CAPABILITY",
        }
    }

    pub const fn default_priority(self) -> i32 {
        match self {
            Self::Guardrail => 90,
            Self::Law => 60,
            Self::Guidance => 30,
            Self::Capability => 50,
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "guardrail" | "caution" | "safety" | "balance" => Some(Self::Guardrail),
            "law" | "process" | "rule" | "policy" => Some(Self::Law),
            "guidance" | "guide" | "style" | "persona" | "context" => Some(Self::Guidance),
            "capability" | "builtin" => Some(Self::Capability),
            _ => None,
        }
    }
}

/// Functional responsibility domain used by `ContextTarget::Auto` to route a named Context
/// piece to whichever harness(es) are actually in charge of that domain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextResponsibility {
    #[default]
    General,
    /// Git branch/master workflow, commits, pushes, PR policy, worktree hygiene -> PM + Builders.
    DeliveryAndGit,
    /// Uncertainty stops, escalation triggers, destructive action guards -> PM + Builders + Specialists.
    SafetyAndUncertainty,
    /// Architecture, single canonical abstraction, no legacy shims, code quality -> Builders + Specialists.
    ArchitectureAndCode,
    /// Tests, scenarios, proof verification, review contracts -> PM + Builders + Specialists.
    VerificationAndReview,
    /// Daemon, cluster nodes, host ops, toolchains -> System Ops + PM.
    OpsAndCluster,
    /// Master-over-subordinate harness driving rules & model-specific driving playbooks -> MasterDriver.
    HarnessDriving,
    /// Operator Execution Inbox curation, deduplication, bundling, and signal-to-noise rules -> InboxSteward.
    InboxTriage,
    /// Client-project media recording, branding, visual style, and deliverable specs -> ArtifactProducer.
    ArtifactProduction,
}

impl ContextResponsibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::DeliveryAndGit => "delivery_and_git",
            Self::SafetyAndUncertainty => "safety_and_uncertainty",
            Self::ArchitectureAndCode => "architecture_and_code",
            Self::VerificationAndReview => "verification_and_review",
            Self::OpsAndCluster => "ops_and_cluster",
            Self::HarnessDriving => "harness_driving",
            Self::InboxTriage => "inbox_triage",
            Self::ArtifactProduction => "artifact_production",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "general" | "auto" | "" => Some(Self::General),
            "delivery_and_git" | "delivery" | "git" | "worktrees" | "workflow" => {
                Some(Self::DeliveryAndGit)
            }
            "safety_and_uncertainty" | "safety" | "uncertainty" | "caution" | "guardrail" => {
                Some(Self::SafetyAndUncertainty)
            }
            "architecture_and_code" | "architecture" | "code" | "style" => {
                Some(Self::ArchitectureAndCode)
            }
            "verification_and_review" | "verification" | "review" | "testing" | "qa" => {
                Some(Self::VerificationAndReview)
            }
            "ops_and_cluster" | "ops" | "cluster" | "infra" | "host" => Some(Self::OpsAndCluster),
            "harness_driving" | "model_driving" | "master_driver" | "driving" | "playbook" => {
                Some(Self::HarnessDriving)
            }
            "inbox_triage" | "inbox" | "triage" | "attention" | "curation" | "steward" => {
                Some(Self::InboxTriage)
            }
            "artifact_production" | "artifact" | "media" | "video" | "videographer" | "recording" | "brand" => {
                Some(Self::ArtifactProduction)
            }
            _ => None,
        }
    }
}

/// Application-level attachment scope of a composable Context piece.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextScope {
    /// Applies automatically across ALL tracked projects (unless excluded on a project).
    #[default]
    Global,
    /// Applies only to projects listed in `bound_projects` (or explicitly attached by a project).
    Projects,
    /// Reusable library piece; active only when explicitly attached to a project, lease, or specialist.
    AttachedOnly,
}

impl ContextScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Projects => "projects",
            Self::AttachedOnly => "attached_only",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "global" | "app" | "all" => Some(Self::Global),
            "projects" | "project" | "bound" => Some(Self::Projects),
            "attached_only" | "attached" | "opt_in" | "manual" => Some(Self::AttachedOnly),
            _ => None,
        }
    }
}

/// Target harness role or specific coding builder harness that receives a composable Context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextTarget {
    /// Route automatically to the harness(es) in charge of `responsibility` / `kind`.
    #[default]
    Auto,
    /// Project Floor Manager AI (plus Read-Only PM side-threads).
    ProjectManager,
    /// All coding builder harnesses (`codex`, `claude`, `pi`, `agy`) via `stack-contract.md`.
    Builders,
    Codex,
    Claude,
    Pi,
    Agy,
    /// Read-only Specialist Floor Agents (`harness-core`).
    Specialists,
    /// System Ops & Cluster Agent (`lane_ops`).
    SystemOps,
    /// Human Trier exploratory QA tester (`human_trier`).
    HumanTrier,
    /// Repo-backed Artifact Producer (`artifact_producer`, e.g. Videographer).
    ArtifactProducer,
    /// Master coding harness driving a subordinate coding harness (`HarnessKind::Master`).
    MasterDriver,
    /// Execution Inbox Steward AI (`inbox_steward`).
    InboxSteward,
}

impl ContextTarget {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ProjectManager => "project_manager",
            Self::Builders => "builders",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Pi => "pi",
            Self::Agy => "agy",
            Self::Specialists => "specialists",
            Self::SystemOps => "system_ops",
            Self::HumanTrier => "human_trier",
            Self::ArtifactProducer => "artifact_producer",
            Self::MasterDriver => "master_driver",
            Self::InboxSteward => "inbox_steward",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "responsible" => Some(Self::Auto),
            "project_manager" | "project-manager" | "pm" | "manager" => Some(Self::ProjectManager),
            "builders" | "builder" | "coding" => Some(Self::Builders),
            "codex" => Some(Self::Codex),
            "claude" | "claude-code" => Some(Self::Claude),
            "pi" | "pi-dev" => Some(Self::Pi),
            "agy" | "antigravity" => Some(Self::Agy),
            "specialists" | "specialist" | "agents" => Some(Self::Specialists),
            "system_ops" | "system-ops" | "ops" => Some(Self::SystemOps),
            "human_trier" | "human-trier" | "trier" | "qa" | "tester" => Some(Self::HumanTrier),
            "artifact_producer" | "artifact-producer" | "producer" | "videographer" | "media" => {
                Some(Self::ArtifactProducer)
            }
            "master_driver" | "master-driver" | "master" | "driver" | "paired" => {
                Some(Self::MasterDriver)
            }
            "inbox_steward" | "inbox-steward" | "inbox_curator" | "inbox" | "steward" => {
                Some(Self::InboxSteward)
            }
            _ => None,
        }
    }
}

/// Caller harness identity when resolving and rendering composed contexts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositionRole {
    ProjectManager,
    ReadOnlyPm,
    Builder,
    MasterDriver,
    Specialist,
    SystemOps,
    HumanTrier,
    ArtifactProducer,
    InboxSteward,
}

impl CompositionRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectManager => "project_manager",
            Self::ReadOnlyPm => "readonly_pm",
            Self::Builder => "builders",
            Self::MasterDriver => "master_driver",
            Self::Specialist => "specialists",
            Self::SystemOps => "system_ops",
            Self::HumanTrier => "human_trier",
            Self::ArtifactProducer => "artifact_producer",
            Self::InboxSteward => "inbox_steward",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project_manager" | "project-manager" | "pm" | "manager" => Some(Self::ProjectManager),
            "readonly_pm" | "readonly-pm" | "ro_pm" | "ro-pm" => Some(Self::ReadOnlyPm),
            "builder" | "builders" | "coding" | "codex" | "claude" | "pi" | "agy" => {
                Some(Self::Builder)
            }
            "master_driver" | "master-driver" | "master" | "driver" | "paired" => {
                Some(Self::MasterDriver)
            }
            "specialist" | "specialists" | "agent" => Some(Self::Specialist),
            "system_ops" | "system-ops" | "ops" => Some(Self::SystemOps),
            "human_trier" | "human-trier" | "trier" | "qa" | "tester" => Some(Self::HumanTrier),
            "artifact_producer" | "artifact-producer" | "producer" | "videographer" | "media" => {
                Some(Self::ArtifactProducer)
            }
            "inbox_steward" | "inbox-steward" | "inbox_curator" | "inbox" | "steward" => {
                Some(Self::InboxSteward)
            }
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_targets() -> Vec<ContextTarget> {
    vec![ContextTarget::Auto]
}

fn default_priority() -> i32 {
    ContextKind::Law.default_priority()
}

/// Sanitize a named context identifier into a clean lowercase slug (`a-z0-9-_`).
pub fn sanitize_context_id(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "context".to_string()
    } else {
        trimmed
    }
}

fn derive_short_label(id: &str, name: &str) -> String {
    let source = if !id.trim().is_empty() { id } else { name };
    let parts: Vec<String> = source
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|p| !p.is_empty())
        .take(2)
        .map(|p| p.chars().take(6).collect::<String>().to_ascii_uppercase())
        .collect();
    if parts.is_empty() {
        "CTX".to_string()
    } else {
        parts.join("·")
    }
}

/// Authorship origin of a [`ComposableContext`].
/// Protects `Operator` and `Builtin` Guardrails, Laws, and Inbox Laws from silent agent
/// tampering or privilege escalation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContextOrigin {
    /// Authored or customized by the human operator (default for existing persisted contexts).
    #[default]
    Operator,
    /// Created by an autonomous Anvil agent (e.g., System Ops guidance).
    Agent,
    /// Seeded built-in platform context or capability spec.
    Builtin,
}

impl ContextOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Agent => "agent",
            Self::Builtin => "builtin",
        }
    }

    pub fn is_protected_from_agent(self) -> bool {
        matches!(self, Self::Operator | Self::Builtin)
    }
}

/// Canonical application-level named composable Context piece.
///
/// Unifies built-in runtime Process Contexts (`Capability`) and user-authored standing
/// prompt pieces (`Law`, `Guardrail`, `Guidance`) + Anvil-controlled `skills` into one
/// clean abstraction shared across daemon storage, Project Manager, Coding Builders,
/// Specialist Agents, System Ops, and Studio UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposableContext {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub short_label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: ContextKind,
    #[serde(default)]
    pub responsibility: ContextResponsibility,
    #[serde(default)]
    pub scope: ContextScope,
    #[serde(default = "default_targets")]
    pub targets: Vec<ContextTarget>,
    /// Optional model/harness wildcard patterns (e.g. `["gpt-6.3-astra*", "*astra*"]`).
    /// Empty matches any model; for `MasterDriver` contexts, patterns match the subordinate model/harness.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_models: Vec<String>,
    /// Optional Shared Agent Hall profile IDs (e.g. `["human-trier"]`, `["videographer"]`).
    /// Empty matches every Hall profile for the matched role; non-empty pins this context strictly
    /// to those profile IDs so sibling agents never bleed into each other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_profiles: Vec<String>,
    #[serde(default = "default_priority")]
    pub priority: i32,
    pub directive: String,
    /// Explicitly composed skills bundled with this Context (Anvil stages ONLY composed skills).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Project IDs when `scope == ContextScope::Projects`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_projects: Vec<String>,
    /// Project IDs excluded when `scope == ContextScope::Global`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
    /// Authorship provenance: defaults to `Operator` for existing user entries (or `Builtin`
    /// when `builtin == true`) so Operator Laws & Guardrails are never silently overwritten.
    #[serde(default)]
    pub origin: ContextOrigin,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_tools: Vec<String>,
    #[serde(default)]
    pub injects_live_context: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}

impl ComposableContext {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        kind: ContextKind,
        directive: impl Into<String>,
    ) -> Self {
        let raw_id = id.into();
        let raw_name = name.into();
        let clean_id = sanitize_context_id(if raw_id.trim().is_empty() {
            &raw_name
        } else {
            &raw_id
        });
        let clean_name = raw_name.trim().to_string();
        let short_label = derive_short_label(&clean_id, &clean_name);
        Self {
            id: clean_id,
            name: clean_name,
            short_label,
            description: String::new(),
            kind,
            responsibility: match kind {
                ContextKind::Guardrail => ContextResponsibility::SafetyAndUncertainty,
                _ => ContextResponsibility::General,
            },
            scope: ContextScope::Global,
            targets: vec![ContextTarget::Auto],
            target_models: Vec::new(),
            target_profiles: Vec::new(),
            priority: kind.default_priority(),
            directive: directive.into().trim().to_string(),
            skills: Vec::new(),
            bound_projects: Vec::new(),
            excluded_projects: Vec::new(),
            enabled: true,
            builtin: false,
            origin: ContextOrigin::Operator,
            auto_tools: Vec::new(),
            injects_live_context: false,
            updated_at: String::new(),
        }
    }

    pub fn from_builtin_spec(spec: &ProcessContextSpec) -> Self {
        Self {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            short_label: spec.short_label.to_string(),
            description: spec.description.to_string(),
            kind: ContextKind::Capability,
            responsibility: ContextResponsibility::General,
            scope: ContextScope::AttachedOnly,
            targets: vec![ContextTarget::Specialists],
            target_models: Vec::new(),
            target_profiles: Vec::new(),
            priority: ContextKind::Capability.default_priority(),
            directive: spec.directive.to_string(),
            skills: Vec::new(),
            bound_projects: Vec::new(),
            excluded_projects: Vec::new(),
            enabled: true,
            builtin: true,
            origin: ContextOrigin::Builtin,
            auto_tools: spec.auto_tools.iter().map(|t| (*t).to_string()).collect(),
            injects_live_context: spec.injects_live_context,
            updated_at: String::new(),
        }
    }

    /// Effective authorship origin (honors legacy persisted rows where `builtin: true` predates `origin`).
    pub fn effective_origin(&self) -> ContextOrigin {
        if self.builtin {
            ContextOrigin::Builtin
        } else {
            self.origin
        }
    }

    /// Returns `true` when autonomous agents may NOT overwrite, disable, or delete this context
    /// without explicit operator approval.
    pub fn is_protected_from_agent(&self) -> bool {
        self.effective_origin().is_protected_from_agent()
    }

    pub fn with_origin(mut self, origin: ContextOrigin) -> Self {
        self.origin = origin;
        self
    }

    pub fn with_short_label(mut self, label: impl Into<String>) -> Self {
        let trimmed = label.into().trim().to_string();
        if !trimmed.is_empty() {
            self.short_label = trimmed;
        }
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into().trim().to_string();
        self
    }

    pub fn with_responsibility(mut self, resp: ContextResponsibility) -> Self {
        self.responsibility = resp;
        self
    }

    pub fn with_scope(mut self, scope: ContextScope) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_targets<I>(mut self, targets: I) -> Self
    where
        I: IntoIterator<Item = ContextTarget>,
    {
        self.targets = targets.into_iter().collect();
        self
    }

    pub fn with_target_models<I, S>(mut self, models: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.target_models = models
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_target_profiles<I, S>(mut self, profiles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.target_profiles = profiles
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_builtin(mut self, builtin: bool) -> Self {
        self.builtin = builtin;
        if builtin {
            self.origin = ContextOrigin::Builtin;
        }
        self
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority.clamp(0, 100);
        self
    }

    pub fn with_skills<I, S>(mut self, skills: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.skills = skills
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_bound_projects<I, S>(mut self, projects: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.bound_projects = projects
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_excluded_projects<I, S>(mut self, projects: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.excluded_projects = projects
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    /// Normalize fields in place before persisting.
    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        let id_src = if self.id.trim().is_empty() {
            self.name.clone()
        } else {
            self.id.clone()
        };
        self.id = sanitize_context_id(&id_src);
        if self.short_label.trim().is_empty() {
            self.short_label = derive_short_label(&self.id, &self.name);
        } else {
            self.short_label = self.short_label.trim().to_string();
        }
        self.description = self.description.trim().to_string();
        self.directive = self.directive.trim().to_string();
        self.priority = self.priority.clamp(0, 100);
        if self.targets.is_empty() {
            self.targets.push(ContextTarget::Auto);
        } else {
            let mut deduped = Vec::new();
            for t in &self.targets {
                if !deduped.contains(t) {
                    deduped.push(*t);
                }
            }
            self.targets = deduped;
        }
        self.target_models = dedupe_strings(&self.target_models);
        self.target_profiles = dedupe_strings(&self.target_profiles);
        self.skills = dedupe_strings(&self.skills);
        self.bound_projects = dedupe_strings(&self.bound_projects);
        self.excluded_projects = dedupe_strings(&self.excluded_projects);
    }

    /// Expand `ContextTarget::Auto` into the concrete harness roles responsible for this context.
    pub fn resolved_targets(&self) -> Vec<ContextTarget> {
        let mut out: Vec<ContextTarget> = Vec::new();
        let has_auto = self.targets.is_empty() || self.targets.contains(&ContextTarget::Auto);
        if has_auto {
            for t in infer_responsible_targets(self) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        for &t in &self.targets {
            if t != ContextTarget::Auto && !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    /// True if this context applies to `role` (and optional specific builder `harness` such as `"codex"`).
    pub fn matches_role(&self, role: CompositionRole, harness: Option<&str>) -> bool {
        let resolved = self.resolved_targets();
        match role {
            CompositionRole::ProjectManager | CompositionRole::ReadOnlyPm => {
                resolved.contains(&ContextTarget::ProjectManager)
            }
            CompositionRole::Builder => {
                if resolved.contains(&ContextTarget::Builders) {
                    return true;
                }
                match harness.map(|h| h.trim().to_ascii_lowercase()).as_deref() {
                    Some("codex") => resolved.contains(&ContextTarget::Codex),
                    Some("claude") => resolved.contains(&ContextTarget::Claude),
                    Some("pi") => resolved.contains(&ContextTarget::Pi),
                    Some("agy") => resolved.contains(&ContextTarget::Agy),
                    // When previewing generic "builders" without a single harness pinned,
                    // match any specific builder target too so users can inspect it.
                    None | Some("") => {
                        resolved.contains(&ContextTarget::Codex)
                            || resolved.contains(&ContextTarget::Claude)
                            || resolved.contains(&ContextTarget::Pi)
                            || resolved.contains(&ContextTarget::Agy)
                    }
                    _ => false,
                }
            }
            CompositionRole::MasterDriver => resolved.contains(&ContextTarget::MasterDriver),
            CompositionRole::Specialist => resolved.contains(&ContextTarget::Specialists),
            CompositionRole::SystemOps => resolved.contains(&ContextTarget::SystemOps),
            CompositionRole::HumanTrier => resolved.contains(&ContextTarget::HumanTrier),
            CompositionRole::ArtifactProducer => {
                resolved.contains(&ContextTarget::ArtifactProducer)
            }
            CompositionRole::InboxSteward => resolved.contains(&ContextTarget::InboxSteward),
        }
    }

    /// True when `target_profiles` is empty OR matches `profile_id` (case-insensitively).
    /// When `profile_id` is absent during a generic role preview, returns `true`.
    pub fn matches_profile(&self, profile_id: Option<&str>) -> bool {
        if self.target_profiles.is_empty() {
            return true;
        }
        let Some(pid) = profile_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        self.target_profiles
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(pid))
    }

    /// True when `target_models` is empty OR any pattern matches `model` (full or bare slug after `/`)
    /// or `harness`. When `model` and `harness` are both absent during a generic preview, returns `true`.
    pub fn matches_model(&self, model: Option<&str>, harness: Option<&str>) -> bool {
        if self.target_models.is_empty() {
            return true;
        }
        let norm_model = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let bare_model = norm_model
            .as_deref()
            .and_then(|m| m.rsplit('/').next())
            .map(str::to_string);
        let norm_harness = harness
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if norm_model.is_none() && norm_harness.is_none() {
            return true;
        }
        self.target_models.iter().any(|pat| {
            let p = pat.trim().to_ascii_lowercase();
            if p.is_empty() {
                return false;
            }
            norm_model
                .as_deref()
                .is_some_and(|m| wildcard_match_ci(&p, m))
                || bare_model
                    .as_deref()
                    .is_some_and(|m| wildcard_match_ci(&p, m))
                || norm_harness
                    .as_deref()
                    .is_some_and(|h| wildcard_match_ci(&p, h))
        })
    }
}

/// Simple case-insensitive wildcard matcher supporting `*` (matches 0..N chars).
pub fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn dedupe_strings(items: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn contains_any_keyword(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn infer_responsible_targets(ctx: &ComposableContext) -> Vec<ContextTarget> {
    if ctx.kind == ContextKind::Capability {
        return vec![ContextTarget::Specialists];
    }
    match ctx.responsibility {
        ContextResponsibility::DeliveryAndGit => {
            vec![ContextTarget::ProjectManager, ContextTarget::Builders]
        }
        ContextResponsibility::SafetyAndUncertainty => vec![
            ContextTarget::ProjectManager,
            ContextTarget::Builders,
            ContextTarget::Specialists,
            ContextTarget::HumanTrier,
            ContextTarget::ArtifactProducer,
        ],
        ContextResponsibility::ArchitectureAndCode => {
            vec![ContextTarget::Builders, ContextTarget::Specialists]
        }
        ContextResponsibility::VerificationAndReview => vec![
            ContextTarget::ProjectManager,
            ContextTarget::Builders,
            ContextTarget::Specialists,
            ContextTarget::HumanTrier,
        ],
        ContextResponsibility::OpsAndCluster => {
            vec![ContextTarget::SystemOps, ContextTarget::ProjectManager]
        }
        ContextResponsibility::HarnessDriving => vec![ContextTarget::MasterDriver],
        ContextResponsibility::InboxTriage => vec![ContextTarget::InboxSteward],
        ContextResponsibility::ArtifactProduction => vec![ContextTarget::ArtifactProducer],
        ContextResponsibility::General => {
            let text = format!(
                "{} {} {}",
                ctx.name, ctx.description, ctx.directive
            )
            .to_ascii_lowercase();
            if contains_any_keyword(
                &text,
                &[
                    "systemd",
                    "daemon",
                    "peer node",
                    "cluster",
                    "archlinux",
                    "mesh",
                    "browser handoff",
                ],
            ) {
                vec![ContextTarget::SystemOps, ContextTarget::ProjectManager]
            } else if ctx.kind == ContextKind::Guardrail
                || contains_any_keyword(
                    &text,
                    &[
                        "unsure",
                        "uncertain",
                        "escalat",
                        "review",
                        "audit",
                        "verif",
                        "spec",
                        "scenario",
                    ],
                )
            {
                vec![
                    ContextTarget::ProjectManager,
                    ContextTarget::Builders,
                    ContextTarget::Specialists,
                ]
            } else {
                vec![ContextTarget::ProjectManager, ContextTarget::Builders]
            }
        }
    }
}

/// Canonical ID for the built-in backing capability suite steward context seeded onto
/// backing projects such as `hazy-media-suite`.
pub const CAPABILITY_SUITE_STEWARD_CONTEXT_ID: &str = "capability-suite-steward";

/// Built-in, operator-editable guidance attached to backing capability suite projects (e.g.
/// `hazy-media-suite`) so their Project Manager and builders maintain production history,
/// synthesize user taste/feedback, and proactively build reusable suite improvements whenever
/// Artifact Producer runs report opportunities or recurring friction.
pub fn builtin_backing_suite_steward_context(bound_projects: Vec<String>) -> ComposableContext {
    let mut ctx = ComposableContext::new(
        CAPABILITY_SUITE_STEWARD_CONTEXT_ID,
        "Capability Suite Steward (History & Self-Improvement)",
        ContextKind::Guidance,
        "This repository is a shared **Backing Capability Suite** powering Artifact Producer agents (such as the Videographer) across other tracked projects — it is the shared studio, toolchain, and visual style library rather than a client project that films itself.\n\
         1. **Keep Structured Memory in KB:** Maintain three crisp KB docs as debriefs, improvement notes, and user artifact ratings arrive: `production-history.md` (concise log of what was produced for which client project and which pipeline worked), `taste-and-feedback.md` (operator aesthetic preferences, visual standards, likes/dislikes), and `golden-paths.md` (proven recipes, settings, and traps to avoid).\n\
         2. **Think Proactively About Suite Improvements:** Whenever an `artifact_producer:improvement_note`, `artifact_producer:debrief`, `artifact_producer:escalation`, or `artifact_producer:user_feedback` packet lands—or whenever you spot the same friction/manual workaround showing up across client projects—think proactively: *\"Should we upgrade the suite itself so future runs get this cleanly out of the box?\"* Queue concrete, reusable builder todos (new preset/template, shader/motion recipe, capture helper, CLI subcommand, or quality check) when the improvement will pay off across future productions.\n\
         3. **Preserve Unified Identity While Staying Project-Agnostic:** Bake reusable craft, styling, pacing, and capture reliability into this suite; keep client-specific branding or app quirks inside each client project's own context/tuning rather than hardcoding one client's specifics into shared defaults.",
    )
    .with_short_label("SUITE·STW")
    .with_description(
        "Gives backing capability repos (like hazy-media-suite) a continuous-improvement mindset: log production history & taste in KB and proactively turn Videographer improvement notes into reusable suite upgrades.",
    )
    .with_responsibility(ContextResponsibility::General)
    .with_scope(ContextScope::Projects)
    .with_targets([ContextTarget::ProjectManager, ContextTarget::Builders])
    .with_bound_projects(bound_projects)
    .with_priority(72)
    .with_builtin(true);
    ctx.normalize();
    ctx
}

/// Built-in, operator-editable default contexts & model-driving playbooks for `MasterDriver`
/// (when a Master coding harness drives a Subordinate coding harness via `HarnessKind::Master`).
///
/// Any user-saved [`ComposableContext`] with the same `id` transparently overrides (or disables)
/// the built-in entry with zero recompilation.
pub fn builtin_model_driving_contexts() -> Vec<ComposableContext> {
    vec![
        ComposableContext::new(
            "master-driver-protocol",
            "Master Harness Driving Protocol",
            ContextKind::Law,
            "You are the Master technical-lead harness driving an Anvil-managed Subordinate coding harness through the native `anvil-drive` bridge.\n\
             1. Always drive your subordinate via `anvil-drive` (`status`, `send`, `wait`, `read`, `answer`, `diff`, `abort`) — NEVER shell out directly to raw `codex`, `claude`, `agy`, or `pi` CLIs, because Anvil enforces workspace isolation, lease `owned_paths`, telemetry, and live Studio visibility through `anvil-drive`.\n\
             2. Read the relevant codebase files and form a crisp architectural plan BEFORE delegating. Send self-contained prompts specifying exact target files/crates, invariants, non-goals, acceptance criteria, and verification commands.\n\
             3. Use `anvil-drive send \"<prompt>\" --wait` for implementation rounds. If a long turn returns `outcome=still_running` or `waiting_backoff`, call `anvil-drive wait` to keep waiting; use `anvil-drive send --mode steer \"...\"` ONLY when the subordinate is clearly going down a wrong path.\n\
             4. If the subordinate returns `outcome=user_input_requested`, inspect its structured question and resolve it decisively via `anvil-drive answer` whenever project context/KB answers it (only escalate back if genuine operator judgment is required).\n\
             5. Never trust completion claims blindly: after every subordinate settle, run `anvil-drive diff` (or `git diff`) and execute real verification commands yourself. If anything is missing or failing, send a concise evidence-backed follow-up citing exact `file:line` and failing output. Stop and summarize cleanly once verified.",
        )
        .with_short_label("DRV·LAW")
        .with_description(
            "Core operating protocol for a Master harness orchestrating a managed Subordinate harness via anvil-drive.",
        )
        .with_responsibility(ContextResponsibility::HarnessDriving)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::MasterDriver])
        .with_priority(85)
        .with_builtin(true),
        ComposableContext::new(
            "playbook-drive-gpt-6-3-astra",
            "Model Playbook: Driving GPT-6.3 Astra",
            ContextKind::Guidance,
            "Subordinate model profile: **GPT-6.3 Astra** (typically via `codex`).\n\
             - **Strengths:** Surgical multi-file systems engineering, strict Rust/TypeScript typing, deep debugging, thorough edge-case implementation, and disciplined end-to-end execution once invariants are clear.\n\
             - **How to prompt it:** Give clear architectural boundaries, exact crate/module entrypoints, explicit invariants, non-goals, and concrete verification commands (`cargo test ...`, `npm run build`). Do NOT micromanage line-by-line edits — let Astra inspect surrounding callers and write idiomatic code.\n\
             - **Cadence & backoff:** Let Astra complete its full turn naturally before critiquing; avoid premature mid-turn steers. If Astra enters provider capacity or HTTP 429 retry backoff (`waiting_backoff`), wait patiently with `anvil-drive wait` rather than aborting.\n\
             - **Review checklist:** Inspect `anvil-drive diff` closely for unrequested extra files, legacy shims, skipped tests, or broad refactors outside scope. Keep follow-up critiques short, concrete, and evidence-backed (`file:line` + observed failing output).",
        )
        .with_short_label("ASTRA·6.3")
        .with_description(
            "Auto-attached driving guide when a Master harness drives GPT-6.3 Astra (prompting, patience on backoff, diff review).",
        )
        .with_responsibility(ContextResponsibility::HarnessDriving)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::MasterDriver])
        .with_target_models(["gpt-6.3-astra*", "gpt-6.2-astra*", "gpt-6-astra*", "*astra*"])
        .with_priority(78)
        .with_builtin(true),
        ComposableContext::new(
            "playbook-drive-claude-opus",
            "Model Playbook: Driving Claude Opus",
            ContextKind::Guidance,
            "Subordinate model profile: **Claude Opus / Sonnet** (via `claude`).\n\
             - **Strengths:** Expressive UI/UX craft, layout hierarchy, visual polish, clear prose, and holistic multi-component frontend/fullstack refactors.\n\
             - **How to prompt it:** Anchor it to concrete visual/behavioral goals, existing design tokens, and strict scope boundaries. Explicitly specify required build/typecheck/test verification commands and forbid leaving placeholder stubs or deleting unrelated controls.\n\
             - **Review checklist:** Always verify real builds (`npm run build`, typecheck, tests) and check `anvil-drive diff` for overly ornate abstractions, accidental removals, or unrequested styling churn.",
        )
        .with_short_label("OPUS·DRV")
        .with_description(
            "Auto-attached driving guide when a Master harness drives Claude Opus / Sonnet.",
        )
        .with_responsibility(ContextResponsibility::HarnessDriving)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::MasterDriver])
        .with_target_models(["claude-opus*", "claude-sonnet*", "claude"])
        .with_priority(72)
        .with_builtin(true),
        ComposableContext::new(
            "playbook-drive-gemini-4-neon",
            "Model Playbook: Driving Gemini 4 Neon",
            ContextKind::Guidance,
            "Subordinate model profile: **Gemini 4 Neon** (via `agy` or `pi`).\n\
             - **Strengths:** Large-context whole-repo synthesis, rapid multi-file iteration, cross-cutting refactors, and multimodal/visual reasoning.\n\
             - **How to prompt it:** State explicit `owned_paths`, canonical abstraction boundaries, and concrete verification gates up front so fast iteration stays tightly scoped.\n\
             - **Review checklist:** Verify every claimed build/test actually ran against the final assembled diff and inspect `anvil-drive diff` for stray artifacts or edits outside scope.",
        )
        .with_short_label("NEON·DRV")
        .with_description(
            "Auto-attached driving guide when a Master harness drives Gemini 4 Neon.",
        )
        .with_responsibility(ContextResponsibility::HarnessDriving)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::MasterDriver])
        .with_target_models(["gemini-4-neon*", "*neon*"])
        .with_priority(72)
        .with_builtin(true),
    ]
}

/// One-click editable starter templates shown in Studio UI & CLI (never silently enabled on a clean install).
pub fn starter_context_templates() -> Vec<ComposableContext> {
    vec![
        ComposableContext::new(
            "direct-to-master",
            "Direct-to-Master Delivery",
            ContextKind::Law,
            "Operate directly on `master` (or the repository's primary branch) by default unless the operator explicitly asks for isolated side work. Passing verification is integration approval: commit and push linearly to `master` without opening unsolicited pull requests or creating tickets. Never force-push or weaken branch protections, always preserve unrelated work, treat linked worktrees as strictly temporary (zero idle linked worktrees by default), and proactively prune or triage stale/inherited linked worktrees and stray temporary branches via `coordinate_worktrees` (auto-removing clean merged ones, consolidating or asking the operator before discarding unmerged/dirty ones).",
        )
        .with_short_label("MASTER·LAW")
        .with_description(
            "Work linearly on master, treat passing verification as integration approval, and never leave stale worktrees behind.",
        )
        .with_responsibility(ContextResponsibility::DeliveryAndGit)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::Auto])
        .with_priority(70),
        ComposableContext::new(
            "pause-when-unsure",
            "Pause & Ask When Unsure",
            ContextKind::Guardrail,
            "Do NOT commit, push, merge, delete branches/worktrees, or perform destructive actions when you are genuinely unsure about operator intent, architectural trade-offs, unexpected dirty/unrelated edits, or failing/unverified checks. Pause cleanly, leave workspace changes intact, state the exact uncertainty and concrete options concisely, and wait for operator confirmation. Proceed decisively without asking on routine, unambiguous, verified work.",
        )
        .with_short_label("CAUTION")
        .with_description(
            "Counterweight guardrail: never commit, push, or delete when genuinely unsure — pause cleanly and ask the operator first.",
        )
        .with_responsibility(ContextResponsibility::SafetyAndUncertainty)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::Auto])
        .with_priority(95),
        ComposableContext::new(
            "single-canonical-code",
            "Single Canonical Abstraction",
            ContextKind::Law,
            "Maintain one canonical implementation per abstraction in its owning crate or module. Do not introduce legacy connectors, compatibility shims, or fallback bridges unless the operator explicitly requests backwards compatibility; update interfaces cleanly to current best practices.",
        )
        .with_short_label("CANONICAL")
        .with_description(
            "One canonical implementation per abstraction; no unsolicited legacy shims or compatibility bridges.",
        )
        .with_responsibility(ContextResponsibility::ArchitectureAndCode)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::Auto])
        .with_priority(60),
        ComposableContext::new(
            "verify-before-done",
            "Verify Before Claiming Done",
            ContextKind::Law,
            "Verify affected builds, tests, and observable boundaries against the final assembled code before committing or reporting completion. Report exact commands, observed PASS/FAIL outcomes, and any unexecuted boundaries honestly; never substitute canned success or claim verification from unrun checks.",
        )
        .with_short_label("VERIFY")
        .with_description(
            "Require real build/test verification against assembled code and honest PASS/FAIL reporting before completion.",
        )
        .with_responsibility(ContextResponsibility::VerificationAndReview)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::Auto])
        .with_priority(65),
        ComposableContext::new(
            "product-spec-governance",
            "Product Spec Anchor & Autonomy Boundary",
            ContextKind::Law,
            "Every project repository anchors product behavior to one canonical, operator-owned Markdown file at `docs/PRODUCT_SPEC.md` (read fallback: `PRODUCT_SPEC.md`).\n\
             1. **Act independently inside the Spec:** Make autonomous product, UX, and engineering decisions freely whenever a choice is implied by, aligned with, or easily reversible under `docs/PRODUCT_SPEC.md`. Do NOT interrupt the operator in the Execution Inbox with nitty-gritty implementation details or low-risk reversible defaults — ship cleanly and note non-obvious calls briefly in your completion summary.\n\
             2. **Direct Inbox questions to the Spec level:** Escalate via a structured Question Card ONLY when you encounter a genuine spec gap, contradiction, scope-boundary change, or irreversible product/auth/security direction trade-off (or when genuinely uncertain about high-impact intent). Frame the question around the Product Spec so one operator decision anchors all future work.\n\
             3. **Operator owns the core Spec:** Coding builders and reviewers MUST NOT silently overwrite `docs/PRODUCT_SPEC.md` (or KB `product-spec`).\n\
             4. **One focused Question Card per distinct change or conflict:** Whenever the operator proposes modifying `docs/PRODUCT_SPEC.md` OR gives an instruction that conflicts with the baseline `docs/PRODUCT_SPEC.md`, surface EACH distinct proposed change or contradiction individually as its own focused Execution Inbox Question Card via `manage_product_spec(action=\"propose_amendment\" | \"propose_conflict\", ...)` (or pass a `changes` array, which Anvil splits into one independent Question Card per item) — NEVER bundle multiple unrelated spec edits or conflicts into a single monolithic card.\n\
             5. **Closed-loop Spec evolution:** After the operator answers a product-decision Question Card, the Project Manager records the verified answer into `docs/PRODUCT_SPEC.md` under `## 6. Settled Product Decisions` via `manage_product_spec(action=\"record_settled_decision\", prompt_id=...)`. Approving, editing, or rejecting any individual spec card updates `docs/PRODUCT_SPEC.md` cleanly without clobbering sibling pending cards.",
        )
        .with_short_label("SPEC·LAW")
        .with_description(
            "Standardizes `docs/PRODUCT_SPEC.md` as the operator-owned product anchor, empowers independent agent decisions inside the spec, and focuses Inbox questions on genuine spec-level decisions.",
        )
        .with_responsibility(ContextResponsibility::General)
        .with_scope(ContextScope::Global)
        .with_targets([
            ContextTarget::Auto,
            ContextTarget::ProjectManager,
            ContextTarget::Builders,
            ContextTarget::MasterDriver,
            ContextTarget::Specialists,
            ContextTarget::HumanTrier,
        ])
        .with_priority(85),
        ComposableContext::new(
            "inbox-signal-hygiene",
            "Inbox Signal Hygiene & Deduplication",
            ContextKind::Law,
            "Keep the Execution Inbox razor-sharp and free of duplicate or stale questions. Collapse semantic duplicate prompts for the same project/topic into one canonical up-to-date card (`supersede_entries`), auto-resolve sibling prompts already settled by a recent operator answer (`resolve_from_answer`), and fold repeated failures from the same goal or subsystem into a single grouped card (`bundle_entries`). Never suppress critical browser handoffs, workspace sync conflicts, or cluster reconciliation alerts.",
        )
        .with_short_label("INBOX·LAW")
        .with_description(
            "Enforce aggressive duplicate collapsing, answer-triggered sibling cleanup, and clean failure grouping in the Execution Inbox.",
        )
        .with_responsibility(ContextResponsibility::InboxTriage)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::InboxSteward])
        .with_priority(75),
        ComposableContext::new(
            "inbox-bundle-reviews",
            "Bundle Routine Project Reviews",
            ContextKind::Guidance,
            "When 2 or more `completed_awaiting_inspection` work items accumulate for the same project, bundle them into a single per-project review card (`bundle_entries`) with a concise rollup summary so the operator can inspect or batch-approve them in one click without drowning out questions, conflicts, or blockers.",
        )
        .with_short_label("REV·BUNDL")
        .with_description(
            "Roll up multi-item completed review queues per project into one compact bundle card.",
        )
        .with_responsibility(ContextResponsibility::InboxTriage)
        .with_scope(ContextScope::Global)
        .with_targets([ContextTarget::InboxSteward])
        .with_priority(65),
        ComposableContext::new(
            "project-qa-playbook",
            "Project QA Playbook (Human Trier)",
            ContextKind::Guidance,
            "Project-specific QA instructions for Human Trier (strictly isolated to the bound project(s)):\n- App entry & auth: specify seeded demo login or startup route here.\n- Core user journeys to verify on every run (e.g. primary flow, error states, mobile + desktop viewports).\n- Known non-bugs or environment quirks to avoid false positives.",
        )
        .with_short_label("QA·GUIDE")
        .with_description(
            "Attach to one specific project to give the shared Human Trier project-tailored QA instructions without cloning the agent.",
        )
        .with_responsibility(ContextResponsibility::VerificationAndReview)
        .with_scope(ContextScope::Projects)
        .with_targets([ContextTarget::HumanTrier])
        .with_priority(70),
        ComposableContext::new(
            "project-recording-guide",
            "Project Recording & Brand Guide (Videographer)",
            ContextKind::Guidance,
            "Project-specific recording & brand requirements for the shared Videographer (strictly isolated to the bound project(s), layered on top of hazy-media-suite's unified house style):\n- Capture framing: preferred viewport/aspect ratio, theme mode, and hero screens to showcase.\n- Brand accents: typography/palette notes or watermark preferences for this project.\n- Privacy/safety: redact or avoid any sensitive data, internal debug panels, or noisy test banners.",
        )
        .with_short_label("REC·GUIDE")
        .with_description(
            "Attach to one specific project to give the shared Videographer project-specific capture & brand specs while keeping your unified studio style.",
        )
        .with_responsibility(ContextResponsibility::ArtifactProduction)
        .with_scope(ContextScope::Projects)
        .with_targets([ContextTarget::ArtifactProducer])
        .with_priority(70),
    ]
}

/// One resolved active piece inside a [`ComposedContextBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedComposedContext {
    pub id: String,
    pub name: String,
    pub short_label: String,
    pub kind: ContextKind,
    pub responsibility: ContextResponsibility,
    pub scope: ContextScope,
    pub priority: i32,
    /// Why this context was activated (`"global"`, `"project_bound"`, `"project_attached"`, `"explicit_attached"`).
    pub activation_source: String,
    pub resolved_targets: Vec<ContextTarget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default)]
    pub origin: ContextOrigin,
    pub directive: String,
}

/// One non-active piece recorded for operator transparency in Effective Prompt Previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedComposedContext {
    pub id: String,
    pub name: String,
    pub kind: ContextKind,
    pub reason: String,
}

/// One composed skill and the exact layer(s) that requested it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedSkillRef {
    pub skill: String,
    pub sources: Vec<String>,
}

/// Deterministic, KV-cache-friendly result of composing all applicable named contexts and
/// skills for a specific harness role and project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedContextBundle {
    pub target_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub active: Vec<ResolvedComposedContext>,
    pub skipped: Vec<SkippedComposedContext>,
    pub composed_skills: Vec<ComposedSkillRef>,
    pub has_guardrails: bool,
    pub has_laws: bool,
    pub prompt_markdown: String,
}

impl ComposedContextBundle {
    pub fn skill_names(&self) -> Vec<String> {
        self.composed_skills
            .iter()
            .map(|s| s.skill.clone())
            .collect()
    }
}

/// Deterministically resolve, order, balance, and render all applicable [`ComposableContext`]s
/// and Anvil-controlled skills for one `(role, harness, project_id)` invocation.
#[allow(clippy::too_many_arguments)]
pub fn compose_contexts_for_target(
    all_contexts: &[ComposableContext],
    project_id: Option<&str>,
    project_attached: &[String],
    project_disabled: &[String],
    extra_attached: &[String],
    project_default_skills: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
) -> ComposedContextBundle {
    compose_contexts_for_target_with_model(
        all_contexts,
        project_id,
        project_attached,
        project_disabled,
        extra_attached,
        project_default_skills,
        extra_skills,
        role,
        harness,
        None,
    )
}

/// Deterministically resolve, order, balance, and render all applicable [`ComposableContext`]s
/// and Anvil-controlled skills for one `(role, harness, model, project_id)` invocation.
///
/// For `CompositionRole::MasterDriver`, merges built-in editable model-driving defaults
/// ([`builtin_model_driving_contexts`]) with any user-saved overrides (a user context sharing the
/// same `id` cleanly replaces or disables the built-in default).
#[allow(clippy::too_many_arguments)]
pub fn compose_contexts_for_target_with_model(
    all_contexts: &[ComposableContext],
    project_id: Option<&str>,
    project_attached: &[String],
    project_disabled: &[String],
    extra_attached: &[String],
    project_default_skills: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
    model: Option<&str>,
) -> ComposedContextBundle {
    compose_contexts_for_target_with_profile(
        all_contexts,
        project_id,
        project_attached,
        project_disabled,
        extra_attached,
        project_default_skills,
        extra_skills,
        role,
        harness,
        model,
        None,
    )
}

/// Deterministically resolve, order, balance, and render all applicable [`ComposableContext`]s
/// and Anvil-controlled skills for one `(role, harness, model, profile_id, project_id)` invocation.
///
/// Guarantees strict per-project and per-profile isolation: `ContextScope::Projects` entries ONLY
/// match when `project_id` is explicitly in `bound_projects`, and non-empty `target_profiles` ONLY
/// match the named Shared Agent Hall profile ID(s).
#[allow(clippy::too_many_arguments)]
pub fn compose_contexts_for_target_with_profile(
    all_contexts: &[ComposableContext],
    project_id: Option<&str>,
    project_attached: &[String],
    project_disabled: &[String],
    extra_attached: &[String],
    project_default_skills: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
    model: Option<&str>,
    profile_id: Option<&str>,
) -> ComposedContextBundle {
    let norm_pid = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let norm_model = model.map(str::trim).filter(|s| !s.is_empty());
    let norm_profile = profile_id.map(str::trim).filter(|s| !s.is_empty());
    let mut active: Vec<ResolvedComposedContext> = Vec::new();
    let mut skipped: Vec<SkippedComposedContext> = Vec::new();

    // Merge user-stored contexts with built-in editable MasterDriver defaults (user entries with
    // matching ID always take precedence over built-in defaults).
    let mut merged: Vec<(ComposableContext, bool)> = all_contexts
        .iter()
        .cloned()
        .map(|c| (c, false))
        .collect();
    if role == CompositionRole::MasterDriver {
        for builtin in builtin_model_driving_contexts() {
            let overridden = all_contexts
                .iter()
                .any(|c| c.id.eq_ignore_ascii_case(&builtin.id));
            if !overridden {
                merged.push((builtin, true));
            }
        }
    }

    for (ctx, is_builtin_default) in &merged {
        if ctx.kind == ContextKind::Capability {
            continue;
        }
        if !ctx.enabled {
            skipped.push(SkippedComposedContext {
                id: ctx.id.clone(),
                name: ctx.name.clone(),
                kind: ctx.kind,
                reason: "disabled_globally".to_string(),
            });
            continue;
        }

        let is_disabled_on_project = project_disabled
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(&ctx.id));
        if is_disabled_on_project {
            skipped.push(SkippedComposedContext {
                id: ctx.id.clone(),
                name: ctx.name.clone(),
                kind: ctx.kind,
                reason: "disabled_by_project".to_string(),
            });
            continue;
        }

        let is_extra_attached = extra_attached
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case(&ctx.id));
        let is_project_attached = project_attached
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case(&ctx.id));

        let activation_source = if is_extra_attached {
            Some("explicit_attached")
        } else if is_project_attached {
            Some("project_attached")
        } else if *is_builtin_default {
            Some("builtin_default")
        } else {
            match ctx.scope {
                ContextScope::Global => {
                    let excluded = norm_pid.is_some_and(|pid| {
                        ctx.excluded_projects
                            .iter()
                            .any(|e| e.trim().eq_ignore_ascii_case(pid))
                    });
                    if excluded {
                        skipped.push(SkippedComposedContext {
                            id: ctx.id.clone(),
                            name: ctx.name.clone(),
                            kind: ctx.kind,
                            reason: "excluded_project".to_string(),
                        });
                        continue;
                    }
                    Some("global")
                }
                ContextScope::Projects => {
                    let matched = norm_pid.is_some_and(|pid| {
                        ctx.bound_projects
                            .iter()
                            .any(|b| b.trim().eq_ignore_ascii_case(pid))
                    });
                    if matched {
                        Some("project_bound")
                    } else {
                        skipped.push(SkippedComposedContext {
                            id: ctx.id.clone(),
                            name: ctx.name.clone(),
                            kind: ctx.kind,
                            reason: "not_bound_to_project".to_string(),
                        });
                        continue;
                    }
                }
                ContextScope::AttachedOnly => {
                    skipped.push(SkippedComposedContext {
                        id: ctx.id.clone(),
                        name: ctx.name.clone(),
                        kind: ctx.kind,
                        reason: "attached_only".to_string(),
                    });
                    continue;
                }
            }
        };

        // Explicitly attached contexts on a Specialist Profile or Lease apply even if `targets` didn't list that role.
        let target_matches = is_extra_attached || ctx.matches_role(role, harness);
        if !target_matches {
            skipped.push(SkippedComposedContext {
                id: ctx.id.clone(),
                name: ctx.name.clone(),
                kind: ctx.kind,
                reason: format!("target_mismatch ({})", role.as_str()),
            });
            continue;
        }

        // Model/harness wildcard filter (auto-selects model-specific driving playbooks!).
        if !is_extra_attached && !ctx.matches_model(norm_model, harness) {
            skipped.push(SkippedComposedContext {
                id: ctx.id.clone(),
                name: ctx.name.clone(),
                kind: ctx.kind,
                reason: format!(
                    "model_mismatch (want [{}], got {})",
                    ctx.target_models.join(", "),
                    norm_model.or(harness).unwrap_or("unspecified")
                ),
            });
            continue;
        }

        // Shared Agent Hall profile filter (pins a context strictly to named profile IDs so sibling agents never bleed).
        if !is_extra_attached && !ctx.matches_profile(norm_profile) {
            skipped.push(SkippedComposedContext {
                id: ctx.id.clone(),
                name: ctx.name.clone(),
                kind: ctx.kind,
                reason: format!(
                    "profile_mismatch (want [{}], got {})",
                    ctx.target_profiles.join(", "),
                    norm_profile.unwrap_or("unspecified")
                ),
            });
            continue;
        }

        active.push(ResolvedComposedContext {
            id: ctx.id.clone(),
            name: ctx.name.clone(),
            short_label: ctx.short_label.clone(),
            kind: ctx.kind,
            responsibility: ctx.responsibility,
            scope: ctx.scope,
            priority: ctx.priority,
            activation_source: activation_source.unwrap_or("global").to_string(),
            resolved_targets: ctx.resolved_targets(),
            target_models: ctx.target_models.clone(),
            target_profiles: ctx.target_profiles.clone(),
            skills: ctx.skills.clone(),
            origin: ctx.effective_origin(),
            directive: ctx.directive.clone(),
        });
    }

    // Deterministic ordering: Guardrails first, then Laws, then Guidance; within each kind:
    // higher priority first, project/explicit overrides before global, then ID ascending.
    active.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| {
                let a_spec = a.activation_source != "global";
                let b_spec = b.activation_source != "global";
                b_spec.cmp(&a_spec)
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    // Collect deduplicated Anvil-controlled skills with provenance.
    let mut composed_skills: Vec<ComposedSkillRef> = Vec::new();
    let mut add_skill = |raw_skill: &str, source: String| {
        let trimmed = raw_skill.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(existing) = composed_skills
            .iter_mut()
            .find(|s| s.skill.eq_ignore_ascii_case(trimmed))
        {
            if !existing.sources.contains(&source) {
                existing.sources.push(source);
            }
        } else {
            composed_skills.push(ComposedSkillRef {
                skill: trimmed.to_string(),
                sources: vec![source],
            });
        }
    };

    for ctx in &active {
        for sk in &ctx.skills {
            add_skill(sk, format!("context:{}", ctx.id));
        }
    }
    for sk in project_default_skills {
        add_skill(sk, "project_default".to_string());
    }
    for sk in extra_skills {
        add_skill(sk, "lease_or_profile".to_string());
    }

    let has_guardrails = active.iter().any(|c| c.kind == ContextKind::Guardrail);
    let has_laws = active.iter().any(|c| c.kind == ContextKind::Law);

    let prompt_markdown = if active.is_empty() {
        String::new()
    } else {
        render_composed_prompt_markdown(&active, role, harness, norm_model, has_guardrails, has_laws)
    };

    ComposedContextBundle {
        target_role: role.as_str().to_string(),
        target_harness: harness
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        target_model: norm_model.map(str::to_string),
        target_profile: norm_profile.map(str::to_string),
        project_id: norm_pid.map(str::to_string),
        active,
        skipped,
        composed_skills,
        has_guardrails,
        has_laws,
        prompt_markdown,
    }
}

fn render_composed_prompt_markdown(
    active: &[ResolvedComposedContext],
    role: CompositionRole,
    harness: Option<&str>,
    model: Option<&str>,
    has_guardrails: bool,
    has_laws: bool,
) -> String {
    let mut out = String::new();
    out.push_str("## COMPOSED ANVIL CONTEXTS & OPERATING LAWS\n");

    let role_mandate = match role {
        CompositionRole::ProjectManager => {
            "Role mandate (`project_manager`): You govern work orchestration, worktree lifecycle, lease brokering, builder dispatches, and escalation decisions. Uphold these operator-composed contexts in your own actions AND carry them faithfully when coordinating worktrees, evaluating settled builders, and deciding whether to ship or ask the operator."
        }
        CompositionRole::ReadOnlyPm => {
            "Role mandate (`readonly_pm`): Ground your read-only consultation answers in these active operator-composed contexts for this project."
        }
        CompositionRole::Builder => match harness.map(str::trim).filter(|s| !s.is_empty()) {
            Some(h) => {
                // Keep static wording clean; append harness label right below.
                let _ = h;
                "Role mandate (`builder`): You are the executing coding harness in this workspace. Anvil started this harness in isolated mode so Anvil controls your active system rules and composed skills. Follow these operator-composed contexts alongside your active brokered lease."
            }
            None => {
                "Role mandate (`builder`): You are the executing coding harness in this workspace. Anvil started this harness in isolated mode so Anvil controls your active system rules and composed skills. Follow these operator-composed contexts alongside your active brokered lease."
            }
        },
        CompositionRole::MasterDriver => {
            "Role mandate (`master_driver`): You are the Master coding harness orchestrating an Anvil-managed Subordinate coding harness through `anvil-drive`. Follow this operating protocol and auto-matched model-driving playbook so you scope work clearly, review real diffs/tests, and get peak results from the subordinate model."
        }
        CompositionRole::Specialist => {
            "Role mandate (`specialist`): Evaluate code, diffs, and work proposals strictly against these operator-composed contexts when reporting findings back to the Project Manager."
        }
        CompositionRole::SystemOps => {
            "Role mandate (`system_ops`): Apply these operator-composed operational contexts when diagnosing or updating cluster nodes and daemon settings."
        }
        CompositionRole::HumanTrier => {
            "Role mandate (`human_trier`): Test the running software from an authentic human user perspective while respecting these strictly project-scoped operator guardrails and QA instructions, then deploy your full feedback packet back to the Project Manager."
        }
        CompositionRole::ArtifactProducer => {
            "Role mandate (`artifact_producer`): Produce high-craft visual/media deliverables for this client project by combining your backing capability suite's tools & unified house style with these strictly client-scoped project requirements and guardrails."
        }
        CompositionRole::InboxSteward => {
            "Role mandate (`inbox_steward`): Curate the operator's Execution Inbox according to these standing Inbox Laws and Guardrails—collapsing semantic duplicates, auto-resolving redundant questions already settled by recent operator answers, bundling repetitive noise, and never silently suppressing critical blockers, sync conflicts, or browser handoffs."
        }
    };
    out.push_str("- ");
    out.push_str(role_mandate);
    if role == CompositionRole::Builder
        && let Some(h) = harness.map(str::trim).filter(|s| !s.is_empty())
    {
        out.push_str(&format!(" (active harness=`{h}`)."));
    } else if role == CompositionRole::MasterDriver {
        match (
            harness.map(str::trim).filter(|s| !s.is_empty()),
            model.map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (Some(h), Some(m)) => {
                out.push_str(&format!(" (subordinate=`{h}` · model=`{m}`)."));
            }
            (Some(h), None) => {
                out.push_str(&format!(" (subordinate=`{h}`)."));
            }
            (None, Some(m)) => {
                out.push_str(&format!(" (subordinate model=`{m}`)."));
            }
            (None, None) => {}
        }
    }
    out.push('\n');

    out.push_str(
        "- Precedence (highest → lowest): (1) Explicit current-turn operator instruction/steering, (2) Active `GUARDRAIL` contexts, (3) Project-scoped `LAW / PROCESS` contexts (plus Anvil-injected repo root instructions when `context_policy=project_only`), (4) Global app-level `LAW / PROCESS` contexts (ordered by priority), (5) `GUIDANCE` contexts, (6) Built-in Anvil default workflow habits.\n",
    );
    if has_guardrails && has_laws {
        out.push_str(
            "- Balancing `GUARDRAIL` vs `LAW / PROCESS`: Guardrails **qualify** Laws rather than canceling them. When a Law authorizes decisive execution (such as integrating straight to `master` once verification passes) and a Guardrail forbids acting when genuinely uncertain, proceed smoothly under the Law whenever intent, scope, and verification are clear — and yield immediately to the Guardrail (pause without committing, pushing, or deleting, and ask the operator concisely) whenever genuine uncertainty, unexpected unrelated edits, or unverified risk triggers the Guardrail.\n",
        );
    } else if has_guardrails {
        out.push_str(
            "- Guardrail discipline: Enforce active `GUARDRAIL` stop conditions strictly when triggered, without over-asking on routine unambiguous tasks.\n",
        );
    } else if has_laws {
        out.push_str(
            "- Law override rule: Operator-composed `LAW / PROCESS` contexts refine or override conflicting built-in Anvil workflow defaults (such as default worktree/branching habits), while NEVER relaxing hard runtime safety invariants (active peer `DO NOT TOUCH` lease boundaries or `read_only` sandbox bounds).\n",
        );
    }
    if has_guardrails && has_laws {
        out.push_str(
            "- Built-in default override rule: Operator-composed Laws refine or override conflicting built-in Anvil workflow defaults, while NEVER relaxing hard runtime safety invariants (active peer `DO NOT TOUCH` lease boundaries or `read_only` sandbox bounds).\n",
        );
    }

    for ctx in active {
        let skills_note = if ctx.skills.is_empty() {
            String::new()
        } else {
            format!(" | skills=[{}]", ctx.skills.join(", "))
        };
        out.push_str(&format!(
            "\n### [{} · p={} · {}] {} (`{}`{skills_note})\n{}\n",
            ctx.kind.badge_label(),
            ctx.priority,
            ctx.activation_source,
            ctx.name,
            ctx.id,
            ctx.directive.trim()
        ));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_context_specs_declare_expected_auto_tools() {
        assert_eq!(builtin_process_contexts().len(), 4);
        assert!(PROJECT_STACKS_SPEC.auto_tools.is_empty());
        assert_eq!(PM_CONFER_SPEC.auto_tools, &["ask_project_manager"]);
        assert_eq!(SCHEDULE_SELF_TUNE_SPEC.auto_tools, &["tune_schedule"]);
        assert_eq!(CHAT_ARCHIVE_SPEC.auto_tools, &["search_past_chats"]);

        let composed = auto_tools_for_process_contexts(&[
            "project-stacks".to_string(),
            "pm-confer".to_string(),
            "PM_CONFER".to_string(),
        ]);
        assert_eq!(composed, vec!["ask_project_manager"]);

        let context_only = auto_tools_for_process_contexts(&["project-stacks".to_string()]);
        assert!(context_only.is_empty());
    }

    #[test]
    fn composable_contexts_balance_guardrails_and_laws_by_role_and_project() {
        let mut templates = starter_context_templates();
        // Attach a skill onto direct-to-master and restrict verify-before-done to one project.
        templates[0].skills = vec!["git-linear".to_string()];
        templates[3].scope = ContextScope::Projects;
        templates[3].bound_projects = vec!["hazy-trade".to_string()];

        // 1. On hazy-trade Coding Builder (`codex`): Guardrail comes first, then direct-to-master, verify, canonical.
        let builder_bundle = compose_contexts_for_target(
            &templates,
            Some("hazy-trade"),
            &[],
            &[],
            &[],
            &["rust-style".to_string()],
            &[],
            CompositionRole::Builder,
            Some("codex"),
        );
        assert!(builder_bundle.has_guardrails);
        assert!(builder_bundle.has_laws);
        let ids: Vec<&str> = builder_bundle.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "pause-when-unsure",
                "product-spec-governance",
                "direct-to-master",
                "verify-before-done",
                "single-canonical-code",
            ]
        );
        assert!(builder_bundle.prompt_markdown.contains("Balancing `GUARDRAIL` vs `LAW / PROCESS`"));
        assert!(builder_bundle.prompt_markdown.contains("active harness=`codex`"));
        assert_eq!(
            builder_bundle.skill_names(),
            vec!["git-linear".to_string(), "rust-style".to_string()]
        );

        // 2. On Project Manager for another project with `direct-to-master` disabled:
        //    `single-canonical-code` targets Builders+Specialists (not PM), `verify-before-done` is bound to hazy-trade,
        //    and `direct-to-master` is disabled on this project -> only `pause-when-unsure` stays active!
        let pm_bundle = compose_contexts_for_target(
            &templates,
            Some("oss-pr-repo"),
            &[],
            &["direct-to-master".to_string()],
            &[],
            &[],
            &[],
            CompositionRole::ProjectManager,
            None,
        );
        let pm_ids: Vec<&str> = pm_bundle.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(pm_ids, vec!["pause-when-unsure", "product-spec-governance"]);
        assert!(pm_bundle
            .skipped
            .iter()
            .any(|s| s.id == "direct-to-master" && s.reason == "disabled_by_project"));
        assert!(pm_bundle
            .skipped
            .iter()
            .any(|s| s.id == "single-canonical-code" && s.reason.starts_with("target_mismatch")));
    }

    #[test]
    fn explicit_single_harness_target_only_matches_that_harness() {
        let claude_only = ComposableContext::new(
            "ui-art-law",
            "UI Art Direction",
            ContextKind::Guidance,
            "Use expressive typography and avoid generic card grids.",
        )
        .with_targets([ContextTarget::Claude])
        .with_skills(["ui-art-direction"]);

        let for_claude = compose_contexts_for_target(
            std::slice::from_ref(&claude_only),
            Some("hazy-sites"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::Builder,
            Some("claude"),
        );
        assert_eq!(for_claude.active.len(), 1);
        assert_eq!(for_claude.skill_names(), vec!["ui-art-direction".to_string()]);

        let for_codex = compose_contexts_for_target(
            &[claude_only],
            Some("hazy-sites"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::Builder,
            Some("codex"),
        );
        assert!(for_codex.active.is_empty());
        assert!(for_codex.skill_names().is_empty());
    }

    #[test]
    fn master_driver_auto_matches_builtin_model_playbooks_and_supports_user_overrides() {
        // 1. Default clean store driving codex:gpt-6.3-astra activates master-driver-protocol + Astra playbook only.
        let astra_bundle = compose_contexts_for_target_with_model(
            &[],
            Some("anvil-agents"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::MasterDriver,
            Some("codex"),
            Some("gpt-6.3-astra"),
        );
        let ids: Vec<&str> = astra_bundle.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["master-driver-protocol", "playbook-drive-gpt-6-3-astra"]
        );
        assert!(astra_bundle
            .skipped
            .iter()
            .any(|s| s.id == "playbook-drive-claude-opus" && s.reason.starts_with("model_mismatch")));
        assert!(astra_bundle
            .prompt_markdown
            .contains("subordinate=`codex` · model=`gpt-6.3-astra`"));

        // 2. User override replaces built-in Astra playbook text, and disabling suppresses it cleanly.
        let mut custom_astra = ComposableContext::new(
            "playbook-drive-gpt-6-3-astra",
            "Custom Astra Playbook",
            ContextKind::Guidance,
            "Always ask Astra to run cargo clippy --all-targets.",
        )
        .with_targets([ContextTarget::MasterDriver])
        .with_target_models(["gpt-6.3-astra*"]);
        let overridden = compose_contexts_for_target_with_model(
            std::slice::from_ref(&custom_astra),
            Some("anvil-agents"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::MasterDriver,
            Some("codex"),
            Some("gpt-6.3-astra"),
        );
        assert!(overridden
            .prompt_markdown
            .contains("Always ask Astra to run cargo clippy --all-targets."));

        custom_astra.enabled = false;
        let disabled = compose_contexts_for_target_with_model(
            &[custom_astra],
            Some("anvil-agents"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::MasterDriver,
            Some("codex"),
            Some("gpt-6.3-astra"),
        );
        let disabled_ids: Vec<&str> = disabled.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(disabled_ids, vec!["master-driver-protocol"]);

        // 3. Brand-new user-created model playbook auto-matches new model slugs without recompile.
        let future_model_pb = ComposableContext::new(
            "playbook-drive-gpt-7-nova",
            "Model Playbook: GPT-7 Nova",
            ContextKind::Guidance,
            "Keep prompts concise and verify async concurrency.",
        )
        .with_targets([ContextTarget::MasterDriver])
        .with_target_models(["gpt-7-nova*"]);
        let future_bundle = compose_contexts_for_target_with_model(
            &[future_model_pb],
            Some("anvil-agents"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::MasterDriver,
            Some("codex"),
            Some("gpt-7-nova-preview"),
        );
        let future_ids: Vec<&str> = future_bundle.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            future_ids,
            vec!["master-driver-protocol", "playbook-drive-gpt-7-nova"]
        );
    }

    #[test]
    fn per_project_and_per_profile_contexts_stay_strictly_isolated_for_trier_and_producer() {
        let proj_a_rec = ComposableContext::new(
            "proj-a-recording",
            "Project A Recording Spec",
            ContextKind::Guidance,
            "Film Project A in 16:9 dark mode, hide debug HUD.",
        )
        .with_scope(ContextScope::Projects)
        .with_targets([ContextTarget::ArtifactProducer])
        .with_bound_projects(["project-a"])
        .with_target_profiles(["videographer"]);

        let proj_b_rec = ComposableContext::new(
            "proj-b-recording",
            "Project B Recording Spec",
            ContextKind::Guidance,
            "Film Project B in 9:16 mobile portrait with light theme.",
        )
        .with_scope(ContextScope::Projects)
        .with_targets([ContextTarget::ArtifactProducer])
        .with_bound_projects(["project-b"]);

        let proj_a_qa = ComposableContext::new(
            "proj-a-qa",
            "Project A QA Flow",
            ContextKind::Guidance,
            "Sign in as demo@project-a.test and verify checkout.",
        )
        .with_scope(ContextScope::Projects)
        .with_targets([ContextTarget::HumanTrier])
        .with_bound_projects(["project-a"]);

        let suite_steward =
            builtin_backing_suite_steward_context(vec!["hazy-media-suite".to_string()]);

        let all = vec![proj_a_rec, proj_b_rec, proj_a_qa, suite_steward];

        // 1. Project A Videographer sees ONLY proj-a-recording — zero bleed from Project B, QA, or suite steward!
        let a_vid = compose_contexts_for_target_with_profile(
            &all,
            Some("project-a"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::ArtifactProducer,
            None,
            None,
            Some("videographer"),
        );
        let a_vid_ids: Vec<&str> = a_vid.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(a_vid_ids, vec!["proj-a-recording"]);
        assert!(a_vid.prompt_markdown.contains("16:9 dark mode"));
        assert!(!a_vid.prompt_markdown.contains("9:16 mobile portrait"));
        assert!(!a_vid.prompt_markdown.contains("demo@project-a.test"));

        // 2. Sibling producer profile on Project A does NOT get context pinned to `videographer`.
        let a_other_prod = compose_contexts_for_target_with_profile(
            &all,
            Some("project-a"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::ArtifactProducer,
            None,
            None,
            Some("diagram-illustrator"),
        );
        assert!(a_other_prod.active.is_empty());
        assert!(
            a_other_prod
                .skipped
                .iter()
                .any(|s| s.id == "proj-a-recording" && s.reason.starts_with("profile_mismatch"))
        );

        // 3. Project B Human Trier sees ZERO contexts from Project A.
        let b_qa = compose_contexts_for_target_with_profile(
            &all,
            Some("project-b"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::HumanTrier,
            None,
            None,
            Some("human-trier"),
        );
        assert!(b_qa.active.is_empty());

        // 4. Backing project `hazy-media-suite` PM receives `capability-suite-steward` cleanly.
        let suite_pm = compose_contexts_for_target_with_profile(
            &all,
            Some("hazy-media-suite"),
            &[],
            &[],
            &[],
            &[],
            &[],
            CompositionRole::ProjectManager,
            None,
            None,
            None,
        );
        let suite_pm_ids: Vec<&str> = suite_pm.active.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(suite_pm_ids, vec![CAPABILITY_SUITE_STEWARD_CONTEXT_ID]);
        assert!(suite_pm.prompt_markdown.contains("production-history.md"));
    }

    #[test]
    fn context_origin_protects_operator_and_builtin_entries_by_default() {
        assert_eq!(ContextOrigin::default(), ContextOrigin::Operator);
        let op_ctx = ComposableContext::new(
            "direct-to-master",
            "Direct to Master",
            ContextKind::Law,
            "Commit directly to master.",
        );
        assert_eq!(op_ctx.effective_origin(), ContextOrigin::Operator);
        assert!(op_ctx.is_protected_from_agent());

        let agent_ctx = ComposableContext::new("ops-note", "Ops Note", ContextKind::Guidance, "Tip")
            .with_origin(ContextOrigin::Agent);
        assert_eq!(agent_ctx.effective_origin(), ContextOrigin::Agent);
        assert!(!agent_ctx.is_protected_from_agent());

        let builtin_ctx = ComposableContext::new("core", "Core", ContextKind::Guardrail, "Guard")
            .with_builtin(true);
        assert_eq!(builtin_ctx.effective_origin(), ContextOrigin::Builtin);
        assert!(builtin_ctx.is_protected_from_agent());
    }
}
