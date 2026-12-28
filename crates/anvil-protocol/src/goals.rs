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

/// Event-driven goal admission. Older goals without this field retain their existing wire shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalGoalTrigger {
    OnStackDrained,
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
    /// Optional early wake when a drained project has a new commit to review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<GlobalGoalTrigger>,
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
    /// Recognize existing idle review goals created before typed triggers were available.
    /// Free-form goal prose is not a policy language.
    pub fn on_stack_drained(&self) -> bool {
        if self.trigger == Some(GlobalGoalTrigger::OnStackDrained) {
            return true;
        }
        let title = self.title.to_ascii_lowercase();
        let words: Vec<_> = title.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        words.contains(&"idle")
            && words
                .iter()
                .any(|w| matches!(*w, "review" | "reviews" | "qa" | "audit" | "audits"))
    }

    pub fn review_cooldown_secs(&self) -> u64 {
        self.cooldown_secs.clamp(14_400, 21_600)
    }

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

/// Which autonomous entry point staged a [`GoalDispatchDto`]; drives Docking Pad attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalDispatchOrigin {
    /// Staged through the Goal Director goal-dispatch entry point (`stage_goal_dispatch`).
    GoalDirector,
    /// Staged by the Quota Strategist (`stage_quota_dispatch`).
    QuotaStrategist,
}

impl GoalDispatchOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GoalDirector => "goal_director",
            Self::QuotaStrategist => "quota_strategist",
        }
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
    /// Git revision targeted by an idle review. Only a claimed dispatch consumes the revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_commit: Option<String>,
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
    /// Includes the reported diagnostic for failed dispatches. Older ledgers
    /// may contain only a preview or omit the note.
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
    /// Entry point that staged this dispatch. Legacy records without this field are attributed
    /// to the Quota Strategist (see [`GoalDispatchDto::effective_origin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<GoalDispatchOrigin>,
    /// Optional ID of the active [`QuotaDrainCampaignDto`] that motivated this dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_campaign_id: Option<String>,
}

impl GoalDispatchDto {
    /// Only linked coding work produces a failure card. Older ledgers also contain failed
    /// opportunistic wakes, interruptions and unclaimed PM briefs.
    pub fn is_coding_failure(&self) -> bool {
        self.status == GoalDispatchStatus::Failed
            && self.dispatch_mode == QuotaDispatchMode::PmReviewBrief
            && self
                .work_item_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
    }

    /// Recorded dispatch origin, defaulting legacy (field-less) records to the Quota Strategist.
    pub fn effective_origin(&self) -> GoalDispatchOrigin {
        self.origin.unwrap_or(GoalDispatchOrigin::QuotaStrategist)
    }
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
    /// Cluster-wide baseline for active and pending-veto dispatches (default 1).
    /// Quota pacing and active drain campaigns can raise the effective limit up to six.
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
    /// Dynamic ramp speed multiplier (`0.25..=2.0`, default `1.0`). Lower values (`< 1.0`) smartly
    /// slow down urgency escalation, cram concurrency, and sweep cadence when pools run hot or
    /// spiky; higher values (`> 1.0`) accelerate catch-up when weekly surplus lags behind landing.
    #[serde(default = "default_ramp_speed_multiplier")]
    pub ramp_speed_multiplier: f64,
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
fn default_ramp_speed_multiplier() -> f64 {
    1.0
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
            ramp_speed_multiplier: default_ramp_speed_multiplier(),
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
        self.ramp_speed_multiplier = if self.ramp_speed_multiplier.is_finite() {
            ((self.ramp_speed_multiplier.clamp(0.25, 2.0)) * 100.0).round() / 100.0
        } else {
            1.0
        };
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
/// canonical throttle band (`"brake"`, `"conserve"`, `"throttle"`, `"idle"`, `"light"`, `"moderate"`,
/// `"heavy"`, `"maximum"`) factoring in both weekly over-burn risk and any companion 5-hour burst
/// window's live headroom.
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

    // Proactive weekly over-burn conservation anchored to true linear weekly headroom balance
    // (`expected_linear_remaining`). Fresh/abundant pools (>= 75% left and >= 85% of their linear
    // weekly budget intact, e.g. 97.8% Gemini right after reset burning 1.88%/h) must NOT falsely
    // panic into `conserve` from a short burst, while genuinely depleted mid-week pools (e.g. 29%
    // Codex with 5 days left -> headroom_ratio ~0.41) MUST reliably enter `conserve` so Quota
    // Strategist protects them instead of piling new builders onto them.
    let expected_linear_remaining =
        landing_target + (100.0 - landing_target) * (reset_hours / 168.0).clamp(0.0, 1.0);
    let headroom_ratio = remaining_percent / expected_linear_remaining.max(1.0);
    let abundant_early_headroom = remaining_percent >= 75.0 && headroom_ratio >= 0.85;
    let severe_midweek_depletion =
        reset_hours > 60.0 && remaining_percent < 40.0 && headroom_ratio < 0.55;
    let midweek_overburn = reset_hours > 48.0
        && remaining_percent < 55.0
        && headroom_ratio < 0.65
        && recent_per_hr >= 0.15;
    let runaway_velocity = reset_hours > 24.0
        && recent_per_hr >= 0.25
        && projected_at_landing < landing_target
        && if abundant_early_headroom {
            recent_per_hr >= 5.0 && velocity_ratio >= 4.0
        } else {
            velocity_ratio >= 2.0
        };
    let weekly_overburn_risk = severe_midweek_depletion || midweek_overburn || runaway_velocity;

    let ramp_scale = if cfg.ramp_speed_multiplier.is_finite() {
        cfg.ramp_speed_multiplier.clamp(0.25, 2.0)
    } else {
        1.0
    };
    let effective_velocity = velocity_ratio / ramp_scale;

    let intensity = if burst_below_floor || !assessment.above_effective_reserve || surplus <= 0.05 {
        "brake"
    } else if weekly_overburn_risk {
        "conserve"
    } else if burst_tight {
        "throttle"
    } else if matches!(
        assessment.urgency_band.as_str(),
        "calm" | "daily_met" | "at_floor"
    ) {
        "idle"
    } else if cfg.pacing_mode == QuotaPacingMode::SteadyDaily {
        if assessment.urgency_band == "daily_catchup" && effective_velocity < 0.75 {
            "moderate"
        } else {
            "light"
        }
    } else if assessment.urgency_band == "final_sprint"
        && required_per_hr >= 1.0
        && effective_velocity < 0.65
        && ramp_scale >= 0.70
        && burst_ample
    {
        "maximum"
    } else if matches!(assessment.urgency_band.as_str(), "cram" | "final_sprint")
        && effective_velocity < 0.85
    {
        "heavy"
    } else if matches!(assessment.urgency_band.as_str(), "ramp" | "cram" | "final_sprint")
        && effective_velocity <= 1.25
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

            let ramp_scale = if cfg.ramp_speed_multiplier.is_finite() {
                cfg.ramp_speed_multiplier.clamp(0.25, 2.0)
            } else {
                1.0
            };
            let ratio_pressure = ((ratio - 1.05) / 1.75).clamp(0.0, 1.0);
            let time_pressure = (1.0 - t_rem).clamp(0.0, 1.0).powf(1.5);
            let surplus_scale = (usable_rem / 35.0).clamp(0.15, 1.0);
            let cram_boost = 0.25 * cram_progress;
            let urgency = (((0.55 * ratio_pressure + 0.45 * time_pressure) + cram_boost)
                * surplus_scale
                * ramp_scale)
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
    /// Active Quota Drain Campaign ID overriding this provider's effective reset deadline & floor (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_drain_id: Option<String>,
    /// Effective reset timestamp imposed by the active Quota Drain Campaign (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_drain_reset_at: Option<DateTime<Utc>>,
    /// Short title of the active Quota Drain Campaign (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_drain_title: Option<String>,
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
    /// Optional 1-based operator focus importance rank (`1` = highest focus priority).
    pub focus_rank: Option<u32>,
    /// True when the project's builders are paused by the operator (receives 0% active share).
    pub builder_paused: bool,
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
    /// Operator-configured 1-based focus importance rank (`1` = top priority), if ordered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_rank: Option<u32>,
    /// True when this project is currently paused by the operator (excluded from active quota share).
    #[serde(default)]
    pub builder_paused: bool,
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

    let active_indices: Vec<usize> = projects
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.builder_paused)
        .map(|(i, _)| i)
        .collect();
    let active_count = active_indices.len();
    let any_active_ranked = active_indices
        .iter()
        .any(|&i| projects[i].focus_rank.is_some());

    // Build deterministic 0-based active focus positions when at least one active project is ranked.
    let mut active_focus_pos: Vec<Option<usize>> = vec![None; n];
    if any_active_ranked {
        let mut sorted_active = active_indices.clone();
        sorted_active.sort_by(|&a, &b| {
            projects[a]
                .focus_rank
                .unwrap_or(u32::MAX)
                .cmp(&projects[b].focus_rank.unwrap_or(u32::MAX))
                .then_with(|| projects[a].project_id.cmp(&projects[b].project_id))
        });
        for (pos, idx) in sorted_active.into_iter().enumerate() {
            active_focus_pos[idx] = Some(pos);
        }
    }

    let configured_vec: Vec<Option<f64>> = projects
        .iter()
        .map(|p| sanitized.get(&p.project_id.trim().to_ascii_lowercase()).copied())
        .collect();

    let active_unconfigured_count = active_indices
        .iter()
        .filter(|&&i| configured_vec[i].is_none())
        .count();
    let active_configured_sum: f64 = active_indices
        .iter()
        .filter_map(|&i| configured_vec[i])
        .sum();

