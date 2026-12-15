use anvil_projects::{GlobalProjectContext, ProjectId, WorkItem};
use serde::{Deserialize, Serialize};

use crate::discovery::ProjectDiscoveryCandidate;
use crate::types::clause::{ClauseIntent, CutBurst};

/// Deterministic outcome produced by the Router + ProjectStack Builder for one [`CutClause`](crate::types::CutClause).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RouteAction {
    /// Registered a brand-new tracked project in `ProjectRegistry` (cluster-independent by default,
    /// or adopting an existing repo / initializing a scratch workspace on an explicitly requested node).
    RegisteredProject {
        project_id: ProjectId,
        name: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adopted_repo_path: Option<String>,
        #[serde(default)]
        verified_git: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initialized_host_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initialized_workspace_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_init_warning: Option<String>,
    },
    /// Delegated an explicit project-lookup request to the dedicated read-only Project Discovery
    /// harness and returned minimal candidate metadata for user confirmation (ZERO auto-adoption).
    DiscoveredProjectCandidates {
        query: String,
        source: String,
        candidates: Vec<ProjectDiscoveryCandidate>,
        summary: String,
    },
    /// Delegated a categorized project clause to that project's tool-calling AI Agent
    /// so the agent purposefully inspects and reorganizes (or leaves unchanged) its todo stack.
    DelegatedToProjectAgent {
        project_id: ProjectId,
        intent: ClauseIntent,
        title: String,
        directive: String,
        priority: i32,
        #[serde(default)]
        source_message_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_work_id: Option<String>,
    },
    /// Pushed a new todo/task onto a project's `ProjectStack`.
    QueuedWork {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    /// Attached a live steering directive to an active/queued item.
    SteeredWork {
        project_id: ProjectId,
        work_item: WorkItem,
        directive: String,
    },
    /// Amended a queued item's prompt/title before execution.
    AmendedWork {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    /// Cancelled an active or queued item.
    CancelledWork {
        project_id: ProjectId,
        work_item: WorkItem,
        reason: String,
    },
    /// Answered a project status check directly from the project's live `ProjectStack` snapshot.
    StatusAnswered {
        project_id: ProjectId,
        summary: String,
    },
    /// Routed a non-mutating project question (kept separate from the coding task stack).
    RoutedProjectQuestion {
        project_id: ProjectId,
        question: String,
    },
    /// Routed an internal configuration, debugging, or cluster node/mesh request to the dedicated
    /// System Ops primitive agent gate (`lane_ops`).
    HandledSystemOps {
        topic: String,
        directive: String,
    },
    /// Routed a studio-wide Global Goals request to the Goal Director (`goal_director`).
    HandledGoalDirector {
        topic: String,
        directive: String,
    },
    /// Routed a quota maximization, pacing curve, absorption tuning, or pre-flight dispatch
    /// veto/run-now request to the dedicated Quota Strategist (`quota_strategist`).
    HandledQuotaStrategist {
        topic: String,
        directive: String,
    },
    /// Routed an exploratory human-testing request directly to the dedicated Human Trier QA
    /// harness (`human_trier`), which tests the software like a real human and deploys its
    /// feedback packet back to the target project's PM Docking Pad (`DOCK`).
    HandledHumanTrier {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<ProjectId>,
        topic: String,
        directive: String,
    },
    /// Routed a decoupled general question to the `Q` lane.
    RoutedGeneral { question: String },
    /// Routed an ambiguous or unresolved clause to the `?` Deep Lookback / Clarify lane.
    RoutedUnsure {
        reason: String,
        directive: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clarification_question: Option<String>,
    },
    /// Dropped conversational fluff / ack chatter into the fluff bin.
    DroppedFluff { text: String },
}

/// Outbound assistant message persisted to `HistoryStore` (`Sender::Assistant`) and surfaced in Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantReply {
    pub message_id: String,
    pub seq: u64,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub content: String,
}

/// End-to-end result of running a [`MessageBurst`](anvil_messages::MessageBurst) through
/// the real LLM Categorizer AND deterministic Router / ProjectStack Builder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessedBurst {
    pub cut_burst: CutBurst,
    pub actions: Vec<RouteAction>,
    #[serde(default)]
    pub replies: Vec<AssistantReply>,
    pub global_context_after: GlobalProjectContext,
}
