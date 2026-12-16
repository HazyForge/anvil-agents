//! Pluggable Quota Strategist primitive agent gate port (`quota_strategist`).
//!
//! Single dedicated control-plane brain for maximizing paid weekly AI subscription quota:
//! evaluates configurable weekly pacing curves (`reset_ratio_ramp` cram near reset vs.
//! `steady_daily` focused daily targets), per-project absorption tiers (`standard` granular
//! reviews, `high` deep audits, `unlimited` token sinks like `world-economy`), soft priority
//! shares, and dispatches QA passes (`Human Trier`), read-only research specialists, and
//! plain-English goal-aligned PM review briefs with pre-flight veto controls.

use anvil_messages::{BurstId, StoredMessage};
use anvil_projects::GlobalProjectContext;
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::CategorizerEvent;

/// Structured request passed from [`BurstPipeline`](crate::BurstPipeline) into the Quota Strategist
/// primitive agent gate whenever the Categorizer classifies a clause as `quota_strategist`.
#[derive(Debug, Clone)]
pub struct QuotaStrategistRequest {
    pub call_id: String,
    pub burst_id: BurstId,
    /// Short normalized topic label (e.g. `"quota_pace"`, `"pacing_mode"`, `"absorption"`, `"shares"`, `"sweep"`, `"veto"`, `"run_now"`, `"policy"`).
    pub topic: String,
    /// Full self-contained user directive/question for the Quota Strategist agent.
    pub directive: String,
    pub history_tail: Vec<StoredMessage>,
    pub global_context: GlobalProjectContext,
}

/// Real LLM + tool-calling result returned by a [`QuotaStrategistAgent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaStrategistOutput {
    pub content: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
}

/// Pluggable tool-calling agent port implementing the dedicated Quota Strategist station.
#[async_trait]
pub trait QuotaStrategistAgent: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn handle(
        &self,
        req: QuotaStrategistRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<QuotaStrategistOutput>;
}
