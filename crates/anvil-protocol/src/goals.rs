use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Whether a Global Goal aims for a finite milestone or is an ongoing evergreen objective.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalGoalKind {
    /// Finite objective with concrete completion criteria that can be marked `achieved`.
    #[default]
    Milestone,
    /// Ongoing / recurring objective (e.g. random code/docs/test audits, hygiene, research)
    /// that stays active across quota windows whenever the cluster is idle.
    Evergreen,
}

impl GlobalGoalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Milestone => "milestone",
            Self::Evergreen => "evergreen",
        }
    }
}

/// Lifecycle state of a Global Goal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalGoalStatus {
    #[default]
    Active,
    Paused,
    Achieved,
    Archived,
}

impl GlobalGoalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Achieved => "achieved",
            Self::Archived => "archived",
        }
    }
}

/// How the Goal Director executes a planned work slice for a Global Goal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAutonomyMode {
    /// Announce the planned work in chat & UI and wait `veto_window_secs` (default 5 min)
    /// before auto-dispatching unless the user stops it (or clicks Run Now).
    #[default]
    PreFlightVeto,
    /// Announce the proposal in chat & UI and wait for explicit user approval (Run Now).
    ProposeOnly,
    /// Dispatch immediately onto the project's Docking Pad and post a concise chat notice.
    Immediate,
}

impl GoalAutonomyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreFlightVeto => "pre_flight_veto",
            Self::ProposeOnly => "propose_only",
            Self::Immediate => "immediate",
        }
    }
}

/// One chronological progress/audit entry attached to a Global Goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalProgressNoteDto {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    /// `"planned"`, `"dispatched"`, `"completed"`, `"failed"`, `"vetoed"`, `"skipped"`, `"reflection"`, or `"status_changed"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub summary: String,
}

/// Cross-project Global Goal that supersedes individual project stacks and guides
/// idle-time / expiring-quota work selected by the Goal Director.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalGoalDto {
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: GlobalGoalKind,
    #[serde(default)]
    pub status: GlobalGoalStatus,
    /// Higher priority goals are preferred first by the Goal Director (default 10).
    #[serde(default = "default_goal_priority")]
    pub priority: i32,
    /// Optional target project IDs (empty or `["*"]` means any tracked project).
    #[serde(default)]
    pub target_projects: Vec<String>,
    /// Optional project IDs excluded when targeting all projects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    /// Optional preferred subscription providers (e.g. `"anthropic-claude"`, `"openai-codex"`, `"google-ai-ultra"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_providers: Vec<String>,
    /// Optional preferred coding harnesses (e.g. `"claude"`, `"codex"`, `"agy"`, `"pi"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_harnesses: Vec<String>,
    /// Autonomy mode when the Goal Director picks this goal (default `PreFlightVeto`).
    #[serde(default)]
    pub autonomy: GoalAutonomyMode,
    /// Minimum cooldown in seconds between dispatches for this goal (default 1800s / 30m).
    #[serde(default = "default_goal_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dispatched_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub dispatch_count: u64,
    #[serde(default)]
    pub completed_count: u64,
    #[serde(default)]
    pub vetoed_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress_notes: Vec<GoalProgressNoteDto>,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

fn default_goal_priority() -> i32 {
    10
}

fn default_goal_cooldown_secs() -> u64 {
    1800
}

impl GlobalGoalDto {
    pub fn applies_to_project(&self, project_id: &str) -> bool {
        if self
            .excluded_projects
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(project_id))
        {
            return false;
        }
        if self.target_projects.is_empty()
            || self.target_projects.iter().any(|p| p.trim() == "*")
        {
            return true;
        }
        self.target_projects
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(project_id))
    }

    pub fn push_note(&mut self, note: GoalProgressNoteDto) {
        self.progress_notes.push(note);
        if self.progress_notes.len() > 25 {
            let overflow = self.progress_notes.len() - 25;
            self.progress_notes.drain(0..overflow);
        }
    }
}