    let raw_weights: Vec<f64> = if active_count == 0 {
        vec![0.0; n]
    } else if active_unconfigured_count == active_count {
        // No explicit shares configured on active projects: use smooth importance-rank weighting
        // when the operator has ordered projects, otherwise preserve equal soft split.
        projects
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                if p.builder_paused {
                    0.0
                } else if let Some(pos) = active_focus_pos[idx] {
                    ((active_count.saturating_sub(pos)) as f64) + 1.0
                } else {
                    100.0 / (active_count as f64)
                }
            })
            .collect()
    } else if active_unconfigured_count == 0 {
        projects
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                if p.builder_paused {
                    0.0
                } else if active_configured_sum > 0.0 {
                    configured_vec[idx].unwrap_or(0.0)
                } else if let Some(pos) = active_focus_pos[idx] {
                    ((active_count.saturating_sub(pos)) as f64) + 1.0
                } else {
                    100.0 / (active_count as f64)
                }
            })
            .collect()
    } else if active_configured_sum < 100.0 {
        // Explicit overrides total < 100% -> split remaining headroom across unconfigured active projects.
        let rem = (100.0 - active_configured_sum) / (active_unconfigured_count as f64);
        projects
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                if p.builder_paused {
                    0.0
                } else {
                    configured_vec[idx].unwrap_or(rem)
                }
            })
            .collect()
    } else {
        // Explicit overrides already >= 100% -> give unconfigured active projects a fair baseline
        // and renormalize proportionally so newly added projects are never silently starved at 0%.
        let fair_baseline = 100.0 / (active_count as f64);
        projects
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                if p.builder_paused {
                    0.0
                } else {
                    configured_vec[idx].unwrap_or(fair_baseline)
                }
            })
            .collect()
    };

    let weight_sum: f64 = raw_weights.iter().sum();
    let mut effective_targets: Vec<f64> = if weight_sum > 0.0 {
        raw_weights
            .iter()
            .map(|w| ((*w / weight_sum) * 1000.0).round() / 10.0)
            .collect()
    } else {
        vec![0.0; n]
    };

    // Absorb tiny 0.1 rounding residue onto the largest positive target so displayed targets sum to 100.0%.
    let rounded_sum: f64 = effective_targets.iter().sum();
    let residue = ((100.0 - rounded_sum) * 10.0).round() / 10.0;
    if weight_sum > 0.0 && residue.abs() >= 0.05 && residue.abs() <= 1.0 {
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
            // than getting starved forever, while paused or 0%-configured projects rank last.
            // Operator focus importance (`focus_rank`) adds a clear monotonic lift so top-focus
            // projects win scarce attention and dispatches first.
            let rank_score = if p.builder_paused {
                -500.0
            } else if effective_target <= 0.0 {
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
                let focus_boost = match active_focus_pos[idx] {
                    Some(pos) if active_count > 1 => {
                        let denom = (active_count - 1) as f64;
                        (((active_count - 1 - pos) as f64) / denom) * 18.0
                    }
                    _ => 0.0,
                };
                deficit + starvation_boost + cram_absorption_boost + focus_boost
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
                    focus_rank: p.focus_rank,
                    builder_paused: p.builder_paused,
                },
            )
        })
        .collect();

    // Sort descending by soft rank score, then operator focus_rank ascending, then effective target %, then project_id.
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| {
                a.1.focus_rank
                    .unwrap_or(u32::MAX)
                    .cmp(&b.1.focus_rank.unwrap_or(u32::MAX))
            })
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

/// Canonical intelligence tier classification used by Quota Strategist's Model Expertise KB and
/// runtime intelligence-floor guardrails to prevent blind downgrades into weak/dumb models on
/// high-intelligence slots (especially Coding Builders, Project Managers, and System Ops).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelIntelligenceTier {
    /// Ultra-fast typed decision/classification primitive (Gemini Decisions API / TypeSafe Jev).
    /// Zero output tokens — strictly for routing/classification/gating, NEVER for coding or reasoning.
    SystemOne,
    /// Lightweight/fast generative model (e.g. `gpt-6-luna`, `gemini-3.5-flash-lite`, `claude-sonnet-5-5-low`, local Ollama).
    /// Suitable for outbound composition, routing fallback, inbox triage, and quick Q&A.
    FastRouter,
    /// Solid balanced reasoning model (e.g. `gemini-4-hydrogen`, `claude-sonnet-5-5-high`, `gpt-6.3-astra:medium`).
    /// Suitable for Quota Strategist, Goal Director, Human Trier, Inbox Steward, and lightweight PMs.
    Balanced,
    /// Flagship frontier model at high reasoning (e.g. `gemini-4-neon`, `gemini-4-neon-high`, `claude-opus-5-5-high`, `gpt-6.3-astra`).
    /// Required floor for Project Managers, System Ops, and deep Agent Hall specialists.
    FrontierHigh,
    /// Peak frontier model at extra-high reasoning (e.g. `gpt-6.3-astra:xhigh`, `gemini-4-neon-xhigh`, `pi/google-ai-ultra/gemini-4-neon:xhigh`, `claude-opus-5-5-high`).
    /// Operator's preferred tier for Coding Builders and complex architectural/engineering passes.
    FrontierXhigh,
}

impl ModelIntelligenceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SystemOne => "system_one",
            Self::FastRouter => "fast_router",
            Self::Balanced => "balanced",
            Self::FrontierHigh => "frontier_high",
            Self::FrontierXhigh => "frontier_xhigh",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::SystemOne => 0,
            Self::FastRouter => 1,
            Self::Balanced => 2,
            Self::FrontierHigh => 3,
            Self::FrontierXhigh => 4,
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system_one" | "system-one" | "decisions" | "jev" => Some(Self::SystemOne),
            "fast_router" | "fast-router" | "fast" | "light" | "mini" => Some(Self::FastRouter),
            "balanced" | "standard" | "medium" => Some(Self::Balanced),
            "frontier_high" | "frontier-high" | "frontier" | "high" => Some(Self::FrontierHigh),
            "frontier_xhigh" | "frontier-xhigh" | "xhigh" | "max" | "flagship" => {
                Some(Self::FrontierXhigh)
            }
            _ => None,
        }
    }

    /// Returns `true` when `self` satisfies `min_required` without an intelligence downgrade.
    /// Note: `SystemOne` is ONLY permitted on slots whose floor is explicitly `SystemOne` or
    /// `FastRouter` (router/categorizer), never on `Balanced`+ slots.
    pub fn satisfies(self, min_required: Self) -> bool {
        if self == Self::SystemOne {
            return matches!(min_required, Self::SystemOne | Self::FastRouter);
        }
        self.rank() >= min_required.rank()
    }
}

/// Infer the canonical [`ModelIntelligenceTier`] of any model identifier (supporting provider
/// prefixes `pi/`, `agy/`, `codex/`, `openai/`, `claude-cli/`, `anthropic/`, `gemini/`,
/// `decisions/`, `openai-decisions/`, `jev/`, `local/`, `ollama/` and reasoning suffixes `:xhigh`, `-xhigh`, etc.).
pub fn infer_model_intelligence_tier(model_spec: &str) -> ModelIntelligenceTier {
    let m = model_spec.trim().to_ascii_lowercase();
    if m.is_empty() {
        return ModelIntelligenceTier::Balanced;
    }
    // Master harness pairs (`driver -> worker`): conservatively take the minimum tier across legs
    // so a weak worker leg can never bypass a project's `coding_min_tier` floor.
    if let Some((driver, worker)) = m.split_once("->") {
        let d_tier = infer_model_intelligence_tier(driver);
        let w_tier = infer_model_intelligence_tier(worker);
        return if d_tier.rank() <= w_tier.rank() {
            d_tier
        } else {
            w_tier
        };
    }
    if m.starts_with("decisions/")
        || m.starts_with("openai-decisions/")
        || m == "openai-decisions"
        || m.starts_with("jev/")
        || m.contains("gemini-decision")
        || m.contains("jev-")
    {
        return ModelIntelligenceTier::SystemOne;
    }
    if m.starts_with("local/") || m.starts_with("ollama/") {
        return ModelIntelligenceTier::FastRouter;
    }
    if m.contains("flash-lite")
        || m.contains("luna")
        || m.contains("-mini")
        || m.contains("_mini")
        || m.contains("/mini")
        || m.contains("haiku")
        || m.contains("-nano")
        || m.contains("_nano")
        || m.ends_with("-low")
        || m.ends_with(":low")
    {
        // Note: frontier flagship models at `-low` (like `opus-low` or `neon-low`) are still at
        // least Balanced; weak/mini/luna models are strictly FastRouter.
        if m.contains("opus") || m.contains("neon") || m.contains("astra") {
            return ModelIntelligenceTier::Balanced;
        }
        return ModelIntelligenceTier::FastRouter;
    }
    if m.contains("xhigh") || m.contains(":max") || m.ends_with("-max") {
        if m.contains("neon")
            || m.contains("astra")
            || m.contains("opus")
            || m.contains("sol")
            || m.contains("o3")
        {
            return ModelIntelligenceTier::FrontierXhigh;
        }
        return ModelIntelligenceTier::FrontierHigh;
    }
    if m.contains("opus") || m.contains("claude-cli/opus") {
        return ModelIntelligenceTier::FrontierXhigh;
    }
    if m.contains("gemini-4-neon") || m.contains("gpt-6.3-astra") || m.contains("gpt-6.2-astra") {
        return ModelIntelligenceTier::FrontierHigh;
    }
    if m.contains("gpt-6.2-sol")
        || m.contains("gpt-6.1-sol")
        || m.contains("gpt-6-astra")
        || m.contains("gemini-4-carbon")
        || m.contains("sonnet-5-5-high")
        || m.contains("claude-sonnet-5-5")
        || m.contains("claude-cli/sonnet")
        || m.contains("deepseek-v4-pro")
        || m.contains("o3")
    {
        return ModelIntelligenceTier::FrontierHigh;
    }
    if m.contains("hydrogen") || m.contains("sonnet") || m.contains("gpt-5.4") || m.contains("gpt-6-sol") {
        return ModelIntelligenceTier::Balanced;
    }
    ModelIntelligenceTier::Balanced
}

