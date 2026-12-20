use anvil_messages::{BurstId, StoredMessage};
use anvil_projects::{GlobalProjectContext, ProjectId, ProjectRegistry, ProjectSignalPacket};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::error::Result;
use crate::outbound::{StackReceiptHint, StructuredQuestionWidget};
use crate::types::{CategorizerEvent, ClauseIntent};

/// Request passed to a project's unified Floor Agent after the Burst Belt categorizes a clause.
#[derive(Debug, Clone)]
pub struct ProjectOrganizeRequest {
    pub call_id: String,
    pub burst_id: BurstId,
    pub project_id: ProjectId,
    pub intent: ClauseIntent,
    pub title: String,
    pub directive: String,
    pub priority: i32,
    pub source_message_ids: Vec<String>,
    pub target_work_id: Option<String>,
    pub history_tail: Vec<StoredMessage>,
    pub global_context: GlobalProjectContext,
    pub project_context: String,
}

impl ProjectOrganizeRequest {
    /// Active chat stack destination that originated this user directive (defaults to `"local_chat"`).
    pub fn destination(&self) -> &str {
        self.history_tail
            .iter()
            .rev()
            .find(|m| self.source_message_ids.iter().any(|sid| sid == m.id.as_str()))
            .or_else(|| self.history_tail.last())
            .map(StoredMessage::destination)
            .unwrap_or(anvil_messages::DEFAULT_CHAT_DESTINATION)
    }
}

/// Typed wake triggers accepted by the unified Project Floor Agent.
///
/// Coalesced per project in the runtime loop so overlapping user bursts, `agent_settled` events,
/// periodic ticks (future Cronjob Floor), and property checks never double-run.
#[derive(Debug, Clone)]
pub enum ProjectFloorTrigger {
    /// Incoming user clause routed from the Burst Belt.
    UserDirective(Box<ProjectOrganizeRequest>),
    /// Builder harness thread emitted `agent_settled`, a hook, or a scheduled progress tick.
    ThreadCheckpoint {
        project_id: ProjectId,
        reason: String,
        delta_text: String,
    },
    /// Outside Stack or workspace binding changed outside a user burst (e.g. Studio UI action).
    OutsideStackChanged {
        project_id: ProjectId,
        reason: String,
    },
    /// Property Steward check (deterministic pre-check guarantees 0 LLM calls once `Acquired` or `Dismissed`).
    PropertyMissing {
        project_id: ProjectId,
        property: String,
    },
    /// Internal system signal delivered straight into this project's Internal Input Port
    /// (from an Event Listener like `OnStackDrained`, a Project Timer, or a Specialist Agent),
    /// bypassing the Chat Burst / Splitter so the PM decides what work to enqueue/dispatch.
    InternalSignal {
        project_id: ProjectId,
        signal: Box<ProjectSignalPacket>,
    },
    /// A running builder harness (`codex`, `claude`, `pi`, etc.) paused mid-turn awaiting a
    /// structured user-input / multiple-choice decision. The Project Manager triages it first:
    /// answering directly if project KB/stack context is authoritative, or proxying the exact
    /// interactive choice card to the user in Chat when human judgment is needed.
    BuilderQuestionRequested {
        project_id: ProjectId,
        request_id: String,
        thread_id: String,
        worker_id: String,
        harness: String,
        title: String,
        questions: Vec<StructuredQuestionWidget>,
    },
}

impl ProjectFloorTrigger {
    pub fn project_id(&self) -> &ProjectId {
        match self {
            Self::UserDirective(req) => &req.project_id,
            Self::ThreadCheckpoint { project_id, .. }
            | Self::OutsideStackChanged { project_id, .. }
            | Self::PropertyMissing { project_id, .. }
            | Self::InternalSignal { project_id, .. }
            | Self::BuilderQuestionRequested { project_id, .. } => project_id,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::UserDirective(req) => {
                format!("[{}] {}: {}", req.intent.as_str(), req.title, req.directive)
            }
            Self::ThreadCheckpoint { reason, .. } => format!("[checkpoint] {reason}"),
            Self::OutsideStackChanged { reason, .. } => format!("[stack_changed] {reason}"),
            Self::PropertyMissing { property, .. } => format!("[property_missing] {property}"),
            Self::InternalSignal { signal, .. } => {
                format!(
                    "[internal:{}:{}] {}",
                    signal.source_kind.as_str(),
                    signal.trigger_reason,
                    signal.source_label
                )
            }
            Self::BuilderQuestionRequested { harness, title, .. } => {
                format!("[builder_question:{harness}] {title}")
            }
        }
    }
}

