use anvil_messages::{MessageBurst, StoredMessage};
use anvil_projects::{ClusterNodeSummary, GlobalProjectContext, WorkspaceBinding};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::{CategorizerEvent, CutBurst};

/// Real LLM call result produced by a [`ResponseSpeaker`], preserving the actual model name
/// and token usage for observability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerOutput {
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}

/// Pluggable Cutter & Categorizer port.
///
/// Consumes one coalesced [`MessageBurst`], the recent tail of the durable `history stack`,
/// and the globally readable [`GlobalProjectContext`] (all active project stacks & summaries),
/// returning clean structured [`CutBurst`] clauses for the deterministic Router.
#[async_trait]
pub trait BurstCategorizer: Send + Sync {
    /// Configured model identifier for this categorizer, if known (`None` renders explicitly as `unknown`).
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Live dynamic model identifier for this categorizer (honors per-building runtime overrides).
    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn categorize(
        &self,
        burst: &MessageBurst,
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
    ) -> Result<CutBurst>;

    /// Categorize while streaming real `harness::Hook` / capability events onto `events` if present.
    async fn categorize_with_events(
        &self,
        burst: &MessageBurst,
        history_tail: &[StoredMessage],
        global_context: &GlobalProjectContext,
        _events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<CutBurst> {
        self.categorize(burst, history_tail, global_context).await
    }
}

/// Pluggable real LLM responder for outbound assistant chat replies (`Q` general answers,
/// project-grounded Q&A, and `?` clarifying follow-up questions).
#[async_trait]
pub trait ResponseSpeaker: Send + Sync {
    /// Configured model identifier for this responder, if known (`None` renders explicitly as `unknown`).
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Live dynamic model identifier for a responder lane (`"lane_q"`, `"lane_unsure"`, or `"project_manager:<id>"`).
    fn resolved_model_name(&self, _slot: &str) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn answer_general(
        &self,
        question: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput>;

    async fn answer_general_with_events(
        &self,
        question: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
        _call_id: &str,
        _events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<SpeakerOutput> {
        self.answer_general(question, global_context, history_tail)
            .await
    }

    async fn answer_project_question(
        &self,
        project_id: &str,
        project_context: &str,
        question: &str,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput>;

    async fn draft_clarification(
        &self,
        reason: &str,
        directive: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput>;

    async fn draft_clarification_with_events(
        &self,
        reason: &str,
        directive: &str,
        global_context: &GlobalProjectContext,
        history_tail: &[StoredMessage],
        _call_id: &str,
        _events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<SpeakerOutput> {
        self.draft_clarification(reason, directive, global_context, history_tail)
            .await
    }
}

/// Verified metadata returned when adopting an existing local folder/git repository via the Burst Belt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedRepoReport {
    pub canonical_path: String,
    pub verified_git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default)]
    pub dirty_files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_stack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme_summary: Option<String>,
    pub binding: WorkspaceBinding,
}

/// Verified metadata returned when initializing a brand-new scratch git workspace on a target
/// cluster node (`ubuntu-wsl`, `archlinux`, `mac-studio`, etc.) during `NewProject` registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializedScratchReport {
    pub worker_id: String,
    pub worker_label: String,
    pub workspace_path: String,
    pub verified_git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub binding: WorkspaceBinding,
}

/// Pluggable workspace port invoked by [`BurstPipeline`](crate::BurstPipeline) when a `NewProject`
/// clause adopts an existing local `repo_path` read-only or explicitly requests initializing a new
/// project workspace on a specific cluster node (`archlinux`, `ubuntu-wsl`, etc.).
#[async_trait]
pub trait WorkspaceAdopter: Send + Sync {
    async fn adopt_existing_repo(
        &self,
        raw_path: &str,
    ) -> std::result::Result<AdoptedRepoReport, String>;

    /// Initialize and bind a fresh git scratch workspace for `project_id` on `target_worker`.
    async fn init_scratch_on_worker(
        &self,
        _project_id: &str,
        _target_worker: &str,
    ) -> std::result::Result<InitializedScratchReport, String> {
        Err("scratch workspace initialization is not configured on this runtime".to_string())
    }
}

/// Pluggable live cluster node provider used by [`BurstPipeline`](crate::BurstPipeline) to
/// hydrate `GlobalProjectContext.nodes` before running the Categorizer, General Q, Lookback,
/// System Ops, or Project Manager so every gate sees connected nodes (e.g. `ubuntu-wsl`,
/// `archlinux`, `mac`) and their platform capabilities (`ios`, `macos`, `linux`, `wsl`, `gpu`).
#[async_trait]
pub trait ClusterContextProvider: Send + Sync {
    async fn cluster_nodes(&self) -> Vec<ClusterNodeSummary>;

    /// Optional compact read-only summary of live subscription quota pools across the cluster
    /// (cached, non-blocking) so PMs and cluster agents can distribute work and research cleanly.
    async fn quota_summary(&self) -> Option<String> {
        None
    }

    /// Optional live runtime & database diagnostic summary for one tracked project (live busy
    /// builder process count, open leases & ages, last harness event age, recent aborted/failed
    /// spans, and explicit limbo/anomaly alerts) so `StatusCheck` and project Q&A never rely
    /// blindly on `work_items.status`.
    async fn project_live_diagnostics(&self, _project_id: &str) -> Option<String> {
        None
    }

    /// Optional deep read-only tool-calling investigation for a project-targeted question or
    /// troubleshooting status check (inspects live DB tables, builder processes, git state, and
    /// codebases before answering).
    async fn investigate_project_question(
        &self,
        _project_id: &str,
        _question: &str,
        _history_tail: &[StoredMessage],
    ) -> Option<SpeakerOutput> {
        None
    }

    /// Optional deep read-only tool-calling investigation for a general operational/database/
    /// cross-project question in main chat.
    async fn investigate_general_question(
        &self,
        _question: &str,
        _history_tail: &[StoredMessage],
    ) -> Option<SpeakerOutput> {
        None
    }
}
