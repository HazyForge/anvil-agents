use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::id::ProjectId;
use super::worker::{
    ContextPolicy, DEFAULT_MASTER_PAIR_SPEC, HarnessKind, LeaseAccess, lease_scope_paths_overlap,
};

/// Canonical `project_id` sentinel for shared reusable agents hosted on the Global Agent Hall.
pub const GLOBAL_AGENT_SCOPE: &str = "*";

/// Canonical allowlist of strictly read-only tools permitted in `AgentProfile::allowed_tools`.
pub const VALID_SPECIALIST_TOOLS: [&str; 8] = [
    "git_diff",
    "read_file",
    "list_files",
    "grep",
    "run_check_command",
    "web_search",
    "web_fetch",
    "browseros",
];

/// Canonical built-in Agent Hall profile ID for the default black-box Human Trier QA agent.
pub const BUILTIN_HUMAN_TRIER_PROFILE_ID: &str = "human-trier";

/// Canonical built-in Agent Hall profile ID for the default repo-backed Videographer producer.
pub const BUILTIN_VIDEOGRAPHER_PROFILE_ID: &str = "videographer";

/// Canonical `project_id` sentinel for fleet-wide [`ScheduledTask`]s that fan out across all
/// tracked projects (except any listed in `excluded_projects`).
pub const GLOBAL_SCHEDULE_SCOPE: &str = GLOBAL_AGENT_SCOPE;

/// Canonical `project_id` sentinel for host/cluster-level [`ScheduledTask`]s that wake System Ops
/// (`lane_ops`) directly (independent of tracked projects).
pub const SYSTEM_OPS_SCHEDULE_SCOPE: &str = "__system_ops__";

/// When a specialized Floor Agent profile can be invoked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentTrigger {
    /// Invoked explicitly on demand by the Project Manager (`invoke_agent`).
    Manual,
    /// Invoked automatically when a builder harness settles (`agent_settled`),
    /// optionally scoped to specific harnesses and/or touched path prefixes.
    OnAgentSettled {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        harnesses: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        path_globs: Vec<String>,
    },
    /// Project Event Listener: fires when the project's work stack drains to idle
    /// (0 active items, 0 queued items, 0 open leases) after completing work.
    /// Defaults `ignore_internal_work = true` so post-drain reviews never recursively loop.
    OnStackDrained {
        #[serde(default = "default_true")]
        ignore_internal_work: bool,
    },
    /// Project Timer: fires periodically on `interval_secs` directly into the project's
    /// internal signal port (bypassing the chat splitter).
    Timer {
        interval_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
}

/// Origin category for an internal project signal packet (separate from user chat/splitter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSignalSourceKind {
    /// Event listener attached to project stack/lifecycle transitions (e.g. `on_stack_drained`).
    Listener,
    /// Periodic or scheduled timer attached directly to an agent profile.
    Timer,
    /// Global Scheduler waking up on a durable one-shot or interval schedule.
    Scheduler,
    /// Shared Read-Only Specialist Agent delivering findings or work proposals to a project's Docking Pad.
    Agent,
    /// System Ops & Cluster Gate (`lane_ops`) delivering host/environment/peer diagnostics or
    /// setup completion back to a project's Docking Pad (`DOCK`) so the PM can resume automatically.
    SystemOps,
    /// Goal Director dispatching idle-time / expiring-quota work slices toward a Global Goal.
    GoalDirector,
    /// Quota Strategist emphasizing a goal-aligned review/improvement brief onto a project's
    /// Docking Pad (or orchestrating QA / specialist passes whose results dock back at the PM).
    QuotaStrategist,
    /// Human Trier QA harness delivering an exploratory human-testing feedback packet (full step
    /// trace, visual/UX/functional observations, and open questions) back to a project's Docking Pad (`DOCK`)
    /// so the Project Manager decides whether code or UX changes are needed.
    HumanTrier,
    /// Repo-backed Artifact Producer (e.g. Videographer backed by `hazy-media-suite`) delivering
    /// finished artifacts to a client project's Docking Pad OR docking production debriefs,
    /// user feedback, and heavy-production escalations back at its backing capability project's PM.
    ArtifactProducer,
}

impl ProjectSignalSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listener => "listener",
            Self::Timer => "timer",
            Self::Scheduler => "scheduler",
            Self::Agent => "agent",
            Self::SystemOps => "system_ops",
            Self::GoalDirector => "goal_director",
            Self::QuotaStrategist => "quota_strategist",
            Self::HumanTrier => "human_trier",
            Self::ArtifactProducer => "artifact_producer",
        }
    }
}

/// Timing cadence for a durable task registered on the Global Scheduler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleKind {
    /// Fires once at or after `run_at`, then automatically marks itself completed/disabled.
    OneShot { run_at: DateTime<Utc> },
    /// Fires repeatedly every `interval_secs` seconds, advancing `next_run_at` durably on each fire.
    Interval {
        interval_secs: u64,
        next_run_at: DateTime<Utc>,
    },
}

/// What the Global Scheduler wakes when a [`ScheduledTask`] becomes due.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTarget {
    /// Send a Courier directly to the project's Docking Pad so the Project Manager evaluates the prompt.
    PingProject,
    /// Wake any shared Agent Hall profile (`specialist`, `human_trier`, or `artifact_producer`)
    /// scoped strictly to this `project_id`, then deliver its findings, Feedback Packet, or
    /// artifact delivery packet back to the project's Docking Pad (`DOCK`).
    RunAgent {
        profile_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_node: Option<String>,
    },
    /// Deliver a scheduled asking question from this project's Project Manager into Chat
    /// (`requires_reply = true`) stamped with deterministic `asking_project_id` provenance so the
    /// user's reply automatically re-routes back to this Project Manager!
    AskProjectQuestion {
        question: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
    },
    /// Wake the System Ops & Cluster Agent (`lane_ops`) directly on a host/cluster maintenance
    /// schedule (e.g. periodic disk hygiene, cache cleanup, node diagnostics) — independent of
    /// whether any projects are registered or active.
    RunSystemOps {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_node: Option<String>,
    },
}

impl ScheduleTarget {
    /// Construct a `RunAgent` target for an Agent Hall `profile_id` with no URL/launch overrides.
    pub fn run_agent(profile_id: impl Into<String>) -> Self {
        Self::RunAgent {
            profile_id: profile_id.into(),
            target_url: None,
            launch_hint: None,
            target_node: None,
        }
    }
}