/// One empirical model/provider entry maintained inside Quota Strategist's Model Expertise KB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelExpertiseEntryDto {
    /// Canonical model spec usable in `BuildingModelRegistry`, builders, or Agent Hall
    /// (e.g. `"pi/google-ai-ultra/gemini-4-neon"`, `"agy/claude-opus-5-5-high"`, `"decisions/gemini-decision-1"`).
    pub model_id: String,
    /// Quota pool billed when running this model (e.g. `"google-ai-ultra-external"`, `"antigravity-3p"`, `"openai-codex"`).
    pub provider_pool: String,
    /// Harness / backend kind (`"pi"`, `"agy"`, `"codex"`, `"openai"`, `"claude-cli"`, `"gemini"`, `"anthropic"`, `"decisions"`, `"jev"`, `"local"`).
    pub harness: String,
    pub intelligence_tier: ModelIntelligenceTier,
    #[serde(default)]
    pub best_for: Vec<String>,
    #[serde(default)]
    pub avoid_for: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub quota_characteristics: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caching_notes: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub operational_tips: String,
    #[serde(default)]
    pub verified_runs: u64,
    pub updated_at: DateTime<Utc>,
}

/// Minimum intelligence guardrail policy for a fleet slot or role class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotIntelligencePolicyDto {
    pub slot_key: String,
    pub label: String,
    pub min_intelligence_tier: ModelIntelligenceTier,
    #[serde(default = "default_true")]
    pub autonomous_lateral_swap_allowed: bool,
    #[serde(default = "default_true")]
    pub downgrade_requires_operator_approval: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// Category of empirical evidence authorizing a model promotion for a specific role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelProofKind {
    /// Live direct single-provider probe (zero silent fallback) testing tool-calling, JSON schema,
    /// Decisions/Jev routing, or role-specific reasoning assertions.
    LiveProbe,
    /// Side-by-side live probe comparing candidate model against the current incumbent on the exact
    /// same role fixture (accuracy, latency, cache hit rate).
    ShadowComparison,
    /// Observed real production reliability harvested from completed `execution_spans` (>=3 runs,
    /// >=85% success rate).
    ProductionTelemetry,
    /// Explicit operator authorization (e.g. via interactive Inbox/Chat decision or direct request).
    OperatorApproved,
}

impl ModelProofKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LiveProbe => "live_probe",
            Self::ShadowComparison => "shadow_comparison",
            Self::ProductionTelemetry => "production_telemetry",
            Self::OperatorApproved => "operator_approved",
        }
    }
}

/// Durable empirical proof verifying that a specific `model_id` works reliably for `target_role`.
/// Required by the runtime Proof Gate before Quota Strategist can promote a model onto any slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelProofRecordDto {
    pub id: String,
    pub model_id: String,
    /// Canonical role key (e.g. `"categorizer"`, `"inbox_steward"`, `"project_manager"`,
    /// `"system_ops"`, `"quota_strategist"`, `"project_builder"`, `"agent_profile"`).
    pub target_role: String,
    pub proof_kind: ModelProofKind,
    pub passed: bool,
    /// `0..=100` assertion / reliability score.
    pub score_percent: u8,
    pub checks_passed: u32,
    pub checks_total: u32,
    pub latency_ms: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared_against_model: Option<String>,
    #[serde(deserialize_with = "deserialize_proof_evidence")]
    pub evidence_summary: String,
    pub verified_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

fn deserialize_proof_evidence<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let mut evidence = String::deserialize(deserializer)?;
    if evidence.starts_with("Observed ")
        && let Some((prefix, _)) = evidence.split_once("% prompt cache)")
        && let Some((before, value)) = prefix.rsplit_once(", ")
        && let Ok(percent) = value.parse::<f64>()
        && !(0.0..=100.0).contains(&percent)
    {
        let normalized = if percent.is_nan() {
            0.0
        } else {
            percent.clamp(0.0, 100.0)
        };
        evidence.replace_range(before.len() + 2..prefix.len(), &format!("{normalized:.1}"));
    }
    Ok(evidence)
}

#[test]
fn reads_legacy_observed_cache_evidence_with_bounded_ratio() {
    use serde::de::IntoDeserializer;
    let raw = "Observed 4/4 completed real prod spans (100% success, avg 20ms, 814.6% prompt cache) over last 24h.";
    let evidence = deserialize_proof_evidence::<
        serde::de::value::StrDeserializer<'_, serde::de::value::Error>,
    >(raw.into_deserializer())
    .unwrap();
    assert_eq!(evidence, raw.replace("814.6%", "100.0%"));
}

/// Normalize a slot/target key into its canonical proof role (e.g. `"project_manager:world-economy"`
/// -> `"project_manager"`, `"project_builder:scout"` -> `"project_builder"`).
pub fn normalize_proof_role(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.starts_with("project_manager:") || trimmed == "pm" {
        return "project_manager".to_string();
    }
    if trimmed.starts_with("project_builder") || trimmed == "builder" || trimmed == "coding_builder" {
        return "project_builder".to_string();
    }
    if trimmed.starts_with("agent_profile") || trimmed == "specialist" {
        return "agent_profile".to_string();
    }
    match trimmed.as_str() {
        "belt" | "router" | "machine_categorizer" => "categorizer".to_string(),
        "outbound_bus" | "composer" => "outbound_composer".to_string(),
        "general_q" | "lane_q_ai" | "q" => "lane_q".to_string(),
        "lookback" | "unsure" | "lane_unsure_ai" => "lane_unsure".to_string(),
        "lane_ops" | "ops" => "system_ops".to_string(),
        "goals" | "lane_goals" => "goal_director".to_string(),
        "quota" | "quota-strategist" => "quota_strategist".to_string(),
        "trier" | "human-trier" => "human_trier".to_string(),
        "inbox" | "steward" | "inbox-steward" => "inbox_steward".to_string(),
        other => other.to_string(),
    }
}

/// Normalize a model spec for proof matching (case-insensitive, trims whitespace, treats bare
/// `google-ai-ultra/*` as equivalent to `pi/google-ai-ultra/*` and bare `gpt-*` as `codex/gpt-*`).
pub fn canonical_proof_model_key(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("google-ai-ultra/") {
        return format!("pi/{lower}");
    }
    if lower.starts_with("gpt-") || lower.starts_with("o3") || lower.starts_with("o4-") {
        return format!("codex/{lower}");
    }
    lower
}

/// Durable audit trail entry recording every fleet model change performed by Quota Strategist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelExpertiseChangeRecordDto {
    pub id: String,
    /// `"building"`, `"project_builder"`, or `"agent_profile"`.
    pub target_kind: String,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_model: Option<String>,
    pub new_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_harness: Option<String>,
    pub rationale: String,
    #[serde(default)]
    pub operator_approved: bool,
    /// Empirical proof record ID (`prf-...`) that authorized this model update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_id: Option<String>,
    /// Short summary of the empirical evidence that authorized this model update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_summary: Option<String>,
    pub changed_at: DateTime<Utc>,
}

/// Quota Strategist's durable, transparent Model Expertise Knowledge Base.
/// Exposed verbatim in Context Transparency & Goals/Quota UI so zero prompts or policies are hidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelExpertiseKbDto {
    pub operator_philosophy: String,
    #[serde(default)]
    pub playbook_markdown: String,
    #[serde(default)]
    pub models: Vec<ModelExpertiseEntryDto>,
    #[serde(default)]
    pub slot_policies: Vec<SlotIntelligencePolicyDto>,
    /// Durable empirical proof records verifying `(model_id, target_role)` performance before promotion.
    #[serde(default)]
    pub proofs: Vec<ModelProofRecordDto>,
    #[serde(default)]
    pub recent_changes: Vec<ModelExpertiseChangeRecordDto>,
    pub updated_at: DateTime<Utc>,
}

impl ModelExpertiseKbDto {
    /// Locate the freshest valid, passing, non-expired empirical proof authorizing `model_id` for
    /// `target_role` at or above `min_score_percent`.
    pub fn find_valid_proof(
        &self,
        model_id: &str,
        target_role: &str,
        min_score_percent: u8,
        now: DateTime<Utc>,
    ) -> Option<&ModelProofRecordDto> {
        let want_model = canonical_proof_model_key(model_id);
        let want_role = normalize_proof_role(target_role);
        self.proofs
            .iter()
            .filter(|p| {
                p.passed
                    && p.score_percent >= min_score_percent
                    && canonical_proof_model_key(&p.model_id) == want_model
                    && normalize_proof_role(&p.target_role) == want_role
                    && p.expires_at.is_none_or(|exp| exp > now)
            })
            .max_by_key(|p| p.verified_at)
    }

    /// Record or replace a proof entry (keeping the latest 60 empirical proof records sorted newest first).
    pub fn record_proof(&mut self, proof: ModelProofRecordDto) {
        let key_m = canonical_proof_model_key(&proof.model_id);
        let key_r = normalize_proof_role(&proof.target_role);
        let kind = proof.proof_kind;
        // Replace older proof of the same `(model, role, kind)` so proofs stay crisp and non-duplicative.
        self.proofs.retain(|existing| {
            !(canonical_proof_model_key(&existing.model_id) == key_m
                && normalize_proof_role(&existing.target_role) == key_r
                && existing.proof_kind == kind)
        });
        self.proofs.insert(0, proof);
        if self.proofs.len() > 60 {
            self.proofs.truncate(60);
        }
    }
}

