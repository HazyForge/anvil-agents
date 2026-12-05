use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::{ProjectId, WorkItemId};

pub const LOCAL_WORKER_ID: &str = "local";
pub const DEFAULT_BUILDER_MODEL: &str = "openai-codex/gpt-6.2-sol";
pub const DEFAULT_DESIRED_WORKTREE_LIMIT: u8 = 3;

/// Identifier for the host / worker machine where a workspace or builder thread lives.
///
/// Defaults to `"local"` on the coordinator host and cleanly addresses future remote/edge workers
/// (e.g., `"mac-studio-1"`, `"gpu-box-east"`) without coupling paths to the local filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkerId(String);

impl WorkerId {
    pub fn local() -> Self {
        Self(LOCAL_WORKER_ID.to_string())
    }

    pub fn new(raw: impl Into<String>) -> Self {
        let s = raw.into();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            Self::local()
        } else {
            Self(trimmed.to_string())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_local(&self) -> bool {
        self.0 == LOCAL_WORKER_ID
    }
}

impl Default for WorkerId {
    fn default() -> Self {
        Self::local()
    }
}

impl fmt::Display for WorkerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for WorkerId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for WorkerId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Supported coding builder harnesses behind the universal `WorkerHarnessAdapter` trait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    #[default]
    Pi,
    Codex,
    Claude,
    Agy,
    OpenCode,
}

impl HarnessKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pi" | "pi.dev" | "pi-dev" => Some(Self::Pi),
            "codex" | "codex-cli" => Some(Self::Codex),
            "claude" | "claude-code" | "claude-opus" | "opus" => Some(Self::Claude),
            "agy" | "antigravity" | "antigravity-cli" => Some(Self::Agy),
            "opencode" | "open-code" => Some(Self::OpenCode),
            _ => None,
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::Pi => DEFAULT_BUILDER_MODEL,
            Self::Codex => "gpt-6.2-sol",
            Self::Claude => "claude-opus-5-5",
            Self::Agy => "gemini-4-neon-high",
            Self::OpenCode => "gpt-6.2-sol",
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Worker-addressed workspace location (supports both local paths and future remote worker paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBinding {
    #[serde(default)]
    pub worker_id: WorkerId,
    /// Path string on `worker_id` (not assumed to exist locally unless `worker_id.is_local()`).
    pub path: String,
    #[serde(default)]
    pub verified_git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
}

impl WorkspaceBinding {
    pub fn local(path: impl Into<String>) -> Self {
        Self {
            worker_id: WorkerId::local(),
            path: path.into(),
            verified_git: false,
            default_branch: None,
            git_remote: None,
        }
    }

    pub fn on_worker(worker_id: impl Into<WorkerId>, path: impl Into<String>) -> Self {
        Self {
            worker_id: worker_id.into(),
            path: path.into(),
            verified_git: false,
            default_branch: None,
            git_remote: None,
        }
    }

    pub fn with_git_verified(mut self, verified: bool) -> Self {
        self.verified_git = verified;
        self
    }

    pub fn with_branch(mut self, branch: impl Into<String>) -> Self {
        let b = branch.into();
        if !b.trim().is_empty() {
            self.default_branch = Some(b);
        }
        self
    }

    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        let r = remote.into();
        if !r.trim().is_empty() {
            self.git_remote = Some(r);
        }
        self
    }

    pub fn compact_label(&self) -> String {
        let git_tag = if self.verified_git { " [git]" } else { "" };
        format!("{}:{}{git_tag}", self.worker_id, self.path)
    }
}

/// Lifecycle state for a dedicated acquirable project property managed by the Property Steward.
///
/// - `Missing`: property has not been acquired yet; Property Steward may check/ask when needed.
/// - `Acquired(T)`: property is populated; Property Steward permanently turns off (0 LLM calls).
/// - `Dismissed`: user explicitly told Anvil to stop asking; permanently turns off (0 LLM calls).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum PropertyState<T> {
    #[default]
    Missing,
    Acquired(T),
    Dismissed,
}