/// Durable scheduled task managed by the Global Scheduler across one or all (`"*"`) tracked projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTask {
    #[serde(default)]
    pub id: String,
    /// Target project ID, or `"*"` ([`GLOBAL_SCHEDULE_SCOPE`]) to fan out to all tracked projects.
    pub project_id: ProjectId,
    /// Optional project IDs excluded when `project_id == "*"` (ignored for single-project tasks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    pub title: String,
    pub prompt: String,
    pub schedule: ScheduleKind,
    pub target: ScheduleTarget,
    /// Hard harness constraint requested for this scheduled task (PM MUST oblige if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    /// Hard model constraint requested for this scheduled task (PM MUST oblige if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<LeaseAccess>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When true (default for recurring `Interval` tasks), the Global Scheduler computes a fast
    /// deterministic 0-LLM fingerprint of the target project (stack revision, open/completed work,
    /// active leases, and git HEAD/status) before firing and skips ticks cleanly if nothing changed
    /// since the last actual fire.
    #[serde(default)]
    pub skip_if_unchanged: bool,
    /// Deterministic 0-LLM target project state fingerprint recorded on the last actual fire
    /// (used for single-project tasks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_state_fingerprint: Option<String>,
    /// Per-project deterministic 0-LLM state fingerprints recorded on the last actual fire when
    /// `project_id == "*"` (wildcard all-projects schedule).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_state_fingerprints: BTreeMap<String, String>,
    /// Number of consecutive quiet `noop` wakes on this schedule (fed to the woken agent so it
    /// can recognize when its own calling interval is too aggressive and self-tune it).
    #[serde(default)]
    pub consecutive_noops: u32,
    /// Optional reason recorded the last time the woken agent self-tuned this schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tuned_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<DateTime<Utc>>,
    /// Timestamp while a `OneShot` schedule is actively in flight (persisted & replicated on
    /// `ScheduledTask` so live Follower-to-Leader failover and restarts recover interrupted
    /// one-shot tasks without relying on node-local metadata) (`C5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight_since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub fire_count: u64,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

impl ScheduledTask {
    pub fn new_one_shot(
        project_id: impl Into<ProjectId>,
        title: impl Into<String>,
        prompt: impl Into<String>,
        after_secs: u64,
        target: ScheduleTarget,
    ) -> Self {
        let now = Utc::now();
        let run_at = now + Duration::seconds(after_secs.max(1) as i64);
        Self {
            id: format!("sched-{}", &Uuid::new_v4().simple().to_string()[..8]),
            project_id: project_id.into(),
            excluded_projects: Vec::new(),
            title: title.into(),
            prompt: prompt.into(),
            schedule: ScheduleKind::OneShot { run_at },
            target,
            required_harness: None,
            required_model: None,
            skills: Vec::new(),
            access: None,
            enabled: true,
            skip_if_unchanged: false,
            last_state_fingerprint: None,
            project_state_fingerprints: BTreeMap::new(),
            consecutive_noops: 0,
            last_tuned_reason: None,
            last_fired_at: None,
            in_flight_since: None,
            fire_count: 0,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn new_interval(
        project_id: impl Into<ProjectId>,
        title: impl Into<String>,
        prompt: impl Into<String>,
        interval_secs: u64,
        target: ScheduleTarget,
    ) -> Self {
        let now = Utc::now();
        let secs = interval_secs.max(5);
        let next_run_at = now + Duration::seconds(secs as i64);
        let skip_if_unchanged = !matches!(target, ScheduleTarget::RunSystemOps { .. });
        Self {
            id: format!("sched-{}", &Uuid::new_v4().simple().to_string()[..8]),
            project_id: project_id.into(),
            excluded_projects: Vec::new(),
            title: title.into(),
            prompt: prompt.into(),
            schedule: ScheduleKind::Interval {
                interval_secs: secs,
                next_run_at,
            },
            target,
            required_harness: None,
            required_model: None,
            skills: Vec::new(),
            access: None,
            enabled: true,
            skip_if_unchanged,
            last_state_fingerprint: None,
            project_state_fingerprints: BTreeMap::new(),
            consecutive_noops: 0,
            last_tuned_reason: None,
            last_fired_at: None,
            in_flight_since: None,
            fire_count: 0,
            created_at: now,
            updated_at: now,
        }
    }

    /// Returns `true` if this schedule targets System Ops (`lane_ops`) directly for host/cluster ops.
    pub fn is_system_ops(&self) -> bool {
        matches!(self.target, ScheduleTarget::RunSystemOps { .. })
            || self.project_id.as_str() == SYSTEM_OPS_SCHEDULE_SCOPE
    }

    /// Returns `true` if this schedule targets all tracked projects (`project_id == "*"`).
    pub fn is_global(&self) -> bool {
        !self.is_system_ops() && self.project_id.as_str() == GLOBAL_SCHEDULE_SCOPE
    }

    /// Returns `true` if this schedule applies to `project_id`.
    pub fn applies_to_project(&self, project_id: &str) -> bool {
        if self.is_system_ops() {
            return false;
        }
        if !self.is_global() {
            return self.project_id.as_str().eq_ignore_ascii_case(project_id);
        }
        !self
            .excluded_projects
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(project_id))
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

    pub fn fingerprint_for(&self, project_id: &str) -> Option<&str> {
        if self.is_global() {
            self.project_state_fingerprints
                .get(project_id)
                .map(String::as_str)
        } else {
            self.last_state_fingerprint.as_deref()
        }
    }

    pub fn set_fingerprint_for(&mut self, project_id: &str, fp: String) {
        if self.is_global() {
            self.project_state_fingerprints
                .insert(project_id.to_string(), fp);
        } else {
            self.last_state_fingerprint = Some(fp);
        }
    }

    pub fn next_run_at(&self) -> DateTime<Utc> {
        match self.schedule {
            ScheduleKind::OneShot { run_at } => run_at,
            ScheduleKind::Interval { next_run_at, .. } => next_run_at,
        }
    }

    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.enabled && now >= self.next_run_at()
    }

    pub fn advance_after_fire(&mut self, now: DateTime<Utc>) {
        self.last_fired_at = Some(now);
        self.fire_count = self.fire_count.saturating_add(1);
        self.updated_at = now;
        match &mut self.schedule {
            ScheduleKind::OneShot { .. } => {
                self.enabled = false;
            }
            ScheduleKind::Interval {
                interval_secs,
                next_run_at,
            } => {
                let step = Duration::seconds((*interval_secs).max(5) as i64);
                *next_run_at = now + step;
            }
        }
    }

    /// Advance a recurring interval's `next_run_at` after a 0-LLM anti-spam skip
    /// (`skipped_unchanged` or `skipped_in_flight`) without incrementing `fire_count`.
    pub fn advance_after_skip(&mut self, now: DateTime<Utc>) {
        self.updated_at = now;
        if let ScheduleKind::Interval {
            interval_secs,
            next_run_at,
        } = &mut self.schedule
        {
            let step = Duration::seconds((*interval_secs).max(5) as i64);
            *next_run_at = now + step;
        }
    }
}

/// Concrete follow-up work item proposed by a Specialist Agent, Listener, or Scheduler for the
/// Project Manager to evaluate and enqueue/dispatch using its normal stack & builder tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedWorkItem {
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<String>,
    /// Hard model constraint requested alongside `target_harness` (PM MUST oblige if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<LeaseAccess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Typed internal packet delivered directly into a project's Docking Pad (`DOCK`)
/// (bypassing the Chat Burst / Splitter) so the Project Manager decides how to act on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSignalPacket {
    pub signal_id: String,
    pub project_id: ProjectId,
    pub source_kind: ProjectSignalSourceKind,
    /// Stable ID of the firing scheduler task, listener, timer, or specialist profile.
    pub source_id: String,
    /// Human-readable label shown in PM prompts and Iso Studio.
    pub source_label: String,
    /// Concrete trigger reason (e.g. `"stack_drained"`, `"scheduled_one_shot"`, `"scheduled_interval"`, `"agent_handoff"`).
    pub trigger_reason: String,
    /// Concise summary / directive delivered into the Project Manager.
    pub summary: String,
    /// Completed work-item IDs (from Work Stack History) that triggered or inform this packet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_work_ids: Vec<String>,
    /// Optional specialist profile ID to run before handing proposals to the PM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// Optional hard harness constraint carried by a scheduled ping or proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    /// Optional hard model constraint carried by a scheduled ping or proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    /// Optional concrete work items proposed for the PM to queue/dispatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed_work_items: Vec<ProposedWorkItem>,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
}

