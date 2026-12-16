//! Pluggable System Ops & Cluster primitive agent gate port (`lane_ops`).
//!
//! Handles chat messages about Anvil Agents internal configurations, daemon/mesh debugging,
//! connecting or diagnosing peer nodes (e.g. Arch Linux, macOS/iOS, WSL), and managing node
//! capability tags without polluting user project stacks or general conceptual Q&A.

use anvil_messages::{BurstId, StoredMessage};
use anvil_projects::GlobalProjectContext;
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::CategorizerEvent;

/// Structured request passed from [`BurstPipeline`](crate::BurstPipeline) into the System Ops
/// primitive agent gate (`lane_ops`) whenever the Categorizer classifies a clause as `system_ops`.
#[derive(Debug, Clone)]
pub struct SystemOpsRequest {
    pub call_id: String,
    pub burst_id: BurstId,
    /// Optional project that originated this ops delegation (e.g. `"hazy-trade"`).
    pub project_id: Option<String>,
    /// Short normalized topic label (e.g. `"node_connect"`, `"cluster_debug"`, `"runtime_config"`, `"capabilities"`).
    pub topic: String,
    /// Full self-contained user directive/question for the System Ops agent.
    pub directive: String,
    pub history_tail: Vec<StoredMessage>,
    pub global_context: GlobalProjectContext,
}

/// Real LLM + tool-calling result returned by a [`SystemOpsAgent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemOpsOutput {
    pub content: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
}

/// Pluggable tool-calling agent port implementing the System Ops & Cluster primitive gate.
///
/// Implemented in `anvil-runtime` (`HarnessSystemOpsAgent`) against live daemon/cluster/mesh
/// state so `anvil-categorizer` remains decoupled from networking and daemon internals.
#[async_trait]
pub trait SystemOpsAgent: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn handle(
        &self,
        req: SystemOpsRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<SystemOpsOutput>;
}