/// Typed wake ping sent by the Global Scheduler (or a project lifecycle hook) directly to a
/// reusable agent profile on the Shared Agent Hall (`agent_hall`: Specialist, Human Trier, or
/// Artifact Producer), carrying project context and optional runtime overrides.
#[derive(Debug, Clone)]
pub struct AgentWakeRequest {
    pub wake_id: String,
    /// `"scheduler"`, `"listener"`, or `"timer"`.
    pub source_kind: String,
    pub source_id: String,
    pub source_label: String,
    pub project_id: ProjectId,
    pub profile_id: String,
    pub trigger_reason: String,
    pub context_prompt: String,
    pub completed_work_ids: Vec<String>,
    pub required_harness: Option<String>,
    pub required_model: Option<String>,
    pub skills: Vec<String>,
    /// Optional target URL override forwarded to Human Trier / Artifact Producer runs.
    pub target_url: Option<String>,
    /// Optional app launch command override forwarded to Human Trier / Artifact Producer runs.
    pub launch_hint: Option<String>,
    /// Optional cluster target node override forwarded to Human Trier / Artifact Producer runs.
    pub target_node: Option<String>,
}

/// Real LLM + tool execution result from a Project Floor Agent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOrganizerOutput {
    pub summary: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub tool_calls_executed: usize,
    pub mutated_stack: bool,
    pub published_to_outbound: bool,
    /// Committed work-item receipt hint (populated ONLY after verified `ProjectRegistry` mutations
    /// during a `UserDirective` run, never on background checkpoints).
    pub accepted_receipt_hint: Option<StackReceiptHint>,
    /// Per-invocation measured context composition & repeated-block report (AA-012).
    pub context_report_json: Option<serde_json::Value>,
}

/// Structured outcome returned by [`ProjectStackOrganizer::wake_shared_agent_outcome`],
/// distinguishing genuine quiet no-ops (agent ran and intentionally stayed quiet) from skipped
/// wakes (project missing/paused, profile missing/disabled, or required port unattached) so
/// linked `GoalDispatch` records are never falsely marked completed on skipped wakes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The agent ran and produced a signal packet to dock at the Project Manager.
    Packet(ProjectSignalPacket),
    /// The agent genuinely ran (or dispatched asynchronously) and intentionally stayed quiet.
    QuietNoop,
    /// The wake was skipped before execution (missing/paused project, missing/disabled profile, etc.).
    Skipped(String),
}

impl WakeOutcome {
    pub fn into_packet(self) -> Option<ProjectSignalPacket> {
        match self {
            Self::Packet(pkt) => Some(pkt),
            Self::QuietNoop | Self::Skipped(_) => None,
        }
    }
}

/// Pluggable Project Floor Agent port that organizes the Outside Stack, checks properties, and
/// coordinates the builder thread while emitting real lifecycle hooks.
///
/// Implemented outside `anvil-categorizer` by `anvil-project-manager::HarnessProjectOrganizer`
/// so `BurstPipeline` stays decoupled from worker harnesses and tool catalogs.
#[async_trait]
pub trait ProjectStackOrganizer: Send + Sync {
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Live dynamic model identifier for one project's Project AI Building.
    fn resolved_model_name(&self, _project_id: &ProjectId) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn organize(
        &self,
        req: ProjectOrganizeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<ProjectOrganizerOutput>;

    async fn handle_trigger(
        &self,
        trigger: ProjectFloorTrigger,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<Option<ProjectOrganizerOutput>> {
        match trigger {
            ProjectFloorTrigger::UserDirective(req) => {
                self.organize(*req, registry, events).await.map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Wake a reusable read-only Specialist Agent on the Shared Agent Hall directly from the
    /// Global Scheduler (or a project lifecycle hook) without waking the Project Manager first.
    /// Returns the Agent's completed outgoing [`ProjectSignalPacket`] (`source_kind = Agent`)
    /// ready to be delivered to the target Project Manager's Docking Pad (`DOCK`).
    async fn wake_shared_agent(
        &self,
        req: AgentWakeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<Option<ProjectSignalPacket>> {
        let _ = (req, registry, events);
        Ok(None)
    }

    /// Detailed wake outcome distinguishing genuine quiet no-ops from skipped wakes.
    async fn wake_shared_agent_outcome(
        &self,
        req: AgentWakeRequest,
        registry: &ProjectRegistry,
        events: &broadcast::Sender<CategorizerEvent>,
    ) -> Result<WakeOutcome> {
        match self.wake_shared_agent(req, registry, events).await? {
            Some(pkt) => Ok(WakeOutcome::Packet(pkt)),
            None => Ok(WakeOutcome::QuietNoop),
        }
    }
}