/// Construct the initial curated Model Expertise KB grounded in the operator's frontier-first philosophy.
pub fn default_model_expertise_kb(now: DateTime<Utc>) -> ModelExpertiseKbDto {
    ModelExpertiseKbDto {
        operator_philosophy: "Prove before promoting: Quota Strategist has full authority to update models across buildings, builders, and Agent Hall profiles ONLY after gathering real empirical proof (direct single-provider probe, shadow comparison against the incumbent, or verified production telemetry) showing the candidate model works reliably for that exact role. Prefer the best frontier models at extra high (xhigh) for coding builders, complex Project Managers, and deep architectural reasoning. NEVER blindly put weak/dumb models into builders or critical reasoning slots. Always ask the operator via Chat/Inbox before lowering intelligence below any slot's floor, attaching your empirical proof numbers.".to_string(),
        playbook_markdown: "## Live Model Operations Playbook\n- **Coding Builders (`project_builder:*`):** Frontier floor (`frontier_high` / `frontier_xhigh`). Safe lateral swaps: `pi` + `google-ai-ultra/gemini-4-neon` (unmetered monthly external pool, ~92% cached), `agy` + `gemini-4-neon-xhigh` (Gemini weekly pool), `agy` + `claude-opus-5-5-high` (Antigravity 3P weekly pool), `codex` + `gpt-6.3-astra:xhigh` (Codex 7-day pool). Reserve `master` multi-agent driver strictly for explicit flagship passes so it does not silently drain Codex.\n- **Project Managers & System Ops (`project_manager`, `system_ops`):** Keep at `frontier_high`+ (e.g. `pi/google-ai-ultra/gemini-4-neon`, `agy/claude-opus-5-5-high`, `agy/claude-sonnet-5-5-high`, or cached `codex/gpt-6.3-astra`). Never downgrade to `gpt-6-luna` or `flash-lite` without operator sign-off.\n- **Control-Plane Strategists (`quota_strategist`, `goal_director`, `human_trier`, `lane_q`):** `balanced`+ tier works reliably (`pi/google-ai-ultra/gemini-4-neon`, `pi/google-ai-ultra/gemini-4-hydrogen`, `agy/claude-sonnet-5-5-high`). Moving these off Codex eliminates tens of millions of uncached weekly Codex tokens.\n- **Router & Curators (`categorizer`, `inbox_steward`, `outbound_composer`, `lane_unsure`):** Ideal candidates for System One zero-output-token primitives (`openai-decisions/gpt-6-luna` with `OPENAI_API_KEY`, `decisions/gemini-decision-2` / `decisions/gemini-decision-1` with `GEMINI_API_KEY`, `jev/jev-latest` with `TYPESAFE_API_KEY`) on `categorizer` and Inbox Steward pre-triage, or fast low-overhead `pi/google-ai-ultra/gemini-4-hydrogen` / `agy/claude-sonnet-5-5-low`.".to_string(),
        models: vec![
            ModelExpertiseEntryDto {
                model_id: "codex/gpt-6.3-astra:xhigh".to_string(),
                provider_pool: "openai-codex".to_string(),
                harness: "codex".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierXhigh,
                best_for: vec!["coding_builder".into(), "complex_debugging".into(), "project_manager".into()],
                avoid_for: vec!["high_frequency_sweeps".into(), "routine_inbox_curation".into()],
                quota_characteristics: "High weekly weight on OpenAI Codex 7-day pool; xhigh reasoning output tokens burn quota quickly when uncached or driving Master loops.".to_string(),
                caching_notes: "Strong prompt caching when sticky prompt_cache_key is set; coding builders hit 95-98% cache.".to_string(),
                operational_tips: "Protect for high-leverage coding & deep reasoning; move high-frequency control-plane sweeps off Codex.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "pi/google-ai-ultra/gemini-4-neon".to_string(),
                provider_pool: "google-ai-ultra-external".to_string(),
                harness: "pi".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                best_for: vec!["coding_builder".into(), "project_manager".into(), "system_ops".into(), "quota_strategist".into()],
                avoid_for: vec![],
                quota_characteristics: "Draws from Google AI Ultra External Harnesses monthly pool (large headroom, independent of Codex and Antigravity weekly limits).".to_string(),
                caching_notes: "Minimal ~520-token CLI overhead in headless --no-tools mode; 90-94% cache hit rate on coding builders.".to_string(),
                operational_tips: "Top lateral frontier swap for coding builders (e.g. world-economy) and control-plane buildings when Codex is over-burning. Supports `:xhigh` suffix for peak reasoning.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "pi/google-ai-ultra/gemini-4-neon:xhigh".to_string(),
                provider_pool: "google-ai-ultra-external".to_string(),
                harness: "pi".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierXhigh,
                best_for: vec!["coding_builder".into(), "project_manager".into(), "deep_architecture".into()],
                avoid_for: vec!["outbound_composer".into(), "categorizer".into()],
                quota_characteristics: "Separate Google AI Ultra External Harnesses monthly pool at peak xhigh thinking.".to_string(),
                caching_notes: "Ultra-lean headless prefix (~520 tokens) with native Google Interactions caching.".to_string(),
                operational_tips: "Best drop-in frontier-xhigh replacement for Codex xhigh builders & complex PMs.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "pi/google-ai-ultra/gemini-4-hydrogen".to_string(),
                provider_pool: "google-ai-ultra-external".to_string(),
                harness: "pi".to_string(),
                intelligence_tier: ModelIntelligenceTier::Balanced,
                best_for: vec!["categorizer".into(), "inbox_steward".into(), "outbound_composer".into(), "quota_strategist".into(), "lane_q".into(), "lane_unsure".into()],
                avoid_for: vec!["coding_builder".into()],
                quota_characteristics: "Fast, low-latency, separate Google AI Ultra External monthly pool (~1.3s API latency).".to_string(),
                caching_notes: "Lean ~520-token system overhead; great default for fast control-plane buildings.".to_string(),
                operational_tips: "Use for control-plane orchestration, routing, and inbox curation to keep Codex free for flagship coding.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "agy/gemini-4-neon-xhigh".to_string(),
                provider_pool: "google-ai-ultra".to_string(),
                harness: "agy".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierXhigh,
                best_for: vec!["coding_builder".into(), "specialist_research".into(), "qa_pass".into(), "cram_burn".into()],
                avoid_for: vec!["tiny_single_turn_routing".into()],
                quota_characteristics: "Antigravity Gemini weekly pool — ideal for heavy cram/final_sprint burn and frontier research/QA/coding.".to_string(),
                caching_notes: "Reports cache_read_tokens (~50%+ reuse on repeated turns); ~18k built-in agent harness context.".to_string(),
                operational_tips: "Escalate here during Gemini weekly cram/final_sprint instead of lightweight hydrogen.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "agy/claude-opus-5-5-high".to_string(),
                provider_pool: "antigravity-3p".to_string(),
                harness: "agy".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierXhigh,
                best_for: vec!["coding_builder".into(), "project_manager".into(), "system_ops".into(), "deep_review".into()],
                avoid_for: vec!["tiny_single_turn_routing".into()],
                quota_characteristics: "Separate Antigravity 3P Claude & GPT weekly pool (often 90%+ untouched headroom!).".to_string(),
                caching_notes: "Strong Anthropic cache_read_tokens reuse on multi-turn sessions.".to_string(),
                operational_tips: "Prime frontier lateral swap when Codex is over-burning or Gemini weekly is near its floor.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "agy/claude-sonnet-5-5-high".to_string(),
                provider_pool: "antigravity-3p".to_string(),
                harness: "agy".to_string(),
                intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                best_for: vec!["project_manager".into(), "quota_strategist".into(), "goal_director".into(), "inbox_steward".into()],
                avoid_for: vec![],
                quota_characteristics: "Separate Antigravity 3P Claude & GPT weekly pool — fast (~1.5s) and high intelligence.".to_string(),
                caching_notes: "Reports cache_read_tokens (~50%+ cached).".to_string(),
                operational_tips: "Great high-intelligence control-plane option using the abundant Antigravity 3P pool.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "openai-decisions/gpt-6-luna".to_string(),
                provider_pool: "openai-api".to_string(),
                harness: "openai-decisions".to_string(),
                intelligence_tier: ModelIntelligenceTier::SystemOne,
                best_for: vec!["categorizer".into(), "intent_routing".into(), "triage_gating".into(), "inbox_pre_triage".into()],
                avoid_for: vec!["coding_builder".into(), "project_manager".into(), "prose_generation".into()],
                quota_characteristics: "OpenAI Decisions API (POST /v1/decisions, OPENAI_API_KEY): evaluates parallel choice/predicate judgments in 1 pass with ZERO output tokens and calibrated probabilities.".to_string(),
                caching_notes: "Single forward pass over shared input; ideal for Categorizer routing and Inbox Steward pre-triage when OPENAI_API_KEY is configured.".to_string(),
                operational_tips: "Preferred OpenAI System One backend for Categorizer and Inbox Steward pre-triage when OPENAI_API_KEY is available.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "decisions/gemini-decision-2".to_string(),
                provider_pool: "google-gemini-api".to_string(),
                harness: "decisions".to_string(),
                intelligence_tier: ModelIntelligenceTier::SystemOne,
                best_for: vec!["categorizer".into(), "intent_routing".into(), "triage_gating".into()],
                avoid_for: vec!["coding_builder".into(), "project_manager".into(), "prose_generation".into()],
                quota_characteristics: "Google Gemini Decisions API v2 (POST /v1beta/decisions, GEMINI_API_KEY): higher accuracy and lower latency than v1 at the same price, full [0,1] noul calibration, ZERO output tokens.".to_string(),
                caching_notes: "Single forward pass over shared input; automatically escalates multi-intent, path/work-ID, or low-confidence messages to fallback LLM.".to_string(),
                operational_tips: "Preferred Google Decisions API backend for the Router/Categorizer building when GEMINI_API_KEY is configured.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "decisions/gemini-decision-1".to_string(),
                provider_pool: "google-gemini-api".to_string(),
                harness: "decisions".to_string(),
                intelligence_tier: ModelIntelligenceTier::SystemOne,
                best_for: vec!["categorizer".into(), "intent_routing".into(), "triage_gating".into()],
                avoid_for: vec!["coding_builder".into(), "project_manager".into(), "prose_generation".into()],
                quota_characteristics: "Google Gemini Decisions API v1 (POST /v1beta/decisions, GEMINI_API_KEY): evaluates parallel choice/noul/score judgments in 1 pass with ZERO output tokens.".to_string(),
                caching_notes: "Single forward pass over shared input; automatically escalates multi-intent or low-confidence messages to fallback LLM.".to_string(),
                operational_tips: "Initial Gemini Decisions API backend; prefer decisions/gemini-decision-2 when available.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "jev/jev-latest".to_string(),
                provider_pool: "typesafe-jev".to_string(),
                harness: "jev".to_string(),
                intelligence_tier: ModelIntelligenceTier::SystemOne,
                best_for: vec!["categorizer".into(), "intent_routing".into(), "triage_gating".into()],
                avoid_for: vec!["coding_builder".into(), "project_manager".into(), "prose_generation".into()],
                quota_characteristics: "TypeSafe Jev System One API (POST /v1/systemone, TYPESAFE_API_KEY): calibrated choice/noul/score probabilities in 1 pass with minimal latency.".to_string(),
                caching_notes: "Structured typed answers with confidence thresholds; ambiguous or multi-clause bursts escalate cleanly to fallback LLM.".to_string(),
                operational_tips: "Alternative specialized System One router primitive when TYPESAFE_API_KEY is configured.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
            ModelExpertiseEntryDto {
                model_id: "codex/gpt-6-luna".to_string(),
                provider_pool: "openai-codex".to_string(),
                harness: "codex".to_string(),
                intelligence_tier: ModelIntelligenceTier::FastRouter,
                best_for: vec!["outbound_composer".into(), "lane_unsure".into()],
                avoid_for: vec!["coding_builder".into(), "project_manager".into(), "system_ops".into()],
                quota_characteristics: "Lightweight OpenAI Codex model — still draws from the Codex 7-day pool; prefer non-Codex pools when Codex is conserving.".to_string(),
                caching_notes: "Supports prompt_cache_key; much lower intelligence than Astra/Neon/Opus.".to_string(),
                operational_tips: "NEVER place on coding builders, Project Managers, or System Ops without explicit operator approval.".to_string(),
                verified_runs: 0,
                updated_at: now,
            },
        ],
        slot_policies: vec![
            SlotIntelligencePolicyDto {
                slot_key: "project_builder".to_string(),
                label: "Coding Builders (All Projects)".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Prefer frontier_xhigh (gpt-6.3-astra:xhigh, gemini-4-neon:xhigh, claude-opus-5-5-high) or frontier_high (pi/gemini-4-neon). NEVER blindly put weak/dumb models on builders.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "project_manager".to_string(),
                label: "Project Manager Buildings".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Orchestrates architecture, review decisions, and task decomposition; keep at frontier_high or frontier_xhigh.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "system_ops".to_string(),
                label: "System Ops Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Runs host diagnostics, DB/infra operations, and recovery; requires frontier_high+.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "quota_strategist".to_string(),
                label: "Quota Strategist Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::Balanced,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Runs frequent autonomous sweeps; prefers non-Codex balanced/frontier models (pi/gemini-4-neon, pi/gemini-4-hydrogen, agy/claude-sonnet-5-5-high).".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "efficiency_architect".to_string(),
                label: "Efficiency Architect Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FrontierHigh,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Diagnoses fleet-wide prompt misalignment, token/cache waste, and Anvil self-improvement fixes; requires frontier_high+.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "goal_director".to_string(),
                label: "Goal Director Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::Balanced,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Manages global goal ledger and priorities.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "human_trier".to_string(),
                label: "Human Trier QA Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::Balanced,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: true,
                notes: "Exploratory QA testing; scales up to frontier_xhigh during cram.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "inbox_steward".to_string(),
                label: "Inbox Steward Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FastRouter,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: false,
                notes: "Inbox deduplication & bundling; works cleanly on fast/balanced non-Codex models.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "categorizer".to_string(),
                label: "Router / Categorizer Belt".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::SystemOne,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: false,
                notes: "Supports OpenAI Decisions API (openai-decisions/gpt-6-luna), Gemini Decisions API (decisions/gemini-decision-2, decisions/gemini-decision-1), TypeSafe Jev (jev/jev-latest) with automatic fallback escalation, or fast/balanced LLMs.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "outbound_composer".to_string(),
                label: "Outbound Composer Bus".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FastRouter,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: false,
                notes: "Formats concise chat replies; fast low-latency non-Codex models excel here.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "lane_q".to_string(),
                label: "General Q&A Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::Balanced,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: false,
                notes: "Answers general questions cleanly.".to_string(),
            },
            SlotIntelligencePolicyDto {
                slot_key: "lane_unsure".to_string(),
                label: "Lookback / Clarification Building".to_string(),
                min_intelligence_tier: ModelIntelligenceTier::FastRouter,
                autonomous_lateral_swap_allowed: true,
                downgrade_requires_operator_approval: false,
                notes: "Asks concise clarifying questions.".to_string(),
            },
        ],
        proofs: Vec::new(),
        recent_changes: Vec::new(),
        updated_at: now,
    }
}

/// How an incoming-reset Quota Drain Campaign was registered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaDrainSource {
    #[default]
    OperatorChat,
    OperatorUi,
    OperatorCli,
    ExternalWatcher,
    ApiIngest,
}

