use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::id::{ProjectId, WorkItemId};

/// Lifecycle state of a work item on a project's job stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkItemStatus {
    Queued,
    Active,
    Completed,
    Cancelled,
    Failed,
}

impl WorkItemStatus {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Active)
    }

    pub fn is_terminal(self) -> bool {
        !self.is_open()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// Review status of a completed work item for evidence-based inspection (`ANV-16` / `ANV-23`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkReviewStatus {
    #[default]
    NotReady,
    PendingReview,
    Approved,
    Reopened,
}

impl WorkReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotReady => "not_ready",
            Self::PendingReview => "pending_review",
            Self::Approved => "approved",
            Self::Reopened => "reopened",
        }
    }
}

/// Structured verification evidence attached to a work item (`ANV-18` / `ANV-23`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkVerificationEvidence {
    pub id: String,
    /// Kind: `"screenshot_pair"`, `"test_output"`, `"command_check"`, `"git_diff"`,
    /// `"deployment_check"`, `"specialist_report"`, `"human_trier"`, or `"note"`.
    pub kind: String,
    pub title: String,
    pub summary: String,
    /// `"passed"`, `"failed"`, or `"info"`.
    #[serde(default = "default_evidence_status")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_behavior: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<String>,
    pub recorded_at: DateTime<Utc>,
}

fn default_evidence_status() -> String {
    "info".to_string()
}

impl WorkVerificationEvidence {
    pub fn new(
        kind: impl Into<String>,
        title: impl Into<String>,
        summary: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        Self {
            id: format!("ev-{}", &Uuid::new_v4().simple().to_string()[..8]),
            kind: kind.into(),
            title: title.into(),
            summary: summary.into(),
            status: status.into(),
            before_artifact: None,
            after_artifact: None,
            running_version: None,
            observed_behavior: None,
            command: None,
            exit_code: None,
            recorded_by: None,
            recorded_at: Utc::now(),
        }
    }
}

/// Durable navigable history record on a work item (`ANV-18`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLifecycleEntry {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    /// Event kind: `"created"`, `"activated"`, `"progress"`, `"steered"`, `"amended"`,
    /// `"reprioritized"`, `"scope_updated"`, `"assigned"`, `"paused"`, `"resumed"`,
    /// `"checkpointed"`, `"evidence_recorded"`, `"completed"`, `"failed"`, `"cancelled"`,
    /// `"reopened"`, `"review_approved"`.
    pub kind: String,
    pub actor: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Steering directive appended to an active or queued work item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringNote {
    pub id: String,
    pub directive: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_message_ids: Vec<String>,
    pub created_at: DateTime<Utc>,
}

impl SteeringNote {
    pub fn new(directive: impl Into<String>, source_message_ids: Vec<String>) -> Self {
        Self {
            id: format!("steer-{}", &Uuid::new_v4().simple().to_string()[..8]),
            directive: directive.into(),
            source_message_ids,
            created_at: Utc::now(),
        }
    }
}

fn default_user_origin() -> String {
    "user".to_string()
}

/// Canonical `WorkItem::agent_name` for a stack-queued black-box Human Trier QA review checkpoint.
pub const HUMAN_TRIER_AGENT_NAME: &str = "human_trier";

/// Returns `true` when an agent/harness label refers to the Human Trier QA harness (`human_trier`).
pub fn is_human_trier_agent(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case(HUMAN_TRIER_AGENT_NAME)
        || trimmed.eq_ignore_ascii_case("human-trier")
        || trimmed.eq_ignore_ascii_case("trier")
}

/// Input specification for queueing a new work item onto a project's job stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWorkItem {
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub source_message_ids: Vec<String>,
    /// Where this item originated (`"user"` for chat/splitter directives, or `"internal:<source>"` for listeners/timers/specialists).
    #[serde(default)]
    pub origin: Option<String>,
    /// Hard harness constraint explicitly requested by the user/scheduler/proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    /// Hard model constraint explicitly requested by the user/scheduler/proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    /// Original user request verbatim text that motivated this work item (`ANV-18`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_request: Option<String>,
    /// Why this work item was created (`ANV-18`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_reason: Option<String>,
    /// Upstream work items that this work item depends on (`ANV-18`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<WorkItemId>,
}