impl<T> PropertyState<T> {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub fn is_acquired(&self) -> bool {
        matches!(self, Self::Acquired(_))
    }

    pub fn is_dismissed(&self) -> bool {
        matches!(self, Self::Dismissed)
    }

    /// Returns `true` when the Property Steward should stay permanently silent for this property.
    pub fn is_resolved(&self) -> bool {
        !self.is_missing()
    }

    pub fn as_acquired(&self) -> Option<&T> {
        match self {
            Self::Acquired(v) => Some(v),
            _ => None,
        }
    }

    pub fn state_label(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Acquired(_) => "acquired",
            Self::Dismissed => "dismissed",
        }
    }
}

fn default_builder_model() -> String {
    DEFAULT_BUILDER_MODEL.to_string()
}

fn default_desired_worktree_limit() -> u8 {
    DEFAULT_DESIRED_WORKTREE_LIMIT
}

/// Dedicated structured properties tracked on each project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectProperties {
    #[serde(default)]
    pub git_repo: PropertyState<WorkspaceBinding>,
    #[serde(default)]
    pub preferred_harness: HarnessKind,
    #[serde(default = "default_builder_model")]
    pub preferred_model: String,
    /// When `true`, the Project Floor Agent will not dispatch new prompts to the builder until resumed.
    #[serde(default)]
    pub builder_paused: bool,
    /// Soft desired maximum number of git worktrees (main + linked) the Project Manager aims to stay
    /// at or under. Coordinated by the Project Manager LLM rather than a hard binary error.
    #[serde(default = "default_desired_worktree_limit")]
    pub desired_worktree_limit: u8,
    /// Anti-habit streak: count of soft overrides taken above `desired_worktree_limit` since the repo
    /// last returned at or under budget (resets to `0` once consolidated back `<= desired_worktree_limit`).
    #[serde(default)]
    pub consecutive_worktree_overrides: u8,
    /// Internal rationale recorded if the Project Manager took a rare silent +1 soft override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worktree_override_reason: Option<String>,
}

impl Default for ProjectProperties {
    fn default() -> Self {
        Self {
            git_repo: PropertyState::Missing,
            preferred_harness: HarnessKind::Pi,
            preferred_model: default_builder_model(),
            builder_paused: false,
            desired_worktree_limit: default_desired_worktree_limit(),
            consecutive_worktree_overrides: 0,
            last_worktree_override_reason: None,
        }
    }
}

/// Whether Anvil spawned and controls this thread or discovered it read-only on the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadOwnership {
    Managed,
    External,
}

impl ThreadOwnership {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
        }
    }
}

/// Live execution state of a tracked builder harness thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    #[default]
    Unbound,
    Idle,
    Busy,
    Error,
    External,
}

impl ThreadStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unbound => "unbound",
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Error => "error",
            Self::External => "external",
        }
    }
}

/// Persistent summary & location record for a builder thread (Anvil-managed or external read-only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedThread {
    pub thread_id: String,
    pub project_id: ProjectId,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    /// Harness-native session path or identifier on `worker_id`.
    pub session_ref: String,
    pub model: String,
    pub ownership: ThreadOwnership,
    #[serde(default)]
    pub status: ThreadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    /// Incremental byte/entry cursor so giant session transcripts are never re-read from zero.
    #[serde(default)]
    pub cursor: u64,
    /// Compact rolling summary readable by the Project Floor Agent.
    #[serde(default)]
    pub rolling_summary: String,
    /// Outside Stack work item IDs currently being pursued by this thread.
    #[serde(default)]
    pub active_work_ids: Vec<WorkItemId>,
    pub updated_at: DateTime<Utc>,
}