impl ProjectSignalPacket {
    pub fn new(
        signal_id: impl Into<String>,
        project_id: impl Into<ProjectId>,
        source_kind: ProjectSignalSourceKind,
        source_id: impl Into<String>,
        source_label: impl Into<String>,
        trigger_reason: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            signal_id: signal_id.into(),
            project_id: project_id.into(),
            source_kind,
            source_id: source_id.into(),
            source_label: source_label.into(),
            trigger_reason: trigger_reason.into(),
            summary: summary.into(),
            completed_work_ids: Vec::new(),
            profile_id: None,
            required_harness: None,
            required_model: None,
            proposed_work_items: Vec::new(),
            created_at: Utc::now(),
        }
    }

    /// Returns `true` when this internal signal should still reach the Project Manager even while
    /// coding builders are paused (`builder_paused == true`) — specifically Artifact Producer
    /// deliveries, backing-suite debriefs, proactive improvement notes, user artifact feedback,
    /// escalations, and explicit Human Trier QA packets. Coding builder dispatch remains strictly
    /// blocked by `builder_paused`, while the PM can still record KB memory (`write_kb_doc`) and
    /// queue concrete work (`add_todo`) without unpausing builders.
    pub fn allows_delivery_while_builder_paused(&self) -> bool {
        matches!(
            self.source_kind,
            ProjectSignalSourceKind::ArtifactProducer | ProjectSignalSourceKind::HumanTrier
        )
    }
}

/// Who authored and owns an [`AgentProfile`] on the Agent Hall.
///
/// Clearly differentiates hand-tailored agents designed by the human operator from dynamic
/// context-driven agents created by a Project Manager LLM, and prevents PMs from silently
/// overwriting or deleting operator-authored agents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOrigin {
    /// Hand-tailored by the human operator (protected from silent PM edits/deletions).
    #[default]
    Operator,
    /// Dynamically created by a Project Manager LLM from project context.
    ProjectManager,
    /// System built-in preset.
    Builtin,
}

impl AgentOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::ProjectManager => "project_manager",
            Self::Builtin => "builtin",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "operator" | "user" | "human" | "custom" | "hand_tailored" => Some(Self::Operator),
            "project_manager" | "pm" | "llm" | "auto" => Some(Self::ProjectManager),
            "builtin" | "built_in" | "system" => Some(Self::Builtin),
            _ => None,
        }
    }
}

/// Execution archetype for an [`AgentProfile`] on the Agent Hall.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    /// Read-only code, web, research, or review specialist (runs via `specialist.rs` on native or
    /// any external worker harness).
    #[default]
    Specialist,
    /// Black-box Human Trier user persona that runs the real application as a human user
    /// (browser/visual inspection, `run_app_as_user`, observations, and Feedback Packet delivery
    /// straight to the PM's Docking Pad) on any chosen model/harness (big or small, smart or dumb).
    HumanTrier,
    /// Repo-backed Artifact Producer (e.g. Videographer backed by `hazy-media-suite`, or future
    /// design/marketing/docs producers) that stays read-only on client repos, draws recipes/tools/KB
    /// from an optional `backing_project_id`, creates verified media/file artifacts directly inside
    /// `<data_dir>/artifacts/<client_project>/`, and feeds production debriefs & user feedback back
    /// to its backing project's PM for continuous improvement.
    ArtifactProducer,
}

impl AgentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Specialist => "specialist",
            Self::HumanTrier => "human_trier",
            Self::ArtifactProducer => "artifact_producer",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "specialist" | "research" | "reviewer" | "read_only" => Some(Self::Specialist),
            "human_trier" | "trier" | "user_tester" | "qa_user" | "human_user" => {
                Some(Self::HumanTrier)
            }
            "artifact_producer" | "producer" | "videographer" | "media_producer" | "creator"
            | "artifact" => Some(Self::ArtifactProducer),
            _ => None,
        }
    }
}