impl NewWorkItem {
    pub fn new(title: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            prompt: prompt.into(),
            priority: 0,
            agent_name: None,
            source_message_ids: Vec::new(),
            origin: None,
            required_harness: None,
            required_model: None,
            original_request: None,
            creation_reason: None,
            depends_on: Vec::new(),
        }
    }

    /// Construct a stack-queued Human Trier QA review checkpoint (`agent_name = "human_trier"`).
    ///
    /// Placed by the Project Manager among coding tasks at whatever priority/grouping makes sense
    /// (after a single unverified item, after a batch of related items, or omitted by discretion).
    pub fn human_trier_review(title: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self::new(title, prompt)
            .with_agent(HUMAN_TRIER_AGENT_NAME)
            .with_origin("internal:pm_qa_review")
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_agent(mut self, agent_name: impl Into<String>) -> Self {
        self.agent_name = Some(agent_name.into());
        self
    }

    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        let o = origin.into();
        let trimmed = o.trim();
        self.origin = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    pub fn with_required_harness(mut self, harness: impl Into<String>) -> Self {
        let h = harness.into();
        let trimmed = h.trim().to_ascii_lowercase();
        self.required_harness = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_required_model(mut self, model: impl Into<String>) -> Self {
        let m = model.into();
        let trimmed = m.trim().to_string();
        self.required_model = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub fn with_original_request(mut self, request: impl Into<String>) -> Self {
        let s = request.into();
        let trimmed = s.trim();
        self.original_request = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    pub fn with_creation_reason(mut self, reason: impl Into<String>) -> Self {
        let s = reason.into();
        let trimmed = s.trim();
        self.creation_reason = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    pub fn with_depends_on<I, W>(mut self, deps: I) -> Self
    where
        I: IntoIterator<Item = W>,
        W: Into<WorkItemId>,
    {
        self.depends_on = deps.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_source_messages<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.source_message_ids = ids.into_iter().map(Into::into).collect();
        self
    }
}

/// A unit of work tracked on a project's job stack (`wi-1`, `wi-2`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: WorkItemId,
    pub project_id: ProjectId,
    pub title: String,
    pub prompt: String,
    pub status: WorkItemStatus,
    pub priority: i32,
    pub agent_name: String,
    #[serde(default = "default_user_origin")]
    pub origin: String,
    /// Hard harness constraint explicitly requested by the user/scheduler/proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_harness: Option<String>,
    /// Hard model constraint explicitly requested by the user/scheduler/proposal (PM MUST oblige).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_message_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steering_notes: Vec<SteeringNote>,
    /// Live progress breadcrumb updated by a coding agent while this item is `Active`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// Original user request that initiated this work item (`ANV-18`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_request: Option<String>,
    /// Explanation of why this work item was created (`ANV-18`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_reason: Option<String>,
    /// Upstream work items this item depends on (`ANV-18`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<WorkItemId>,
    /// Machine/node that last claimed or executed this item (`ANV-18` / `ANV-22`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_machine: Option<String>,
    /// Builder thread ID executing or that executed this item (`ANV-18`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_thread_id: Option<String>,
    /// Workspace file paths modified while working on this item (`ANV-18`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_modified: Vec<String>,
    /// Structured verification evidence supporting completion (`ANV-18` / `ANV-23`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_evidence: Vec<WorkVerificationEvidence>,
    /// Complete navigable lifecycle history of this work item (`ANV-18`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_history: Vec<WorkLifecycleEntry>,
    /// Evidence review status for completed work inspection (`ANV-16` / `ANV-23`).
    #[serde(default)]
    pub review_status: WorkReviewStatus,
    /// Number of times this work item was reopened after completion/failure (`ANV-23`).
    #[serde(default)]
    pub reopen_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reopen_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WorkItem {
    pub fn is_internal(&self) -> bool {
        self.origin.trim().starts_with("internal:")
    }

    /// Returns `true` when this stack item is a queued/active Human Trier QA review checkpoint
    /// (`agent_name = "human_trier"`) rather than a coding-builder implementation item.
    pub fn is_human_trier_review(&self) -> bool {
        is_human_trier_agent(&self.agent_name)
            || self
                .required_harness
                .as_deref()
                .is_some_and(is_human_trier_agent)
    }

    /// Append a structured lifecycle event to this work item's permanent history.
    pub fn push_lifecycle(
        &mut self,
        kind: impl Into<String>,
        actor: impl Into<String>,
        summary: impl Into<String>,
        detail: Option<String>,
    ) {
        let next_seq = self
            .lifecycle_history
            .last()
            .map(|e| e.seq + 1)
            .unwrap_or(1);
        self.lifecycle_history.push(WorkLifecycleEntry {
            seq: next_seq,
            timestamp: Utc::now(),
            kind: kind.into(),
            actor: actor.into(),
            summary: summary.into(),
            detail: detail.filter(|s| !s.trim().is_empty()),
        });
    }

    /// Record modified file paths (deduplicated, preserving order).
    pub fn merge_files_modified<I, S>(&mut self, paths: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for p in paths {
            let trimmed = p.into().trim().to_string();
            if !trimmed.is_empty() && !self.files_modified.iter().any(|e| e == &trimmed) {
                self.files_modified.push(trimmed);
            }
        }
    }
}
