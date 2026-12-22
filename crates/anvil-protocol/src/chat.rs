use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::cursor::{ClientSurface, EventCursor};
use crate::goals::GoalDispatchNoticeDto;
use crate::node::NodeId;

/// One app-verified task row rendered inside a multi-item inline queue receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatReceiptItemDto {
    pub title: String,
    pub status: String,
}

/// Validated inline queue receipt attached to a composed chat delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatReceiptDto {
    pub receipt_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_key: Option<String>,
    pub project_id: String,
    pub project_name: String,
    pub goal: String,
    pub understood: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_item_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ChatReceiptItemDto>,
    /// Node/host label that executed the work (e.g. `"archlinux"`, `"ubuntu-wsl"`; AA-015).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executing_node: Option<String>,
    /// Remaining open work on THIS project (active + queued; AA-015).
    #[serde(default)]
    pub project_remaining_active: usize,
    #[serde(default)]
    pub project_remaining_queued: usize,
    /// Remaining open work across OTHER projects in the cluster (distinguishes project vs cluster completion; AA-015).
    #[serde(default)]
    pub cluster_remaining_active: usize,
    #[serde(default)]
    pub cluster_remaining_queued: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cluster_active_projects: Vec<String>,
    /// Unresolved warnings (low disk, paused project, sync conflicts; AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Unresolved dependency issues (unsatisfied `depends_on`, missing/yanked offline crates; AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_issues: Vec<String>,
    /// Important technical caveats preserved verbatim without truncation (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub technical_caveats: Vec<String>,
    /// Files modified during execution (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_modified: Vec<String>,
    /// Concise verification evidence summaries (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_evidence: Vec<String>,
    /// Direct paths to generated artifacts or verification logs (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_paths: Vec<String>,
}

/// One selectable option inside a structured single-choice or multi-choice question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOptionDto {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

/// One question inside an interactive chat question prompt (supports single-select, multi-select,
/// optional custom "Other" text input, and optional secret masking).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredQuestionDto {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOptionDto>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default = "default_allow_other")]
    pub allow_other: bool,
    #[serde(default)]
    pub is_secret: bool,
}

fn default_allow_other() -> bool {
    true
}

/// User (or PM) submitted answer for one question inside a [`QuestionPromptDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswerDto {
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_text: Option<String>,
}

impl QuestionAnswerDto {
    /// Flatten selected labels + custom "Other" text into non-empty answer strings.
    pub fn flattened_values(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .selected
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(other) = self
            .other_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !out.iter().any(|v| v == other)
        {
            out.push(other.to_string());
        }
        out
    }
}

/// Origin of a structured interactive question prompt surfaced in chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionPromptSource {
    /// Originated from Anvil's own agents (PM, `?` Clarifier, Discovery, System Ops, Scheduler).
    AnvilAgent,
    /// Proxied live mid-turn user-input request from a coding builder harness (`codex`, `claude`, `pi`, etc.).
    BuilderHarness,
}

/// Live lifecycle status of a structured interactive question prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionPromptStatus {
    Pending,
    Answered,
    AnsweredByPm,
    Dismissed,
    Expired,
    Superseded,
}

impl QuestionPromptStatus {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::AnsweredByPm => "answered_by_pm",
            Self::Dismissed => "dismissed",
            Self::Expired => "expired",
            Self::Superseded => "superseded",
        }
    }
}

/// Interactive single-choice / multi-choice / multi-question card delivered inline in Chat.
///
/// Used uniformly for BOTH Anvil-native clarifying questions and proxied builder-harness pauses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionPromptDto {
    pub prompt_id: String,
    pub source: QuestionPromptSource,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Canonical idempotency / topic key (e.g. `"worktree_hygiene:hazy-trade"` or `"schedule_question:sch-1"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    /// Normalized content fingerprint used to suppress duplicate re-asks after a recent answer/dismissal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Canonical `prompt_id` that superseded this duplicate prompt, when `status == Superseded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    pub questions: Vec<StructuredQuestionDto>,
    pub status: QuestionPromptStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<QuestionAnswerDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    /// Voice call ID that originally produced this clarification question (closed clarification loop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_voice_call_id: Option<String>,
    /// Exact spoken excerpt from the originating voice call that required clarification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_voice_excerpt: Option<String>,
}

/// One media/file item rendered inside an interactive [`ArtifactGalleryDto`] in Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryItemDto {
    pub artifact_id: String,
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    pub artifact_kind: String,
    pub mime_type: String,
    pub url: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub source_kind: String,
    #[serde(default)]
    pub retention: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Interactive media gallery widget carried on outbound deliveries so Chat/mobile/TUI clients can
/// play recordings, inspect screenshots, download deliverables, or Save/Pin against auto-purge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryDto {
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub artifacts: Vec<ArtifactGalleryItemDto>,
}

/// Structured chat widget carried on outbound deliveries for mobile/TUI/desktop rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "widget", rename_all = "snake_case")]
pub enum ChatWidgetDto {
    QueueReceipt(ChatReceiptDto),
    GoalDispatchNotice(GoalDispatchNoticeDto),
    QuestionPrompt(QuestionPromptDto),
    ArtifactGallery(ArtifactGalleryDto),
}

/// Compact metadata describing one upstream agent item folded into an outbound delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatDeliveryItemDto {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub source: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub lane: String,
    pub requires_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

