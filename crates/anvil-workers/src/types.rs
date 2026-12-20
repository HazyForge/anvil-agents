use anvil_projects::{EffectiveLaunchPermissions, HarnessKind, ProjectId, WorkerId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How the Project Floor Agent delivers work or redirection to a builder harness thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchMode {
    /// Start a turn immediately when the builder is idle.
    Prompt,
    /// Queue a follow-up that runs only after the builder naturally settles (zero mid-turn disturbance).
    FollowUp,
    /// Interrupt/redirect the active run after the current tool completes (use only on cancel/conflict).
    Steer,
}

impl DispatchMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::FollowUp => "follow_up",
            Self::Steer => "steer",
        }
    }
}

/// One selectable option inside a live mid-turn user-input request from a builder harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderQuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

/// One structured question emitted by a paused builder harness (`codex`, `claude`, `pi`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderQuestionItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<BuilderQuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default = "default_builder_allow_other")]
    pub allow_other: bool,
    #[serde(default)]
    pub is_secret: bool,
}

fn default_builder_allow_other() -> bool {
    true
}

/// One answered question passed back to a waiting builder harness subprocess.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderQuestionAnswer {
    pub question_id: String,
    #[serde(default)]
    pub answers: Vec<String>,
}

/// Resolution written back to a paused builder harness waiting for interactive user input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BuilderUserInputResolution {
    Answered {
        answers: Vec<BuilderQuestionAnswer>,
    },
    Cancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Harness-agnostic canonical stream of builder activity emitted at zero LLM cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CanonicalThreadEvent {
    ThreadStarted {
        project_id: ProjectId,
        thread_id: String,
        worker_id: WorkerId,
        harness_kind: HarnessKind,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_model: Option<String>,
        session_ref: String,
    },
    TurnStarted {
        project_id: ProjectId,
        thread_id: String,
    },
    ToolStarted {
        project_id: ProjectId,
        thread_id: String,
        tool_call_id: String,
        tool_name: String,
        args_summary: String,
    },
    ToolFinished {
        project_id: ProjectId,
        thread_id: String,
        tool_call_id: String,
        tool_name: String,
        is_error: bool,
        result_summary: String,
    },
    /// Emitted by harnesses that expose native plan/todo updates (e.g. Codex `update_plan`, Claude `TodoWrite`).
    PlanUpdated {
        project_id: ProjectId,
        thread_id: String,
        items: Vec<String>,
    },
    /// Reasoning / thinking summary emitted by a builder harness (`ANV-14`).
    ReasoningUpdated {
        project_id: ProjectId,
        thread_id: String,
        summary: String,
        #[serde(default)]
        is_final: bool,
    },
    AssistantMessage {
        project_id: ProjectId,
        thread_id: String,
        text: String,
    },
    QueueUpdated {
        project_id: ProjectId,
        thread_id: String,
        steering_count: usize,
        follow_up_count: usize,
    },
    AgentSettled {
        project_id: ProjectId,
        thread_id: String,
        aborted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_assistant_text: Option<String>,
    },
    /// Incremental token usage reported by a builder harness turn/message (always positive delta, never cumulative).
    TokenUsageReported {
        project_id: ProjectId,
        thread_id: String,
        #[serde(default)]
        worker_id: WorkerId,
        #[serde(default)]
        harness_kind: HarnessKind,
        #[serde(default)]
        model: String,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cached_input_tokens: u64,
    },
    /// Emitted when a builder harness pauses mid-turn awaiting structured user/PM input
    /// (e.g. Codex `item/tool/requestUserInput`, Claude `AskUserQuestion`, Pi `extension_ui_request`).
    UserInputRequested {
        project_id: ProjectId,
        thread_id: String,
        worker_id: WorkerId,
        harness_kind: HarnessKind,
        request_id: String,
        title: String,
        questions: Vec<BuilderQuestionItem>,
    },
    /// Emitted when a pending builder user-input request is answered or cancelled.
    UserInputResolved {
        project_id: ProjectId,
        thread_id: String,
        request_id: String,
        cancelled: bool,
    },
    /// Emitted when an active builder turn enters provider retry/backoff (e.g. HTTP 429 or model at capacity; ANV-33).
    ProviderBackoff {
        project_id: ProjectId,
        thread_id: String,
        backoff: anvil_projects::ProviderBackoffState,
    },
    /// Emitted when an active builder turn resumes work after a provider backoff delay (ANV-33).
    ProviderBackoffCleared {
        project_id: ProjectId,
        thread_id: String,
    },
    Error {
        project_id: ProjectId,
        thread_id: String,
        message: String,
    },
}