/// Lifecycle state of one Goal Director planned/staged/dispatched work slice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalDispatchStatus {
    /// Announced to chat/UI with a live veto countdown (`execute_at`); auto-dispatches unless stopped.
    #[default]
    PendingVeto,
    /// Announced to chat/UI (`propose_only` goal); waits for explicit user "Run Now" or "Cancel".
    AwaitingApproval,
    /// Sent as a `ProjectSignalPacket` to the target project's Docking Pad.
    Dispatched,
    /// Underlying project work item completed successfully.
    Completed,
    /// Dispatch or underlying project work item failed.
    Failed,
    /// Explicitly stopped/vetoed by the user during pre-flight or approval.
    Vetoed,
    /// Skipped cleanly at execution time because the target project became busy or quota dropped below reserve.
    Skipped,
}

impl GoalDispatchStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingVeto => "pending_veto",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Dispatched => "dispatched",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Vetoed => "vetoed",
            Self::Skipped => "skipped",
        }
    }

    pub const fn is_pending(self) -> bool {
        matches!(self, Self::PendingVeto | Self::AwaitingApproval)
    }

    pub const fn is_active_or_pending(self) -> bool {
        matches!(
            self,
            Self::PendingVeto | Self::AwaitingApproval | Self::Dispatched
        )
    }
}

/// One planned, staged, or executed work slice created by the Goal Director.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalDispatchDto {
    pub id: String,
    pub goal_id: String,
    pub goal_title: String,
    pub project_id: String,
    pub title: String,
    pub prompt: String,
    /// Subscription provider whose headroom motivated this dispatch (e.g. `"anthropic-claude"`).
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// Hard harness pinned on the dispatched project packet (`"claude"`, `"codex"`, `"agy"`, `"pi"`).
    pub required_harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    /// Concise Goal Director reasoning explaining why this provider, goal, and task were chosen.
    pub rationale: String,
    #[serde(default)]
    pub status: GoalDispatchStatus,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent_at_plan: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_after_secs_at_plan: Option<u64>,
}

/// Inline interactive chat card emitted when the Goal Director stages a pre-flight dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDispatchNoticeDto {
    pub dispatch_id: String,
    pub goal_id: String,
    pub goal_title: String,
    pub project_id: String,
    pub title: String,
    pub provider: String,
    pub required_harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    pub rationale: String,
    pub status: GoalDispatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_countdown_label: Option<String>,
}

/// Durable configuration & pacing policy for the Goal Director autopilot loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalDirectorConfigDto {
    /// Master switch for automatic idle-time Goal Director evaluations (default: true).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Pre-flight veto countdown in seconds after announcing a planned run (default: 300s / 5 min).
    #[serde(default = "default_veto_window_secs")]
    pub veto_window_secs: u64,
    /// Baseline cadence in seconds between automatic Goal Director evaluations (default: 900s / 15 min).
    #[serde(default = "default_eval_interval_secs")]
    pub evaluation_interval_secs: u64,
    /// Seconds of cluster/user idle time before automatic sweeps consider the system idle (default: 300s / 5 min).
    #[serde(default = "default_idle_grace_secs")]
    pub idle_grace_secs: u64,
    /// Never dispatch onto a provider whose active window is below this remaining % (default: 20%).
    #[serde(default = "default_reserve_floor_percent")]
    pub reserve_floor_percent: f64,
    /// Max concurrent active or pending Goal Director dispatches cluster-wide (default: 1).
    #[serde(default = "default_max_concurrent_goal_runs")]
    pub max_concurrent_goal_runs: u32,
    /// Whether the Goal Director may target projects that already have active user work (default: false).
    #[serde(default)]
    pub allow_busy_projects: bool,
    /// Days of daily provider/model usage history retained in SQLite (default: 30).
    #[serde(default = "default_usage_retention_days")]
    pub daily_usage_retention_days: u32,
    /// Next scheduled automatic evaluation timestamp (may be dynamically tuned by Goal Director).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_evaluation_at: Option<DateTime<Utc>>,
    /// Timestamp of the last completed Goal Director evaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_evaluation_at: Option<DateTime<Utc>>,
    /// Short human-readable summary of the Goal Director's latest decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_decision_summary: Option<String>,
}

