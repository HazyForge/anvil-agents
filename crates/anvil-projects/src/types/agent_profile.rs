use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::ProjectId;
use super::worker::{ContextPolicy, LeaseAccess, lease_scope_paths_overlap};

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
    /// Periodic or scheduled timer attached directly to the project.
    Timer,
    /// Floor Specialist Agent proposing follow-up work to the Project Manager.
    Agent,
}

impl ProjectSignalSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listener => "listener",
            Self::Timer => "timer",
            Self::Agent => "agent",
        }
    }
}

/// Concrete follow-up work item proposed by a Specialist Agent, Listener, or Timer for the
/// Project Manager to evaluate and enqueue/dispatch using its normal stack & builder tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedWorkItem {
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<LeaseAccess>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Typed internal packet delivered directly into a project's Internal Signal Input Port
/// (bypassing the Chat Burst / Splitter) so the Project Manager decides how to act on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSignalPacket {
    pub signal_id: String,
    pub project_id: ProjectId,
    pub source_kind: ProjectSignalSourceKind,
    /// Stable ID of the firing listener, timer, or specialist profile (e.g. `"post-batch-griller"`).
    pub source_id: String,
    /// Human-readable label shown in PM prompts and Iso Studio.
    pub source_label: String,
    /// Concrete trigger reason (e.g. `"stack_drained"`, `"timer_tick"`, `"manual_fire"`).
    pub trigger_reason: String,
    /// Concise summary / directive delivered into the Project Manager.
    pub summary: String,
    /// Completed work-item IDs (from Work Stack History) that triggered or inform this packet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_work_ids: Vec<String>,
    /// Optional specialist profile ID to run before handing proposals to the PM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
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
            proposed_work_items: Vec::new(),
            created_at: Utc::now(),
        }
    }
}

/// Reusable Floor / Specialist Agent profile with a focused job, low-pollution skill/tool
/// envelope, and hub-and-spoke reporting back to the Project Manager.
///
/// Unlike general coding builders (`codex`, `claude`, `agy`, `pi`) where the PM dynamically
/// composes skills per task, these lightweight `harness-core` agents each own one specific
/// recurring job (e.g. Lean 4 proof verification, spec/contract conformance, coding rule
/// enforcement, release-note drafting, or momentum checks) and pass structured findings
/// back to the Project Manager so the PM decides how to steer or update builders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    /// Stable slug within the project (e.g. `"lean-verifier"`, `"spec-enforcer"`, `"rules-auditor"`).
    pub id: String,
    pub project_id: ProjectId,
    /// Human-readable display name shown in the PM prompt and Iso Studio.
    pub name: String,
    /// Concise 1-2 line description of the agent's job so the PM knows when to invoke it.
    pub description: String,
    /// Focused system/job instructions defining this agent's opinionated standards and output criteria.
    pub job_instructions: String,
    /// Lease/workspace access mode (`ReadOnly` by default so it runs concurrently with builders).
    #[serde(default = "default_profile_access")]
    pub access: LeaseAccess,
    /// Context isolation policy (`Strict` by default to prevent host `AGENTS.md` / global skill leakage).
    #[serde(default = "default_profile_context_policy")]
    pub context_policy: ContextPolicy,
    /// Curated skills explicitly composed into this agent's isolated context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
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
    /// Optional model override for this `harness-core` agent (falls back to PM's model when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "Utc::now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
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
            name: name.into().trim().to_string(),
            description: description.into().trim().to_string(),
            job_instructions: job_instructions.into().trim().to_string(),
            access: LeaseAccess::ReadOnly,
            context_policy: ContextPolicy::Strict,
            skills: Vec::new(),
            allowed_tools: Vec::new(),
            allowed_commands: Vec::new(),
            triggers: vec![AgentTrigger::Manual],
            model: None,
            enabled: true,
            created_at: now,
            updated_at: now,
        }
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

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let m = model.into();
        let trimmed = m.trim();
        self.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    /// Returns `true` if this enabled profile should automatically run when `harness` settles
    /// after touching `changed_files` (or `owned_paths` when `changed_files` is empty).
    pub fn matches_agent_settled(
        &self,
        harness: &str,
        changed_files: &[String],
        owned_paths: &[String],
    ) -> bool {
        if !self.enabled {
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

/// Sanitize a profile ID into a clean lowercase slug (`a-z0-9-_`).
pub fn sanitize_profile_id(raw: &str) -> String {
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
        "agent".to_string()
    } else {
        trimmed
    }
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