/// Structured provenance linking a user message to the specific question prompt,
/// pending reply, or project query it is answering.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyContextDto {
    /// Assistant message ID being answered, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    /// Structured `QuestionPromptDto::prompt_id` being answered, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    /// Project ID whose PM / builder asked the question (used for deterministic routing & badges).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Short human-readable title/header of the originating question or query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_title: Option<String>,
    /// Concise excerpt of the question prompt text so chat readers and LLMs see what was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_preview: Option<String>,
}

impl ReplyContextDto {
    /// Return a trimmed, normalized copy, or `None` if all fields are empty.
    pub fn normalized(self) -> Option<Self> {
        let clean = |v: Option<String>, max_chars: usize| -> Option<String> {
            let trimmed = v.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
            let compact: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
            if compact.is_empty() {
                return None;
            }
            if compact.chars().count() <= max_chars {
                Some(compact)
            } else {
                let cut: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
                Some(format!("{}…", cut.trim_end()))
            }
        };
        let norm = Self {
            reply_to_message_id: clean(self.reply_to_message_id, 128),
            prompt_id: clean(self.prompt_id, 128),
            project_id: clean(self.project_id, 96),
            question_title: clean(self.question_title, 120),
            question_preview: clean(self.question_preview, 220),
        };
        if norm.is_empty() { None } else { Some(norm) }
    }

    pub fn is_empty(&self) -> bool {
        self.reply_to_message_id.is_none()
            && self.prompt_id.is_none()
            && self.project_id.is_none()
            && self.question_title.is_none()
            && self.question_preview.is_none()
    }
}

/// One durable item in the user/assistant chat timeline (designed for mobile & TUI rendering).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTimelineEntry {
    pub seq: u64,
    pub term: u64,
    pub message_id: String,
    pub sender: String,
    pub destination: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<ChatWidgetDto>,
    #[serde(default)]
    pub requires_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_surface: Option<ClientSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_context: Option<ReplyContextDto>,
    pub origin_node: NodeId,
    pub created_at: DateTime<Utc>,
}

/// Paginated response from `GetChatTimeline` / `GET /v1/chat/timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTimelinePage {
    pub destination: String,
    pub entries: Vec<ChatTimelineEntry>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_seq: Option<u64>,
    pub head_cursor: EventCursor,
}

/// Actionable blocker or question awaiting a user reply (mobile inbox / notification badge).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReplyItem {
    pub seq: u64,
    pub message_id: String,
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_prompt: Option<QuestionPromptDto>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub resolved: bool,
}

/// Pipeline stage at which chat message processing failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatProcessingStage {
    Ingress,
    Buffering,
    Categorization,
    Routing,
    Responder,
    Delivery,
}

impl ChatProcessingStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingress => "ingress",
            Self::Buffering => "buffering",
            Self::Categorization => "categorization",
            Self::Routing => "routing",
            Self::Responder => "responder",
            Self::Delivery => "delivery",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Ingress => "Message Ingress",
            Self::Buffering => "Burst Buffering",
            Self::Categorization => "Categorization (LLM Provider)",
            Self::Routing => "Lane Routing",
            Self::Responder => "Response Generation",
            Self::Delivery => "Outbound Delivery",
        }
    }
}

/// Lightweight real-time chat indicator for mobile/TUI clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ChatActivityState {
    Idle,
    Buffering { count: usize },
    Thinking { summary: String },
    Composing,
    Failed {
        stage: ChatProcessingStage,
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_ids: Vec<String>,
    },
}

/// Summary of one persisted chat stack (`destination`) returned by `ListChats` / `CreateChat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatStackSummaryDto {
    pub destination: String,
    pub title: String,
    pub message_count: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    #[serde(default)]
    pub last_preview: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Ranked full-text search hit across persisted archived chat stacks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatArchiveSearchHitDto {
    pub seq: u64,
    pub message_id: String,
    pub destination: String,
    pub sender: String,
    pub content: String,
    pub snippet: String,
    pub created_at: DateTime<Utc>,
    pub score: f64,
}

/// Optional anchor attaching an in-chat Aside conversation to a specific chat message,
/// Question Card, Execution Inbox entry, or Workspace Sync Conflict (or general chat).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAsideAnchorDto {
    /// Anchor kind: `"chat"`, `"message"`, `"question"`, `"inbox_entry"`, or `"conflict"`.
    #[serde(default = "default_aside_anchor_kind")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

fn default_aside_anchor_kind() -> String {
    "chat".to_string()
}

impl Default for ChatAsideAnchorDto {
    fn default() -> Self {
        Self {
            kind: default_aside_anchor_kind(),
            message_id: None,
            prompt_id: None,
            entry_id: None,
            project_id: None,
            title: None,
            excerpt: None,
        }
    }
}

/// One user question or advisor reply inside an in-chat Aside thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAsideTurnDto {
    pub turn_id: String,
    /// `"user"` or `"assistant"`.
    pub role: String,
    pub content: String,
    /// Compact read-only sources/tools/files the Aside Advisor actually inspected for this reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inspected_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub created_at: DateTime<Utc>,
}

/// Persistent, cross-device in-chat Aside discussion thread (never fires Categorizer or mutates
/// project stacks — strictly a side-discussion with an omniscient read-only advisor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAsideThreadDto {
    pub thread_id: String,
    pub destination: String,
    #[serde(default)]
    pub anchor: ChatAsideAnchorDto,
    #[serde(default)]
    pub turns: Vec<ChatAsideTurnDto>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