fn default_true() -> bool {
    true
}
fn default_veto_window_secs() -> u64 {
    300
}
fn default_eval_interval_secs() -> u64 {
    900
}
fn default_idle_grace_secs() -> u64 {
    300
}
fn default_reserve_floor_percent() -> f64 {
    20.0
}
fn default_max_concurrent_goal_runs() -> u32 {
    1
}
fn default_usage_retention_days() -> u32 {
    30
}

impl Default for GoalDirectorConfigDto {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            veto_window_secs: default_veto_window_secs(),
            evaluation_interval_secs: default_eval_interval_secs(),
            idle_grace_secs: default_idle_grace_secs(),
            reserve_floor_percent: default_reserve_floor_percent(),
            max_concurrent_goal_runs: default_max_concurrent_goal_runs(),
            allow_busy_projects: false,
            daily_usage_retention_days: default_usage_retention_days(),
            next_evaluation_at: None,
            last_evaluation_at: None,
            last_decision_summary: None,
        }
    }
}

impl GoalDirectorConfigDto {
    pub fn clamped(mut self) -> Self {
        self.veto_window_secs = self.veto_window_secs.clamp(15, 3600);
        self.evaluation_interval_secs = self.evaluation_interval_secs.clamp(60, 14_400);
        self.idle_grace_secs = self.idle_grace_secs.clamp(0, 7200);
        self.reserve_floor_percent = self.reserve_floor_percent.clamp(5.0, 80.0);
        self.max_concurrent_goal_runs = self.max_concurrent_goal_runs.clamp(1, 6);
        self.daily_usage_retention_days = self.daily_usage_retention_days.clamp(7, 90);
        self
    }
}

/// Daily rollup of observed subscription quota burn for one `(date, provider, window_id)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyProviderUsageDto {
    pub date: String,
    pub provider: String,
    pub window_id: String,
    pub window_kind: String,
    pub samples_count: u32,
    pub min_remaining_percent: f64,
    pub max_remaining_percent: f64,
    pub latest_remaining_percent: f64,
    /// Sum of observed negative steps in `remaining_percent` on this UTC day (ignoring resets).
    pub estimated_used_delta_percent: f64,
    pub resets_detected: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_reset_after_secs: Option<u64>,
}

/// Daily rollup of actual model runs & token consumption across builders and control-plane AI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyModelUsageDto {
    pub date: String,
    pub provider: String,
    pub harness: String,
    pub model: String,
    pub runs_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

/// Live quota + historical daily burn pace projection for one subscription provider window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderPaceInsightDto {
    pub provider: String,
    pub display_name: String,
    #[serde(default)]
    pub harnesses: Vec<String>,
    pub window_id: String,
    pub window_label: String,
    pub window_kind: String,
    pub remaining_percent: f64,
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_after_secs: Option<u64>,
    pub today_burn_percent: f64,
    pub avg_daily_burn_percent_7d: f64,
    /// Estimated remaining % that will expire unused at reset if recent daily burn pace continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_unspent_at_reset_percent: Option<f64>,
    pub above_reserve_floor: bool,
}

/// Complete daily usage & quota pace snapshot fed to the Goal Director AI and UI dashboards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyUsageAnalyticsDto {
    pub generated_at: DateTime<Utc>,
    pub days: u32,
    #[serde(default)]
    pub pace_insights: Vec<ProviderPaceInsightDto>,
    #[serde(default)]
    pub provider_daily: Vec<DailyProviderUsageDto>,
    #[serde(default)]
    pub model_daily: Vec<DailyModelUsageDto>,
}

/// Unified overview returned by `GetGoalDirectorOverview` for Studio, Desktop, CLI, and Goal Director.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalDirectorOverviewDto {
    pub config: GoalDirectorConfigDto,
    #[serde(default)]
    pub goals: Vec<GlobalGoalDto>,
    #[serde(default)]
    pub dispatches: Vec<GoalDispatchDto>,
    pub analytics: DailyUsageAnalyticsDto,
    pub cluster_idle: bool,
    pub idle_secs: u64,
    pub active_builders_count: usize,
}