impl QuotaDrainSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OperatorChat => "operator_chat",
            Self::OperatorUi => "operator_ui",
            Self::OperatorCli => "operator_cli",
            Self::ExternalWatcher => "external_watcher",
            Self::ApiIngest => "api_ingest",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "operator_chat" | "chat" => Some(Self::OperatorChat),
            "operator_ui" | "ui" | "studio" | "desktop" => Some(Self::OperatorUi),
            "operator_cli" | "cli" => Some(Self::OperatorCli),
            "external_watcher" | "watcher" | "telegram" | "feed" => Some(Self::ExternalWatcher),
            "api_ingest" | "api" | "ingest" | "webhook" => Some(Self::ApiIngest),
            _ => None,
        }
    }
}

/// Lifecycle state of a Quota Drain Campaign.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaDrainStatus {
    /// Armed and actively draining quota via Quota Strategist dispatches until `reset_at`
    /// (or target floor / early provider reset / operator cancellation).
    #[default]
    Active,
    /// Automatically finished when `reset_at` arrived, provider reset early, or target floor reached.
    Completed,
    /// Explicitly stopped by the operator or Quota Strategist.
    Cancelled,
}

impl QuotaDrainStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// How an active Quota Drain Campaign chooses work to burn usage on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaDrainMode {
    /// Go hard on prioritized work across eligible projects ("things that need to get done":
    /// focus-ranked projects, pending reviews/QA/specialists, active Global Goals).
    #[default]
    Priorities,
    /// Direct the burn specifically toward named projects, goals, agent profiles, and/or
    /// an explicit `focus_directive` objective.
    Directed,
}

impl QuotaDrainMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Priorities => "priorities",
            Self::Directed => "directed",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "priorities" | "priority" | "general" | "backlog" | "default" | "all" => {
                Some(Self::Priorities)
            }
            "directed" | "specific" | "focused" | "targeted" | "custom" => Some(Self::Directed),
            _ => None,
        }
    }
}

fn default_drain_target_floor_percent() -> f64 {
    2.0
}

fn default_drain_burst_floor_percent() -> f64 {
    5.0
}

fn default_drain_max_concurrent() -> u32 {
    5
}

/// Durable incoming-reset Quota Drain Campaign.
///
/// Overrides a provider pool's effective reset deadline (`min(api_reset_at, reset_at)`), drops
/// the pool's reserve floor to `target_floor_percent`, ramps Quota Strategist dispatch concurrency
/// & refill speed immediately, and steers `pm_review_brief` / `qa_pass` / `specialist_run`
/// dispatches without mutating project coding builder assignments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaDrainCampaignDto {
    #[serde(default)]
    pub id: String,
    /// Canonical subscription quota pool (`openai-codex`, `anthropic-claude`, `google-ai-ultra`,
    /// `antigravity-3p`, `google-ai-ultra-external`).
    pub provider: String,
    /// Known incoming reset timestamp (UTC).
    pub reset_at: DateTime<Utc>,
    #[serde(default)]
    pub status: QuotaDrainStatus,
    #[serde(default)]
    pub mode: QuotaDrainMode,
    /// Short human-readable title (auto-generated if omitted).
    #[serde(default)]
    pub title: String,
    /// Optional free-form directive steering what to burn quota on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_directive: String,
    /// Optional target project IDs (empty or `["*"]` means all eligible non-paused projects).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_projects: Vec<String>,
    /// Optional excluded project IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    /// Optional Global Goal IDs prioritized during this drain.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_goal_ids: Vec<String>,
    /// Optional preferred Agent Hall profile IDs (e.g. `human-trier`, `world-economy-web-research`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_agent_profiles: Vec<String>,
    /// Optional allowed dispatch modes (`pm_review_brief`, `qa_pass`, `specialist_run`).
    /// Empty means all modes are eligible.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatch_modes: Vec<QuotaDispatchMode>,
    /// Target remaining % floor to drain down to (0.0..=50.0, default 2.0%).
    #[serde(default = "default_drain_target_floor_percent")]
    pub target_floor_percent: f64,
    /// Short-window (5h) burst guard floor during this drain (0.0..=50.0, default 5.0%;
    /// `0.0` allows draining straight through the 5h window into a full reset).
    #[serde(default = "default_drain_burst_floor_percent")]
    pub burst_floor_percent: f64,
    /// Target parallel Quota Strategist dispatch slots while active (1..=6, default 5).
    #[serde(default = "default_drain_max_concurrent")]
    pub max_concurrent_runs: u32,
    /// Whether this drain may dispatch onto projects with active/queued work (default: true).
    #[serde(default = "default_true")]
    pub allow_busy_projects: bool,
    /// How this drain was registered.
    #[serde(default)]
    pub source: QuotaDrainSource,
    /// Optional provenance label (e.g. `"chat"`, `"studio"`, `"telegram:@codex_alerts"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    /// Optional idempotency / deduplication key for future watchers & webhook forwarders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    /// Optional raw announcement text captured at ingest time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_notice: Option<String>,
    /// Remaining % observed when the drain started (if metered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_remaining_percent: Option<f64>,
    /// Latest remaining % observed while active (if metered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_remaining_percent: Option<f64>,
    /// Count of Quota Strategist dispatches staged for this drain campaign.
    #[serde(default)]
    pub dispatches_staged: u64,
    /// Completion or cancellation reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

