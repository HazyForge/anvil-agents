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

/// How the Quota Strategist executes a planned work slice for a Global Goal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAutonomyMode {
    /// Announce the planned work in chat & UI and wait `veto_window_secs` (default 5 min)
    /// before auto-dispatching unless the user stops it (or clicks Run Now).
    PreFlightVeto,
    /// Announce the proposal in chat & UI and wait for explicit user approval (Run Now).
    ProposeOnly,
    /// Dispatch immediately & unattended (no confirmation prompt or veto wait), while still
    /// enforcing per-project safety checks and reserve-floor guardrails.
    #[default]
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

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "immediate" | "autonomous" | "auto" | "unattended" => Some(Self::Immediate),
            "pre_flight_veto" | "preflight_veto" | "veto" => Some(Self::PreFlightVeto),
            "propose_only" | "propose" | "confirm" | "confirm_each" => Some(Self::ProposeOnly),
            _ => None,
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

/// Weekly quota pacing strategy for the Goal Director autopilot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPacingMode {
    /// End-loaded ratio toward time left until weekly reset (default).
    /// Avoids forcing daily burn early in the week; as reset approaches with unused quota,
    /// smoothly ramps cram urgency, tapers the weekly reserve floor, and shifts toward
    /// broader / higher-entropy searches, reviews, and token-burning work.
    #[default]
    ResetRatioRamp,
    /// Dedicated per-day quota targets spread across the week with lower-entropy,
    /// tightly scoped requests.
    SteadyDaily,
}

impl QuotaPacingMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ResetRatioRamp => "reset_ratio_ramp",
            Self::SteadyDaily => "steady_daily",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reset_ratio_ramp" | "ratio_ramp" | "ramp" | "cram" | "end_loaded" | "ratio" => {
                Some(Self::ResetRatioRamp)
            }
            "steady_daily" | "daily" | "steady" | "uniform" | "daily_target" => {
                Some(Self::SteadyDaily)
            }
            _ => None,
        }
    }
}

/// Recommended exploration/entropy posture communicated by Goal Director to Project Managers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaEntropyPosture {
    /// Low-entropy, surgical, tightly bounded reviews or targeted checks.
    Focused,
    /// Moderate exploration and thoroughness (multi-file audits, scoped research waves).
    #[default]
    Balanced,
    /// Liberal, high-entropy exploration & deep token-burning work (wide online discovery,
    /// multi-angle deep reviews, exhaustive QA/edge-case sweeps).
    Liberal,
}

impl QuotaEntropyPosture {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Focused => "focused",
            Self::Balanced => "balanced",
            Self::Liberal => "liberal",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "focused" | "low" | "tight" | "surgical" => Some(Self::Focused),
            "balanced" | "medium" | "moderate" => Some(Self::Balanced),
            "liberal" | "high" | "exploratory" | "cram" => Some(Self::Liberal),
            _ => None,
        }
    }
}

/// How much surplus/expiring quota a project can productively absorb without busywork.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectQuotaAbsorption {
    /// Standard project: benefits from granular code, docs, test, and architecture reviews.
    #[default]
    Standard,
    /// High-absorption project: benefits from deeper multi-pass audits, test hardening, or heavy analysis.
    High,
    /// Unlimited token-sink project (e.g. `world-economy`): effectively boundless high-value work
    /// (continuous online research, source discovery, live QA) that thrives on burning expiring quota.
    Unlimited,
}

impl ProjectQuotaAbsorption {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::High => "high",
            Self::Unlimited => "unlimited",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "normal" | "granular" | "review" => Some(Self::Standard),
            "high" | "deep" | "heavy" => Some(Self::High),
            "unlimited" | "sink" | "token_sink" | "research" | "unbounded" => Some(Self::Unlimited),
            _ => None,
        }
    }
}

/// Editable per-project surplus quota absorption & emphasis profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQuotaProfileDto {
    #[serde(default)]
    pub absorption: ProjectQuotaAbsorption,
    /// Optional concise guidance emphasized to the PM when offering surplus quota
    /// (e.g. online registry research, live globe QA, deep invariant audits).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub emphasis: String,
    /// Allow Goal Director to send read-only/specialist quota opportunities to this project's PM
    /// even when coding items are queued (no active builder collision; PM decides execution).
    #[serde(default = "default_true")]
    pub allow_specialist_when_queued: bool,
}

impl Default for ProjectQuotaProfileDto {
    fn default() -> Self {
        Self {
            absorption: ProjectQuotaAbsorption::Standard,
            emphasis: String::new(),
            allow_specialist_when_queued: true,
        }
    }
}

