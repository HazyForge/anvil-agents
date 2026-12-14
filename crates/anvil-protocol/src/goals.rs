use std::collections::BTreeMap;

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
    /// Editable soft priority allocation shares per project ID (0..=100, normalized proportionally).
    ///
    /// Soft guidance ONLY — never a hard cap or block. Tells the Goal Director how to prioritize
    /// expiring/resetting quota across projects while ensuring lower-percentage projects still get turns.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_quota_shares: BTreeMap<String, f64>,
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
            project_quota_shares: BTreeMap::new(),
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
        self.project_quota_shares = sanitize_project_quota_shares(&self.project_quota_shares);
        self
    }
}

/// Sanitize and clamp raw `project_id -> percentage` soft share entries (`0.0..=100.0`, 1 decimal).
pub fn sanitize_project_quota_shares(raw: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
    let mut cleaned = BTreeMap::new();
    for (k, v) in raw {
        let key = k.trim().to_ascii_lowercase();
        if key.is_empty() || !v.is_finite() {
            continue;
        }
        let clamped = (v.clamp(0.0, 100.0) * 10.0).round() / 10.0;
        cleaned.insert(key, clamped);
    }
    cleaned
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
    /// Whether `remaining_percent` is a live provider-reported percentage (`true`) vs. an active
    /// unmetered external-harness allowance (`false`).
    #[serde(default = "default_true")]
    pub metered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_after_secs: Option<u64>,
    pub today_burn_percent: f64,
    pub avg_daily_burn_percent_7d: f64,
    /// Estimated remaining % that will expire unused at reset if recent daily burn pace continues.
    /// Computed ONLY for metered weekly resetting windows — never for 5-hour burst/rate-limit windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_unspent_at_reset_percent: Option<f64>,
    pub above_reserve_floor: bool,
}

impl ProviderPaceInsightDto {
    pub fn is_weekly_reset_window(&self) -> bool {
        crate::is_weekly_quota_window_kind(&self.window_kind)
    }

    pub fn is_short_burst_window(&self) -> bool {
        crate::is_short_burst_quota_window_kind(&self.window_kind)
            || crate::is_short_burst_quota_window_id(&self.window_id)
    }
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

/// Input metrics for one tracked project when computing soft quota-share priority insights.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectQuotaAllocationInput {
    pub project_id: String,
    pub project_name: String,
    /// Non-vetoed/non-skipped Goal Director dispatches in the lookback window.
    pub recent_goal_dispatches: u64,
    /// Total builder + control-plane runs attributed to this project in the lookback window.
    pub recent_project_runs: u64,
    /// Total input + output tokens attributed to this project in the lookback window.
    pub recent_project_tokens: u64,
    /// Timestamp of the project's most recent non-vetoed Goal Director dispatch (if any).
    pub last_goal_dispatch_at: Option<DateTime<Utc>>,
}

/// Live soft quota-priority allocation & anti-starvation insight for one project.
///
/// Always soft guidance (never a hard limit): higher positive `deficit_percent` and lower
/// `priority_rank` (`1` = highest next priority) guide the Goal Director when picking which
/// idle project receives expiring/resetting subscription quota, while allowing smooth fallback
/// to any other eligible project so paid quota is never wasted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectQuotaAllocationInsightDto {
    pub project_id: String,
    pub project_name: String,
    /// Explicit soft share % configured by the user (or `None` when inheriting fair default split).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_share_percent: Option<f64>,
    /// Effective normalized soft target % across all tracked projects (sums to 100%).
    pub effective_target_percent: f64,
    /// Goal Director dispatches for this project in the lookback window (excluding vetoed/skipped).
    pub recent_goal_dispatches: u64,
    /// Observed % share of recent Goal Director dispatches in the lookback window.
    pub actual_goal_share_percent: f64,
    /// Builder + control-plane runs attributed to this project in the lookback window.
    pub recent_project_runs: u64,
    /// Builder + control-plane tokens attributed to this project in the lookback window.
    pub recent_project_tokens: u64,
    /// Observed % share of total recent project token/run activity across tracked projects.
    pub actual_usage_share_percent: f64,
    /// `effective_target_percent - actual_goal_share_percent` (positive = due for priority; negative = ahead, still eligible).
    pub deficit_percent: f64,
    /// Hours since the project's last Goal Director dispatch (`None` = never dispatched by Goal Director).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours_since_last_goal_dispatch: Option<f64>,
    /// Soft priority rank (`1` = highest next priority, combining target deficit + anti-starvation).
    pub priority_rank: usize,
}