impl QuotaDrainCampaignDto {
    pub fn clamped(mut self) -> Self {
        let canonical_pool = crate::normalize_subscription_quota_pool(&self.provider)
            .map(str::to_string)
            .unwrap_or_else(|| self.provider.trim().to_ascii_lowercase());
        self.provider = canonical_pool;
        self.target_floor_percent = if self.target_floor_percent.is_finite() {
            (self.target_floor_percent.clamp(0.0, 50.0) * 10.0).round() / 10.0
        } else {
            default_drain_target_floor_percent()
        };
        self.burst_floor_percent = if self.burst_floor_percent.is_finite() {
            (self.burst_floor_percent.clamp(0.0, 50.0) * 10.0).round() / 10.0
        } else {
            default_drain_burst_floor_percent()
        };
        self.max_concurrent_runs = self.max_concurrent_runs.clamp(1, 6);
        self.title = self.title.trim().chars().take(140).collect();
        self.focus_directive = self.focus_directive.trim().chars().take(1600).collect();
        self.target_projects = self
            .target_projects
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.excluded_projects = self
            .excluded_projects
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.target_goal_ids = self
            .target_goal_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.target_agent_profiles = self
            .target_agent_profiles
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.source_label = self
            .source_label
            .map(|s| s.trim().chars().take(120).collect::<String>())
            .filter(|s| !s.is_empty());
        self.dedupe_key = self
            .dedupe_key
            .map(|s| s.trim().chars().take(160).collect::<String>())
            .filter(|s| !s.is_empty());
        self.raw_notice = self
            .raw_notice
            .map(|s| s.trim().chars().take(1000).collect::<String>())
            .filter(|s| !s.is_empty());
        if self.mode == QuotaDrainMode::Priorities
            && (!self.focus_directive.is_empty()
                || (!self.target_projects.is_empty()
                    && !self.target_projects.iter().any(|p| p == "*"))
                || !self.target_agent_profiles.is_empty())
        {
            self.mode = QuotaDrainMode::Directed;
        }
        if self.title.is_empty() {
            let short_pool = match self.provider.as_str() {
                "openai-codex" => "Codex",
                "anthropic-claude" => "Claude",
                "google-ai-ultra" => "Gemini Ultra",
                "antigravity-3p" => "Antigravity 3P",
                "google-ai-ultra-external" => "Google External",
                other => other,
            };
            self.title = format!(
                "{short_pool} Reset Drain ({})",
                self.reset_at.format("%b %d %H:%M UTC")
            );
        }
        self
    }

    pub fn is_active_at(&self, now: DateTime<Utc>) -> bool {
        self.status == QuotaDrainStatus::Active && self.reset_at > now
    }

    pub fn seconds_remaining_at(&self, now: DateTime<Utc>) -> u64 {
        self.reset_at
            .signed_duration_since(now)
            .num_seconds()
            .max(0) as u64
    }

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

    /// Synthetic `goal_id` used when a drain-backed dispatch has no parent Global Goal.
    pub fn synthetic_goal_id(&self) -> String {
        format!("drain:{}", self.id)
    }
}

/// Watcher- & API-friendly request payload for ingesting an incoming quota reset notice
/// (accepts either structured fields OR a raw announcement `notice_text` such as a Telegram alert).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaResetNoticeIngestRequestDto {
    /// Optional raw announcement text (e.g. `"Codex will reset by Dec 25 21:00 UTC"`).
    /// Parsed deterministically when `provider` or `reset_at` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_text: Option<String>,
    /// Optional explicit provider pool or alias (`codex`, `claude`, `google-ai-ultra`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional explicit reset deadline (RFC3339 or human UTC string such as `"Dec 25 21:00 UTC"` or `"in 3h"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<QuotaDrainMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_directive: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_goal_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_agent_profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatch_modes: Vec<QuotaDispatchMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_floor_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_floor_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_runs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_busy_projects: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<QuotaDrainSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
}

/// Result of deterministically parsing a human or watcher-forwarded reset announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuotaResetNotice {
    pub provider: String,
    pub reset_at: DateTime<Utc>,
}

fn parse_month_name(tok: &str) -> Option<u32> {
    match tok.trim().trim_end_matches('.').to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_clock_hms(raw: &str) -> Option<(u32, u32, u32)> {
    let cleaned = raw.trim().trim_end_matches(|c: char| matches!(c, ',' | '.' | ';' | ')'));
    let lower = cleaned.to_ascii_lowercase();
    let (base, is_pm, is_am) = if let Some(b) = lower.strip_suffix("pm") {
        (b.trim(), true, false)
    } else if let Some(b) = lower.strip_suffix("am") {
        (b.trim(), false, true)
    } else {
        (lower.as_str(), false, false)
    };
    let mut parts = base.split(':');
    let h_raw = parts.next()?.parse::<u32>().ok()?;
    let m = match parts.next() {
        Some(ms) => ms.parse::<u32>().ok()?,
        None if is_am || is_pm => 0,
        None => return None,
    };
    let s = match parts.next() {
        Some(ss) => ss.parse::<u32>().ok()?,
        None => 0,
    };
    if parts.next().is_some() || m > 59 || s > 59 {
        return None;
    }
    let h = if is_pm {
        if h_raw == 0 || h_raw > 12 {
            return None;
        }
        if h_raw == 12 { 12 } else { h_raw + 12 }
    } else if is_am {
        if h_raw == 0 || h_raw > 12 {
            return None;
        }
        if h_raw == 12 { 0 } else { h_raw }
    } else {
        if h_raw > 23 {
            return None;
        }
        h_raw
    };
    Some((h, m, s))
}

fn make_utc_datetime(year: i32, month: u32, day: u32, h: u32, m: u32, s: u32) -> Option<DateTime<Utc>> {
    let date = chrono::NaiveDate::from_ymd_opt(year, month, day)?;
    let dt = date.and_hms_opt(h, m, s)?;
    Some(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc))
}

fn resolve_month_day_year(month: u32, day: u32, h: u32, m: u32, s: u32, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    use chrono::Datelike;
    let cur_year = now.year();
    let cand = make_utc_datetime(cur_year, month, day, h, m, s)?;
    // If the month/day already passed by more than 12 hours this year, roll forward to next year
    // (e.g. announcing "Jan 2 00:00 UTC" on Dec 28).
    if cand < now - chrono::Duration::hours(12) {
        make_utc_datetime(cur_year + 1, month, day, h, m, s)
    } else {
        Some(cand)
    }
}

fn parse_relative_duration_secs(raw: &str) -> Option<i64> {
    let lower = raw.trim().to_ascii_lowercase();
    let body = lower.strip_prefix("in ").unwrap_or(&lower).trim();
    if body.is_empty() {
        return None;
    }
    let mut total_secs: i64 = 0;
    let mut matched = false;
    let tokens: Vec<&str> = body.split_whitespace().collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].trim_matches(|c: char| matches!(c, ',' | '.' | ';'));
        if tok.is_empty() || tok == "and" {
            i += 1;
            continue;
        }
        // Compact form: `2h30m`, `90m`, `3h`, `1d`
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit())
            && tok.chars().any(|c| c.is_ascii_alphabetic())
        {
            let bytes = tok.as_bytes();
            let mut pos = 0usize;
            while pos < bytes.len() {
                let num_start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                if pos == num_start {
                    break;
                }
                let val = tok[num_start..pos].parse::<i64>().ok()?;
                let unit_start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
                    pos += 1;
                }
                let unit = &tok[unit_start..pos];
                let mult = match unit {
                    "d" | "day" | "days" => 86_400,
                    "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                    "m" | "min" | "mins" | "minute" | "minutes" => 60,
                    "s" | "sec" | "secs" | "second" | "seconds" => 1,
                    _ => return None,
                };
                total_secs = total_secs.saturating_add(val.saturating_mul(mult));
                matched = true;
            }
            i += 1;
            continue;
        }
        // Spaced form: `3 hours`, `45 mins`, `2 days`
        if let Ok(val) = tok.parse::<i64>()
            && i + 1 < tokens.len()
        {
            let unit = tokens[i + 1].trim_matches(|c: char| matches!(c, ',' | '.' | ';'));
            let mult = match unit {
                "d" | "day" | "days" => 86_400,
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                "m" | "min" | "mins" | "minute" | "minutes" => 60,
                "s" | "sec" | "secs" | "second" | "seconds" => 1,
                _ => break,
            };
            total_secs = total_secs.saturating_add(val.saturating_mul(mult));
            matched = true;
            i += 2;
            continue;
        }
        break;
    }
    if matched && total_secs > 0 {
        Some(total_secs)
    } else {
        None
    }
}