impl CanonicalThreadEvent {
    pub fn project_id(&self) -> &ProjectId {
        match self {
            Self::ThreadStarted { project_id, .. }
            | Self::TurnStarted { project_id, .. }
            | Self::ToolStarted { project_id, .. }
            | Self::ToolFinished { project_id, .. }
            | Self::PlanUpdated { project_id, .. }
            | Self::ReasoningUpdated { project_id, .. }
            | Self::AssistantMessage { project_id, .. }
            | Self::QueueUpdated { project_id, .. }
            | Self::AgentSettled { project_id, .. }
            | Self::TokenUsageReported { project_id, .. }
            | Self::UserInputRequested { project_id, .. }
            | Self::UserInputResolved { project_id, .. }
            | Self::ProviderBackoff { project_id, .. }
            | Self::ProviderBackoffCleared { project_id, .. }
            | Self::Error { project_id, .. } => project_id,
        }
    }
}

/// Compact runtime state of an active managed builder thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSnapshot {
    pub project_id: ProjectId,
    pub thread_id: String,
    pub worker_id: WorkerId,
    pub harness_kind: HarnessKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_permissions: Option<EffectiveLaunchPermissions>,
    pub session_ref: String,
    pub is_busy: bool,
    /// Active turn ID reported by the executing worker while a turn is in-flight (`ANV-30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    /// Active provider retry/backoff metadata when waiting on rate-limit/capacity retry (`ANV-33`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_backoff: Option<anvil_projects::ProviderBackoffState>,
    /// Live dual-harness state when `harness_kind == HarnessKind::Master`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_state: Option<anvil_projects::PairedHarnessState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    pub pending_steering: usize,
    pub pending_follow_up: usize,
    pub tool_calls_since_start: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub rolling_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reasoning_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_assistant_text: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Read-only summary of an external harness session discovered on a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSessionSummary {
    pub session_id: String,
    pub session_ref: String,
    pub worker_id: WorkerId,
    pub harness_kind: HarnessKind,
    pub cwd: String,
    pub model: String,
    pub cursor: u64,
    pub summary: String,
    pub recent_turns: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

/// Result of inspecting a candidate workspace directory on a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCheckResult {
    pub exists: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_remote: Option<String>,
}

/// Live snapshot of one git worktree belonging to a project's repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    pub is_main: bool,
    pub is_active_workspace: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_prunable: bool,
    pub dirty_count: usize,
    #[serde(default)]
    pub ahead_of_target: usize,
    #[serde(default)]
    pub behind_target: usize,
    #[serde(default)]
    pub touched_areas: Vec<String>,
}

/// Result returned when removing a linked git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedWorktreeResult {
    pub main_worktree_path: String,
    pub was_active_workspace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_branch: Option<String>,
    pub branch_deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_delete_note: Option<String>,
}

/// Real git and filesystem evidence gathered directly from a bound workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEvidence {
    pub workspace_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    pub status_short: String,
    pub diff_stat: String,
    pub changed_files: Vec<String>,
    pub recent_commits: Vec<String>,
    #[serde(default)]
    pub worktrees: Vec<WorktreeInfo>,
}

/// Verbatim structured record emitted by a builder harness subprocess (stored 100% durably).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawHarnessEmit {
    pub project_id: ProjectId,
    pub thread_id: String,
    pub worker_id: WorkerId,
    pub harness_kind: HarnessKind,
    pub event_type: String,
    pub summary: String,
    pub raw_json: String,
}

/// Request specification for one ephemeral, isolated, read-only Specialist Agent run
/// executed on a native worker harness (`codex`, `claude`, `agy`, `pi`, `master`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EphemeralHarnessRunSpec {
    pub model: String,
    pub prompt: String,
    #[serde(default)]
    pub allow_web_research: bool,
    #[serde(default)]
    pub allow_browseros: bool,
    #[serde(default)]
    pub allow_shell: bool,
    #[serde(default = "default_ephemeral_specialist_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_ephemeral_specialist_timeout_secs() -> u64 {
    180
}

/// Output & token telemetry returned by one ephemeral Specialist Agent harness execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EphemeralHarnessRunOutput {
    pub final_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}