/// Canonical soft quota allocation & anti-starvation ranker shared by Goal Director, UI, and CLI.
pub fn compute_project_quota_allocations(
    projects: &[ProjectQuotaAllocationInput],
    configured_shares: &BTreeMap<String, f64>,
    now: DateTime<Utc>,
) -> Vec<ProjectQuotaAllocationInsightDto> {
    if projects.is_empty() {
        return Vec::new();
    }

    let sanitized = sanitize_project_quota_shares(configured_shares);
    let n = projects.len();

    let configured_vec: Vec<Option<f64>> = projects
        .iter()
        .map(|p| sanitized.get(&p.project_id.trim().to_ascii_lowercase()).copied())
        .collect();

    let unconfigured_count = configured_vec.iter().filter(|v| v.is_none()).count();
    let configured_sum: f64 = configured_vec.iter().flatten().sum();

    let raw_weights: Vec<f64> = if unconfigured_count == n {
        // No overrides configured -> equal soft split.
        vec![100.0 / (n as f64); n]
    } else if unconfigured_count == 0 {
        if configured_sum > 0.0 {
            configured_vec.iter().map(|v| v.unwrap_or(0.0)).collect()
        } else {
            vec![100.0 / (n as f64); n]
        }
    } else if configured_sum < 100.0 {
        // Explicit overrides total < 100% -> split remaining headroom evenly across unconfigured projects.
        let rem = (100.0 - configured_sum) / (unconfigured_count as f64);
        configured_vec.iter().map(|v| v.unwrap_or(rem)).collect()
    } else {
        // Explicit overrides already >= 100% -> give unconfigured projects a fair equal baseline
        // and renormalize proportionally so newly added projects are never silently starved at 0%.
        let fair_baseline = 100.0 / (n as f64);
        configured_vec
            .iter()
            .map(|v| v.unwrap_or(fair_baseline))
            .collect()
    };

    let weight_sum: f64 = raw_weights.iter().sum();
    let mut effective_targets: Vec<f64> = if weight_sum > 0.0 {
        raw_weights
            .iter()
            .map(|w| ((*w / weight_sum) * 1000.0).round() / 10.0)
            .collect()
    } else {
        vec![((1000.0 / (n as f64)).round()) / 10.0; n]
    };

    // Absorb tiny 0.1 rounding residue onto the largest positive target so displayed targets sum to 100.0%.
    let rounded_sum: f64 = effective_targets.iter().sum();
    let residue = ((100.0 - rounded_sum) * 10.0).round() / 10.0;
    if residue.abs() >= 0.05 && residue.abs() <= 1.0 {
        if let Some((idx, _)) = effective_targets
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0.0)
            .max_by(|a, b| a.1.total_cmp(b.1))
        {
            effective_targets[idx] =
                (((effective_targets[idx] + residue).max(0.0)) * 10.0).round() / 10.0;
        }
    }

    let total_goal_dispatches: u64 = projects.iter().map(|p| p.recent_goal_dispatches).sum();
    let total_project_tokens: u64 = projects.iter().map(|p| p.recent_project_tokens).sum();
    let total_project_runs: u64 = projects.iter().map(|p| p.recent_project_runs).sum();

    let mut scored: Vec<(f64, ProjectQuotaAllocationInsightDto)> = projects
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let effective_target = effective_targets[idx];
            let actual_goal_share = if total_goal_dispatches > 0 {
                (((p.recent_goal_dispatches as f64 / total_goal_dispatches as f64) * 1000.0).round())
                    / 10.0
            } else {
                0.0
            };
            let actual_usage_share = if total_project_tokens > 0 {
                (((p.recent_project_tokens as f64 / total_project_tokens as f64) * 1000.0).round())
                    / 10.0
            } else if total_project_runs > 0 {
                (((p.recent_project_runs as f64 / total_project_runs as f64) * 1000.0).round())
                    / 10.0
            } else {
                0.0
            };
            let deficit = ((effective_target - actual_goal_share) * 10.0).round() / 10.0;
            let hours_since = p.last_goal_dispatch_at.map(|ts| {
                let hrs = (now.signed_duration_since(ts).num_seconds().max(0) as f64) / 3600.0;
                (hrs * 10.0).round() / 10.0
            });

            // Gentle anti-starvation boost ensures smaller-share projects still rotate in rather
            // than getting starved forever, while 0%-configured projects rank last as soft fallback.
            let rank_score = if effective_target <= 0.0 {
                deficit - 100.0
            } else {
                let starvation_boost = if p.recent_goal_dispatches == 0 && total_goal_dispatches >= 2 {
                    (total_goal_dispatches as f64 * 2.5).min(15.0)
                } else if let Some(h) = hours_since
                    && h > 24.0
                {
                    ((h - 24.0) / 12.0).min(12.0)
                } else {
                    0.0
                };
                deficit + starvation_boost
            };

            (
                rank_score,
                ProjectQuotaAllocationInsightDto {
                    project_id: p.project_id.clone(),
                    project_name: p.project_name.clone(),
                    configured_share_percent: configured_vec[idx],
                    effective_target_percent: effective_target,
                    recent_goal_dispatches: p.recent_goal_dispatches,
                    actual_goal_share_percent: actual_goal_share,
                    recent_project_runs: p.recent_project_runs,
                    recent_project_tokens: p.recent_project_tokens,
                    actual_usage_share_percent: actual_usage_share,
                    deficit_percent: deficit,
                    hours_since_last_goal_dispatch: hours_since,
                    priority_rank: 0,
                },
            )
        })
        .collect();

    // Sort descending by soft rank score, then effective target %, then project_id for stability.
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| {
                b.1.effective_target_percent
                    .total_cmp(&a.1.effective_target_percent)
            })
            .then_with(|| a.1.project_id.cmp(&b.1.project_id))
    });

    scored
        .into_iter()
        .enumerate()
        .map(|(i, (_, mut insight))| {
            insight.priority_rank = i + 1;
            insight
        })
        .collect()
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
    /// Per-project soft quota-priority shares, observed recent shares, and anti-starvation ranks.
    #[serde(default)]
    pub project_allocations: Vec<ProjectQuotaAllocationInsightDto>,
    pub cluster_idle: bool,
    pub idle_secs: u64,
    pub active_builders_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    fn proj(id: &str, goal_runs: u64, last_hours_ago: Option<i64>, now: DateTime<Utc>) -> ProjectQuotaAllocationInput {
        ProjectQuotaAllocationInput {
            project_id: id.to_string(),
            project_name: id.to_string(),
            recent_goal_dispatches: goal_runs,
            recent_project_runs: goal_runs,
            recent_project_tokens: goal_runs * 1000,
            last_goal_dispatch_at: last_hours_ago.map(|h| now - ChronoDuration::hours(h)),
        }
    }

    #[test]
    fn equal_split_when_no_shares_configured() {
        let now = Utc::now();
        let inputs = vec![
            proj("hazy-trade", 0, None, now),
            proj("scout", 0, None, now),
            proj("anvil-agents", 0, None, now),
            proj("wishlist", 0, None, now),
        ];
        let out = compute_project_quota_allocations(&inputs, &BTreeMap::new(), now);
        assert_eq!(out.len(), 4);
        for item in &out {
            assert_eq!(item.configured_share_percent, None);
            assert!((item.effective_target_percent - 25.0).abs() < 0.01);
        }
    }

    #[test]
    fn weighted_shares_prioritize_higher_percent_without_starving_smaller_projects() {
        let now = Utc::now();
        let shares = BTreeMap::from([
            ("hazy-trade".to_string(), 40.0),
            ("anvil-agents".to_string(), 30.0),
            ("scout".to_string(), 20.0),
            ("wishlist".to_string(), 10.0),
        ]);

        // Cold start: highest target ranks #1.
        let mut counts = [0u64; 4];
        let ids = ["hazy-trade", "anvil-agents", "scout", "wishlist"];
        let mut last_seen: [Option<i64>; 4] = [None; 4];

        // Simulate 10 consecutive soft-priority dispatches.
        for step in 0..10 {
            let inputs: Vec<_> = ids
                .iter()
                .enumerate()
                .map(|(i, id)| proj(id, counts[i], last_seen[i], now))
                .collect();
            let ranked = compute_project_quota_allocations(&inputs, &shares, now);
            let winner = &ranked[0].project_id;
            let idx = ids.iter().position(|id| id == winner).unwrap();
            counts[idx] += 1;
            last_seen[idx] = Some(0);
            for (j, slot) in last_seen.iter_mut().enumerate() {
                if j != idx
                    && let Some(h) = slot.as_mut()
                {
                    *h += 1;
                }
            }
            if step == 3 {
                // Every single project — including the 10% project — must have had a turn within 4 runs.
                assert_eq!(counts, [1, 1, 1, 1], "small project must not starve");
            }
        }
        assert_eq!(counts, [4, 3, 2, 1], "10-run distribution should match 40/30/20/10");
    }

    #[test]
    fn partial_and_over_100_overrides_normalize_cleanly_without_zeroing_new_projects() {
        let now = Utc::now();
        let inputs = vec![
            proj("hazy-trade", 0, None, now),
            proj("anvil-agents", 0, None, now),
            proj("scout", 0, None, now),
            proj("wishlist", 0, None, now),
        ];

        // Partial override < 100%: remaining 60% split equally among 3 others (20% each).
        let partial = BTreeMap::from([("hazy-trade".to_string(), 40.0)]);
        let out_partial = compute_project_quota_allocations(&inputs, &partial, now);
        let ht = out_partial.iter().find(|p| p.project_id == "hazy-trade").unwrap();
        let wl = out_partial.iter().find(|p| p.project_id == "wishlist").unwrap();
        assert!((ht.effective_target_percent - 40.0).abs() < 0.01);
        assert!((wl.effective_target_percent - 20.0).abs() < 0.01);

        // Existing overrides already total 100%, then a 4th project ("wishlist") is added:
        // wishlist should still get a non-zero fair baseline rather than 0%.
        let full_three = BTreeMap::from([
            ("hazy-trade".to_string(), 50.0),
            ("anvil-agents".to_string(), 30.0),
            ("scout".to_string(), 20.0),
        ]);
        let out_four = compute_project_quota_allocations(&inputs, &full_three, now);
        let wl2 = out_four.iter().find(|p| p.project_id == "wishlist").unwrap();
        assert!(wl2.effective_target_percent > 15.0);
        let total: f64 = out_four.iter().map(|p| p.effective_target_percent).sum();
        assert!((total - 100.0).abs() <= 0.15);
    }

    #[test]
    fn zero_share_ranks_last_as_soft_fallback() {
        let now = Utc::now();
        let shares = BTreeMap::from([
            ("hazy-trade".to_string(), 100.0),
            ("wishlist".to_string(), 0.0),
        ]);
        let inputs = vec![
            proj("hazy-trade", 5, Some(1), now),
            proj("wishlist", 0, None, now),
        ];
        let out = compute_project_quota_allocations(&inputs, &shares, now);
        assert_eq!(out[0].project_id, "hazy-trade");
        assert_eq!(out[1].project_id, "wishlist");
        assert_eq!(out[1].effective_target_percent, 0.0);
    }
}