/// Deterministically parse a reset timestamp from RFC3339 or common human/announcement formats:
/// - RFC3339 (`2026-12-25T21:00:00Z`, `2026-12-25T15:00:00-06:00`)
/// - ISO date + time (`2026-12-25 21:00 UTC`, `2026-12-25 21:00`)
/// - Month + Day + Time (`Dec 25 21:00 UTC`, `Dec 25, 2026 at 21:00 UTC`, `December 25th 9pm UTC`)
/// - Relative (`in 3 hours`, `in 2h30m`, `in 45m`, `today 21:00 UTC`, `tomorrow 00:00 UTC`)
pub fn parse_reset_timestamp_loose(raw: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("reset_at timestamp is required".to_string());
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(epoch) = trimmed.parse::<i64>()
        && epoch > 1_700_000_000
        && let Some(dt) = DateTime::<Utc>::from_timestamp(epoch, 0)
    {
        return Ok(dt);
    }

    // Relative duration (`in 2h`, `in 90 minutes`, `3h30m`)
    if let Some(secs) = parse_relative_duration_secs(trimmed) {
        return Ok(now + chrono::Duration::seconds(secs));
    }

    // Strip common filler words and scan tokens cleanly.
    let norm = trimmed.replace([',', '(', ')'], " ");
    let tokens: Vec<&str> = norm.split_whitespace().collect();

    // 1. ISO date `YYYY-MM-DD` followed by optional `T`/`at` and clock `HH:MM[:SS]`.
    for (i, tok) in tokens.iter().enumerate() {
        let candidate = tok.trim_end_matches(|c: char| matches!(c, ',' | '.'));
        if let Ok(dt) = DateTime::parse_from_rfc3339(candidate) {
            return Ok(dt.with_timezone(&Utc));
        }
        if candidate.len() == 10
            && candidate.as_bytes()[4] == b'-'
            && candidate.as_bytes()[7] == b'-'
            && let Ok(date) = chrono::NaiveDate::parse_from_str(candidate, "%Y-%m-%d")
        {
            let mut time_opt = None;
            for next in tokens.iter().skip(i + 1).take(3) {
                let nlow = next.to_ascii_lowercase();
                if matches!(nlow.as_str(), "at" | "by" | "on" | "around" | "utc" | "gmt" | "z") {
                    continue;
                }
                if let Some(hms) = parse_clock_hms(next) {
                    time_opt = Some(hms);
                    break;
                }
            }
            let (h, m, s) = time_opt.unwrap_or((0, 0, 0));
            if let Some(dt) = date.and_hms_opt(h, m, s) {
                return Ok(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
            }
        }
    }

    // 2. `today` / `tomorrow` + clock time (UTC)
    for (i, tok) in tokens.iter().enumerate() {
        let low = tok.to_ascii_lowercase();
        if low == "today" || low == "tomorrow" {
            let base_date = if low == "tomorrow" {
                (now + chrono::Duration::days(1)).date_naive()
            } else {
                now.date_naive()
            };
            for next in tokens.iter().skip(i + 1).take(3) {
                if let Some((h, m, s)) = parse_clock_hms(next)
                    && let Some(dt) = base_date.and_hms_opt(h, m, s)
                {
                    return Ok(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
                }
            }
        }
    }

    // 3. `Dec 25 [2026] [at] 21:00 [UTC]` or `25 Dec [2026] 21:00 [UTC]`
    let strip_day = |s: &str| -> Option<u32> {
        let lower = s.trim().to_ascii_lowercase();
        let trimmed_ord = lower
            .trim_end_matches("st")
            .trim_end_matches("nd")
            .trim_end_matches("rd")
            .trim_end_matches("th");
        let d = trimmed_ord.parse::<u32>().ok()?;
        (1..=31).contains(&d).then_some(d)
    };
    for (i, tok) in tokens.iter().enumerate() {
        if let Some(month) = parse_month_name(tok) {
            // Check `Month Day` first, then `Day Month`
            let (day_opt, scan_start) = if let Some(d) = tokens.get(i + 1).and_then(|s| strip_day(s)) {
                (Some(d), i + 2)
            } else if i > 0
                && let Some(d) = strip_day(tokens[i - 1])
            {
                (Some(d), i + 1)
            } else {
                (None, i + 1)
            };
            if let Some(day) = day_opt {
                let mut explicit_year: Option<i32> = None;
                let mut clock_hms: Option<(u32, u32, u32)> = None;
                for next in tokens.iter().skip(scan_start).take(5) {
                    let nclean = next.trim_matches(|c: char| matches!(c, ',' | '.' | ';'));
                    if explicit_year.is_none()
                        && nclean.len() == 4
                        && let Ok(yr) = nclean.parse::<i32>()
                        && (2024..=2100).contains(&yr)
                    {
                        explicit_year = Some(yr);
                        continue;
                    }
                    if clock_hms.is_none()
                        && let Some(hms) = parse_clock_hms(nclean)
                    {
                        clock_hms = Some(hms);
                        continue;
                    }
                }
                let (h, m, s) = clock_hms.unwrap_or((0, 0, 0));
                let dt_opt = match explicit_year {
                    Some(yr) => make_utc_datetime(yr, month, day, h, m, s),
                    None => resolve_month_day_year(month, day, h, m, s, now),
                };
                if let Some(dt) = dt_opt {
                    return Ok(dt);
                }
            }
        }
    }

    // 4. Bare clock time with UTC (`21:00 UTC` -> today if still ahead, else tomorrow)
    for (i, tok) in tokens.iter().enumerate() {
        if let Some((h, m, s)) = parse_clock_hms(tok) {
            let next_is_tz = tokens
                .get(i + 1)
                .is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "utc" | "gmt" | "z"));
            let has_utc_anywhere = tokens
                .iter()
                .any(|t| matches!(t.to_ascii_lowercase().as_str(), "utc" | "gmt" | "z"));
            if next_is_tz || has_utc_anywhere {
                let today_dt = now
                    .date_naive()
                    .and_hms_opt(h, m, s)
                    .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
                if let Some(dt) = today_dt {
                    if dt <= now {
                        return Ok(dt + chrono::Duration::days(1));
                    }
                    return Ok(dt);
                }
            }
        }
    }

    // 5. Embedded relative phrase inside longer prose (`... resets in 3 hours ...`)
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find("in ")
        && let Some(secs) = parse_relative_duration_secs(&lower[idx..])
    {
        return Ok(now + chrono::Duration::seconds(secs));
    }

    Err(format!(
        "could not parse reset timestamp `{trimmed}` (use RFC3339 like `2026-12-25T21:00:00Z`, `Dec 25 21:00 UTC`, or `in 3h`)"
    ))
}

/// Detect canonical subscription quota pool mentioned in a raw announcement or notice string.
pub fn detect_provider_in_notice_text(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("antigravity-3p") || lower.contains("antigravity 3p") || lower.contains("agy-3p")
    {
        return Some("antigravity-3p");
    }
    if lower.contains("google-ai-ultra-external")
        || lower.contains("external harness")
        || lower.contains("pi-external")
    {
        return Some("google-ai-ultra-external");
    }
    if lower.contains("openai-codex")
        || lower.contains("codex")
        || lower.contains("chatgpt")
        || lower.contains("openai")
    {
        return Some("openai-codex");
    }
    if lower.contains("anthropic-claude")
        || lower.contains("claude")
        || lower.contains("anthropic")
    {
        return Some("anthropic-claude");
    }
    if lower.contains("google-ai-ultra")
        || lower.contains("google ai ultra")
        || lower.contains("antigravity")
        || lower.contains("gemini")
    {
        return Some("google-ai-ultra");
    }
    None
}