/// Execution vehicle chosen by the Quota Strategist for a quota-backed dispatch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaDispatchMode {
    /// Send a clean, quota-agnostic goal review/improvement brief to the Project Manager's Docking Pad;
    /// the PM decides the exact coding/review slice or defers.
    #[default]
    PmReviewBrief,
    /// Run a black-box QA pass directly via a Human Trier Agent Hall profile (e.g. `human-trier` or
    /// `world-economy-user-trier`) on the pinned expiring pool, then dock the QA report at the PM so
    /// the PM acts or asks.
    QaPass,
    /// Run a read-only domain specialist Agent Hall profile (e.g. `world-economy-web-research`) on
    /// the pinned expiring pool, then dock the research/audit findings at the PM so the PM acts or asks.
    SpecialistRun,
}

impl QuotaDispatchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PmReviewBrief => "pm_review_brief",
            Self::QaPass => "qa_pass",
            Self::SpecialistRun => "specialist_run",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pm_review_brief" | "pm_brief" | "review" | "code_review" | "builder" => {
                Some(Self::PmReviewBrief)
            }
            "qa_pass" | "qa" | "human_trier" | "trier" => Some(Self::QaPass),
            "specialist_run" | "specialist" | "research" | "agent" => Some(Self::SpecialistRun),
            _ => None,
        }
    }

    /// True when this dispatch runs directly on Agent Hall / Human Trier and docks results at the PM
    /// without colliding with active/queued coding leases.
    pub const fn is_direct_agent_pass(self) -> bool {
        matches!(self, Self::QaPass | Self::SpecialistRun)
    }
}

