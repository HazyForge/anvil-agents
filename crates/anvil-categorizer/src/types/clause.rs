use anvil_messages::BurstId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Target routing subject assigned by the Cutter & Categorizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClauseSubject {
    /// Routed to an existing tracked project (ID, display name, or alias).
    Project { label: String },
    /// Request to register a brand-new tracked project (or adopt an existing local folder/git repo).
    NewProject {
        suggested_name: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_path: Option<String>,
    },
    /// Explicit request to search for an existing project on disk via the dedicated read-only
    /// Project Discovery harness (returns minimal candidates for confirmation; never auto-adopts).
    DiscoverProject { query: String },
    /// Internal Anvil Agents configuration, daemon/mesh debugging, and connecting or managing
    /// cluster peer nodes & capabilities (`OPS` / `lane_ops` primitive agent gate).
    SystemOps { topic: String },
    /// Cross-project Global Goals ledger & milestone/evergreen management (`goal_director`).
    GoalDirector { topic: String },
    /// Dedicated weekly quota pacing, cram/daily strategy, entropy tuning, per-project absorption
    /// profiles, soft quota shares, and pre-flight QA/research/review dispatch & veto management
    /// (`quota_strategist`).
    QuotaStrategist { topic: String },
    /// Exploratory human-like black-box QA software tester (`human_trier` primitive agent gate)
    /// that tests a running app/CLI/UI with human tools and deploys a Feedback Packet back to the
    /// target project's Project Manager Docking Pad.
    HumanTrier {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_ref: Option<String>,
        topic: String,
    },
    /// Decoupled general knowledge / architecture question (`Q` lane).
    General,
    /// Insufficient context or genuinely ambiguous target (`?` Deep Lookback / Clarify lane).
    Unsure { reason: String },
}

/// Action intent classified for a single extracted clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClauseIntent {
    /// Add a new task / todo item onto the project's `ProjectStack`.
    NewWork,
    /// Steer or adjust an active/open work item mid-run.
    Steer,
    /// Amend a queued work item's scope before it starts.
    Amend,
    /// Cancel an active or queued work item.
    Cancel,
    /// Ask a question (non-mutating; does NOT queue coding work).
    Question,
    /// Check progress/status of an active or queued project task (non-mutating).
    StatusCheck,
    /// Conversational acknowledgment, filler, or already-resolved chatter (drop to fluff bin).
    Fluff,
}

impl ClauseIntent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewWork => "new_work",
            Self::Steer => "steer",
            Self::Amend => "amend",
            Self::Cancel => "cancel",
            Self::Question => "question",
            Self::StatusCheck => "status_check",
            Self::Fluff => "fluff",
        }
    }
}

/// Certainty of the subject & intent classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClauseConfidence {
    Clear,
    Ambiguous,
}

/// Single cleanly cut clause + routing metadata ready for the deterministic Router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutClause {
    pub index: usize,
    pub subject: ClauseSubject,
    pub intent: ClauseIntent,
    pub confidence: ClauseConfidence,
    /// Short imperative todo/task title (3-8 words) or concise clause label.
    pub title: String,
    /// Self-contained actionable directive, question, steering instruction, or cancel reason.
    pub directive: String,
    /// Priority for queued tasks (`0` = normal, `10` = urgent/blocking).
    pub priority: i32,
    /// Optional specific work item ID (`wi-1`, `wi-2`, ...) when steering/amending/cancelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_work_id: Option<String>,
    /// Originating verbatim `StoredMessage` IDs from the `MessageBurst`.
    #[serde(default)]
    pub source_message_ids: Vec<String>,
    /// Concise model explanation of the classification decision.
    pub reasoning: String,
    /// Direct question to ask the user in chat when `confidence == Ambiguous` or `subject` is `Unsure`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clarification_question: Option<String>,
}

/// Complete categorized output produced for one [`anvil_messages::MessageBurst`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutBurst {
    pub burst_id: BurstId,
    pub model: String,
    pub clauses: Vec<CutClause>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}