impl TrackedThread {
    pub fn new_managed(
        thread_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        session_ref: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            project_id: project_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            session_ref: session_ref.into(),
            model: model.into(),
            ownership: ThreadOwnership::Managed,
            status: ThreadStatus::Idle,
            active_tool: None,
            cursor: 0,
            rolling_summary: String::new(),
            active_work_ids: Vec::new(),
            updated_at: Utc::now(),
        }
    }

    pub fn new_external(
        thread_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        session_ref: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            thread_id: thread_id.into(),
            project_id: project_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            session_ref: session_ref.into(),
            model: model.into(),
            ownership: ThreadOwnership::External,
            status: ThreadStatus::External,
            active_tool: None,
            cursor: 0,
            rolling_summary: String::new(),
            active_work_ids: Vec::new(),
            updated_at: Utc::now(),
        }
    }
}

/// Lifecycle state of an explicit 3-party `StackLease` between Project Stack, Project Manager Agent, and Builder Harness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    #[default]
    Active,
    Negotiating,
    WaitingForUser,
    Settled,
    Released,
}

impl LeaseState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Negotiating => "negotiating",
            Self::WaitingForUser => "waiting_for_user",
            Self::Settled => "settled",
            Self::Released => "released",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "negotiating" => Some(Self::Negotiating),
            "waiting_for_user" | "waiting" => Some(Self::WaitingForUser),
            "settled" => Some(Self::Settled),
            "released" => Some(Self::Released),
            _ => None,
        }
    }

    /// True while a lease is still open on the floor (`Active`, `Negotiating`, or `WaitingForUser`).
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Active | Self::Negotiating | Self::WaitingForUser)
    }

    /// True when automated background ticks/checkpoints must NOT auto-dispatch work.
    pub fn blocks_auto_dispatch(&self) -> bool {
        matches!(self, Self::WaitingForUser)
    }
}

/// Explicit brokered ownership contract over 1..N Outside Stack items for a single builder thread.
///
/// Strictly at most ONE open `StackLease` exists per project at a time (stack integrity over parallelization).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackLease {
    pub lease_id: String,
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    pub stack_revision: u64,
    #[serde(default)]
    pub claimed_work_ids: Vec<WorkItemId>,
    #[serde(default)]
    pub state: LeaseState,
    #[serde(default)]
    pub negotiation_round: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl StackLease {
    pub fn new(
        lease_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        thread_id: impl Into<String>,
        worker_id: impl Into<WorkerId>,
        harness_kind: HarnessKind,
        stack_revision: u64,
        claimed_work_ids: Vec<WorkItemId>,
    ) -> Self {
        let now = Utc::now();
        Self {
            lease_id: lease_id.into(),
            project_id: project_id.into(),
            thread_id: thread_id.into(),
            worker_id: worker_id.into(),
            harness_kind,
            stack_revision,
            claimed_work_ids,
            state: LeaseState::Active,
            negotiation_round: 0,
            baseline_git_head: None,
            note: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn claims_item(&self, work_id: &WorkItemId) -> bool {
        self.claimed_work_ids.iter().any(|w| w == work_id)
    }

    pub fn transition(&mut self, state: LeaseState, note: Option<String>) {
        self.state = state;
        self.note = note;
        self.updated_at = Utc::now();
    }
}

/// Input payload for durably appending one verbatim record emitted by a builder harness (`pi`, `codex`, `claude`, `agy`, `opencode`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewHarnessEvent {
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    pub event_type: String,
    pub summary: String,
    /// Full verbatim JSON line emitted by the harness subprocess.
    pub raw_json: String,
}

/// Persisted append-only record of everything a builder harness emitted during execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessEventRecord {
    pub seq: u64,
    pub project_id: ProjectId,
    pub thread_id: String,
    #[serde(default)]
    pub worker_id: WorkerId,
    #[serde(default)]
    pub harness_kind: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    pub event_type: String,
    pub summary: String,
    pub raw_json: String,
    pub timestamp: DateTime<Utc>,
}