/// Lifecycle state of one Quota Strategist planned/staged/dispatched work slice.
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
    /// Active pacing mode when this dispatch was planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_mode: Option<QuotaPacingMode>,
    /// Computed provider urgency score (`0.0..=1.0`) when this dispatch was planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgency_score: Option<f64>,
    /// Recommended exploration/entropy posture emphasized to the Project Manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entropy_posture: Option<QuotaEntropyPosture>,
    /// Recorded Project Manager execution outcome (`"accepted_builder"`, `"accepted_specialist"`, `"qa_delivered_to_pm"`, `"specialist_delivered_to_pm"`, `"deferred_by_pm"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pm_outcome: Option<String>,
    /// Execution vehicle chosen by Quota Strategist (`pm_review_brief`, `qa_pass`, or `specialist_run`).
    #[serde(default)]
    pub dispatch_mode: QuotaDispatchMode,
    /// Target Agent Hall profile ID when `dispatch_mode` is `qa_pass` (e.g. `human-trier`,
    /// `world-economy-user-trier`) or `specialist_run` (e.g. `world-economy-web-research`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_agent_profile_id: Option<String>,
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
    /// Weekly pacing strategy (`reset_ratio_ramp` default vs `steady_daily`).
    #[serde(default)]
    pub pacing_mode: QuotaPacingMode,
    /// Hours before weekly reset where `reset_ratio_ramp` enters full cram ramp & weekly floor taper (default: 36h).
    #[serde(default = "default_cram_window_hours")]
    pub cram_window_hours: u64,
    /// Weekly reserve floor % tapered down to right before reset in `reset_ratio_ramp` (default: 5%).
    /// Short-burst 5-hour windows ALWAYS keep the full untapered `reserve_floor_percent`.
    #[serde(default = "default_final_reserve_floor_percent")]
    pub final_reserve_floor_percent: f64,
    /// Hours before weekly reset by which `reset_ratio_ramp` aims to land at `final_reserve_floor_percent`
    /// (default: 2h, configurable 0..=24h).
    #[serde(default = "default_target_landing_buffer_hours")]
    pub target_landing_buffer_hours: u64,
    /// Optional explicit daily % burn target used in `steady_daily` mode (if `None`, computes `usable_remaining / days_left`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_target_percent: Option<f64>,
    /// Upper bound on the entropy/exploration posture emphasized to PMs (default: `liberal`).
    #[serde(default = "default_entropy_ceiling")]
    pub entropy_ceiling: QuotaEntropyPosture,
    /// Per-project quota absorption tier (`standard` / `high` / `unlimited`) and surplus emphasis notes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_quota_profiles: BTreeMap<String, ProjectQuotaProfileDto>,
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
fn default_cram_window_hours() -> u64 {
    36
}
fn default_final_reserve_floor_percent() -> f64 {
    5.0
}
fn default_target_landing_buffer_hours() -> u64 {
    2
}
fn default_entropy_ceiling() -> QuotaEntropyPosture {
    QuotaEntropyPosture::Liberal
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
            pacing_mode: QuotaPacingMode::default(),
            cram_window_hours: default_cram_window_hours(),
            final_reserve_floor_percent: default_final_reserve_floor_percent(),
            target_landing_buffer_hours: default_target_landing_buffer_hours(),
            daily_target_percent: None,
            entropy_ceiling: default_entropy_ceiling(),
            project_quota_profiles: BTreeMap::new(),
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
        self.cram_window_hours = self.cram_window_hours.clamp(6, 96);
        self.final_reserve_floor_percent = self
            .final_reserve_floor_percent
            .clamp(2.0, self.reserve_floor_percent);
        self.target_landing_buffer_hours = self
            .target_landing_buffer_hours
            .min(24)
            .min(self.cram_window_hours.saturating_sub(1));
        self.daily_target_percent = self.daily_target_percent.and_then(|v| {
            if v.is_finite() {
                Some(((v.clamp(1.0, 50.0)) * 10.0).round() / 10.0)
            } else {
                None
            }
        });
        self.project_quota_profiles = sanitize_project_quota_profiles(&self.project_quota_profiles);
        self
    }

    pub fn profile_for_project(&self, project_id: &str) -> ProjectQuotaProfileDto {
        let key = project_id.trim().to_ascii_lowercase();
        self.project_quota_profiles
            .get(&key)
            .cloned()
            .unwrap_or_default()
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

/// Sanitize `project_id -> ProjectQuotaProfileDto` entries (lowercase keys, trimmed emphasis).
pub fn sanitize_project_quota_profiles(
    raw: &BTreeMap<String, ProjectQuotaProfileDto>,
) -> BTreeMap<String, ProjectQuotaProfileDto> {
    let mut cleaned = BTreeMap::new();
    for (k, p) in raw {
        let key = k.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let emphasis: String = p.emphasis.trim().chars().take(400).collect();
        cleaned.insert(
            key,
            ProjectQuotaProfileDto {
                absorption: p.absorption,
                emphasis,
                allow_specialist_when_queued: p.allow_specialist_when_queued,
            },
        );
    }
    cleaned
}

/// Canonical weekly pacing computation result for one metered weekly resetting window.
#[derive(Debug, Clone, PartialEq)]
pub struct WeeklyPacingAssessment {
    pub pacing_mode: QuotaPacingMode,
    pub effective_reserve_floor_percent: f64,
    pub time_remaining_ratio: Option<f64>,
    pub remaining_to_time_ratio: Option<f64>,
    pub daily_target_percent: Option<f64>,
    pub urgency_score: f64,
    pub urgency_band: String,
    pub recommended_entropy: QuotaEntropyPosture,
    pub above_effective_reserve: bool,
}

/// Compute the effective weekly reserve floor % for a metered weekly window.
///
/// In `ResetRatioRamp`, smoothly tapers from `reserve_floor_percent` down to
/// `final_reserve_floor_percent` between `cram_window_hours` and `target_landing_buffer_hours`
/// before reset (holding `final_reserve_floor_percent` through the final buffer hours).
/// In `SteadyDaily`, holds `reserve_floor_percent` constant.
/// Short-burst 5-hour windows NEVER call this — they always keep the untapered `reserve_floor_percent`.
pub fn effective_weekly_reserve_floor(
    reset_after_secs: Option<u64>,
    cfg: &GoalDirectorConfigDto,
) -> f64 {
    let base = cfg.reserve_floor_percent.clamp(5.0, 80.0);
    if cfg.pacing_mode != QuotaPacingMode::ResetRatioRamp {
        return (base * 10.0).round() / 10.0;
    }
    let final_floor = cfg.final_reserve_floor_percent.clamp(2.0, base);
    let cram_hours = cfg.cram_window_hours.clamp(6, 96);
    let buffer_hours = cfg
        .target_landing_buffer_hours
        .min(24)
        .min(cram_hours.saturating_sub(1));
    let cram_secs = (cram_hours as f64) * 3600.0;
    let buffer_secs = (buffer_hours as f64) * 3600.0;
    let Some(secs) = reset_after_secs else {
        return (base * 10.0).round() / 10.0;
    };
    let secs_f = secs as f64;
    if secs_f >= cram_secs {
        return (base * 10.0).round() / 10.0;
    }
    if secs_f <= buffer_secs {
        return (final_floor * 10.0).round() / 10.0;
    }
    let span = (cram_secs - buffer_secs).max(1.0);
    let progress = ((cram_secs - secs_f) / span).clamp(0.0, 1.0);
    let tapered = base - progress * (base - final_floor);
    (tapered * 10.0).round() / 10.0
}

/// Closed-loop short-horizon landing velocity assessment for one metered weekly window.
#[derive(Debug, Clone, PartialEq)]
pub struct WeeklyLandingVelocityAssessment {
    pub landing_target_percent: f64,
    pub landing_runway_hours: f64,
    pub required_burn_per_hour_percent: f64,
    pub recent_burn_per_hour_percent: f64,
    pub burn_velocity_ratio: f64,
    pub projected_remaining_at_landing_percent: f64,
    pub recommended_intensity: String,
}

/// Compute closed-loop target-landing velocity (`recent_burn_per_hour` vs `required_burn_per_hour`
/// to reach `final_reserve_floor_percent` by `target_landing_buffer_hours` before reset) and the
/// canonical throttle band (`"brake"`, `"throttle"`, `"idle"`, `"light"`, `"moderate"`, `"heavy"`,
/// `"maximum"`) factoring in any companion 5-hour burst window's live headroom.
pub fn evaluate_weekly_landing_velocity(
    remaining_percent: f64,
    reset_after_secs: Option<u64>,
    recent_burn_per_hour_percent: f64,
    burst_guard_remaining_percent: Option<f64>,
    assessment: &WeeklyPacingAssessment,
    cfg: &GoalDirectorConfigDto,
) -> Option<WeeklyLandingVelocityAssessment> {
    let reset_secs = reset_after_secs?;
    let base_floor = cfg.reserve_floor_percent.clamp(5.0, 80.0);
    let landing_target = if cfg.pacing_mode == QuotaPacingMode::ResetRatioRamp {
        cfg.final_reserve_floor_percent.clamp(2.0, base_floor)
    } else {
        base_floor
    };
    let reset_hours = reset_secs as f64 / 3600.0;
    let buffer_hours = cfg.target_landing_buffer_hours.min(24) as f64;
    let runway_hours = (reset_hours - buffer_hours).max(0.0);
    let surplus = (remaining_percent - landing_target).max(0.0);
    let required_per_hr = if surplus <= 0.05 {
        0.0
    } else {
        surplus / runway_hours.max(0.5)
    };
    let recent_per_hr = recent_burn_per_hour_percent.max(0.0);
    let velocity_ratio = if required_per_hr <= 0.01 {
        1.5
    } else {
        recent_per_hr / required_per_hr
    };
    let projected_at_landing = (remaining_percent - recent_per_hr * runway_hours).clamp(0.0, 100.0);

    let burst_below_floor =
        burst_guard_remaining_percent.is_some_and(|b| b < base_floor);
    let burst_tight =
        burst_guard_remaining_percent.is_some_and(|b| b < (base_floor + 20.0));
    let burst_ample =
        burst_guard_remaining_percent.is_none_or(|b| b >= (base_floor + 30.0));

    let intensity = if burst_below_floor || !assessment.above_effective_reserve || surplus <= 0.05 {
        "brake"
    } else if burst_tight {
        "throttle"
    } else if matches!(
        assessment.urgency_band.as_str(),
        "calm" | "daily_met" | "at_floor"
    ) {
        "idle"
    } else if cfg.pacing_mode == QuotaPacingMode::SteadyDaily {
        if assessment.urgency_band == "daily_catchup" && velocity_ratio < 0.75 {
            "moderate"
        } else {
            "light"
        }
    } else if assessment.urgency_band == "final_sprint"
        && required_per_hr >= 1.0
        && velocity_ratio < 0.65
        && burst_ample
    {
        "maximum"
    } else if matches!(assessment.urgency_band.as_str(), "cram" | "final_sprint")
        && velocity_ratio < 0.85
    {
        "heavy"
    } else if matches!(assessment.urgency_band.as_str(), "ramp" | "cram" | "final_sprint")
        && velocity_ratio <= 1.25
    {
        "moderate"
    } else {
        "light"
    };

    Some(WeeklyLandingVelocityAssessment {
        landing_target_percent: (landing_target * 10.0).round() / 10.0,
        landing_runway_hours: (runway_hours * 10.0).round() / 10.0,
        required_burn_per_hour_percent: (required_per_hr * 100.0).round() / 100.0,
        recent_burn_per_hour_percent: (recent_per_hr * 100.0).round() / 100.0,
        burn_velocity_ratio: (velocity_ratio * 100.0).round() / 100.0,
        projected_remaining_at_landing_percent: (projected_at_landing * 10.0).round() / 10.0,
        recommended_intensity: intensity.to_string(),
    })
}

/// Canonical weekly quota pacing evaluator shared by `event_log`, `runtime`, `goal_director`, CLI, and UI.
pub fn evaluate_weekly_window_pacing(
    remaining_percent: f64,
    reset_after_secs: Option<u64>,
    today_burn_percent: f64,
    cfg: &GoalDirectorConfigDto,
) -> WeeklyPacingAssessment {
    const WEEK_SECS: f64 = 7.0 * 86_400.0;
    let effective_floor = effective_weekly_reserve_floor(reset_after_secs, cfg);
    let usable_rem = (remaining_percent - effective_floor).max(0.0);
    let above_effective_reserve = remaining_percent >= effective_floor;

    let time_remaining_ratio = reset_after_secs.map(|s| {
        let r = (s as f64 / WEEK_SECS).clamp(0.0, 1.0);
        (r * 1000.0).round() / 1000.0
    });
    let remaining_to_time_ratio = time_remaining_ratio.map(|t_rem| {
        let denom = (100.0 * t_rem).max(2.0);
        ((remaining_percent / denom) * 100.0).round() / 100.0
    });
    let days_left = reset_after_secs
        .map(|s| (s as f64 / 86_400.0).max(1.0 / 24.0))
        .unwrap_or(7.0);
    let computed_daily_slice = if usable_rem > 0.0 {
        let raw = usable_rem / days_left.max(1.0);
        Some(((raw.clamp(0.5, usable_rem)) * 10.0).round() / 10.0)
    } else {
        Some(0.0)
    };

    let cap_entropy = |raw: QuotaEntropyPosture| -> QuotaEntropyPosture {
        if raw > cfg.entropy_ceiling {
            cfg.entropy_ceiling
        } else {
            raw
        }
    };

    match cfg.pacing_mode {
        QuotaPacingMode::ResetRatioRamp => {
            if !above_effective_reserve || usable_rem <= 0.0 {
                return WeeklyPacingAssessment {
                    pacing_mode: cfg.pacing_mode,
                    effective_reserve_floor_percent: effective_floor,
                    time_remaining_ratio,
                    remaining_to_time_ratio,
                    daily_target_percent: computed_daily_slice,
                    urgency_score: 0.0,
                    urgency_band: "at_floor".to_string(),
                    recommended_entropy: QuotaEntropyPosture::Focused,
                    above_effective_reserve,
                };
            }
            let t_rem = time_remaining_ratio.unwrap_or(0.5);
            let ratio = remaining_to_time_ratio.unwrap_or(1.0);
            let cram_secs = (cfg.cram_window_hours.clamp(6, 96) as f64) * 3600.0;
            let cram_progress = reset_after_secs
                .map(|s| {
                    if (s as f64) < cram_secs {
                        (1.0 - (s as f64 / cram_secs)).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);

            let ratio_pressure = ((ratio - 1.05) / 1.75).clamp(0.0, 1.0);
            let time_pressure = (1.0 - t_rem).clamp(0.0, 1.0).powf(1.5);
            let surplus_scale = (usable_rem / 35.0).clamp(0.15, 1.0);
            let cram_boost = 0.25 * cram_progress;
            let urgency = (((0.55 * ratio_pressure + 0.45 * time_pressure) + cram_boost)
                * surplus_scale)
                .clamp(0.0, 1.0);
            let urgency_rounded = (urgency * 100.0).round() / 100.0;

            let urgency_band = if urgency_rounded >= 0.85 {
                "final_sprint"
            } else if urgency_rounded >= 0.60 {
                "cram"
            } else if urgency_rounded >= 0.30 {
                "ramp"
            } else {
                "calm"
            }
            .to_string();

            let raw_entropy = if urgency_rounded >= 0.65 {
                QuotaEntropyPosture::Liberal
            } else if urgency_rounded >= 0.30 {
                QuotaEntropyPosture::Balanced
            } else {
                QuotaEntropyPosture::Focused
            };

            WeeklyPacingAssessment {
                pacing_mode: cfg.pacing_mode,
                effective_reserve_floor_percent: effective_floor,
                time_remaining_ratio,
                remaining_to_time_ratio,
                daily_target_percent: computed_daily_slice,
                urgency_score: urgency_rounded,
                urgency_band,
                recommended_entropy: cap_entropy(raw_entropy),
                above_effective_reserve,
            }
        }
        QuotaPacingMode::SteadyDaily => {
            let target = cfg
                .daily_target_percent
                .map(|v| v.min(usable_rem).max(0.0))
                .or(computed_daily_slice)
                .unwrap_or(0.0);
            let target_rounded = (target * 10.0).round() / 10.0;
            if !above_effective_reserve || usable_rem <= 0.0 {
                return WeeklyPacingAssessment {
                    pacing_mode: cfg.pacing_mode,
                    effective_reserve_floor_percent: effective_floor,
                    time_remaining_ratio,
                    remaining_to_time_ratio,
                    daily_target_percent: Some(target_rounded),
                    urgency_score: 0.0,
                    urgency_band: "at_floor".to_string(),
                    recommended_entropy: QuotaEntropyPosture::Focused,
                    above_effective_reserve,
                };
            }
            let daily_deficit = (target_rounded - today_burn_percent.max(0.0)).max(0.0);
            let (urgency, band, raw_entropy) = if daily_deficit <= 0.5 || target_rounded <= 0.5 {
                (0.0, "daily_met", QuotaEntropyPosture::Focused)
            } else {
                let frac = (daily_deficit / target_rounded.max(1.0)).clamp(0.0, 1.0);
                let u = (0.15 + 0.55 * frac).clamp(0.15, 0.70);
                let band = if frac >= 0.65 {
                    "daily_catchup"
                } else {
                    "daily_on_track"
                };
                // Dedicated daily quota mode prefers disciplined, lower-entropy requests.
                let ent = if frac >= 0.85 && daily_deficit >= 8.0 {
                    QuotaEntropyPosture::Balanced
                } else {
                    QuotaEntropyPosture::Focused
                };
                (u, band, ent)
            };
            WeeklyPacingAssessment {
                pacing_mode: cfg.pacing_mode,
                effective_reserve_floor_percent: effective_floor,
                time_remaining_ratio,
                remaining_to_time_ratio,
                daily_target_percent: Some(target_rounded),
                urgency_score: (urgency * 100.0).round() / 100.0,
                urgency_band: band.to_string(),
                recommended_entropy: cap_entropy(raw_entropy),
                above_effective_reserve,
            }
        }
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
    /// Active pacing mode used to evaluate this window.
    #[serde(default)]
    pub pacing_mode: QuotaPacingMode,
    /// Effective reserve floor % for this window (tapers near reset in `reset_ratio_ramp`, full floor for 5h guards).
    #[serde(default = "default_reserve_floor_percent")]
    pub effective_reserve_floor_percent: f64,
    /// Fraction of the 7-day weekly window still remaining (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_remaining_ratio: Option<f64>,
    /// `remaining_percent / (100 * time_remaining_ratio)` — values >1.0 mean more quota than time left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_to_time_ratio: Option<f64>,
    /// Daily burn target % (governing target in `steady_daily`, informational in `reset_ratio_ramp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_target_percent: Option<f64>,
    /// Continuous burn/cram urgency score (`0.0..=1.0`).
    #[serde(default)]
    pub urgency_score: f64,
    /// Human-readable pacing band (`"calm"`, `"ramp"`, `"cram"`, `"final_sprint"`, `"daily_met"`, `"daily_on_track"`, `"daily_catchup"`, `"low_5h_guard"`, `"unmetered_pool"`).
    #[serde(default)]
    pub urgency_band: String,
    /// Recommended exploration/entropy posture for Project Managers receiving this pool's quota.
    #[serde(default)]
    pub recommended_entropy: QuotaEntropyPosture,
    /// Target remaining % to land at by `target_landing_buffer_hours` before weekly reset (e.g. 5%).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_target_percent: Option<f64>,
    /// Hours left until the target landing point (`reset_after_hours - target_landing_buffer_hours`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_runway_hours: Option<f64>,
    /// Required hourly burn % from now to reach `landing_target_percent` at landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_burn_per_hour_percent: Option<f64>,
    /// Actual live hourly burn % measured over the last ~3 hours (short-horizon closed-loop feedback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_burn_per_hour_percent: Option<f64>,
    /// `recent_burn_per_hour_percent / required_burn_per_hour_percent` (<0.7 = under-burning; ~1.0 = on glidepath).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_velocity_ratio: Option<f64>,
    /// Projected remaining % at `target_landing_buffer_hours` before reset at current recent hourly pace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_remaining_at_landing_percent: Option<f64>,
    /// Live remaining % of this provider's companion 5-hour burst window (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_guard_remaining_percent: Option<f64>,
    /// Closed-loop throttle recommendation (`"brake"`, `"throttle"`, `"idle"`, `"light"`, `"moderate"`, `"heavy"`, `"maximum"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recommended_intensity: String,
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
    /// Per-project surplus absorption tier (`standard`, `high`, or `unlimited` token sink).
    #[serde(default)]
    pub absorption: ProjectQuotaAbsorption,
    /// Optional concise guidance emphasized to the PM when offering surplus quota.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub emphasis: String,
    /// Whether Goal Director may offer read-only/specialist quota opportunities while coding items are queued.
    #[serde(default = "default_true")]
    pub allow_specialist_when_queued: bool,
}

/// Canonical soft quota allocation & anti-starvation ranker shared by Goal Director, UI, and CLI.
pub fn compute_project_quota_allocations(
    projects: &[ProjectQuotaAllocationInput],
    configured_shares: &BTreeMap<String, f64>,
    now: DateTime<Utc>,
) -> Vec<ProjectQuotaAllocationInsightDto> {
    compute_project_quota_allocations_with_profiles(
        projects,
        configured_shares,
        &BTreeMap::new(),
        0.0,
        now,
    )
}

/// Profile- and cram-aware soft quota allocation & anti-starvation ranker.
///
/// During calm/steady pacing (`cram_urgency < 0.60`), ranks strictly by soft share deficit +
/// anti-starvation so every project rotates fairly for granular reviews.
/// During late-week cram (`cram_urgency >= 0.60`), gently lifts `Unlimited` and `High` absorption
/// token-sink projects so heavy expiring quota routes into unbounded high-value work (e.g. online
/// research) instead of forcing busywork on bounded repos, while never starving `Standard` repos.
pub fn compute_project_quota_allocations_with_profiles(
    projects: &[ProjectQuotaAllocationInput],
    configured_shares: &BTreeMap<String, f64>,
    profiles: &BTreeMap<String, ProjectQuotaProfileDto>,
    cram_urgency: f64,
    now: DateTime<Utc>,
) -> Vec<ProjectQuotaAllocationInsightDto> {
    if projects.is_empty() {
        return Vec::new();
    }

    let sanitized = sanitize_project_quota_shares(configured_shares);
    let sanitized_profiles = sanitize_project_quota_profiles(profiles);
    let cram_intensity = if cram_urgency >= 0.60 {
        ((cram_urgency - 0.60) / 0.40).clamp(0.0, 1.0)
    } else {
        0.0
    };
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
            let key = p.project_id.trim().to_ascii_lowercase();
            let profile = sanitized_profiles.get(&key).cloned().unwrap_or_default();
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
            // During late-week cram, Unlimited / High absorption projects get a smooth priority lift
            // so heavy expiring quota routes into high-value token sinks without busywork.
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
                let cram_absorption_boost = match profile.absorption {
                    ProjectQuotaAbsorption::Unlimited => 28.0 * cram_intensity,
                    ProjectQuotaAbsorption::High => 12.0 * cram_intensity,
                    ProjectQuotaAbsorption::Standard => 0.0,
                };
                deficit + starvation_boost + cram_absorption_boost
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
                    absorption: profile.absorption,
                    emphasis: profile.emphasis,
                    allow_specialist_when_queued: profile.allow_specialist_when_queued,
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

    #[test]
    fn reset_ratio_ramp_stays_calm_early_week_and_crams_liberally_near_reset() {
        let cfg = GoalDirectorConfigDto::default();
        assert_eq!(cfg.pacing_mode, QuotaPacingMode::ResetRatioRamp);

        // Day 1 (6 days left) with 95% remaining -> calm, focused, full 20% floor (no forced daily burn!).
        let early = evaluate_weekly_window_pacing(95.0, Some(6 * 86_400), 1.0, &cfg);
        assert_eq!(early.urgency_band, "calm");
        assert!(early.urgency_score < 0.20, "early week should stay calm: {early:?}");
        assert_eq!(early.recommended_entropy, QuotaEntropyPosture::Focused);
        assert!((early.effective_reserve_floor_percent - 20.0).abs() < 0.01);

        // 41h left with 64.5% remaining (ratio ~2.64x) -> cram / liberal!
        let approaching = evaluate_weekly_window_pacing(64.5, Some(41 * 3600), 5.0, &cfg);
        assert!(approaching.urgency_score >= 0.65, "41h w/ 64.5% left should cram: {approaching:?}");
        assert_eq!(approaching.recommended_entropy, QuotaEntropyPosture::Liberal);
        assert!(approaching.remaining_to_time_ratio.unwrap() > 2.5);

        // 12h left inside 36h cram window with 45% remaining -> final_sprint, liberal, tapered floor (~10%).
        let sprint = evaluate_weekly_window_pacing(45.0, Some(12 * 3600), 2.0, &cfg);
        assert_eq!(sprint.urgency_band, "final_sprint");
        assert_eq!(sprint.recommended_entropy, QuotaEntropyPosture::Liberal);
        assert!(
            sprint.effective_reserve_floor_percent > 9.0
                && sprint.effective_reserve_floor_percent < 11.0,
            "12h/36h taper should land around 10%: {}",
            sprint.effective_reserve_floor_percent
        );
    }

    #[test]
    fn steady_daily_targets_daily_slice_with_low_entropy_and_backs_off_when_met() {
        let cfg = GoalDirectorConfigDto {
            pacing_mode: QuotaPacingMode::SteadyDaily,
            daily_target_percent: Some(12.0),
            ..GoalDirectorConfigDto::default()
        };

        // Behind today's 12% target (only 2% burned) -> focused/steady catchup, full 20% floor.
        let behind = evaluate_weekly_window_pacing(80.0, Some(5 * 86_400), 2.0, &cfg);
        assert_eq!(behind.urgency_band, "daily_catchup");
        assert_eq!(behind.recommended_entropy, QuotaEntropyPosture::Focused);
        assert!((behind.effective_reserve_floor_percent - 20.0).abs() < 0.01);
        assert_eq!(behind.daily_target_percent, Some(12.0));

        // Met today's 12% target -> urgency 0, daily_met.
        let met = evaluate_weekly_window_pacing(68.0, Some(5 * 86_400), 12.2, &cfg);
        assert_eq!(met.urgency_band, "daily_met");
        assert_eq!(met.urgency_score, 0.0);
        assert_eq!(met.recommended_entropy, QuotaEntropyPosture::Focused);
    }

    #[test]
    fn cram_urgency_lifts_unlimited_token_sink_without_distorting_calm_fairness() {
        let now = Utc::now();
        let inputs = vec![
            proj("world-economy", 2, Some(2), now),
            proj("hazy-trade", 1, Some(4), now),
            proj("anvil-agents", 2, Some(2), now),
        ];
        let profiles = BTreeMap::from([(
            "world-economy".to_string(),
            ProjectQuotaProfileDto {
                absorption: ProjectQuotaAbsorption::Unlimited,
                emphasis: "Continuous worldwide online registry & supply-chain research".into(),
                allow_specialist_when_queued: true,
            },
        )]);

        // Calm (urgency 0.1): hazy-trade has lower share (1 vs 2 runs) -> ranks #1.
        let calm = compute_project_quota_allocations_with_profiles(
            &inputs,
            &BTreeMap::new(),
            &profiles,
            0.1,
            now,
        );
        assert_eq!(calm[0].project_id, "hazy-trade");

        // Final sprint cram (urgency 0.95): unlimited token sink world-economy rises to #1!
        let cram = compute_project_quota_allocations_with_profiles(
            &inputs,
            &BTreeMap::new(),
            &profiles,
            0.95,
            now,
        );
        assert_eq!(cram[0].project_id, "world-economy");
        assert_eq!(cram[0].absorption, ProjectQuotaAbsorption::Unlimited);

        // Even during final sprint, a completely starved standard project (0 runs) still gets a turn!
        let with_starved = vec![
            proj("world-economy", 3, Some(1), now),
            proj("hazy-trade", 2, Some(2), now),
            proj("scout", 0, None, now),
        ];
        let cram_starved = compute_project_quota_allocations_with_profiles(
            &with_starved,
            &BTreeMap::new(),
            &profiles,
            0.95,
            now,
        );
        assert_eq!(cram_starved[0].project_id, "scout");
    }

    #[test]
    fn landing_buffer_tapers_floor_to_final_reserve_before_reset_and_drives_closed_loop_intensity() {
        let cfg = GoalDirectorConfigDto::default();
        assert_eq!(cfg.target_landing_buffer_hours, 2);
        assert!((cfg.final_reserve_floor_percent - 5.0).abs() < 0.01);

        // At or inside the 2h landing buffer, the effective floor reaches exact 5%.
        let at_buffer = effective_weekly_reserve_floor(Some(2 * 3600), &cfg);
        assert!((at_buffer - 5.0).abs() < 0.01, "floor at 2h buffer: {at_buffer}");
        let inside_buffer = effective_weekly_reserve_floor(Some(3600), &cfg);
        assert!((inside_buffer - 5.0).abs() < 0.01, "floor at 1h buffer: {inside_buffer}");

        // Real-world scenario: 59.7% left, 22h to reset -> 20h runway to land at 5% -> need ~2.74%/h.
        // Observed 3h burn = 0.55%/h (0.20x required), 5h burst guard healthy at 92.8% -> MAXIMUM!
        let pacing = evaluate_weekly_window_pacing(59.7, Some(22 * 3600), 1.5, &cfg);
        let max_vel = evaluate_weekly_landing_velocity(
            59.7,
            Some(22 * 3600),
            0.55,
            Some(92.8),
            &pacing,
            &cfg,
        )
        .expect("velocity assessment");
        assert!((max_vel.landing_target_percent - 5.0).abs() < 0.01);
        assert!((max_vel.landing_runway_hours - 20.0).abs() < 0.05);
        assert!((max_vel.required_burn_per_hour_percent - 2.74).abs() < 0.02);
        assert_eq!(max_vel.recommended_intensity, "maximum");
        assert!(max_vel.projected_remaining_at_landing_percent > 45.0);

        // Same weekly state, but 5h burst headroom drops to 35% -> THROTTLE so 5h stays safe.
        let throttled = evaluate_weekly_landing_velocity(
            59.7,
            Some(22 * 3600),
            0.55,
            Some(35.0),
            &pacing,
            &cfg,
        )
        .expect("throttled velocity");
        assert_eq!(throttled.recommended_intensity, "throttle");

        // 5h burst drops to 18% -> BRAKE immediately.
        let braked = evaluate_weekly_landing_velocity(
            59.7,
            Some(22 * 3600),
            0.55,
            Some(18.0),
            &pacing,
            &cfg,
        )
        .expect("braked velocity");
        assert_eq!(braked.recommended_intensity, "brake");

        // Running well ahead of glidepath (3.6%/h vs 2.74%/h required = 1.31x) -> LIGHT coasting.
        let ahead = evaluate_weekly_landing_velocity(
            59.7,
            Some(22 * 3600),
            3.6,
            Some(85.0),
            &pacing,
            &cfg,
        )
        .expect("ahead velocity");
        assert_eq!(ahead.recommended_intensity, "light");

        // Already at or below the 5% target -> BRAKE (stop burning past reserve floor).
        let landed_pacing = evaluate_weekly_window_pacing(4.8, Some(3 * 3600), 1.0, &cfg);
        let landed = evaluate_weekly_landing_velocity(
            4.8,
            Some(3 * 3600),
            1.0,
            Some(90.0),
            &landed_pacing,
            &cfg,
        )
        .expect("landed velocity");
        assert_eq!(landed.recommended_intensity, "brake");

        // Calm early-week window -> IDLE.
        let calm_pacing = evaluate_weekly_window_pacing(95.0, Some(6 * 86_400), 1.0, &cfg);
        let calm_vel = evaluate_weekly_landing_velocity(
            95.0,
            Some(6 * 86_400),
            0.2,
            Some(100.0),
            &calm_pacing,
            &cfg,
        )
        .expect("calm velocity");
        assert_eq!(calm_vel.recommended_intensity, "idle");
    }
}