/// Deterministically extract `(provider, reset_at)` from a raw incoming reset notice
/// (e.g. a Telegram alert or operator chat line like `"Codex will reset by Dec 25 21:00 UTC"`).
pub fn parse_quota_reset_notice_text(
    text: &str,
    now: DateTime<Utc>,
) -> Result<ParsedQuotaResetNotice, String> {
    let provider = detect_provider_in_notice_text(text).ok_or_else(|| {
        format!(
            "could not identify subscription provider in notice (mention one of: {})",
            crate::CANONICAL_SUBSCRIPTION_QUOTA_POOLS.join(", ")
        )
    })?;
    let reset_at = parse_reset_timestamp_loose(text, now)?;
    Ok(ParsedQuotaResetNotice {
        provider: provider.to_string(),
        reset_at,
    })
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
    /// Quota Strategist's durable, transparent Model Expertise Knowledge Base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_expertise_kb: Option<ModelExpertiseKbDto>,
    /// Active and recent incoming-reset Quota Drain Campaigns.
    #[serde(default)]
    pub quota_drains: Vec<QuotaDrainCampaignDto>,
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
            focus_rank: None,
            builder_paused: false,
        }
    }

    #[test]
    fn focus_order_weights_default_shares_and_paused_projects_get_zero() {
        let now = Utc::now();
        let mut a = proj("client-dashboard", 0, None, now);
        a.focus_rank = Some(1);
        let mut b = proj("world-economy", 0, None, now);
        b.focus_rank = Some(2);
        let mut c = proj("wishlist", 0, None, now);
        c.focus_rank = Some(3);
        let mut d = proj("scout", 0, None, now);
        d.focus_rank = Some(4);
        d.builder_paused = true;

        let out = compute_project_quota_allocations(&[d, c, b, a], &BTreeMap::new(), now);
        assert_eq!(out[0].project_id, "client-dashboard");
        assert_eq!(out[0].focus_rank, Some(1));
        assert_eq!(out[1].project_id, "world-economy");
        assert_eq!(out[2].project_id, "wishlist");
        assert_eq!(out[3].project_id, "scout");
        assert!(out[3].builder_paused);
        assert_eq!(out[3].effective_target_percent, 0.0);
        assert!(out[0].effective_target_percent > out[1].effective_target_percent);
        assert!(out[1].effective_target_percent > out[2].effective_target_percent);
        let active_sum: f64 = out.iter().map(|i| i.effective_target_percent).sum();
        assert!((active_sum - 100.0).abs() < 0.2, "targets sum to 100%, got {active_sum}");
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

        // Real-world Codex over-burn: 37% left with 133.7h left, burning 7.01%/h vs 0.24%/h -> CONSERVE!
        let codex_pacing =
            evaluate_weekly_window_pacing(37.0, Some((133.7 * 3600.0) as u64), 35.0, &cfg);
        let codex_vel = evaluate_weekly_landing_velocity(
            37.0,
            Some((133.7 * 3600.0) as u64),
            7.01,
            None,
            &codex_pacing,
            &cfg,
        )
        .expect("codex overburn velocity");
        assert_eq!(codex_vel.recommended_intensity, "conserve");
        assert_eq!(codex_vel.projected_remaining_at_landing_percent, 0.0);

        // Regression guard: freshly reset Antigravity Gemini at 97.8% remaining with 166.5h left
        // burning a brief 1.88%/h burst (only 2.2% used total, healthy 5h guard) must NOT falsely
        // panic into `conserve`!
        let gemini_fresh_pacing =
            evaluate_weekly_window_pacing(97.8, Some((166.5 * 3600.0) as u64), 2.2, &cfg);
        let gemini_fresh_vel = evaluate_weekly_landing_velocity(
            97.8,
            Some((166.5 * 3600.0) as u64),
            1.88,
            Some(95.0),
            &gemini_fresh_pacing,
            &cfg,
        )
        .expect("fresh gemini velocity");
        assert_ne!(
            gemini_fresh_vel.recommended_intensity, "conserve",
            "97.8% freshly reset pool must not falsely enter conserve"
        );
        assert_eq!(gemini_fresh_vel.recommended_intensity, "idle");

        // Regression guard: mid-week heavily depleted Codex at 29% remaining with 117h (~5d) left
        // burning 0.33%/h (headroom_ratio ~0.41 vs linear weekly budget) MUST enter `conserve`
        // so Quota Strategist protects it instead of recommending moving builders onto it!
        let codex_midweek_pacing =
            evaluate_weekly_window_pacing(29.0, Some((117.0 * 3600.0) as u64), 5.0, &cfg);
        let codex_midweek_vel = evaluate_weekly_landing_velocity(
            29.0,
            Some((117.0 * 3600.0) as u64),
            0.33,
            Some(100.0),
            &codex_midweek_pacing,
            &cfg,
        )
        .expect("codex midweek velocity");
        assert_eq!(codex_midweek_vel.recommended_intensity, "conserve");

        // Even when temporarily quiet (0.0%/h), 29% left with 117h left is severely depleted mid-week
        // and must remain in `conserve` so builders are not moved onto it.
        let codex_quiet_vel = evaluate_weekly_landing_velocity(
            29.0,
            Some((117.0 * 3600.0) as u64),
            0.0,
            Some(100.0),
            &codex_midweek_pacing,
            &cfg,
        )
        .expect("codex quiet depleted velocity");
        assert_eq!(codex_quiet_vel.recommended_intensity, "conserve");
    }

    #[test]
    fn model_intelligence_tier_guards_builders_and_allows_lateral_frontier_swaps() {
        assert_eq!(
            infer_model_intelligence_tier("codex/gpt-6.3-astra:xhigh"),
            ModelIntelligenceTier::FrontierXhigh
        );
        assert_eq!(
            infer_model_intelligence_tier("pi/google-ai-ultra/gemini-4-neon"),
            ModelIntelligenceTier::FrontierHigh
        );
        assert_eq!(
            infer_model_intelligence_tier("agy/claude-opus-5-6-high"),
            ModelIntelligenceTier::FrontierXhigh
        );
        assert_eq!(
            infer_model_intelligence_tier("claude/claude-opus-5-6"),
            ModelIntelligenceTier::FrontierXhigh
        );
        // Legacy 5.5 aliases continue to infer the same frontier intelligence tier cleanly.
        assert_eq!(
            infer_model_intelligence_tier("agy/claude-opus-5-5-high"),
            ModelIntelligenceTier::FrontierXhigh
        );
        assert_eq!(
            infer_model_intelligence_tier("claude/claude-opus-5-5"),
            ModelIntelligenceTier::FrontierXhigh
        );
        let kb = default_model_expertise_kb(Utc::now());
        assert!(
            kb.models.iter().any(|m| m.model_id == "agy/claude-opus-5-5-high"),
            "default KB must advertise live agy/claude-opus-5-5-high"
        );
        assert!(
            !kb.models.iter().any(|m| m.model_id == "agy/claude-opus-5-6-high"),
            "default KB must not advertise unrecognized agy/claude-opus-5-6-high"
        );
        assert_eq!(
            infer_model_intelligence_tier("decisions/gemini-decision-1"),
            ModelIntelligenceTier::SystemOne
        );
        assert_eq!(
            infer_model_intelligence_tier("openai-decisions/gpt-6-luna"),
            ModelIntelligenceTier::SystemOne
        );
        assert_eq!(
            infer_model_intelligence_tier("decisions/gpt-6-luna"),
            ModelIntelligenceTier::SystemOne
        );
        assert_eq!(
            infer_model_intelligence_tier("jev/jev-latest"),
            ModelIntelligenceTier::SystemOne
        );
        assert_eq!(
            infer_model_intelligence_tier("gpt-6-luna"),
            ModelIntelligenceTier::FastRouter
        );
        // Builders require FrontierHigh+: pi/gemini-4-neon and claude-opus pass, gpt-6-luna & decisions fail!
        assert!(
            infer_model_intelligence_tier("pi/google-ai-ultra/gemini-4-neon")
                .satisfies(ModelIntelligenceTier::FrontierHigh)
        );
        assert!(
            !infer_model_intelligence_tier("gpt-6-luna")
                .satisfies(ModelIntelligenceTier::FrontierHigh)
        );
        assert!(
            !infer_model_intelligence_tier("decisions/gemini-decision-1")
                .satisfies(ModelIntelligenceTier::Balanced)
        );
        assert!(
            infer_model_intelligence_tier("decisions/gemini-decision-1")
                .satisfies(ModelIntelligenceTier::FastRouter)
        );
    }

    #[test]
    fn model_proof_ledger_enforces_freshness_role_normalization_and_score_floor() {
        let now = Utc::now();
        let mut kb = default_model_expertise_kb(now);
        assert!(
            kb.find_valid_proof("agy/claude-sonnet-5-5-high", "project_manager:world-economy", 80, now)
                .is_none()
        );

        // Passing fresh proof for project_manager authorizes project_manager:<any>.
        kb.record_proof(ModelProofRecordDto {
            id: "prf-1".into(),
            model_id: "agy/claude-sonnet-5-5-high".into(),
            target_role: "project_manager".into(),
            proof_kind: ModelProofKind::LiveProbe,
            passed: true,
            score_percent: 100,
            checks_passed: 3,
            checks_total: 3,
            latency_ms: 1450,
            input_tokens: 1200,
            output_tokens: 90,
            cached_input_tokens: 600,
            compared_against_model: None,
            evidence_summary: "3/3 tool-calling + fidelity checks passed".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });
        assert_eq!(
            kb.find_valid_proof("agy/claude-sonnet-5-5-high", "project_manager:world-economy", 100, now)
                .map(|p| p.id.as_str()),
            Some("prf-1")
        );

        // Expired proof is rejected.
        kb.record_proof(ModelProofRecordDto {
            id: "prf-expired".into(),
            model_id: "pi/google-ai-ultra/gemini-4-neon".into(),
            target_role: "project_builder".into(),
            proof_kind: ModelProofKind::ProductionTelemetry,
            passed: true,
            score_percent: 96,
            checks_passed: 24,
            checks_total: 25,
            latency_ms: 4200,
            input_tokens: 100_000,
            output_tokens: 2000,
            cached_input_tokens: 92_000,
            compared_against_model: None,
            evidence_summary: "expired telemetry".into(),
            verified_at: now - ChronoDuration::days(20),
            expires_at: Some(now - ChronoDuration::days(1)),
        });
        assert!(
            kb.find_valid_proof("google-ai-ultra/gemini-4-neon", "project_builder:world-economy", 85, now)
                .is_none()
        );
    }

    #[test]
    fn ramp_speed_multiplier_smoothly_slows_down_or_accelerates_ramp_urgency_and_intensity() {
        let normal = GoalDirectorConfigDto::default();
        let mut slowed = normal.clone();
        slowed.ramp_speed_multiplier = 0.55;

        // 18h left before weekly reset, 55% remaining, recent burn 1.2%/h, healthy 5h guard (90%).
        let normal_pacing = evaluate_weekly_window_pacing(55.0, Some(18 * 3600), 10.0, &normal);
        let slowed_pacing = evaluate_weekly_window_pacing(55.0, Some(18 * 3600), 10.0, &slowed);
        assert!(
            slowed_pacing.urgency_score < normal_pacing.urgency_score,
            "slowed urgency {} should be lower than normal {}",
            slowed_pacing.urgency_score,
            normal_pacing.urgency_score
        );

        let normal_vel = evaluate_weekly_landing_velocity(
            55.0,
            Some(18 * 3600),
            1.2,
            Some(90.0),
            &normal_pacing,
            &normal,
        )
        .expect("normal vel");
        let slowed_vel = evaluate_weekly_landing_velocity(
            55.0,
            Some(18 * 3600),
            1.2,
            Some(90.0),
            &slowed_pacing,
            &slowed,
        )
        .expect("slowed vel");
        assert_eq!(normal_vel.recommended_intensity, "maximum");
        assert_ne!(
            slowed_vel.recommended_intensity, "maximum",
            "slowed ramp (0.55x) must suppress maximum spike intensity (got {})",
            slowed_vel.recommended_intensity
        );
    }

    #[test]
    fn parses_quota_reset_notices_and_clamps_drain_campaigns() {
        let now = DateTime::parse_from_rfc3339("2026-12-25T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let parsed_codex =
            parse_quota_reset_notice_text("Codex will reset by dec 25 21:00 utc", now)
                .expect("parse codex dec 25 notice");
        assert_eq!(parsed_codex.provider, "openai-codex");
        assert_eq!(parsed_codex.reset_at.to_rfc3339(), "2026-12-25T21:00:00+00:00");

        let parsed_iso = parse_quota_reset_notice_text(
            "Anthropic Claude weekly limit resets at 2026-12-26T00:00:00Z",
            now,
        )
        .expect("parse claude rfc3339 notice");
        assert_eq!(parsed_iso.provider, "anthropic-claude");
        assert_eq!(parsed_iso.reset_at.to_rfc3339(), "2026-12-26T00:00:00+00:00");

        let parsed_rel = parse_quota_reset_notice_text("Gemini Ultra resets in 2h30m", now)
            .expect("parse relative reset");
        assert_eq!(parsed_rel.provider, "google-ai-ultra");
        assert_eq!(parsed_rel.reset_at.to_rfc3339(), "2026-12-25T20:30:00+00:00");

        // Year rollover when announcing Jan 2 on Dec 25.
        let rolled = parse_reset_timestamp_loose("Jan 2 15:00 UTC", now).expect("year rollover");
        assert_eq!(rolled.to_rfc3339(), "2027-01-02T15:00:00+00:00");

        // Campaign clamping normalizes alias pool, promotes to Directed when focus_directive is set,
        // and generates a descriptive title.
        let drain = QuotaDrainCampaignDto {
            id: "qd-test1".into(),
            provider: "codex".into(),
            reset_at: parsed_codex.reset_at,
            status: QuotaDrainStatus::Active,
            mode: QuotaDrainMode::Priorities,
            title: String::new(),
            focus_directive: "Hammer auth E2E tests and live QA".into(),
            target_projects: vec!["world-economy".into()],
            excluded_projects: Vec::new(),
            target_goal_ids: Vec::new(),
            target_agent_profiles: Vec::new(),
            dispatch_modes: Vec::new(),
            target_floor_percent: -5.0,
            burst_floor_percent: 3.0,
            max_concurrent_runs: 12,
            allow_busy_projects: true,
            source: QuotaDrainSource::OperatorChat,
            source_label: Some("chat".into()),
            dedupe_key: None,
            raw_notice: None,
            initial_remaining_percent: None,
            last_remaining_percent: None,
            dispatches_staged: 0,
            resolution_note: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        }
        .clamped();
        assert_eq!(drain.provider, "openai-codex");
        assert_eq!(drain.mode, QuotaDrainMode::Directed);
        assert_eq!(drain.target_floor_percent, 0.0);
        assert_eq!(drain.max_concurrent_runs, 6);
        assert!(drain.title.contains("Codex"));
        assert!(drain.applies_to_project("world-economy"));
        assert!(!drain.applies_to_project("hazy-trade"));
        assert!(drain.is_active_at(now));
        assert!(!drain.is_active_at(parsed_codex.reset_at));
    }
}
