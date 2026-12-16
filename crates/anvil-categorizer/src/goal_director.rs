//! Pluggable Goal Director primitive agent gate port (`goal_director`).
//!
//! Handles natural-language chat messages about studio-wide / cross-project Global Goals,
//! daily quota & model usage pacing, pre-flight veto approvals/cancellations, and Goal Director
//! autopilot policy without polluting individual project work stacks.

use anvil_messages::{BurstId, StoredMessage};
use anvil_projects::GlobalProjectContext;
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::CategorizerEvent;

/// Structured request passed from [`BurstPipeline`](crate::BurstPipeline) into the Goal Director
/// primitive agent gate whenever the Categorizer classifies a clause as `goal_director`.
#[derive(Debug, Clone)]
pub struct GoalDirectorRequest {
    pub call_id: String,
    pub burst_id: BurstId,
    /// Short normalized topic label (e.g. `"goals"`, `"veto"`, `"quota_pace"`, `"sweep"`, `"policy"`).
    pub topic: String,
    /// Full self-contained user directive/question for the Goal Director agent.
    pub directive: String,
    pub history_tail: Vec<StoredMessage>,
    pub global_context: GlobalProjectContext,
}

/// Real LLM + tool-calling result returned by a [`GoalDirectorAgent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalDirectorOutput {
    pub content: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
}

/// Pluggable tool-calling agent port implementing the Goal Director station.
///
/// Implemented in `anvil-runtime` (`HarnessGoalDirectorAgent`) against live Global Goals,
/// daily quota/model analytics, and project idle state.
#[async_trait]
pub trait GoalDirectorAgent: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn handle(
        &self,
        req: GoalDirectorRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<GoalDirectorOutput>;
}