/// Reusable Floor / Specialist Agent profile with a focused job, low-pollution skill/tool
/// envelope, and hub-and-spoke reporting back to the Project Manager.
///
/// Unlike general coding builders (`codex`, `claude`, `agy`, `pi`) where the PM dynamically
/// composes skills per task, these lightweight `harness-core` agents each own one specific
/// recurring job (e.g. Lean 4 proof verification, spec/contract conformance, coding rule
/// enforcement, release-note drafting, momentum checks, or black-box Human Trier user personas)
/// and pass structured findings back to the Project Manager so the PM decides how to steer or
/// update builders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    /// Stable slug (`"post-batch-griller"`, `"lean-verifier"`, `"world-economy-user-trier"`).
    pub id: String,
    /// Owning scope (`"*"` = shared global read-only agent on the Agent Hall; legacy per-project IDs still deserialize cleanly).
    #[serde(default = "default_global_project_id")]
    pub project_id: ProjectId,
    /// Optional subset of project IDs this global agent applies to (empty = reusable across ALL projects).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_projects: Vec<String>,
    /// Authorship provenance: `operator` (hand-tailored by human) vs `project_manager` (created by PM LLM) vs `builtin`.
    #[serde(default)]
    pub origin: AgentOrigin,
    /// When `origin == ProjectManager`, records which project's PM created this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_project: Option<String>,
    /// Execution archetype (`specialist` vs `human_trier`).
    #[serde(default)]
    pub agent_kind: AgentKind,
    /// Human-readable display name shown in the PM prompt and Iso Studio.
    pub name: String,
    /// Concise 1-2 line description of the agent's job so the PM knows when to invoke it.
    pub description: String,
    /// Optional concise PM-facing usage context dynamically injected into Project Manager prompts
    /// whenever this profile applies to that project — telling the PM when to invoke this agent,
    /// what arguments (`target_url`, `launch_hint`, `work_id`, etc.) to pass, and what it returns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pm_context: Option<String>,
    /// Focused system/job instructions defining this agent's opinionated standards, persona, and output criteria.
    pub job_instructions: String,
    /// Optional default URL when `agent_kind == HumanTrier` (e.g. `"http://127.0.0.1:8080/"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    /// Optional default launch command hint when `agent_kind == HumanTrier` (e.g. `"./scripts/serve-dist.py --host 127.0.0.1 --port 8080"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_hint: Option<String>,
    /// Optional backing capability project ID (e.g. `"hazy-media-suite"`) whose KB, playbooks,
    /// recipes, skills, and CLI tooling this agent draws from when producing artifacts for any
    /// client project — and whose PM Docking Pad receives production debriefs, user feedback, and
    /// escalations for continuous improvement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_project_id: Option<String>,
    /// When `true` (default) and `backing_project_id` is set, each completed production run
    /// automatically docks a compact Production Debrief signal at the backing project's PM so
    /// reusable techniques, taste/feedback rules, and CLI templates improve over time.
    #[serde(default = "default_true")]
    pub auto_debrief_backing_project: bool,
    /// Lease/workspace access mode (`ReadOnly` by default so it runs concurrently with builders).
    #[serde(default = "default_profile_access")]
    pub access: LeaseAccess,
    /// Context isolation policy (`Strict` by default to prevent host `AGENTS.md` / global skill leakage).
    #[serde(default = "default_profile_context_policy")]
    pub context_policy: ContextPolicy,
    /// Curated skills explicitly composed into this agent's isolated context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Reusable Process Context IDs attached to this agent (e.g. `"project-stacks"`,
    /// `"pm-confer"`, `"schedule-self-tune"`). Each Process Context injects its reusable
    /// directive (+ optional live stack context) and automatically registers any declared
    /// `auto_tools` (e.g. `ask_project_manager`, `tune_schedule`) onto the LLM harness.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_contexts: Vec<String>,
    /// Allowlisted lightweight tools (`git_diff`, `read_file`, `list_files`, `grep`, `run_check_command`).
    /// When empty, defaults to safe read-only inspection (`git_diff`, `read_file`, `list_files`, `grep`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// Explicit command prefixes permitted for `run_check_command` (e.g. `["lake build", "cargo clippy"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_commands: Vec<String>,
    /// Invocation triggers (`Manual`, `OnAgentSettled`, etc.).
    #[serde(default = "default_profile_triggers")]
    pub triggers: Vec<AgentTrigger>,
    /// Optional worker harness backing this Specialist Agent (`codex`, `claude`, `agy`, `pi`,
    /// `master`). When `None` (and `model` doesn't imply an external harness), executes inside
    /// Anvil's lightweight in-process `harness-core` loop; when `Some(h)`, runs an ephemeral,
    /// isolated read-only turn on worker harness `h` using that harness's native subscription pool,
    /// web tools, and BrowserOS neo MCP without conflicting with active coding leases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessKind>,
    /// Optional model override (e.g. `claude-haiku-5-5`, `claude-sonnet-5-5-low`,
    /// `google-ai-ultra/gemini-3.5-flash-lite`, `gpt-6-luna`; falls back to harness default or PM model when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Explicit high-trust privilege slugs granted to this entity (e.g. `"route_inter_agent_comms"`,
    /// `"mutate_agent_prompts"`, `"dispatch_self_improvement"`, `"forge_custom_entities"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub privileges: Vec<String>,
    /// Optional short tactical badge/glyph rendered on the Forge Deck Game Menu (e.g. `"EFF"`, `"AUD"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_glyph: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

fn default_global_project_id() -> ProjectId {
    ProjectId::new(GLOBAL_AGENT_SCOPE)
}

fn default_profile_access() -> LeaseAccess {
    LeaseAccess::ReadOnly
}

fn default_profile_context_policy() -> ContextPolicy {
    ContextPolicy::Strict
}

fn default_profile_triggers() -> Vec<AgentTrigger> {
    vec![AgentTrigger::Manual]
}

fn default_true() -> bool {
    true
}

