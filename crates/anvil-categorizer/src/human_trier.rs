//! Pluggable Human Trier QA primitive agent gate port (`human_trier`).
//!
//! Acts as close to a real human software tester as possible using strictly human-facing tools
//! (browser, multimodal visual inspection, desktop/GUI CUA, launching/exercising the built app
//! or CLI, reading user-facing docs, Live Browser Handoff, and non-blocking read-only PM confer —
//! NEVER editing source code). When done, it deploys a rich Feedback Packet (`ProjectSignalPacket`
//! with `ProjectSignalSourceKind::HumanTrier`) straight to the target project's Docking Pad (`DOCK`)
//! so the Project Manager has complete context of what the Trier just did and decides whether
//! changes or follow-up user questions are needed.

use anvil_messages::{BurstId, StoredMessage};
use anvil_projects::GlobalProjectContext;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::error::Result;
use crate::types::CategorizerEvent;

/// Structured request passed from [`BurstPipeline`](crate::BurstPipeline) (or directly from a
/// Project Manager / Global Scheduler) into the Human Trier QA harness (`human_trier`).
#[derive(Debug, Clone)]
pub struct HumanTrierRequest {
    pub call_id: String,
    pub burst_id: BurstId,
    /// Chat destination and source message IDs when dispatched from the burst pipeline.
    pub reply_context: Option<(String, Vec<String>)>,
    /// Target tracked project ID if known (used to deploy the feedback packet to its PM Docking Pad).
    pub project_id: Option<String>,
    /// Short normalized topic/focus label (e.g. `"exploratory_qa"`, `"ui_flow"`, `"cli_test"`).
    pub topic: String,
    /// Full self-contained testing directive or user request for the Human Trier.
    pub directive: String,
    /// Optional explicit starting URL to test (e.g. `"http://127.0.0.1:5173"`).
    pub target_url: Option<String>,
    /// Optional launch hint explaining how a human starts the app/CLI/server under test.
    pub launch_hint: Option<String>,
    /// Optional target cluster node label/ID (`"local"`, `"archlinux"`, `"mac-studio"`, etc.).
    pub target_node: Option<String>,
    /// Optional specific areas or user journeys to prioritize while exploring.
    pub focus_areas: Vec<String>,
    /// Optional specific question the PM wants answered by trying the software.
    pub question: Option<String>,
    /// Optional linked stack `WorkItemId`s (e.g. `["wi-4"]`) when executing a stack-queued
    /// Human Trier QA review checkpoint so the runtime marks them Completed upon packet deploy.
    pub work_ids: Vec<String>,
    /// Optional explicit harness override (`"native"`, `"codex"`, `"claude"`, `"agy"`, `"pi"`, `"master"`).
    /// Enables running Human Trier with ANY model family (big or small, smart or dumb).
    pub harness_override: Option<String>,
    /// Optional explicit model override (e.g. `"gpt-6-luna"`, `"claude-haiku-5-5"`,
    /// `"gemini-3.5-flash-lite"`, `"gemini-4-neon-high"`, `"gpt-6.3-astra"`, `"local/qwen2.5:3b"`).
    pub model_override: Option<String>,
    /// Optional Agent Hall profile ID when invoked via a hand-tailored or PM-authored Human Trier persona.
    pub profile_id: Option<String>,
    /// Optional persona display name (e.g. `"World Economy Curious Novice"`).
    pub persona_name: Option<String>,
    /// Optional persona-specific instructions layered on top of the black-box Human Trier contract.
    pub persona_instructions: Option<String>,
    /// Optional authorship origin (`"operator"`, `"project_manager"`, `"builtin"`) carried into packets.
    pub origin: Option<String>,
    /// Whether the Human Trier should automatically deploy its Feedback Packet to the target
    /// project's PM Docking Pad (`DOCK`) upon finishing (defaults to `true`).
    pub auto_deploy_feedback_packet: bool,
    pub history_tail: Vec<StoredMessage>,
    pub global_context: GlobalProjectContext,
}

/// Structured observation logged by the Human Trier during an exploratory testing session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanTrierObservation {
    /// `"pass"`, `"bug"`, `"visual"`, `"ux_friction"`, `"error"`, `"performance"`, or `"question"`.
    pub category: String,
    /// `"info"`, `"low"`, `"medium"`, `"high"`, or `"blocker"`.
    pub severity: String,
    pub title: String,
    pub what_i_did: String,
    pub what_i_saw: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// One chronological step recorded automatically while the Human Trier tested the software.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanTrierStepRecord {
    pub step: usize,
    pub tool_name: String,
    pub action_summary: String,
    pub outcome_summary: String,
    pub success: bool,
}

/// Real LLM + tool-calling result returned by a [`HumanTrierAgent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanTrierOutput {
    pub content: String,
    /// `"looks_good"`, `"issues_found"`, `"blocked"`, or `"needs_clarification"`.
    pub verdict: String,
    pub target_project_id: Option<String>,
    pub packet_deployed: bool,
    pub packet_id: Option<String>,
    pub observations: Vec<HumanTrierObservation>,
    pub steps_taken: Vec<HumanTrierStepRecord>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
    /// True when the underlying model/harness produced empty, truncated, or unstructured output
    /// missing the required verdict (signaling `ResponderFailed` instead of `ResponderCompleted`).
    pub incomplete_output: bool,
    /// Work item IDs actually transitioned to `Completed` during this Human Trier run (empty
    /// whenever `verdict` is not `"looks_good"` or linked items are ineligible to close).
    pub completed_work_ids: Vec<String>,
}

/// Pluggable tool-calling agent port implementing the Human Trier QA harness (`human_trier`).
///
/// Implemented in `anvil-runtime` (`HarnessHumanTrierAgent`) against live browser/CUA/CDP,
/// host app execution, read-only PM side-thread confer, and PM Docking Pad packet delivery so
/// `anvil-categorizer` remains decoupled from runtime/browser/network internals.
#[async_trait]
pub trait HumanTrierAgent: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    /// Direct operator invocation only. Scheduled/goal wakes, PM tools and inferred
    /// chat overrides always use handle, even if they specify a model.
    async fn handle_operator_request(
        &self,
        req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<HumanTrierOutput> {
        self.handle(req, events).await
    }

    async fn handle(
        &self,
        req: HumanTrierRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> Result<HumanTrierOutput>;
}