impl AgentProfile {
    pub fn new(
        project_id: impl Into<ProjectId>,
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        job_instructions: impl Into<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: sanitize_profile_id(&id.into()),
            project_id: project_id.into(),
            bound_projects: Vec::new(),
            origin: AgentOrigin::Operator,
            created_by_project: None,
            agent_kind: AgentKind::Specialist,
            name: name.into().trim().to_string(),
            description: description.into().trim().to_string(),
            pm_context: None,
            job_instructions: job_instructions.into().trim().to_string(),
            target_url: None,
            launch_hint: None,
            backing_project_id: None,
            auto_debrief_backing_project: true,
            access: LeaseAccess::ReadOnly,
            context_policy: ContextPolicy::Strict,
            skills: Vec::new(),
            process_contexts: Vec::new(),
            allowed_tools: Vec::new(),
            allowed_commands: Vec::new(),
            triggers: vec![AgentTrigger::Manual],
            harness: None,
            model: None,
            privileges: Vec::new(),
            icon_glyph: None,
            enabled: true,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn with_privileges(mut self, privileges: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.privileges = privileges
            .into_iter()
            .map(|p| p.into().trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    pub fn with_icon_glyph(mut self, glyph: impl Into<String>) -> Self {
        let g = glyph.into().trim().to_string();
        self.icon_glyph = if g.is_empty() { None } else { Some(g) };
        self
    }

    /// Create a shared global reusable read-only Specialist Agent hosted on the Global Agent Hall.
    pub fn new_global(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        job_instructions: impl Into<String>,
    ) -> Self {
        Self::new(GLOBAL_AGENT_SCOPE, id, name, description, job_instructions)
    }

    pub fn is_global(&self) -> bool {
        self.project_id.as_str() == GLOBAL_AGENT_SCOPE
    }

    pub fn applies_to_project(&self, project_id: &str) -> bool {
        if !self.is_global() {
            return self.project_id.as_str() == project_id;
        }
        self.bound_projects.is_empty()
            || self
                .bound_projects
                .iter()
                .any(|p| p.trim().eq_ignore_ascii_case(project_id))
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

    pub fn with_access(mut self, access: LeaseAccess) -> Self {
        self.access = access;
        self
    }

    pub fn with_context_policy(mut self, policy: ContextPolicy) -> Self {
        self.context_policy = policy;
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

    pub fn with_process_contexts<I, S>(mut self, contexts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.process_contexts = contexts
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_allowed_tools<I, S>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_tools = tools
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_allowed_commands<I, S>(mut self, commands: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_commands = commands
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_triggers(mut self, triggers: Vec<AgentTrigger>) -> Self {
        self.triggers = triggers;
        self
    }

    pub fn with_harness(mut self, harness: Option<HarnessKind>) -> Self {
        self.harness = harness;
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let m = model.into();
        let trimmed = m.trim();
        self.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    pub fn with_origin(mut self, origin: AgentOrigin, created_by_project: Option<String>) -> Self {
        self.origin = origin;
        self.created_by_project = created_by_project;
        self
    }

    pub fn with_agent_kind(mut self, kind: AgentKind) -> Self {
        self.agent_kind = kind;
        self
    }

    pub fn with_trier_target(
        mut self,
        target_url: Option<String>,
        launch_hint: Option<String>,
    ) -> Self {
        self.target_url = target_url.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        self.launch_hint = launch_hint.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        self
    }

    pub fn is_human_trier(&self) -> bool {
        self.agent_kind == AgentKind::HumanTrier
    }

    pub fn is_artifact_producer(&self) -> bool {
        self.agent_kind == AgentKind::ArtifactProducer
    }

    pub fn with_backing_project(
        mut self,
        backing_project_id: Option<String>,
        auto_debrief: bool,
    ) -> Self {
        self.backing_project_id = backing_project_id.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
        self.auto_debrief_backing_project = auto_debrief;
        self
    }

    /// Validate canonical profile invariants before persistence or execution:
    /// - `id` must be non-empty, contain sluggable ASCII alphanumeric/`_` characters, and already
    ///   match its canonical slug from [`validate_and_sanitize_profile_id`].
    /// - Every entry in `allowed_tools` must be a valid read-only tool in [`VALID_SPECIALIST_TOOLS`].
    /// - Non-`Specialist` profiles (`HumanTrier`, `ArtifactProducer`) must not carry
    ///   `AgentTrigger::OnAgentSettled` triggers, which are reserved for inline read-only specialists.
    pub fn validate(&self) -> crate::Result<()> {
        let canonical = validate_and_sanitize_profile_id(&self.id)
            .map_err(crate::ProjectError::InvalidInput)?;
        if self.id != canonical {
            return Err(crate::ProjectError::InvalidInput(format!(
                "agent profile id `{}` is not canonical (expected `{canonical}`)",
                self.id
            )));
        }
        for raw_tool in &self.allowed_tools {
            let tool = raw_tool.trim();
            if tool.is_empty()
                || !VALID_SPECIALIST_TOOLS
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(tool))
            {
                return Err(crate::ProjectError::InvalidInput(format!(
                    "unsupported specialist tool `{raw_tool}` (allowed read-only tools: [{}])",
                    VALID_SPECIALIST_TOOLS.join(", ")
                )));
            }
        }
        if self.agent_kind != AgentKind::Specialist
            && self
                .triggers
                .iter()
                .any(|t| matches!(t, AgentTrigger::OnAgentSettled { .. }))
        {
            return Err(crate::ProjectError::InvalidInput(format!(
                "agent profile `{}` (`agent_kind={}`) cannot use `on_agent_settled` trigger (supported only for `specialist` profiles)",
                self.id,
                self.agent_kind.as_str()
            )));
        }
        Ok(())
    }

    pub fn is_operator_authored(&self) -> bool {
        self.origin == AgentOrigin::Operator
    }

    /// Returns `true` when Project Manager LLMs must NOT silently overwrite, pause, or delete
    /// this profile (covers both human-authored `Operator` and seeded `Builtin` Hall profiles).
    pub fn is_protected_from_pm(&self) -> bool {
        matches!(self.origin, AgentOrigin::Operator | AgentOrigin::Builtin)
    }

    pub fn with_pm_context(mut self, pm_context: impl Into<String>) -> Self {
        let raw = pm_context.into();
        let trimmed = raw.trim();
        self.pm_context = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    /// Resolve which worker harness should execute this Specialist Agent (`None` = built-in
    /// in-process `harness-core` loop). Explicit `self.harness` always wins; when `None`,
    /// non-OpenAI model slugs automatically route to their owning harness so PMs can specify
    /// any model seamlessly.
    pub fn effective_harness(&self) -> Option<HarnessKind> {
        if let Some(h) = self.harness {
            return Some(h);
        }
        infer_specialist_harness_from_model(self.model.as_deref())
    }

    /// Resolve the concrete model slug to pass to `harness` (explicit `self.model` when set,
    /// stripping any redundant leading `<harness>:` or `<harness>/` prefix matching `harness`;
    /// otherwise a fast, quota-friendly default for that harness).
    pub fn effective_model_for_harness(&self, harness: HarnessKind) -> String {
        if let Some(m) = self.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((prefix, rest)) = m.split_once(':')
                && HarnessKind::parse_loose(prefix) == Some(harness)
                && !rest.trim().is_empty()
                && !super::worker::is_valid_reasoning_effort(rest)
            {
                return rest.trim().to_string();
            }
            if let Some((prefix, rest)) = m.split_once('/')
                && HarnessKind::parse_loose(prefix) == Some(harness)
                && !rest.trim().is_empty()
            {
                return rest.trim().to_string();
            }
            return m.to_string();
        }
        default_specialist_model_for_harness(harness).to_string()
    }

    /// Returns `true` if this enabled profile should automatically run when `harness` settles
    /// after touching `changed_files` (or `owned_paths` when `changed_files` is empty).
    pub fn matches_agent_settled(
        &self,
        harness: &str,
        changed_files: &[String],
        owned_paths: &[String],
    ) -> bool {
        if !self.enabled || self.agent_kind != AgentKind::Specialist {
            return false;
        }
        let norm_h = harness.trim().to_ascii_lowercase();
        let effective_paths: &[String] = if !changed_files.is_empty() {
            changed_files
        } else {
            owned_paths
        };
        for trigger in &self.triggers {
            if let AgentTrigger::OnAgentSettled {
                harnesses,
                path_globs,
            } = trigger
            {
                let harness_ok = harnesses.is_empty()
                    || harnesses
                        .iter()
                        .any(|h| h.trim().eq_ignore_ascii_case(&norm_h));
                if !harness_ok {
                    continue;
                }
                let path_ok = path_globs.is_empty()
                    || effective_paths.is_empty()
                    || path_globs.iter().any(|glob| {
                        effective_paths
                            .iter()
                            .any(|p| lease_scope_paths_overlap(glob, p))
                    });
                if path_ok {
                    return true;
                }
            }
        }
        false
    }

    /// Returns `Some(ignore_internal_work)` if this enabled profile has an `OnStackDrained` listener trigger.
    pub fn stack_drained_trigger(&self) -> Option<bool> {
        if !self.enabled {
            return None;
        }
        self.triggers.iter().find_map(|t| match t {
            AgentTrigger::OnStackDrained {
                ignore_internal_work,
            } => Some(*ignore_internal_work),
            _ => None,
        })
    }

    /// Returns `Some((interval_secs, prompt))` if this enabled profile has a `Timer` trigger.
    pub fn timer_trigger(&self) -> Option<(u64, Option<&str>)> {
        if !self.enabled {
            return None;
        }
        self.triggers.iter().find_map(|t| match t {
            AgentTrigger::Timer {
                interval_secs,
                prompt,
            } if *interval_secs > 0 => Some((*interval_secs, prompt.as_deref())),
            _ => None,
        })
    }
}

/// Strictly validate and sanitize a raw profile ID into a clean lowercase slug (`a-z0-9-_`).
///
/// Rejects raw inputs containing no ASCII alphanumeric or `_` characters (e.g. `""`, `"   "`,
/// `"!!!"`, `"---"`) instead of silently coercing them to `"agent"`.
pub fn validate_and_sanitize_profile_id(raw: &str) -> std::result::Result<String, String> {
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
        return Err(format!(
            "invalid agent profile_id `{raw}`: must contain at least one ASCII letter, digit, or `_`"
        ));
    }
    Ok(trimmed)
}

/// Sanitize a profile ID into a clean lowercase slug (`a-z0-9-_`), falling back to `"agent"`
/// for non-profile filesystem/slug callers that cannot fail.
pub fn sanitize_profile_id(raw: &str) -> String {
    validate_and_sanitize_profile_id(raw).unwrap_or_else(|_| "agent".to_string())
}

/// Outcome of one deterministic command executed by a Specialist Agent via `run_check_command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistCommandOutcome {
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub output_excerpt: String,
}

/// Structured findings returned by a Floor / Specialist Agent back to the Project Manager
/// (hub-and-spoke handoff: the PM reads this report and decides how to steer/update builders).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistAgentReport {
    pub profile_id: String,
    pub profile_name: String,
    pub project_id: ProjectId,
    /// What triggered this run (e.g. `"agent_settled:codex"` or `"pm_invoke"`).
    pub trigger: String,
    pub access: LeaseAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<String>,
    /// `"pass"`, `"findings"`, `"escalate"`, or `"error"`.
    pub outcome: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_next_step: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands_run: Vec<SpecialistCommandOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills_loaded: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed_work_items: Vec<ProposedWorkItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}

impl SpecialistAgentReport {
    /// Render a compact, deterministic Markdown summary for injection into the PM checkpoint.
    pub fn render_for_pm(&self) -> String {
        let mut out = format!(
            "### Specialist Agent `{}` ({}) — outcome=`{}` [trigger={} | access={}",
            self.profile_id,
            self.profile_name,
            self.outcome,
            self.trigger,
            self.access.as_str()
        );
        if let Some(ref h) = self.target_harness {
            out.push_str(&format!(" | target_harness={h}"));
        }
        if !self.skills_loaded.is_empty() {
            out.push_str(&format!(" | skills={}", self.skills_loaded.join(",")));
        }
        out.push_str("]\n");
        out.push_str(&format!("- Summary: {}\n", self.summary.trim()));
        if !self.commands_run.is_empty() {
            out.push_str("- Verification commands:\n");
            for cmd in &self.commands_run {
                let badge = if cmd.passed { "PASS" } else { "FAIL" };
                out.push_str(&format!(
                    "  - [{badge} exit={}] `{}`: {}\n",
                    cmd.exit_code,
                    cmd.command,
                    cmd.output_excerpt.trim().replace('\n', " ")
                ));
            }
        }
        if !self.findings.is_empty() {
            out.push_str("- Findings:\n");
            for f in &self.findings {
                out.push_str(&format!("  - {f}\n"));
            }
        }
        if !self.proposed_work_items.is_empty() {
            out.push_str("- Proposed Work Items for Project Manager:\n");
            for item in &self.proposed_work_items {
                let h = item.target_harness.as_deref().unwrap_or("default");
                let acc = item.access.map(|a| a.as_str()).unwrap_or("read_write");
                let sk = if item.skills.is_empty() {
                    String::new()
                } else {
                    format!(" skills=[{}]", item.skills.join(", "))
                };
                out.push_str(&format!(
                    "  - **{}** [harness=`{h}` | access=`{acc}` | p={}{sk}]: {}\n",
                    item.title, item.priority, item.prompt
                ));
            }
        }
        if let Some(ref next) = self.suggested_next_step
            && !next.trim().is_empty()
        {
            out.push_str(&format!("- Suggested PM action: {}\n", next.trim()));
        }
        out
    }
}

/// Canonical fast, quota-friendly default model for an Agent Hall Specialist running on a
/// specific worker harness when `AgentProfile.model` is not explicitly specified.
pub fn default_specialist_model_for_harness(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Claude => "claude-haiku-5-5",
        HarnessKind::Agy => "gemini-4-hydrogen-low",
        HarnessKind::Pi | HarnessKind::OpenCode => "google-ai-ultra/gemini-3.5-flash-lite",
        HarnessKind::Codex => "gpt-6-luna",
        HarnessKind::Master => DEFAULT_MASTER_PAIR_SPEC,
    }
}

/// Infer the owning worker harness when `AgentProfile.harness` is `None` but `AgentProfile.model`
/// explicitly names a non-OpenAI / multi-harness model slug.
pub fn infer_specialist_harness_from_model(model: Option<&str>) -> Option<HarnessKind> {
    let raw = model?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("->") {
        return Some(HarnessKind::Master);
    }
    let lower = raw.to_ascii_lowercase();
    if let Some((prefix, rest)) = lower.split_once(':')
        && !rest.trim().is_empty()
        && !super::worker::is_valid_reasoning_effort(rest)
        && let Some(h) = HarnessKind::parse_loose(prefix)
    {
        return Some(h);
    }
    if let Some((prefix, rest)) = lower.split_once('/')
        && !rest.trim().is_empty()
        && let Some(h) = HarnessKind::parse_loose(prefix)
    {
        return Some(h);
    }
    if lower.contains('/') {
        return Some(HarnessKind::Pi);
    }
    if lower.starts_with("gemini-")
        || lower.starts_with("gemini ")
        || lower.starts_with("neon")
        || lower.starts_with("carbon")
        || lower.starts_with("hydrogen")
    {
        return Some(HarnessKind::Agy);
    }
    if lower.starts_with("claude") || lower.starts_with("haiku") || lower.starts_with("sonnet") || lower.starts_with("opus") {
        // Antigravity 3P Claude effort slugs (`claude-sonnet-5-5-low`, `claude-sonnet-5-5-high`, etc.)
        // run via `agy`; native Anthropic slugs (`claude-haiku-5-5`, `claude-opus-5-5`, `claude-sonnet-5-5:low`)
        // run via `claude`.
        if lower.ends_with("-low") || lower.ends_with("-medium") || lower.ends_with("-high") {
            return Some(HarnessKind::Agy);
        }
        return Some(HarnessKind::Claude);
    }
    None
}

/// Built-in default Shared Agent Hall profiles seeded idempotently on daemon startup when absent.
///
/// Each built-in profile carries its own concise `pm_context` so Project Managers dynamically know
/// when and how to invoke it without hardcoded agent-specific prompt paragraphs, and uses
/// `AgentOrigin::Builtin` so operators can edit or pause it while PMs cannot silently overwrite it.
pub fn builtin_agent_hall_profiles() -> Vec<AgentProfile> {
    vec![
        AgentProfile::new_global(
            BUILTIN_HUMAN_TRIER_PROFILE_ID,
            "Human Trier",
            "Black-box exploratory QA tester — opens and uses the live app (browser/GUI CUA, multimodal vision, CLI/HTTP, zero code edits) and deploys a structured Feedback Packet to your Docking Pad.",
            "Act as a thorough, authentic human software tester interacting strictly from the outside (never reading or editing source code). Open the live app or invoke the CLI/HTTP surface, exercise core user journeys plus messy real-world edge cases, inspect screenshots and console/network errors, log concrete reproducible observations, and deploy a full Feedback Packet to the Project Manager.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::HumanTrier)
        .with_pm_context(
            "Use via `invoke_agent(profile_id=\"human-trier\", task=..., work_id=..., target_url=..., launch_hint=...)` (or schedule with `target_kind=\"run_agent\", target_agent_id=\"human-trier\"`) ONLY for live UI/UX, visual, or end-to-end user verification that automated tests cannot prove. Queue QA checkpoints with `add_todo(..., agent_name=\"human_trier\")` and NEVER pass them to `feed_builder`. Returns a structured Feedback Packet + `WorkVerificationEvidence` to `DOCK`; immediately queue & dispatch fixes for clear bugs.",
        ),
        AgentProfile::new_global(
            BUILTIN_VIDEOGRAPHER_PROFILE_ID,
            "Videographer",
            "Produces polished app walkthroughs, product demos, and motion videos for any project using Hazy Media Suite techniques and accumulated user taste feedback.",
            "Produce the best-looking video deliverable for the client project while strictly keeping the client repo read-only. Always read `taste-and-feedback.md` and `golden-paths.md` from `hazy-media-suite` first, rehearse interactions before capture, visually inspect key frames with `inspect_media_frame`, commit verified H.264 MP4 deliverables directly to the client project's Artifact Store, and debrief `hazy-media-suite` with what worked well and what can improve.",
        )
        .with_origin(AgentOrigin::Builtin, None)
        .with_agent_kind(AgentKind::ArtifactProducer)
        .with_backing_project(Some("hazy-media-suite".to_string()), true)
        .with_pm_context(
            "Use via `invoke_agent(profile_id=\"videographer\", task=..., work_id=..., target_url=..., launch_hint=..., requested_by_user=true)` whenever the user asks for a video, walkthrough, product demo, or crafted media artifact for this project. NEVER delegate creative recording to `consult_system_ops` — use System Ops ONLY to unblock missing host/env prerequisites (app server, Chromium, Playwright, FFmpeg, `hazy-media`), then hand recording back here. Delivers verified MP4s into this project's Artifact Store (shareable via `share_artifact`) and auto-debriefs `hazy-media-suite`.",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::worker::{
        MasterHarnessSpec, normalize_agy_model_and_effort, normalize_claude_model_and_effort,
    };

    #[test]
    fn canonical_slash_qualified_model_specs_route_to_owning_harness_and_strip_prefix() {
        let cases = [
            (
                "agy/gemini-4-neon-high",
                Some(HarnessKind::Agy),
                "gemini-4-neon-high",
            ),
            (
                "agy/claude-sonnet-5-5-low",
                Some(HarnessKind::Agy),
                "claude-sonnet-5-5-low",
            ),
            (
                "antigravity/gemini-4-neon-low",
                Some(HarnessKind::Agy),
                "gemini-4-neon-low",
            ),
            (
                "claude/claude-sonnet-5-5:high",
                Some(HarnessKind::Claude),
                "claude-sonnet-5-5:high",
            ),
            (
                "claude-cli/claude-opus-5-5:xhigh",
                Some(HarnessKind::Claude),
                "claude-opus-5-5:xhigh",
            ),
            (
                "codex/gpt-6.3-astra:xhigh",
                Some(HarnessKind::Codex),
                "gpt-6.3-astra:xhigh",
            ),
            (
                "codex-cli/astra-xhigh",
                Some(HarnessKind::Codex),
                "astra-xhigh",
            ),
            (
                "pi/google-ai-ultra/gemini-4-neon:xhigh",
                Some(HarnessKind::Pi),
                "google-ai-ultra/gemini-4-neon:xhigh",
            ),
            (
                "google-ai-ultra/gemini-3.5-flash-lite",
                Some(HarnessKind::Pi),
                "google-ai-ultra/gemini-3.5-flash-lite",
            ),
            (
                "openai-codex/gpt-6.3-astra:xhigh",
                Some(HarnessKind::Pi),
                "openai-codex/gpt-6.3-astra:xhigh",
            ),
            (
                "claude:claude-sonnet-5-5:medium",
                Some(HarnessKind::Claude),
                "claude-sonnet-5-5:medium",
            ),
            (
                "agy:gemini-4-neon:low",
                Some(HarnessKind::Agy),
                "gemini-4-neon:low",
            ),
            (
                "opus:high",
                Some(HarnessKind::Claude),
                "opus:high",
            ),
        ];

        for (raw_model, expected_harness, expected_effective) in cases {
            assert_eq!(
                infer_specialist_harness_from_model(Some(raw_model)),
                expected_harness,
                "harness inference mismatch for `{raw_model}`"
            );
            let profile = AgentProfile::new_global("p", "P", "desc", "prompt").with_model(raw_model);
            let h = expected_harness.expect("expected Some harness");
            assert_eq!(
                profile.effective_model_for_harness(h),
                expected_effective,
                "effective_model_for_harness mismatch for `{raw_model}` on {h}"
            );
        }

        assert_eq!(
            infer_specialist_harness_from_model(Some("master/agy:neon -> codex:astra")),
            Some(HarnessKind::Master)
        );
        assert_eq!(
            AgentProfile::new_global("p", "P", "desc", "prompt")
                .with_model("master/agy:neon -> codex:astra")
                .effective_model_for_harness(HarnessKind::Master),
            "agy:neon -> codex:astra"
        );
        assert_eq!(
            AgentProfile::new_global("p", "P", "desc", "prompt")
                .with_model("agy:neon -> codex:astra")
                .effective_model_for_harness(HarnessKind::Master),
            "agy:neon -> codex:astra"
        );
        assert_eq!(
            infer_specialist_harness_from_model(Some("master/agy:neon")),
            Some(HarnessKind::Master)
        );
        assert_eq!(infer_specialist_harness_from_model(Some("gpt-6-luna")), None);
    }

    #[test]
    fn canonical_agy_claude_and_master_model_normalization_handles_explicit_efforts() {
        assert_eq!(
            normalize_agy_model_and_effort("gemini-4-neon-high:low"),
            ("gemini-4-neon-low".to_string(), Some("low".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("agy/gemini-4-neon-low:xhigh"),
            ("gemini-4-neon-xhigh".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("claude-sonnet-5-5-high:low"),
            ("claude-sonnet-5-5-low".to_string(), Some("low".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("claude-opus-5-6-low:high"),
            ("claude-opus-5-5-high".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("claude-opus-5-6-high"),
            ("claude-opus-5-5-high".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("agy/claude-opus-5-6-high:xhigh"),
            ("claude-opus-5-5-high".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("claude-opus-5-6-medium"),
            (
                "claude-opus-5-5-medium".to_string(),
                Some("medium".to_string())
            )
        );
        assert_eq!(
            normalize_agy_model_and_effort("claude-opus-5-6-low"),
            ("claude-opus-5-5-low".to_string(), Some("low".to_string()))
        );
        assert_eq!(
            normalize_agy_model_and_effort("opus"),
            ("claude-opus-5-5-high".to_string(), Some("high".to_string()))
        );
        // Explicit 5.5 aliases still normalize cleanly for persisted configs.
        assert_eq!(
            normalize_agy_model_and_effort("claude-opus-5-5-low:high"),
            ("claude-opus-5-5-high".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_claude_model_and_effort("claude-cli/claude-sonnet-5-5:high"),
            ("claude-sonnet-5-5".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_claude_model_and_effort("claude:opus:xhigh"),
            ("claude-opus-5-6".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            normalize_claude_model_and_effort("claude:opus-5-5:xhigh"),
            ("claude-opus-5-5".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            normalize_claude_model_and_effort("claude opus 5.6:high"),
            ("claude-opus-5-6".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            normalize_claude_model_and_effort("opus-5-6"),
            ("claude-opus-5-6".to_string(), None)
        );

        let slash_pair =
            MasterHarnessSpec::parse("agy/gemini-4-neon:xhigh -> codex/gpt-6.3-astra:xhigh")
                .expect("slash-qualified master pair spec should parse");
        assert_eq!(slash_pair.master_harness, HarnessKind::Agy);
        assert_eq!(slash_pair.master_model, "gemini-4-neon:xhigh");
        assert_eq!(slash_pair.subordinate_harness, HarnessKind::Codex);
        assert_eq!(slash_pair.subordinate_model, "gpt-6.3-astra:xhigh");

        let prefixed_pair =
            MasterHarnessSpec::parse("master/claude-cli/claude-opus-5-5:high -> codex/astra-xhigh")
                .expect("master/-prefixed pair spec should parse");
        assert_eq!(prefixed_pair.master_harness, HarnessKind::Claude);
        assert_eq!(prefixed_pair.master_model, "claude-opus-5-5:high");
        assert_eq!(prefixed_pair.subordinate_harness, HarnessKind::Codex);
        assert_eq!(prefixed_pair.subordinate_model, "astra-xhigh");
    }

    #[test]
    fn wi101_profile_id_validation_agent_validate_and_non_claude_agy_default() {
        // H-3: Agy specialist default must be policy-compliant (non-Claude).
        let agy_default = default_specialist_model_for_harness(HarnessKind::Agy);
        assert_eq!(agy_default, "gemini-4-hydrogen-low");
        assert!(
            !crate::model_routing::is_claude(agy_default),
            "default_specialist_model_for_harness(Agy) must not be Claude"
        );

        // C-1 / H-5: Strict canonical ID validation rejects empty/symbol-only inputs.
        for bad in ["", "   ", "!!!", "---", "@#$%^&*()"] {
            assert!(
                validate_and_sanitize_profile_id(bad).is_err(),
                "expected invalid profile_id `{bad}` to be rejected"
            );
        }
        assert_eq!(
            validate_and_sanitize_profile_id("Human Trier").unwrap(),
            "human-trier"
        );
        assert_eq!(
            validate_and_sanitize_profile_id("  human--TRIER  ").unwrap(),
            "human-trier"
        );
        assert_eq!(
            validate_and_sanitize_profile_id("qa_auditor_1").unwrap(),
            "qa_auditor_1"
        );

        // AgentProfile::validate() enforces canonical ID, VALID_SPECIALIST_TOOLS, and trigger/kind rules.
        let mut bad_id = AgentProfile::new_global("ok", "Ok", "Desc", "Instr");
        bad_id.id = "Human Trier".into();
        assert!(bad_id.validate().is_err());

        let mut empty_id = AgentProfile::new_global("ok", "Ok", "Desc", "Instr");
        empty_id.id = "!!!".into();
        assert!(empty_id.validate().is_err());

        let bad_tool = AgentProfile::new_global("scout", "Scout", "Desc", "Instr")
            .with_allowed_tools(["read_file", "bash_exec"]);
        assert!(bad_tool.validate().is_err());

        let good_tools = AgentProfile::new_global("scout", "Scout", "Desc", "Instr")
            .with_allowed_tools(VALID_SPECIALIST_TOOLS);
        assert!(good_tools.validate().is_ok());

        // M-2: HumanTrier & ArtifactProducer cannot carry OnAgentSettled triggers and never match.
        let bad_trier = AgentProfile::new_global("trier-settled", "Trier", "Desc", "Instr")
            .with_agent_kind(AgentKind::HumanTrier)
            .with_triggers(vec![AgentTrigger::OnAgentSettled {
                harnesses: vec![],
                path_globs: vec![],
            }]);
        assert!(bad_trier.validate().is_err());
        assert!(!bad_trier.matches_agent_settled("codex", &[], &[]));

        let bad_producer =
            AgentProfile::new_global("prod-settled", "Producer", "Desc", "Instr")
                .with_agent_kind(AgentKind::ArtifactProducer)
                .with_triggers(vec![AgentTrigger::OnAgentSettled {
                    harnesses: vec![],
                    path_globs: vec![],
                }]);
        assert!(bad_producer.validate().is_err());
        assert!(!bad_producer.matches_agent_settled("codex", &[], &[]));
    }
}
