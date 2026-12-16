use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

struct OutboundCachedTokensLedger {
    order: VecDeque<String>,
    values: HashMap<String, u64>,
}

fn outbound_cached_tokens_ledger() -> &'static StdMutex<OutboundCachedTokensLedger> {
    static LEDGER: OnceLock<StdMutex<OutboundCachedTokensLedger>> = OnceLock::new();
    LEDGER.get_or_init(|| {
        StdMutex::new(OutboundCachedTokensLedger {
            order: VecDeque::new(),
            values: HashMap::new(),
        })
    })
}

fn record_outbound_batch_cached_tokens(batch_id: &str, cached_input_tokens: u64) {
    if cached_input_tokens == 0 || batch_id.trim().is_empty() {
        return;
    }
    let mut guard = outbound_cached_tokens_ledger()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = batch_id.to_string();
    if !guard.values.contains_key(&key) {
        guard.order.push_back(key.clone());
        while guard.order.len() > 256 {
            if let Some(evicted) = guard.order.pop_front() {
                guard.values.remove(&evicted);
            }
        }
    }
    guard.values.insert(key, cached_input_tokens);
}

/// Consume the exact `cached_input_tokens` observed for an outbound composer batch (returns `0` if none).
pub fn take_outbound_batch_cached_tokens(batch_id: &str) -> u64 {
    let mut guard = outbound_cached_tokens_ledger()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.values.remove(batch_id).unwrap_or(0)
}

use anvil_messages::{HistoryStore, InboundMessage, Sender, StoredMessage};
use anvil_projects::{LeaseState, ProjectId, ProjectRegistry, WorkItemId, WorkItemStatus};
use anvil_tools::{HarnessFactoryId, OutboundComposerCapability};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use harness::adapters::JsonSchemaHook;
use harness::openai::response_model;
use harness::prelude::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::capability_hook::{CapabilitySink, MiniFactoryCapabilityHook, emit_capability_step};
use crate::error::{CategorizerError, Result};
use crate::model_factory::{BuildingModelRegistry, DynamicModel, SLOT_OUTBOUND_COMPOSER};
use crate::ports::SpeakerOutput;
use crate::types::strict_openai_schema;

/// Wording guidance housed exclusively inside the Output Bus AI factory so upstream workers and
/// specialized agents stay focused on their tasks and publish structured facts only.
pub const OUTBOUND_COMPOSER_PROMPT: &str = r#"You are Anvil Agents' Output Bus AI Factory Composer.
Every user-facing status update, answer, blocker, and question passes through you—even a single update.
Your job is fast, faithful, natural relay into local Chat from structured agent facts and app-verified stack anchors.

Strict rules:
1. ALWAYS produce a standalone readable `text` field (plain text / light Markdown, no raw tables) so plain-text surfaces, text fallback mode, and chat history remain completely clear.
2. ZERO INTERNAL JARGON (EXCEPT ACTIONABLE BLOCKERS): The user in Chat does NOT know Anvil's internal architecture. For routine progress and results, NEVER surface internal work item IDs (`wi-1`, `wi-2`), lease IDs (`lease-...`), internal terms (`lease`, `settled lease`, `stack_rev`, `worktree`, `builder`, `harness`, `project floor`, `internal signal`, `specialist`), raw file/line tracebacks, or worker/tool names (`codex`, `pi`, `claude`, `agy`) unless the user explicitly asked for them. Translate routine outcomes into plain human product language (e.g. say "the backend work is complete" instead of "wi-1 is complete and the Pi lease is settled"). **EXCEPTION for `blocker` / `question` items:** whenever the user must sign in, choose between specific coding tools/providers (e.g. `pi` vs `codex`), enter a device code, click an OAuth/handoff URL, or unblock a specific missing file/dependency path, **ALWAYS preserve those exact tool names, device codes, clickable URLs, and missing paths verbatim** so the user knows exactly what is blocked and what choice they're approving (never blur `pi` vs `codex` into vague phrasing like "the preferred path").
3. SOURCE ATTRIBUTION & COMPLETION HONESTY:
   - Preserve each distinct source/project and its facts clearly.
   - NEVER imply another agent's or another project's work is complete when only one source reported progress or completion.
   - NEVER invent completed tasks, passing tests, or queue states not stated in the structured facts or verified anchors.
4. Preserve EVERY blocker, failure reason, and actionable question/choice the user needs to answer—never bury, soften, or omit a required reply.
5. Keep clarification turns ("understood, nothing queued yet") distinct from actually queued work—NEVER claim work is queued unless an app-verified anchor confirms it.
6. Inline `receipts` decision:
   - You may ONLY emit a receipt referencing an `anchor_id` explicitly listed under `App-Verified Receipt Anchors` below.
   - If NO anchors are provided (e.g., independent worker progress/blockers, Q&A, or clarifications), ALWAYS return `"receipts": []`.
   - When an anchor confirms a newly queued / active / waiting goal OR a `verified_status="completed"` goal, emit ONE crisp receipt for that `anchor_id` (short `goal` <= 72 chars + 1-sentence `understood` <= 160 chars) and keep `text` concise so it complements rather than repeats the card.
   - For `verified_status="completed"` anchors, ALWAYS emit the completion receipt closing out the task (even when `is_update=true` supersedes the earlier queued receipt).
   - When an anchor lists multiple parallel, queued, or completed `tasks`, make sure `goal` and `understood` reflect ALL of those tasks together (not just one of them).
   - For minor steering/amendment updates (`verified_status="updated"`, `is_update=true`) where a card would add noise, prefer concise plain text with `"receipts": []` unless scope materially changed.
   - Never contradict an anchor's verified status or next step.
7. When an item carries an attached interactive `question_prompt` option card, write a brief 1–2 sentence lead-in framing the decision—do NOT duplicate every option bullet in prose because the interactive choice card renders right underneath.
8. DELTA-ONLY ANTI-DUPLICATION & TRIGGER SCOPING:
   - ONLY answer user messages listed under `Triggering User Message(s) For This Batch`. NEVER answer a newer unrelated user question that is NOT in this batch's triggering messages (another lane is already handling it).
   - ALWAYS check `Recently Sent Assistant Messages (Already Delivered In Chat — DO NOT REPEAT)`: NEVER repeat confirmations, status summaries, or facts already delivered there. Write ONLY net-new facts, status changes, corrections, or caveats (keep corrections crisp, e.g. a brief follow-up clarification rather than repeating the full original answer).
   - Return `"suppress": true` (with `"text": ""`, `"receipts": []`) ONLY when EVERY item in this batch is a redundant progress/status update already communicated in `Recently Sent Assistant Messages`, with NO `requires_reply` questions, NO blockers, and NO app-verified receipt anchors. Otherwise ALWAYS return `"suppress": false`."#;

/// Typed classification for an outbound update published onto the shared [`OutboundChatBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundKind {
    ProgressReport,
    Blocker,
    Question,
    Result,
}

impl OutboundKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProgressReport => "progress_report",
            Self::Blocker => "blocker",
            Self::Question => "question",
            Self::Result => "result",
        }
    }

    pub fn human_label(self) -> &'static str {
        match self {
            Self::ProgressReport => "progress update",
            Self::Blocker => "blocker",
            Self::Question => "question",
            Self::Result => "update",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::ProgressReport => "PROG",
            Self::Blocker => "BLOCK",
            Self::Question => "ASK",
            Self::Result => "RES",
        }
    }
}

/// Destination for outbound delivery. All batching, history scoping, receipt dedup, and
/// composition are strictly isolated per [`OutboundDestination`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDestination {
    #[default]
    LocalChat,
    /// Distinct chat session/channel; never batched or mixed with `LocalChat` or any other `Chat`.
    Chat(String),
}

impl OutboundDestination {
    pub fn key(&self) -> String {
        match self {
            Self::LocalChat => "local_chat".to_string(),
            Self::Chat(id) => format!("chat:{id}"),
        }
    }

    /// Parse a persisted chat destination key (`"local_chat"` or `"chat:<id>"`) losslessly.
    pub fn from_key(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "local_chat" {
            Self::LocalChat
        } else if let Some(rest) = trimmed.strip_prefix("chat:") {
            let clean = rest.trim();
            if clean.is_empty() {
                Self::LocalChat
            } else {
                Self::Chat(clean.to_string())
            }
        } else {
            Self::Chat(trimmed.to_string())
        }
    }
}

/// Structured fact record published by an agent onto the Output Bus.
///
/// Agents publish structured facts, results, blockers, and questions; ONLY the Output Bus AI
/// composer turns them into user-facing Chat prose (and on composer failure, ONLY the bus
/// synthesizes a sanitized fallback from verified metadata + these structured facts—never raw prose).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundFacts {
    /// Short topic/task subject (e.g., "Health table formatter", "Binance testnet auth").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Concise observed facts or results attributable strictly to this source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<String>,
    /// Explicit blocker reason when `kind == OutboundKind::Blocker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    /// Explicit question the user needs to answer when `requires_reply == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// Optional durable identifier for a PM-sent or scheduled asking question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    /// Optional compact context summary attached by the asking Project Manager so replies carry
    /// full context back into the PM's turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_context: Option<String>,
    /// Optional explicit options for the user to choose from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// True ONLY if this specific source completed its own scoped step (never implies other work is done).
    #[serde(default)]
    pub scope_completed: bool,
}

/// Authoritative provenance stamped by [`OutboundChatBus`] onto delivered assistant messages
/// whenever a Project Manager sends an asking question (`requires_reply = true`, whether immediate
/// via `publish_update` or scheduled via `ScheduleTarget::AskProjectQuestion`).
///
/// Allows `BurstPipeline` / the Categorizer to re-route user replies **deterministically** back to
/// the asking project's Project Manager (and fall back cleanly to LLM deduction when absent or
/// ambiguous across multiple projects).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmQuestionProvenance {
    pub project_id: String,
    pub source: String,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
}

impl OutboundFacts {
    pub fn is_empty(&self) -> bool {
        self.subject
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && self.facts.iter().all(|f| f.trim().is_empty())
            && self
                .blocker
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .question
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.choices.iter().all(|c| c.trim().is_empty())
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    pub fn with_fact(mut self, fact: impl Into<String>) -> Self {
        let f = fact.into();
        if !f.trim().is_empty() {
            self.facts.push(f);
        }
        self
    }

    pub fn with_facts<I, S>(mut self, facts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for f in facts {
            let s = f.into();
            if !s.trim().is_empty() {
                self.facts.push(s);
            }
        }
        self
    }

    pub fn with_blocker(mut self, blocker: impl Into<String>) -> Self {
        self.blocker = Some(blocker.into());
        self
    }

    pub fn with_question(mut self, question: impl Into<String>) -> Self {
        self.question = Some(question.into());
        self
    }

    pub fn with_question_id(mut self, question_id: impl Into<String>) -> Self {
        let q = question_id.into();
        if !q.trim().is_empty() {
            self.question_id = Some(q);
        }
        self
    }

    pub fn with_question_context(mut self, context: impl Into<String>) -> Self {
        let c = context.into();
        if !c.trim().is_empty() {
            self.question_context = Some(c);
        }
        self
    }

    pub fn with_choices<I, S>(mut self, choices: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for c in choices {
            let s = c.into();
            if !s.trim().is_empty() {
                self.choices.push(s);
            }
        }
        self
    }

    pub fn with_scope_completed(mut self, completed: bool) -> Self {
        self.scope_completed = completed;
        self
    }

    /// Compact summary string used only for internal event previews (never forwarded raw to Chat).
    pub fn compact_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(sub) = self.subject.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(sub.to_string());
        }
        if let Some(b) = self.blocker.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(format!("Blocker: {b}"));
        }
        for f in &self.facts {
            let t = f.trim();
            if !t.is_empty() {
                parts.push(t.to_string());
            }
        }
        if let Some(q) = self.question.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(q.to_string());
        }
        parts.join(" · ")
    }
}

/// What kind of committed stack mutation a producer is hinting at (verified against `ProjectRegistry` at flush time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptActionKind {
    Enqueued,
    Updated,
    Completed,
}

/// Internal producer claim hint attached ONLY after a committed `ProjectRegistry` mutation.
/// Verified against live `ProjectStack` state at flush time; `work_ids` are never sent to Chat UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackReceiptHint {
    pub project_id: String,
    #[serde(default)]
    pub work_ids: Vec<String>,
    pub action: ReceiptActionKind,
}

/// App-verified high-level status rendered on an inline Project Queue Receipt card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueReceiptStatus {
    /// Accepted onto `ProjectStack.queued` and ready to run.
    Queued,
    /// Accepted and already running as `ProjectStack.active`.
    InProgress,
    /// Amended or steered an existing open item on `ProjectStack`.
    Updated,
    /// Accepted onto `ProjectStack.queued`, waiting on a verified prerequisite
    /// (missing `git_repo`, paused builder, or `LeaseState::WaitingForUser`).
    WaitingToStart,
    /// Verified completed on `ProjectRegistry` (closes out earlier queued/active receipt).
    Completed,
}

impl QueueReceiptStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::Updated => "updated",
            Self::WaitingToStart => "waiting_to_start",
            Self::Completed => "completed",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::InProgress => "In progress",
            Self::Updated => "Updated",
            Self::WaitingToStart => "Queued · waiting",
            Self::Completed => "Completed",
        }
    }
}

/// One app-verified task entry rendered on an inline Chat to-do receipt card.
/// Strictly sourced from `ProjectRegistry`'s live `ProjectStack` (never exposes `wi-N` IDs or harness names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueReceiptItem {
    pub title: String,
    pub status: QueueReceiptStatus,
}

/// Validated, inert, read-only inline queue receipt rendered by Chat.
///
/// Project identity, status, task board items, next step, and stack revision are strictly
/// app-supplied from `ProjectRegistry`; only `goal` and `understood` are model-worded (and sanitized by Rust).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQueueReceiptWidget {
    pub version: u8,
    pub receipt_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_key: Option<String>,
    pub project_id: String,
    pub project_name: String,
    pub status: QueueReceiptStatus,
    pub goal: String,
    pub understood: String,
    pub next_step: String,
    pub stack_revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<QueueReceiptItem>,
    /// Verified work item IDs covered by this receipt (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_item_ids: Vec<String>,
    /// Currently active work item ID on this project, if any (AA-015).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_work_item_id: Option<String>,
    /// Executing node/host label (e.g. `"archlinux"`, `"ubuntu-wsl"`; AA-015).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executing_node: Option<String>,
    /// Remaining open work on THIS project (AA-015).
    #[serde(default)]
    pub project_remaining_active: usize,
    #[serde(default)]
    pub project_remaining_queued: usize,
    /// Remaining open work across OTHER projects in the cluster (AA-015).
    #[serde(default)]
    pub cluster_remaining_active: usize,
    #[serde(default)]
    pub cluster_remaining_queued: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cluster_active_projects: Vec<String>,
    /// Unresolved warnings surfaced without truncation (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Unresolved dependency issues surfaced without truncation (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_issues: Vec<String>,
    /// Technical caveats preserved verbatim without truncation (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub technical_caveats: Vec<String>,
    /// Workspace files modified during execution (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_modified: Vec<String>,
    /// Verification evidence summaries (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_evidence: Vec<String>,
    /// Direct paths to verification artifacts / generated files (AA-015).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_paths: Vec<String>,
}

/// Inline interactive pre-flight notice widget emitted when the Goal Director stages a
/// quota-driven work slice with a veto countdown (or approval prompt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDispatchNoticeWidget {
    pub dispatch_id: String,
    pub goal_id: String,
    pub goal_title: String,
    pub project_id: String,
    pub title: String,
    pub provider: String,
    pub required_harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_model: Option<String>,
    pub rationale: String,
    /// `"pending_veto"`, `"awaiting_approval"`, `"dispatched"`, `"vetoed"`, etc.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_countdown_label: Option<String>,
}

/// One selectable option inside an inline interactive question card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOptionWidget {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

/// One structured question inside an inline interactive question card (supports single-select,
/// multi-select, custom "Other" text input, and optional secret masking).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredQuestionWidget {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOptionWidget>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default = "default_true")]
    pub allow_other: bool,
    #[serde(default)]
    pub is_secret: bool,
}

/// Submitted answer for one question inside a [`QuestionPromptWidget`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswerWidget {
    pub question_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_text: Option<String>,
}

/// Inline interactive single-choice / multi-choice / multi-question card attached to an outbound message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionPromptWidget {
    pub prompt_id: String,
    /// `"anvil_agent"` or `"builder_harness"`.
    pub source: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    pub questions: Vec<StructuredQuestionWidget>,
    /// `"pending"`, `"answered"`, `"answered_by_pm"`, `"dismissed"`, `"expired"`, or `"superseded"`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<QuestionAnswerWidget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
}

/// One media/file item rendered inside an interactive [`ArtifactGalleryWidget`] in Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryItemWidget {
    pub artifact_id: String,
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// `"image"`, `"video"`, `"audio"`, `"document"`, or `"other"`.
    pub artifact_kind: String,
    pub mime_type: String,
    /// Relative HTTP streaming URL (e.g. `"/api/artifacts/world-economy/art-abc123/content"`).
    pub url: String,
    #[serde(default)]
    pub size_bytes: u64,
    /// `"human_trier"`, `"project_manager"`, `"builder"`, `"specialist"`, or `"operator"`.
    #[serde(default)]
    pub source_kind: String,
    /// `"ephemeral"`, `"retained"`, or `"pinned"`.
    #[serde(default)]
    pub retention: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Interactive media gallery card embedded inline inside a Chat message so operators can watch
/// videos, inspect images in a lightbox, download, or click "Save / Pin" to protect an artifact
/// from automatic retention purging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactGalleryWidget {
    pub project_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub artifacts: Vec<ArtifactGalleryItemWidget>,
}

/// Strictly typed outbound Chat widget union (pure inert data—zero executable UI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatWidget {
    ProjectQueueReceipt(ProjectQueueReceiptWidget),
    GoalDispatchNotice(GoalDispatchNoticeWidget),
    QuestionPrompt(QuestionPromptWidget),
    ArtifactGallery(ArtifactGalleryWidget),
}

/// Server-only dedup & goal-memory record persisted in `StoredMessage.metadata["receipt_ledger"]`.
/// Never serialized to the frontend Chat UI so internal `work_ids` stay hidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptLedgerEntry {
    pub receipt_key: String,
    pub project_id: String,
    pub goal: String,
    pub work_ids: Vec<String>,
    pub stack_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<QueueReceiptStatus>,
}

/// OpenAI `strict: true` receipt draft emitted by the Output Bus AI Composer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrictReceiptDraft {
    /// Must match one of the app-provided `anchor_id` values in this batch (e.g. "rcpt_0").
    pub anchor_id: String,
    /// Concise user-intent title (3-10 words). No internal work IDs or worker names.
    pub goal: String,
    /// One crisp sentence summarizing what was understood from the user's request.
    pub understood: String,
}

/// OpenAI `strict: true` envelope emitted by the Output Bus AI Composer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StrictOutboundCompose {
    /// Required readable plain-text / Markdown reply (universal text fallback; empty only when `suppress` is true).
    pub text: String,
    /// Optional inline queue receipts referencing app-provided `anchor_id`s; empty for plain text.
    pub receipts: Vec<StrictReceiptDraft>,
    /// Set `true` ONLY when every item in this batch is already covered by recently sent assistant
    /// messages in this chat and has no new blockers, questions, or receipt anchors.
    #[serde(default)]
    pub suppress: bool,
}

/// App-verified receipt anchor passed to the Output Bus Composer for a single `(destination, project_id)` in a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReceiptAnchor {
    pub anchor_id: String,
    pub destination: OutboundDestination,
    pub receipt_key: String,
    pub supersedes_key: Option<String>,
    pub prior_goal: Option<String>,
    pub project_id: String,
    pub project_name: String,
    pub status: QueueReceiptStatus,
    pub next_step: String,
    pub stack_revision: u64,
    pub verified_work_ids: Vec<String>,
    pub active_work_item_id: Option<String>,
    pub verified_items: Vec<QueueReceiptItem>,
    pub executing_node: Option<String>,
    pub project_remaining_active: usize,
    pub project_remaining_queued: usize,
    pub cluster_remaining_active: usize,
    pub cluster_remaining_queued: usize,
    pub cluster_active_projects: Vec<String>,
    pub warnings: Vec<String>,
    pub dependency_issues: Vec<String>,
    pub technical_caveats: Vec<String>,
    pub files_modified: Vec<String>,
    pub verification_evidence: Vec<String>,
    pub artifact_paths: Vec<String>,
}

/// Scoped context for a single Output Bus Composer call—strictly bounded to the same destination
/// and the project(s) referenced in the batch (never `GlobalProjectContext` or unrelated chats).
#[derive(Debug, Clone)]
pub struct OutboundComposeContext {
    pub destination: OutboundDestination,
    pub items: Vec<OutboundItem>,
    pub history_tail: Vec<StoredMessage>,
    /// `(project_id, project_name, current_goal_summary)` ONLY for projects referenced by `items`.
    pub scoped_project_goals: Vec<(String, String, Option<String>)>,
    pub verified_anchors: Vec<VerifiedReceiptAnchor>,
}

/// Structured output returned by an [`OutboundComposer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedOutboundOutput {
    pub content: String,
    pub receipt_drafts: Vec<StrictReceiptDraft>,
    pub suppress: bool,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

/// Live verified stack summary returned by [`StackReceiptVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProjectStackInfo {
    pub project_id: String,
    pub project_name: String,
    pub stack_revision: u64,
    pub verified_open_work_ids: Vec<String>,
    pub active_work_item_id: Option<String>,
    pub verified_items: Vec<QueueReceiptItem>,
    pub status: QueueReceiptStatus,
    pub next_step: String,
    pub active_goal_hint: Option<String>,
    pub executing_node: Option<String>,
    pub project_remaining_active: usize,
    pub project_remaining_queued: usize,
    pub cluster_remaining_active: usize,
    pub cluster_remaining_queued: usize,
    pub cluster_active_projects: Vec<String>,
    pub warnings: Vec<String>,
    pub dependency_issues: Vec<String>,
    pub technical_caveats: Vec<String>,
    pub files_modified: Vec<String>,
    pub verification_evidence: Vec<String>,
    pub artifact_paths: Vec<String>,
}

/// Read-only verification port used by [`OutboundChatBus`] to confirm that hinted work items
/// actually landed on the referenced project's `ProjectStack` before minting receipt anchors.
#[async_trait]
pub trait StackReceiptVerifier: Send + Sync {
    async fn verify_receipt_hint(
        &self,
        hint: &StackReceiptHint,
    ) -> Option<VerifiedProjectStackInfo>;

    async fn project_goal_context(&self, project_id: &str) -> Option<(String, Option<String>)>;
}

#[async_trait]
impl StackReceiptVerifier for ProjectRegistry {
    async fn verify_receipt_hint(
        &self,
        hint: &StackReceiptHint,
    ) -> Option<VerifiedProjectStackInfo> {
        let pid = ProjectId::new(hint.project_id.trim());
        let snap = self.project_snapshot(&pid).await.ok().flatten()?;
        let leases = self.list_active_leases(&pid).await.unwrap_or_default();
        let recent_leases = self.list_leases(&pid, 20).await.unwrap_or_default();

        // AA-015: Compute cluster-wide remaining open work across ALL OTHER projects so
        // completing one project NEVER falsely reports cluster-wide "All caught up".
        let mut cluster_remaining_active = 0usize;
        let mut cluster_remaining_queued = 0usize;
        let mut cluster_active_projects = Vec::new();
        if let Ok(gctx) = self.global_context().await {
            for other in gctx.projects {
                if other.project.id == pid {
                    continue;
                }
                let oa = other.stack.all_active().len();
                let oq = other.stack.queued.len();
                if oa > 0 || oq > 0 {
                    cluster_remaining_active += oa;
                    cluster_remaining_queued += oq;
                    cluster_active_projects.push(format!(
                        "{} ({oa} active, {oq} queued)",
                        other.project.name
                    ));
                }
            }
        }

        // AA-015: Resolve human-friendly executing node label from leases, work item, or workspace binding.
        let resolve_node_label = |raw: &str| -> String {
            let trimmed = raw.trim();
            if let Some(rep) = snap.project.properties.workspace_replicas.iter().find(|r| {
                r.worker_id.as_str().eq_ignore_ascii_case(trimmed)
                    || r.worker_label.eq_ignore_ascii_case(trimmed)
            }) && !rep.worker_label.trim().is_empty()
            {
                return rep.worker_label.clone();
            }
            trimmed.to_string()
        };

        let active_items = snap.stack.all_active();
        let active_work_item_id = active_items.first().map(|w| w.id.to_string());

        if hint.action == ReceiptActionKind::Completed {
            let mut seen_ids: BTreeSet<String> = BTreeSet::new();
            let mut completed_items = Vec::new();
            for raw_id in &hint.work_ids {
                let id_str = raw_id.trim();
                if id_str.is_empty() || !seen_ids.insert(id_str.to_string()) {
                    continue;
                }
                let wid = WorkItemId::new(id_str);
                if let Ok(Some(item)) = self.store().get_work_item(&pid, &wid).await
                    && item.status == WorkItemStatus::Completed
                {
                    completed_items.push(item);
                }
            }

            // Fail closed: never mint a completion receipt unless at least one hinted work item
            // is genuinely verified `Completed` in `ProjectRegistry`.
            if completed_items.is_empty() {
                return None;
            }

            let mut verified_ids: Vec<String> = completed_items
                .iter()
                .map(|w| w.id.to_string())
                .collect();
            verified_ids.sort();
            verified_ids.dedup();

            let mut waiting_work_ids: BTreeSet<String> = BTreeSet::new();
            for lease in &leases {
                if lease.state == LeaseState::WaitingForUser {
                    for wid in &lease.claimed_work_ids {
                        waiting_work_ids.insert(wid.to_string());
                    }
                }
            }
            let lease_waiting = leases
                .iter()
                .any(|l| l.state == LeaseState::WaitingForUser);
            let git_missing = snap.project.properties.git_repo.is_missing();
            let paused = snap.project.properties.builder_paused;
            let total_active = active_items.len();
            let total_queued = snap.stack.queued.len();

            let mut verified_items: Vec<QueueReceiptItem> =
                Vec::with_capacity(completed_items.len() + total_active + total_queued);
            for done in &completed_items {
                let title = sanitize_plain_text(&done.title, 84);
                if !title.is_empty() {
                    verified_items.push(QueueReceiptItem {
                        title,
                        status: QueueReceiptStatus::Completed,
                    });
                }
            }
            for active in &active_items {
                let title = sanitize_plain_text(&active.title, 84);
                if title.is_empty() {
                    continue;
                }
                let item_status = if waiting_work_ids.contains(active.id.as_str())
                    || (lease_waiting && waiting_work_ids.is_empty())
                {
                    QueueReceiptStatus::WaitingToStart
                } else {
                    QueueReceiptStatus::InProgress
                };
                verified_items.push(QueueReceiptItem {
                    title,
                    status: item_status,
                });
            }
            for queued in &snap.stack.queued {
                let title = sanitize_plain_text(&queued.title, 84);
                if title.is_empty() {
                    continue;
                }
                let item_status = if git_missing || paused {
                    QueueReceiptStatus::WaitingToStart
                } else {
                    QueueReceiptStatus::Queued
                };
                verified_items.push(QueueReceiptItem {
                    title,
                    status: item_status,
                });
            }

            let executing_node = completed_items
                .iter()
                .find_map(|w| {
                    recent_leases
                        .iter()
                        .find(|l| l.claimed_work_ids.contains(&w.id))
                        .map(|l| resolve_node_label(l.worker_id.as_str()))
                })
                .or_else(|| {
                    completed_items
                        .iter()
                        .find_map(|w| w.assigned_machine.as_deref().map(&resolve_node_label))
                })
                .or_else(|| {
                    snap.project
                        .properties
                        .git_repo
                        .as_acquired()
                        .map(|b| resolve_node_label(b.worker_id.as_str()))
                });

            let mut warnings = Vec::new();
            let mut dependency_issues = Vec::new();
            let mut technical_caveats = Vec::new();
            let mut files_modified = Vec::new();
            let mut verification_evidence = Vec::new();
            let mut artifact_paths = Vec::new();

            if paused {
                warnings.push(format!("Project '{}' execution is currently paused.", snap.project.name));
            }
            // Surface unsatisfied `depends_on` on remaining queued items
            let all_items_map: BTreeMap<String, WorkItemStatus> = self
                .store()
                .list_work_items(&pid)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|w| (w.id.to_string(), w.status))
                .collect();
            for q in &snap.stack.queued {
                for dep in &q.depends_on {
                    let st = all_items_map.get(dep.as_str()).copied();
                    if st != Some(WorkItemStatus::Completed) {
                        dependency_issues.push(format!(
                            "Queued item '{}' is waiting on dependency {} (status: {})",
                            q.title,
                            dep,
                            st.map(|s| s.as_str()).unwrap_or("missing")
                        ));
                    }
                }
            }

            // Collect untruncated technical caveats, warnings, files_modified, and verification
            // evidence / artifacts from all completed items (AA-015).
            for done in &completed_items {
                for f in &done.files_modified {
                    if !f.trim().is_empty() && !files_modified.contains(f) {
                        files_modified.push(f.clone());
                    }
                }
                for ev in &done.verification_evidence {
                    let line = format!("[{}:{}] {} — {}", ev.kind, ev.status, ev.title, ev.summary);
                    if !verification_evidence.contains(&line) {
                        verification_evidence.push(line);
                    }
                    if ev.status.eq_ignore_ascii_case("failed")
                        || ev.status.eq_ignore_ascii_case("warn")
                    {
                        warnings.push(format!("{}: {}", ev.title, ev.summary));
                    }
                    if ev.kind.eq_ignore_ascii_case("caveat")
                        || ev.title.to_ascii_lowercase().contains("caveat")
                        || ev.title.to_ascii_lowercase().contains("durability")
                        || ev.title.to_ascii_lowercase().contains("limitation")
                    {
                        technical_caveats.push(ev.summary.clone());
                    }
                    for art in [ev.before_artifact.as_ref(), ev.after_artifact.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        if !art.trim().is_empty() && !artifact_paths.contains(art) {
                            artifact_paths.push(art.clone());
                        }
                    }
                }
                if let Some(ref summary) = done.result_summary {
                    for line in summary.lines().map(str::trim).filter(|l| !l.is_empty()) {
                        let low = line.to_ascii_lowercase();
                        if low.contains("caveat")
                            || low.contains("trade-off")
                            || low.contains("tradeoff")
                            || low.contains("durability")
                            || low.contains("limitation")
                            || low.contains("note:")
                        {
                            // Preserve technical caveats verbatim WITHOUT truncation!
                            if !technical_caveats.iter().any(|c| c == line) {
                                technical_caveats.push(line.to_string());
                            }
                        } else if low.contains("warning:") || low.contains("yanked") {
                            if !warnings.iter().any(|w| w == line) {
                                warnings.push(line.to_string());
                            }
                        }
                    }
                }
            }

            let node_tag = executing_node
                .as_deref()
                .map(|n| format!(" on {n}"))
                .unwrap_or_default();
            let next_step = if total_active >= 2 {
                if total_queued > 0 {
                    format!(
                        "Project '{}' continuing{node_tag} with {total_active} active tasks ({total_queued} more queued)",
                        snap.project.name
                    )
                } else {
                    format!(
                        "Project '{}' continuing{node_tag} with {total_active} active tasks",
                        snap.project.name
                    )
                }
            } else if total_active == 1 {
                let active_title = active_items
                    .first()
                    .map(|w| sanitize_plain_text(&w.title, 96))
                    .unwrap_or_default();
                if !active_title.is_empty() {
                    if total_queued > 0 {
                        format!(
                            "Continuing{node_tag}: {active_title} ({total_queued} more queued on '{}')",
                            snap.project.name
                        )
                    } else {
                        format!("Continuing{node_tag}: {active_title}")
                    }
                } else if total_queued > 0 {
                    format!("Continuing{node_tag} with active work ({total_queued} more queued)")
                } else {
                    format!("Continuing{node_tag} with active work")
                }
            } else if total_queued > 0 {
                let next_title = snap
                    .stack
                    .queued
                    .first()
                    .map(|w| sanitize_plain_text(&w.title, 96))
                    .unwrap_or_default();
                if paused {
                    format!("Project '{}' paused ({total_queued} queued)", snap.project.name)
                } else if !next_title.is_empty() {
                    if total_queued > 1 {
                        format!("Up next on '{}': {next_title} (+{} more)", snap.project.name, total_queued - 1)
                    } else {
                        format!("Up next on '{}': {next_title}", snap.project.name)
                    }
                } else {
                    format!("{total_queued} queued task(s) up next on '{}'", snap.project.name)
                }
            } else if cluster_remaining_active > 0 || cluster_remaining_queued > 0 {
                // AA-015: Distinguish project completion from cluster-wide completion!
                format!(
                    "Project '{}' complete{node_tag} — cluster still has {} active, {} queued ({})",
                    snap.project.name,
                    cluster_remaining_active,
                    cluster_remaining_queued,
                    cluster_active_projects.join("; ")
                )
            } else {
                format!(
                    "All caught up — project '{}' complete{node_tag} and no remaining work across the cluster",
                    snap.project.name
                )
            };

            let active_goal_hint = Some(
                completed_items
                    .iter()
                    .map(|w| sanitize_plain_text(&w.title, 96))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" + "),
            )
            .filter(|s| !s.is_empty());

            return Some(VerifiedProjectStackInfo {
                project_id: snap.project.id.to_string(),
                project_name: snap.project.name,
                stack_revision: snap.project.stack_revision,
                verified_open_work_ids: verified_ids,
                active_work_item_id,
                verified_items,
                status: QueueReceiptStatus::Completed,
                next_step,
                active_goal_hint,
                executing_node,
                project_remaining_active: total_active,
                project_remaining_queued: total_queued,
                cluster_remaining_active,
                cluster_remaining_queued,
                cluster_active_projects,
                warnings,
                dependency_issues,
                technical_caveats,
                files_modified,
                verification_evidence,
                artifact_paths,
            });
        }

        let mut open_set: BTreeSet<String> = BTreeSet::new();
        for active in &active_items {
            open_set.insert(active.id.to_string());
        }
        for q in &snap.stack.queued {
            open_set.insert(q.id.to_string());
        }

        let mut verified_open: Vec<String> = hint
            .work_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|id| !id.is_empty() && open_set.contains(id))
            .collect();
        verified_open.sort();
        verified_open.dedup();

        // Fail closed: never mint a receipt if none of the hinted work items are open on this project's stack.
        if verified_open.is_empty() {
            return None;
        }

        let mut waiting_work_ids: BTreeSet<String> = BTreeSet::new();
        for lease in &leases {
            if lease.state == LeaseState::WaitingForUser {
                for wid in &lease.claimed_work_ids {
                    waiting_work_ids.insert(wid.to_string());
                }
            }
        }
        let lease_waiting = leases
            .iter()
            .any(|l| l.state == LeaseState::WaitingForUser);

        let active_hinted: Vec<_> = active_items
            .iter()
            .filter(|a| verified_open.iter().any(|id| id == a.id.as_str()))
            .collect();
        let any_active = !active_hinted.is_empty();
        let all_active_hinted_waiting = any_active
            && lease_waiting
            && active_hinted.iter().all(|a| {
                waiting_work_ids.is_empty() || waiting_work_ids.contains(a.id.as_str())
            });
        let git_missing = snap.project.properties.git_repo.is_missing();
        let paused = snap.project.properties.builder_paused;
        let total_active = active_items.len();
        let total_queued = snap.stack.queued.len();

        // Build app-verified task board items across ALL currently open stack items (active first, then queued)
        // so parallel multi-item work is truthfully reflected in Chat without exposing internal IDs or harnesses.
        let mut verified_items: Vec<QueueReceiptItem> =
            Vec::with_capacity(total_active + total_queued);
        for active in &active_items {
            let title = sanitize_plain_text(&active.title, 84);
            if title.is_empty() {
                continue;
            }
            let item_status = if waiting_work_ids.contains(active.id.as_str())
                || (lease_waiting && waiting_work_ids.is_empty())
            {
                QueueReceiptStatus::WaitingToStart
            } else if hint.action == ReceiptActionKind::Updated
                && verified_open.iter().any(|id| id == active.id.as_str())
            {
                QueueReceiptStatus::Updated
            } else {
                QueueReceiptStatus::InProgress
            };
            verified_items.push(QueueReceiptItem {
                title,
                status: item_status,
            });
        }
        for queued in &snap.stack.queued {
            let title = sanitize_plain_text(&queued.title, 84);
            if title.is_empty() {
                continue;
            }
            let item_status = if git_missing || paused {
                QueueReceiptStatus::WaitingToStart
            } else if hint.action == ReceiptActionKind::Updated
                && verified_open.iter().any(|id| id == queued.id.as_str())
            {
                QueueReceiptStatus::Updated
            } else {
                QueueReceiptStatus::Queued
            };
            verified_items.push(QueueReceiptItem {
                title,
                status: item_status,
            });
        }

        let (status, next_step) = if hint.action == ReceiptActionKind::Updated {
            let step = if any_active {
                if total_active >= 2 {
                    format!("Applied across {total_active} active tasks")
                } else {
                    "Applied to the work currently running".to_string()
                }
            } else if paused {
                "Updated on the stack (project paused)".to_string()
            } else if git_missing {
                "Updated on the stack — needs a repo folder or scratch workspace to start"
                    .to_string()
            } else {
                "Updated on the stack for when it runs next".to_string()
            };
            (QueueReceiptStatus::Updated, step)
        } else if any_active {
            if all_active_hinted_waiting {
                (
                    QueueReceiptStatus::WaitingToStart,
                    "Paused — waiting for your confirmation".to_string(),
                )
            } else if total_active >= 2 {
                let step = if total_queued > 0 {
                    format!("Working on {total_active} tasks in parallel ({total_queued} queued)")
                } else {
                    format!("Working on {total_active} tasks in parallel")
                };
                (QueueReceiptStatus::InProgress, step)
            } else {
                let step = if total_queued > 0 {
                    format!("Working on it now ({total_queued} more queued)")
                } else {
                    "Working on it now".to_string()
                };
                (QueueReceiptStatus::InProgress, step)
            }
        } else if git_missing {
            (
                QueueReceiptStatus::WaitingToStart,
                "Needs a repo folder or scratch workspace to start".to_string(),
            )
        } else if paused {
            (
                QueueReceiptStatus::WaitingToStart,
                "Project execution is paused".to_string(),
            )
        } else if lease_waiting {
            (
                QueueReceiptStatus::WaitingToStart,
                "Waiting for your reply on current work".to_string(),
            )
        } else {
            let earliest_idx = snap
                .stack
                .queued
                .iter()
                .position(|w| verified_open.iter().any(|id| id == w.id.as_str()))
                .unwrap_or(0);
            let step = match (!active_items.is_empty(), earliest_idx) {
                (true, 0) => "Up next once current work finishes",
                (true, _) => "Queued behind current work",
                (false, 0) => "Up next on the stack",
                (false, _) => "Queued behind earlier stack work",
            };
            (QueueReceiptStatus::Queued, step.to_string())
        };

        let active_goal_hint = if active_items.len() >= 2 {
            Some(
                active_items
                    .iter()
                    .map(|w| sanitize_plain_text(&w.title, 48))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" + "),
            )
        } else {
            active_items
                .first()
                .map(|w| sanitize_plain_text(&w.title, 96))
        };

        let executing_node = leases
            .first()
            .map(|l| resolve_node_label(l.worker_id.as_str()))
            .or_else(|| {
                active_items
                    .first()
                    .and_then(|w| w.assigned_machine.as_deref().map(&resolve_node_label))
            })
            .or_else(|| {
                snap.project
                    .properties
                    .git_repo
                    .as_acquired()
                    .map(|b| resolve_node_label(b.worker_id.as_str()))
            });

        Some(VerifiedProjectStackInfo {
            project_id: snap.project.id.to_string(),
            project_name: snap.project.name,
            stack_revision: snap.project.stack_revision,
            verified_open_work_ids: verified_open,
            active_work_item_id,
            verified_items,
            status,
            next_step,
            active_goal_hint,
            executing_node,
            project_remaining_active: total_active,
            project_remaining_queued: total_queued,
            cluster_remaining_active,
            cluster_remaining_queued,
            cluster_active_projects,
            warnings: Vec::new(),
            dependency_issues: Vec::new(),
            technical_caveats: Vec::new(),
            files_modified: Vec::new(),
            verification_evidence: Vec::new(),
            artifact_paths: Vec::new(),
        })
    }

    async fn project_goal_context(&self, project_id: &str) -> Option<(String, Option<String>)> {
        let pid = ProjectId::new(project_id.trim());
        let snap = self.project_snapshot(&pid).await.ok().flatten()?;
        let goal_hint = snap
            .stack
            .active
            .as_ref()
            .or_else(|| snap.stack.queued.first())
            .map(|w| sanitize_plain_text(&w.title, 96))
            .filter(|s| !s.is_empty());
        Some((snap.project.name, goal_hint))
    }
}

fn default_true() -> bool {
    true
}

fn default_compose_timeout_ms() -> u64 {
    20_000
}

/// A typed outbound update published by any Anvil component onto the shared [`OutboundChatBus`].
///
/// Producers publish structured facts (`facts`), results, blockers, and questions—never directly
/// writing to Chat. Every item goes through the Output Bus AI composer; on composer failure,
/// `content` (raw agent prose) is NEVER forwarded directly to Chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundItem {
    pub id: String,
    /// Producer identity, e.g. `"general_q"`, `"lookback_ai"`, `"project:scout"`, `"worker:hazy-trade"`.
    pub source_component: String,
    /// Visual/routing lane hint (`"general"`, `"project"`, `"unsure"`, `"new_project"`, `"background"`).
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    /// Exact user message IDs that triggered this outbound item (prevents leaking newer unrelated
    /// user questions from concurrent bursts into this batch's composer prompt).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_message_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    pub kind: OutboundKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional raw producer note/draft fed ONLY as untrusted input to the Output Bus composer
    /// (NEVER forwarded directly to Chat, even on composer failure).
    #[serde(default)]
    pub content: String,
    /// Structured facts, blockers, results, and questions published by the producer.
    #[serde(default)]
    pub facts: OutboundFacts,
    #[serde(default)]
    pub requires_reply: bool,
    #[serde(default)]
    pub destination: OutboundDestination,
    /// Whether this item may be grouped with other compatible items arriving in the same batching window.
    #[serde(default = "default_true")]
    pub batchable: bool,
    /// Internal stack-acceptance hint verified against `ProjectRegistry` at flush time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_hint: Option<StackReceiptHint>,
    /// Optional app-verified structured widgets attached directly by trusted runtime components
    /// (e.g. Goal Director pre-flight veto countdown cards).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_widgets: Vec<ChatWidget>,
    pub created_at: DateTime<Utc>,
}

impl OutboundItem {
    pub fn new(
        source_component: impl Into<String>,
        kind: OutboundKind,
        content: impl Into<String>,
    ) -> Self {
        let src = source_component.into();
        let lane = default_lane_for_source(&src);
        let requires_reply = matches!(kind, OutboundKind::Question | OutboundKind::Blocker);
        Self {
            id: format!("out-{}", &Uuid::new_v4().simple().to_string()[..12]),
            source_component: src,
            lane,
            project_id: None,
            burst_id: None,
            source_message_ids: Vec::new(),
            work_id: None,
            kind,
            title: None,
            content: content.into(),
            facts: OutboundFacts::default(),
            requires_reply,
            destination: OutboundDestination::LocalChat,
            batchable: true,
            receipt_hint: None,
            attached_widgets: Vec::new(),
            created_at: Utc::now(),
        }
    }

    /// Preferred constructor: publish structured facts, results, blockers, or questions with zero raw prose.
    pub fn from_facts(
        source_component: impl Into<String>,
        kind: OutboundKind,
        facts: OutboundFacts,
    ) -> Self {
        let summary = facts.compact_summary();
        let mut item = Self::new(source_component, kind, summary);
        item.facts = facts;
        item
    }

    pub fn progress_report(
        source_component: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self::new(source_component, OutboundKind::ProgressReport, content)
    }

    pub fn blocker(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Blocker, content)
    }

    pub fn question(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Question, content)
    }

    pub fn result(source_component: impl Into<String>, content: impl Into<String>) -> Self {
        Self::new(source_component, OutboundKind::Result, content)
    }

    pub fn with_lane(mut self, lane: impl Into<String>) -> Self {
        self.lane = lane.into();
        self
    }

    pub fn with_project(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn with_burst(mut self, burst_id: impl Into<String>) -> Self {
        self.burst_id = Some(burst_id.into());
        self
    }

    pub fn with_source_message_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.source_message_ids = ids
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    pub fn with_work(mut self, work_id: impl Into<String>) -> Self {
        self.work_id = Some(work_id.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_facts(mut self, facts: OutboundFacts) -> Self {
        if self.content.trim().is_empty() {
            self.content = facts.compact_summary();
        }
        self.facts = facts;
        self
    }

    pub fn with_widget(mut self, widget: ChatWidget) -> Self {
        self.attached_widgets.push(widget);
        self
    }

    pub fn with_requires_reply(mut self, requires_reply: bool) -> Self {
        self.requires_reply = requires_reply;
        self
    }

    pub fn with_destination(mut self, destination: OutboundDestination) -> Self {
        self.destination = destination;
        self
    }

    pub fn with_batchable(mut self, batchable: bool) -> Self {
        self.batchable = batchable;
        self
    }

    /// Attach a committed stack-mutation claim hint to be verified live against `ProjectRegistry`.
    pub fn with_receipt_hint(mut self, hint: StackReceiptHint) -> Self {
        self.receipt_hint = Some(hint);
        self
    }

    /// Two outbound items are compatible for grouping ONLY when both opt into batching
    /// and target the exact same [`OutboundDestination`]. Unrelated chats never combine.
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.batchable && other.batchable && self.destination == other.destination
    }
}

fn default_lane_for_source(src: &str) -> String {
    if src == "general_q" {
        "general".to_string()
    } else if src == "lookback_ai" {
        "unsure".to_string()
    } else if src.starts_with("goal_director") {
        "goal_director".to_string()
    } else if src.starts_with("quota_strategist") {
        "quota_strategist".to_string()
    } else if src.starts_with("project:") {
        "project".to_string()
    } else {
        "background".to_string()
    }
}

/// How an outbound batch was delivered into Chat.
///
/// Solo passthrough and validated fast-path shortcuts are intentionally absent: EVERY batch
/// goes through the Output Bus AI composer, or falls back to a bus-synthesized verified-facts summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDeliveryMode {
    /// Every normal batch (1 item or 2+ compatible items) composed by ONE Output Bus AI call.
    Composed,
    /// Composer exceeded `compose_timeout_ms` — bus synthesized sanitized fallback from verified facts only.
    TimeoutFallback,
    /// Composer errored or unavailable — bus synthesized sanitized fallback from verified facts only.
    ComposerFallback,
}

impl OutboundDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Composed => "composed",
            Self::TimeoutFallback => "timeout_fallback",
            Self::ComposerFallback => "composer_fallback",
        }
    }
}

/// Non-blocking latency & fidelity telemetry emitted alongside every [`OutboundDelivery`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDeliveryTelemetry {
    pub queue_wait_ms: u64,
    pub verify_ms: u64,
    pub model_ms: u64,
    pub end_to_end_ms: u64,
    #[serde(default)]
    pub fast_path_downgraded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downgrade_reason: Option<String>,
    #[serde(default)]
    pub anchors_offered: usize,
    #[serde(default)]
    pub anchors_rejected: usize,
    #[serde(default)]
    pub widgets_emitted: usize,
    #[serde(default = "default_true")]
    pub requires_reply_preserved: bool,
}

/// Short, bounded batching window & timeout tuning for the shared [`OutboundChatBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundBatchConfig {
    /// Short quiet window after each item arrives before flushing the bus batch.
    pub quiet_window_ms: u64,
    /// Hard upper bound from the first item in a batch to keep latency bounded.
    pub max_window_ms: u64,
    /// Maximum items coalesced into one composed outbound update.
    pub max_items: usize,
    /// Hard wall-clock timeout for the Output Bus composer call before verified-facts fallback.
    #[serde(default = "default_compose_timeout_ms")]
    pub compose_timeout_ms: u64,
}

impl Default for OutboundBatchConfig {
    fn default() -> Self {
        Self {
            quiet_window_ms: 800,
            max_window_ms: 2000,
            max_items: 6,
            compose_timeout_ms: default_compose_timeout_ms(),
        }
    }
}

impl OutboundBatchConfig {
    pub fn validate(&self) -> Result<()> {
        if self.max_items == 0 {
            return Err(CategorizerError::Outbound(
                "outbound max_items must be >= 1".to_string(),
            ));
        }
        if self.max_window_ms < self.quiet_window_ms {
            return Err(CategorizerError::Outbound(
                "outbound max_window_ms must be >= quiet_window_ms".to_string(),
            ));
        }
        Ok(())
    }
}

/// Delivery receipt emitted when an outbound reply reaches Chat exclusively through [`OutboundChatBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDelivery {
    pub batch_id: String,
    pub mode: OutboundDeliveryMode,
    pub items: Vec<OutboundItem>,
    pub composed: bool,
    pub fallback_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub message_id: String,
    pub seq: u64,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
    pub destination: OutboundDestination,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<ChatWidget>,
    #[serde(default)]
    pub telemetry: OutboundDeliveryTelemetry,
}

/// Real-time lifecycle events emitted by [`OutboundChatBus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum OutboundBusEvent {
    /// A component published a typed outbound item onto the shared bus.
    ItemQueued {
        item: OutboundItem,
        pending_count: usize,
        quiet_window_ms: u64,
        max_window_ms: u64,
    },
    /// Compatible batch entered the Output Bus AI composer (1 item or 2+ items).
    ComposeStarted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        items: Vec<OutboundItem>,
    },
    /// Composer LLM call succeeded with real model attribution and token usage.
    ComposeCompleted {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cached_input_tokens: u64,
        item_count: usize,
        output_preview: String,
    },
    /// Composer LLM call timed out or failed; bus synthesizes a verified-facts fallback (never raw prose).
    ComposeFailed {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        item_count: usize,
    },
    /// Outbound update persisted directly to Chat (`HistoryStore`) exclusively by the bus.
    BatchDelivered(OutboundDelivery),
    /// Real hook, contract, or tool execution began on the Outbound Composer mini harness factory.
    FactoryCapabilityStarted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        arguments_summary: String,
    },
    /// Real hook, contract, or tool execution completed on the Outbound Composer mini harness factory.
    FactoryCapabilityCompleted {
        factory_id: String,
        call_id: String,
        invocation_id: String,
        capability_name: String,
        capability_kind: String,
        success: bool,
        result_summary: String,
    },
}

/// Shared publish abstraction implemented by [`OutboundChatBus`].
/// Producers hold ONLY this write-to-bus handle; they cannot compose or deliver directly to Chat.
#[async_trait]
pub trait OutboundPublisher: Send + Sync {
    async fn publish(&self, item: OutboundItem) -> Result<String>;
}

/// Pluggable low-latency LLM composer invoked for EVERY compatible batch in [`OutboundChatBus`].
#[async_trait]
pub trait OutboundComposer: Send + Sync {
    /// Configured model identifier if known (`None` renders explicitly as `unknown`).
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Live dynamic model identifier (honors per-building runtime overrides).
    fn resolved_model_name(&self) -> Option<String> {
        self.model_name().map(str::to_string)
    }

    async fn compose(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput>;

    async fn compose_with_events(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
        _call_id: &str,
        _events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<SpeakerOutput> {
        self.compose(items, history_tail).await
    }

    async fn compose_structured_with_events(
        &self,
        ctx: &OutboundComposeContext,
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<ComposedOutboundOutput> {
        let plain = self
            .compose_with_events(&ctx.items, &ctx.history_tail, call_id, events)
            .await?;
        Ok(ComposedOutboundOutput {
            content: plain.content,
            receipt_drafts: Vec::new(),
            suppress: false,
            model: plain.model,
            input_tokens: plain.input_tokens,
            output_tokens: plain.output_tokens,
            cached_input_tokens: plain.cached_input_tokens,
        })
    }
}

/// Real LLM-backed [`OutboundComposer`] built on bare [`harness::Harness`] + [`JsonSchemaHook`].
pub struct HarnessOutboundComposer<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    schema: serde_json::Value,
}

impl<M: Model + Clone + 'static> HarnessOutboundComposer<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            building_models: None,
            schema: strict_openai_schema::<StrictOutboundCompose>(),
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.building_models = Some(registry);
        self
    }

    fn active_model(&self) -> DynamicModel {
        match &self.building_models {
            Some(reg) => {
                if reg.override_for_slot(SLOT_OUTBOUND_COMPOSER).is_some() {
                    DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_OUTBOUND_COMPOSER))
                } else {
                    DynamicModel::from_model(self.model.clone())
                }
            }
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    async fn run_structured_compose(
        &self,
        ctx: &OutboundComposeContext,
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<ComposedOutboundOutput> {
        let sink = events.cloned().map(CapabilitySink::Outbound);
        let prompt = build_outbound_composer_prompt(ctx);

        emit_capability_step(
            sink.as_ref(),
            HarnessFactoryId::OutboundComposer,
            call_id,
            OutboundComposerCapability::BatchItemsPrompt.descriptor(),
            format!(
                "{} item(s) · {} anchor(s) · {} history msg(s)",
                ctx.items.len(),
                ctx.verified_anchors.len(),
                ctx.history_tail.len()
            ),
            true,
            format!("scoped prompt built ({} chars)", prompt.len()),
        );

        let active_model = self.active_model();
        let fallback_name = active_model.name().trim().to_string();
        let cached_hook =
            crate::providers::CachedTokensHook::new("anvil:building:outbound_composer");
        let cached_counter = cached_hook.counter();
        let mut builder = Harness::builder(active_model)
            .system_prompt(OUTBOUND_COMPOSER_PROMPT)
            .hook(cached_hook)
            .hook(JsonSchemaHook::new(
                "anvil_outbound_compose",
                self.schema.clone(),
            ))
            .max_turns(2);
        if let Some(s) = sink {
            builder = builder.hook(MiniFactoryCapabilityHook::new(
                HarnessFactoryId::OutboundComposer,
                call_id,
                OutboundComposerCapability::ComposeTurnHook.descriptor(),
                s,
            ));
        }
        let h = builder.build()?;
        let out = h.run(prompt).await?;
        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!fallback_name.is_empty()).then_some(fallback_name));

        let raw = out.final_message.content.trim();
        let json_str = strip_markdown_json_fence(raw);
        let parsed: StrictOutboundCompose = serde_json::from_str(json_str).map_err(|e| {
            CategorizerError::Parse(format!(
                "outbound composer schema parse failed: {e}; snippet={}",
                raw.chars().take(180).collect::<String>()
            ))
        })?;

        let cached_input_tokens = cached_counter
            .load(std::sync::atomic::Ordering::SeqCst)
            .min(out.usage.input_tokens);
        Ok(ComposedOutboundOutput {
            content: parsed.text.trim().to_string(),
            receipt_drafts: parsed.receipts,
            suppress: parsed.suppress,
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
        })
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> OutboundComposer for HarnessOutboundComposer<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
    }

    fn resolved_model_name(&self) -> Option<String> {
        if let Some(ref reg) = self.building_models
            && let Some(ov) = reg.override_for_slot(SLOT_OUTBOUND_COMPOSER)
        {
            return Some(ov);
        }
        self.model_name().map(str::to_string)
    }

    async fn compose(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
    ) -> Result<SpeakerOutput> {
        let ctx = OutboundComposeContext {
            destination: items
                .first()
                .map(|i| i.destination.clone())
                .unwrap_or_default(),
            items: items.to_vec(),
            history_tail: history_tail.to_vec(),
            scoped_project_goals: Vec::new(),
            verified_anchors: Vec::new(),
        };
        let res = self.run_structured_compose(&ctx, "compose", None).await?;
        Ok(SpeakerOutput {
            content: res.content,
            model: res.model,
            input_tokens: res.input_tokens,
            output_tokens: res.output_tokens,
            cached_input_tokens: res.cached_input_tokens,
        })
    }

    async fn compose_with_events(
        &self,
        items: &[OutboundItem],
        history_tail: &[StoredMessage],
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<SpeakerOutput> {
        let ctx = OutboundComposeContext {
            destination: items
                .first()
                .map(|i| i.destination.clone())
                .unwrap_or_default(),
            items: items.to_vec(),
            history_tail: history_tail.to_vec(),
            scoped_project_goals: Vec::new(),
            verified_anchors: Vec::new(),
        };
        let res = self.run_structured_compose(&ctx, call_id, events).await?;
        Ok(SpeakerOutput {
            content: res.content,
            model: res.model,
            input_tokens: res.input_tokens,
            output_tokens: res.output_tokens,
            cached_input_tokens: res.cached_input_tokens,
        })
    }

    async fn compose_structured_with_events(
        &self,
        ctx: &OutboundComposeContext,
        call_id: &str,
        events: Option<&broadcast::Sender<OutboundBusEvent>>,
    ) -> Result<ComposedOutboundOutput> {
        self.run_structured_compose(ctx, call_id, events).await
    }
}

fn build_outbound_composer_prompt(ctx: &OutboundComposeContext) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "## Destination Scope\nchat_destination=`{}` | batch_size={}\n\n",
        ctx.destination.key(),
        ctx.items.len()
    ));

    let mut batch_source_ids = std::collections::BTreeSet::new();
    for item in &ctx.items {
        for mid in &item.source_message_ids {
            let trimmed = mid.trim();
            if !trimmed.is_empty() {
                batch_source_ids.insert(trimmed.to_string());
            }
        }
    }

    if !ctx.history_tail.is_empty() {
        let triggering_users: Vec<&StoredMessage> = if !batch_source_ids.is_empty() {
            ctx.history_tail
                .iter()
                .filter(|m| m.sender == Sender::User && batch_source_ids.contains(m.id.as_str()))
                .collect()
        } else {
            Vec::new()
        };
        let recent_assistant: Vec<&StoredMessage> = ctx
            .history_tail
            .iter()
            .filter(|m| m.sender != Sender::User)
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        if !triggering_users.is_empty() {
            prompt.push_str("## Triggering User Message(s) For This Batch (ONLY answer these)\n");
            for m in triggering_users {
                let reply_tag = m
                    .reply_context_prompt_tag()
                    .map(|tag| format!(" {tag}"))
                    .unwrap_or_default();
                prompt.push_str(&format!(
                    "- [user u{}{reply_tag}] {}\n",
                    m.seq,
                    m.content.trim()
                ));
            }
            prompt.push('\n');
        } else {
            prompt.push_str(
                "## Triggering User Message(s) For This Batch\n\
                 (none — async/background update; do NOT answer newer unrelated user questions in chat)\n\n",
            );
        }

        if !recent_assistant.is_empty() {
            prompt.push_str(
                "## Recently Sent Assistant Messages (Already Delivered In Chat — DO NOT REPEAT)\n",
            );
            for m in recent_assistant {
                let snippet: String = m.content.trim().chars().take(480).collect();
                prompt.push_str(&format!("- [assistant a{}] {snippet}\n", m.seq));
            }
            prompt.push('\n');
        }
    }

    if !ctx.scoped_project_goals.is_empty() {
        prompt.push_str("## Current Goal Context (ONLY projects referenced in this batch)\n");
        for (pid, pname, goal) in &ctx.scoped_project_goals {
            match goal {
                Some(g) => prompt.push_str(&format!("- {pname} (`{pid}`): current goal = \"{g}\"\n")),
                None => prompt.push_str(&format!("- {pname} (`{pid}`)\n")),
            }
        }
        prompt.push('\n');
    }

    prompt.push_str(&format!(
        "## Structured Agent Updates To Compose ({} item(s))\n",
        ctx.items.len()
    ));
    for (idx, item) in ctx.items.iter().enumerate() {
        prompt.push_str(&format!(
            "{}. [{}] source=`{}`",
            idx + 1,
            item.kind.as_str(),
            item.source_component
        ));
        if let Some(pid) = &item.project_id {
            prompt.push_str(&format!(" project=`{pid}`"));
        }
        if item.requires_reply {
            prompt.push_str(" requires_reply=true");
        }
        prompt.push_str(&format!(
            " source_scope_completed={}",
            item.facts.scope_completed
        ));
        prompt.push('\n');

        if !item.facts.is_empty() {
            if let Some(sub) = &item.facts.subject {
                prompt.push_str(&format!("   subject: {}\n", sub.trim()));
            }
            if let Some(b) = &item.facts.blocker {
                prompt.push_str(&format!("   blocker: {}\n", b.trim()));
            }
            for f in &item.facts.facts {
                if !f.trim().is_empty() {
                    prompt.push_str(&format!("   fact: {}\n", f.trim()));
                }
            }
            if let Some(q) = &item.facts.question {
                prompt.push_str(&format!("   question: {}\n", q.trim()));
            }
            if !item.facts.choices.is_empty() {
                prompt.push_str(&format!("   choices: {}\n", item.facts.choices.join(" | ")));
            }
            for w in &item.attached_widgets {
                match w {
                    ChatWidget::QuestionPrompt(qp) => {
                        prompt.push_str(&format!(
                            "   attached_question_card: \"{}\" ({} question(s) rendered interactively below)\n",
                            qp.title,
                            qp.questions.len()
                        ));
                    }
                    ChatWidget::ArtifactGallery(gallery) => {
                        let kinds = gallery
                            .artifacts
                            .iter()
                            .map(|a| format!("{}:{}", a.artifact_kind, a.title))
                            .collect::<Vec<_>>()
                            .join(", ");
                        prompt.push_str(&format!(
                            "   attached_artifact_gallery: \"{}\" ({} media artifact(s) rendered interactively below with inline video/image preview and Save/Pin controls: [{}])\n",
                            gallery.title,
                            gallery.artifacts.len(),
                            kinds
                        ));
                    }
                    _ => {}
                }
            }
        } else if !item.content.trim().is_empty() {
            // Untrusted raw note from legacy/uninstructed caller — must be rewritten cleanly.
            prompt.push_str(&format!("   unstructured_note: {}\n", item.content.trim()));
        }
        prompt.push('\n');
    }

    prompt.push_str("## App-Verified Receipt Anchors\n");
    if ctx.verified_anchors.is_empty() {
        prompt.push_str("NONE — do NOT attach any receipt widget; return `\"receipts\": []`.\n\n");
    } else {
        for anchor in &ctx.verified_anchors {
            prompt.push_str(&format!(
                "- anchor_id=`{}` | project=\"{}\" (`{}`) | verified_status=`{}` | verified_next_step=\"{}\" | is_update={}",
                anchor.anchor_id,
                anchor.project_name,
                anchor.project_id,
                anchor.status.as_str(),
                anchor.next_step,
                anchor.supersedes_key.is_some()
            ));
            if let Some(prev) = &anchor.prior_goal {
                prompt.push_str(&format!(" | prior_goal=\"{prev}\""));
            }
            if !anchor.verified_items.is_empty() {
                let tasks: Vec<String> = anchor
                    .verified_items
                    .iter()
                    .map(|it| format!("(\"{}\", {})", it.title, it.status.as_str()))
                    .collect();
                prompt.push_str(&format!(" | tasks=[{}]", tasks.join(", ")));
            }
            prompt.push('\n');
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "Return strict JSON `{ \"text\": ..., \"receipts\": [...], \"suppress\": false }`: preserve each source/project attribution and all blockers/questions without repeating already-delivered assistant messages, answering untriggered user questions, leaking internal IDs, or implying uncompleted work is finished.",
    );
    prompt
}

/// Private capability sink owned EXCLUSIVELY by [`OutboundChatBus`] so no other component
/// in `anvil-categorizer` can append `Sender::Assistant` messages directly to `HistoryStore`.
struct BusChatDeliverySink {
    history: Arc<dyn HistoryStore>,
}

impl BusChatDeliverySink {
    fn new(history: Arc<dyn HistoryStore>) -> Self {
        Self { history }
    }

    async fn recent_for_destination(
        &self,
        destination: &OutboundDestination,
        limit: usize,
    ) -> Vec<StoredMessage> {
        let dest_key = destination.key();
        self.history
            .recent_for_destination(&dest_key, limit)
            .await
            .unwrap_or_default()
    }

    async fn deliver_assistant_message(
        &self,
        destination: &OutboundDestination,
        content: String,
        widgets: &[ChatWidget],
        ledger_entries: &[ReceiptLedgerEntry],
        requires_reply: bool,
        asking_project_id: Option<&str>,
        pm_questions: &[PmQuestionProvenance],
    ) -> std::result::Result<StoredMessage, anvil_messages::MessageError> {
        let mut msg = InboundMessage::new(Sender::Assistant, content)
            .with_metadata("destination", serde_json::json!(destination.key()));
        if requires_reply {
            msg = msg.with_metadata("requires_reply", serde_json::json!(true));
        }
        if let Some(pid) = asking_project_id.map(str::trim).filter(|s| !s.is_empty()) {
            msg = msg.with_metadata("asking_project_id", serde_json::json!(pid));
        }
        if !pm_questions.is_empty()
            && let Ok(val) = serde_json::to_value(pm_questions)
        {
            msg = msg.with_metadata("pm_questions", val);
        }
        if !widgets.is_empty()
            && let Ok(val) = serde_json::to_value(widgets)
        {
            msg = msg.with_metadata("widgets", val);
        }
        if !ledger_entries.is_empty()
            && let Ok(val) = serde_json::to_value(ledger_entries)
        {
            msg = msg.with_metadata("receipt_ledger", val);
        }
        self.history.append(msg).await
    }
}

enum OutboundCommand {
    Publish(OutboundItem),
    Flush(oneshot::Sender<Vec<OutboundDelivery>>),
    Shutdown(oneshot::Sender<Vec<OutboundDelivery>>),
}

/// Shared Outbound Chat Bus & Output Bus AI Factory — the SOLE delivery path for assistant Chat updates:
/// - Every compatible batch (1 item or 2+ items) goes through ONE low-latency Output Bus composer call.
/// - Zero solo passthrough or fast-path shortcuts.
/// - Strictly isolates unrelated [`OutboundDestination`] chats in batching, history, and dedup.
/// - On composer timeout or failure, ONLY the bus synthesizes a sanitized fallback from verified
///   metadata & structured [`OutboundFacts`] — NEVER forwarding raw agent prose (`item.content`).
/// - Never feeds delivered output back into `MessageIngress` / `BurstHandle` / `Categorizer`.
#[derive(Clone)]
pub struct OutboundChatBus {
    tx: mpsc::UnboundedSender<OutboundCommand>,
    events: broadcast::Sender<OutboundBusEvent>,
    config: OutboundBatchConfig,
    composer_model: Option<String>,
}

impl OutboundChatBus {
    pub fn spawn(
        history: Arc<dyn HistoryStore>,
        composer: Option<Arc<dyn OutboundComposer>>,
        config: OutboundBatchConfig,
    ) -> Result<Self> {
        Self::spawn_with_verifier(history, composer, None, config)
    }

    pub fn spawn_with_verifier(
        history: Arc<dyn HistoryStore>,
        composer: Option<Arc<dyn OutboundComposer>>,
        verifier: Option<Arc<dyn StackReceiptVerifier>>,
        config: OutboundBatchConfig,
    ) -> Result<Self> {
        config.validate()?;
        let composer_model = composer
            .as_ref()
            .and_then(|c| c.model_name())
            .map(str::to_string);
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(256);
        let events_bg = events.clone();
        let sink = BusChatDeliverySink::new(history);

        tokio::spawn(run_outbound_bus_loop(
            sink,
            composer,
            verifier,
            config,
            rx,
            events_bg,
        ));

        Ok(Self {
            tx,
            events,
            config,
            composer_model,
        })
    }

    pub fn config(&self) -> OutboundBatchConfig {
        self.config
    }

    pub fn composer_model_name(&self) -> Option<&str> {
        self.composer_model.as_deref()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OutboundBusEvent> {
        self.events.subscribe()
    }

    /// Non-blocking publish onto the shared bus (returns its unique item ID immediately).
    pub async fn publish(&self, item: OutboundItem) -> Result<String> {
        if item.content.trim().is_empty() && item.facts.is_empty() {
            return Err(CategorizerError::Outbound(
                "outbound item must provide structured facts or non-empty content".to_string(),
            ));
        }
        let id = item.id.clone();
        self.tx
            .send(OutboundCommand::Publish(item))
            .map_err(|_| CategorizerError::Outbound("outbound chat bus is closed".into()))?;
        Ok(id)
    }

    /// Immediately flush any queued outbound items and return all resulting deliveries.
    pub async fn flush_now(&self) -> Vec<OutboundDelivery> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(OutboundCommand::Flush(reply_tx)).is_err() {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }

    /// Flush remaining queued items and stop the bus loop cleanly.
    pub async fn shutdown(&self) -> Vec<OutboundDelivery> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(OutboundCommand::Shutdown(reply_tx)).is_err() {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }
}

#[async_trait]
impl OutboundPublisher for OutboundChatBus {
    async fn publish(&self, item: OutboundItem) -> Result<String> {
        OutboundChatBus::publish(self, item).await
    }
}

/// Partition pending items into compatible groups preserving arrival order.
/// Unrelated destinations (`LocalChat` vs `Chat("other")`) NEVER share a group.
fn partition_compatible_groups(items: Vec<OutboundItem>) -> Vec<Vec<OutboundItem>> {
    let mut groups: Vec<Vec<OutboundItem>> = Vec::new();
    for item in items {
        if let Some(existing) = groups
            .iter_mut()
            .find(|g| g.first().is_some_and(|head| head.is_compatible_with(&item)))
        {
            existing.push(item);
        } else {
            groups.push(vec![item]);
        }
    }
    groups
}

async fn run_outbound_bus_loop(
    sink: BusChatDeliverySink,
    composer: Option<Arc<dyn OutboundComposer>>,
    verifier: Option<Arc<dyn StackReceiptVerifier>>,
    config: OutboundBatchConfig,
    mut rx: mpsc::UnboundedReceiver<OutboundCommand>,
    events: broadcast::Sender<OutboundBusEvent>,
) {
    let mut pending: Vec<OutboundItem> = Vec::new();
    let mut quiet_deadline: Option<tokio::time::Instant> = None;
    let mut max_deadline: Option<tokio::time::Instant> = None;

    let quiet_dur = Duration::from_millis(config.quiet_window_ms);
    let max_dur = Duration::from_millis(config.max_window_ms);

    loop {
        if pending.is_empty() {
            match rx.recv().await {
                Some(OutboundCommand::Publish(item)) => {
                    let now = tokio::time::Instant::now();
                    let batchable = item.batchable;
                    pending.push(item.clone());
                    let _ = events.send(OutboundBusEvent::ItemQueued {
                        item,
                        pending_count: pending.len(),
                        quiet_window_ms: config.quiet_window_ms,
                        max_window_ms: config.max_window_ms,
                    });
                    if pending.len() >= config.max_items || !batchable || quiet_dur.is_zero() {
                        let batch = std::mem::take(&mut pending);
                        quiet_deadline = None;
                        max_deadline = None;
                        let _ = deliver_pending(
                            &sink,
                            composer.as_deref(),
                            verifier.as_deref(),
                            config,
                            &events,
                            batch,
                        )
                        .await;
                    } else {
                        quiet_deadline = Some(now + quiet_dur);
                        max_deadline = Some(now + max_dur);
                    }
                }
                Some(OutboundCommand::Flush(reply)) => {
                    let _ = reply.send(Vec::new());
                }
                Some(OutboundCommand::Shutdown(reply)) => {
                    let _ = reply.send(Vec::new());
                    break;
                }
                None => break,
            }
            continue;
        }

        let deadline = match (quiet_deadline, max_deadline) {
            (Some(q), Some(m)) if m < q => m,
            (Some(q), _) => q,
            (None, Some(m)) => m,
            (None, None) => tokio::time::Instant::now(),
        };

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                let batch = std::mem::take(&mut pending);
                quiet_deadline = None;
                max_deadline = None;
                let _ = deliver_pending(
                    &sink,
                    composer.as_deref(),
                    verifier.as_deref(),
                    config,
                    &events,
                    batch,
                ).await;
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(OutboundCommand::Publish(item)) => {
                        let now = tokio::time::Instant::now();
                        pending.push(item.clone());
                        let _ = events.send(OutboundBusEvent::ItemQueued {
                            item,
                            pending_count: pending.len(),
                            quiet_window_ms: config.quiet_window_ms,
                            max_window_ms: config.max_window_ms,
                        });
                        if pending.len() >= config.max_items {
                            let batch = std::mem::take(&mut pending);
                            quiet_deadline = None;
                            max_deadline = None;
                            let _ = deliver_pending(
                                &sink,
                                composer.as_deref(),
                                verifier.as_deref(),
                                config,
                                &events,
                                batch,
                            ).await;
                        } else {
                            quiet_deadline = Some(now + quiet_dur);
                        }
                    }
                    Some(OutboundCommand::Flush(reply)) => {
                        let batch = std::mem::take(&mut pending);
                        quiet_deadline = None;
                        max_deadline = None;
                        let delivered = deliver_pending(
                            &sink,
                            composer.as_deref(),
                            verifier.as_deref(),
                            config,
                            &events,
                            batch,
                        ).await;
                        let _ = reply.send(delivered);
                    }
                    Some(OutboundCommand::Shutdown(reply)) => {
                        let batch = std::mem::take(&mut pending);
                        let delivered = deliver_pending(
                            &sink,
                            composer.as_deref(),
                            verifier.as_deref(),
                            config,
                            &events,
                            batch,
                        ).await;
                        let _ = reply.send(delivered);
                        break;
                    }
                    None => {
                        let batch = std::mem::take(&mut pending);
                        let _ = deliver_pending(
                            &sink,
                            composer.as_deref(),
                            verifier.as_deref(),
                            config,
                            &events,
                            batch,
                        ).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn deliver_pending(
    sink: &BusChatDeliverySink,
    composer: Option<&dyn OutboundComposer>,
    verifier: Option<&dyn StackReceiptVerifier>,
    config: OutboundBatchConfig,
    events: &broadcast::Sender<OutboundBusEvent>,
    items: Vec<OutboundItem>,
) -> Vec<OutboundDelivery> {
    if items.is_empty() {
        return Vec::new();
    }

    let groups = partition_compatible_groups(items);
    let mut out = Vec::new();

    for group in groups {
        let batch_id = format!("out-batch-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let destination = group
            .first()
            .map(|i| i.destination.clone())
            .unwrap_or_default();
        let earliest_created = group
            .iter()
            .map(|i| i.created_at)
            .min()
            .unwrap_or_else(Utc::now);
        let flush_started = Instant::now();
        let queue_wait_ms = Utc::now()
            .signed_duration_since(earliest_created)
            .num_milliseconds()
            .max(0) as u64;

        // 1. Read strictly same-destination chat tail & receipt ledger (never mixes unrelated chats).
        let verify_started = Instant::now();
        let same_dest_history = sink.recent_for_destination(&destination, 12).await;
        let prior_ledger = extract_receipt_ledger(&same_dest_history);

        // 2. Fold stack receipt hints per project and verify live against `ProjectRegistry`.
        let (verified_anchors, skipped_exact_dup_completions) =
            build_verified_anchors_with_dup_info(&group, &destination, verifier, &prior_ledger)
                .await;
        // AA-007: If EVERY item in this batch is an already-delivered completion result (matched
        // exactly in this destination's receipt ledger, e.g. after reconnect/failover replay) and
        // no non-duplicate questions/blockers/results remain, suppress duplicate prose too!
        let all_items_are_dup_completions = skipped_exact_dup_completions > 0
            && verified_anchors.is_empty()
            && group.iter().all(|item| {
                item.kind == OutboundKind::Result
                    && !item.requires_reply
                    && item
                        .receipt_hint
                        .as_ref()
                        .is_some_and(|h| h.action == ReceiptActionKind::Completed)
            });
        if all_items_are_dup_completions {
            continue;
        }
        let scoped_project_goals =
            build_scoped_project_goals(&group, verifier, &prior_ledger, &verified_anchors).await;
        let verify_ms = verify_started.elapsed().as_millis() as u64;

        // 3. MANDATORY Output Bus composer path for EVERY compatible batch (1 or N items).
        //    No solo passthrough or fast-path shortcuts exist.
        if let Some(delivery) = run_composer_and_deliver(
            sink,
            composer,
            config,
            events,
            batch_id,
            destination,
            group,
            same_dest_history,
            scoped_project_goals,
            verified_anchors,
            queue_wait_ms,
            verify_ms,
            flush_started,
        )
        .await
        {
            out.push(delivery);
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
async fn run_composer_and_deliver(
    sink: &BusChatDeliverySink,
    composer: Option<&dyn OutboundComposer>,
    config: OutboundBatchConfig,
    events: &broadcast::Sender<OutboundBusEvent>,
    batch_id: String,
    destination: OutboundDestination,
    group: Vec<OutboundItem>,
    same_dest_history: Vec<StoredMessage>,
    scoped_project_goals: Vec<(String, String, Option<String>)>,
    verified_anchors: Vec<VerifiedReceiptAnchor>,
    queue_wait_ms: u64,
    verify_ms: u64,
    flush_started: Instant,
) -> Option<OutboundDelivery> {
    let call_id = format!("compose-{batch_id}");
    let configured_model = composer.and_then(|c| c.resolved_model_name());
    let anchors_offered = verified_anchors.len();

    let _ = events.send(OutboundBusEvent::ComposeStarted {
        batch_id: batch_id.clone(),
        call_id: call_id.clone(),
        model: configured_model.clone(),
        items: group.clone(),
    });

    let ctx = OutboundComposeContext {
        destination: destination.clone(),
        items: group.clone(),
        history_tail: same_dest_history,
        scoped_project_goals: scoped_project_goals.clone(),
        verified_anchors: verified_anchors.clone(),
    };

    let any_requires_reply = group.iter().any(|i| i.requires_reply);
    let can_suppress = !any_requires_reply
        && verified_anchors.is_empty()
        && group.iter().all(|i| {
            i.attached_widgets.is_empty()
                && !matches!(i.kind, OutboundKind::Blocker | OutboundKind::Question)
        });

    let model_started = Instant::now();
    let timeout_dur = Duration::from_millis(config.compose_timeout_ms.max(1));
    let compose_res: std::result::Result<ComposedOutboundOutput, (bool, String)> = match composer {
        Some(c) => match tokio::time::timeout(
            timeout_dur,
            c.compose_structured_with_events(&ctx, &call_id, Some(events)),
        )
        .await
        {
            Ok(Ok(out)) if out.suppress && can_suppress => Ok(out),
            Ok(Ok(out)) if !out.content.trim().is_empty() => Ok(out),
            Ok(Ok(_)) => Err((false, "outbound composer returned empty content".to_string())),
            Ok(Err(e)) => Err((false, e.to_string())),
            Err(_) => Err((
                true,
                format!(
                    "outbound composer timed out after {}ms",
                    config.compose_timeout_ms
                ),
            )),
        },
        None => Err((false, "no outbound composer LLM configured".to_string())),
    };
    let model_ms = model_started.elapsed().as_millis() as u64;

    let (asking_project_id, pm_questions) = extract_pm_question_provenance(&group);
    let unique_project = {
        let first_pid = group.first().and_then(|i| i.project_id.clone());
        if first_pid.is_some() && group.iter().all(|i| i.project_id == first_pid) {
            first_pid
        } else {
            None
        }
    };
    let burst_id = group.iter().find_map(|i| i.burst_id.clone());
    let lane = if group.len() == 1 {
        group[0].lane.clone()
    } else if any_requires_reply {
        "bus_clarify".to_string()
    } else {
        "bus".to_string()
    };

    match compose_res {
        Ok(composed) => {
            let actual_model = composed.model.or(configured_model);
            let cached_input_tokens = composed.cached_input_tokens.min(composed.input_tokens);
            record_outbound_batch_cached_tokens(&batch_id, cached_input_tokens);
            if composed.suppress && can_suppress {
                let _ = events.send(OutboundBusEvent::ComposeCompleted {
                    batch_id: batch_id.clone(),
                    call_id: call_id.clone(),
                    model: actual_model,
                    input_tokens: composed.input_tokens,
                    output_tokens: composed.output_tokens,
                    cached_input_tokens,
                    item_count: group.len(),
                    output_preview: "[suppressed redundant outbound batch]".to_string(),
                });
                return None;
            }
            let content = composed.content.trim().to_string();
            let (mut widgets, ledger_entries, anchors_rejected) =
                validate_and_assemble_widgets(&verified_anchors, &composed.receipt_drafts);
            for item in &group {
                for w in &item.attached_widgets {
                    widgets.push(w.clone());
                }
            }

            let _ = events.send(OutboundBusEvent::ComposeCompleted {
                batch_id: batch_id.clone(),
                call_id: call_id.clone(),
                model: actual_model.clone(),
                input_tokens: composed.input_tokens,
                output_tokens: composed.output_tokens,
                cached_input_tokens,
                item_count: group.len(),
                output_preview: content.clone(),
            });

            let stored = sink
                .deliver_assistant_message(
                    &destination,
                    content,
                    &widgets,
                    &ledger_entries,
                    any_requires_reply,
                    asking_project_id.as_deref(),
                    &pm_questions,
                )
                .await
                .ok()?;

            let requires_reply_preserved =
                !any_requires_reply || contains_actionable_ask(&stored.content);
            let telemetry = OutboundDeliveryTelemetry {
                queue_wait_ms,
                verify_ms,
                model_ms,
                end_to_end_ms: queue_wait_ms + flush_started.elapsed().as_millis() as u64,
                fast_path_downgraded: false,
                downgrade_reason: None,
                anchors_offered,
                anchors_rejected,
                widgets_emitted: widgets.len(),
                requires_reply_preserved,
            };

            let delivery = OutboundDelivery {
                batch_id,
                mode: OutboundDeliveryMode::Composed,
                items: group,
                composed: true,
                fallback_used: false,
                fallback_error: None,
                model: actual_model,
                input_tokens: composed.input_tokens,
                output_tokens: composed.output_tokens,
                cached_input_tokens,
                message_id: stored.id.to_string(),
                seq: stored.seq,
                lane,
                project_id: unique_project,
                burst_id,
                destination,
                content: stored.content,
                widgets,
                telemetry,
            };
            let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
            Some(delivery)
        }
        Err((timed_out, err)) => {
            let _ = events.send(OutboundBusEvent::ComposeFailed {
                batch_id: batch_id.clone(),
                call_id,
                model: configured_model,
                error: err.clone(),
                item_count: group.len(),
            });

            let mode = if timed_out {
                OutboundDeliveryMode::TimeoutFallback
            } else {
                OutboundDeliveryMode::ComposerFallback
            };

            // HARD INVARIANT: On composer failure, ONLY the bus synthesizes a sanitized fallback
            // strictly from app-verified project/stack anchors & sanitized structured `OutboundFacts`.
            // Raw agent prose (`item.content`) is NEVER forwarded to Chat!
            let fallback_content = build_verified_fallback_text(
                &group,
                &verified_anchors,
                &scoped_project_goals,
            );
            let (mut fallback_widgets, fallback_ledger) =
                synthesize_completion_widgets(&verified_anchors);
            for item in &group {
                for w in &item.attached_widgets {
                    fallback_widgets.push(w.clone());
                }
            }
            let stored = sink
                .deliver_assistant_message(
                    &destination,
                    fallback_content,
                    &fallback_widgets,
                    &fallback_ledger,
                    any_requires_reply,
                    asking_project_id.as_deref(),
                    &pm_questions,
                )
                .await
                .ok()?;

            let requires_reply_preserved =
                !any_requires_reply || contains_actionable_ask(&stored.content);
            let telemetry = OutboundDeliveryTelemetry {
                queue_wait_ms,
                verify_ms,
                model_ms,
                end_to_end_ms: queue_wait_ms + flush_started.elapsed().as_millis() as u64,
                fast_path_downgraded: false,
                downgrade_reason: None,
                anchors_offered,
                anchors_rejected: 0,
                widgets_emitted: fallback_widgets.len(),
                requires_reply_preserved,
            };

            let delivery = OutboundDelivery {
                batch_id,
                mode,
                items: group,
                composed: false,
                fallback_used: true,
                fallback_error: Some(err),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                message_id: stored.id.to_string(),
                seq: stored.seq,
                lane,
                project_id: unique_project,
                burst_id,
                destination,
                content: stored.content,
                widgets: fallback_widgets,
                telemetry,
            };
            let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
            Some(delivery)
        }
    }
}

/// Extract deterministic PM-sent question provenance from a flush batch of [`OutboundItem`]s.
///
/// Returns `(unambiguous_asking_project_id, pm_questions)`:
/// - `pm_questions` contains every `requires_reply == true` item in `group` that carries a
///   `project_id` (sent by that project's PM via `publish_update` or scheduled `AskProjectQuestion`).
/// - `unambiguous_asking_project_id` is `Some(pid)` ONLY when every `requires_reply == true` item
///   in `group` belongs to that single `pid` (never stamped when two projects or a non-project
///   clarifier asked in the same batch).
fn extract_pm_question_provenance(
    group: &[OutboundItem],
) -> (Option<String>, Vec<PmQuestionProvenance>) {
    let reply_items: Vec<&OutboundItem> = group.iter().filter(|i| i.requires_reply).collect();
    if reply_items.is_empty() {
        return (None, Vec::new());
    }
    let mut pm_questions = Vec::new();
    for item in &reply_items {
        let Some(pid) = item
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let question = item
            .facts
            .question
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.facts
                    .blocker
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| item.content.trim())
            .to_string();
        let context_summary = item
            .facts
            .question_context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let parts: Vec<&str> = item
                    .facts
                    .facts
                    .iter()
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.is_empty() {
                    item.facts
                        .subject
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                } else {
                    Some(parts.join(" · "))
                }
            });
        let mut choices = item.facts.choices.clone();
        let mut question_id = item.facts.question_id.clone();
        for w in &item.attached_widgets {
            if let ChatWidget::QuestionPrompt(qp) = w {
                if question_id.is_none() {
                    question_id = Some(qp.prompt_id.clone());
                }
                if choices.is_empty()
                    && let Some(first_q) = qp.questions.first()
                {
                    choices = first_q.options.iter().map(|o| o.label.clone()).collect();
                }
            }
        }
        pm_questions.push(PmQuestionProvenance {
            project_id: pid.to_string(),
            source: item.source_component.clone(),
            lane: item.lane.clone(),
            title: item.title.clone(),
            question,
            context_summary,
            choices,
            question_id,
        });
    }

    let first_pid = reply_items
        .first()
        .and_then(|i| i.project_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let unambiguous = match first_pid {
        Some(pid)
            if reply_items.iter().all(|i| {
                i.project_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|p| p.eq_ignore_ascii_case(pid))
            }) =>
        {
            Some(pid.to_string())
        }
        _ => None,
    };
    (unambiguous, pm_questions)
}

/// Bus-only deterministic fallback synthesizer.
///
/// Builds sanitized, source-attributed plain text EXCLUSIVELY from:
/// 1. App-verified project names & verified [`VerifiedReceiptAnchor`] statuses/next steps
/// 2. Sanitized structured [`OutboundFacts`] fields (`subject`, `facts`, `blocker`, `question`, `choices`)
///
/// Raw untrusted `item.content` prose is NEVER read or forwarded here.
fn build_verified_fallback_text(
    group: &[OutboundItem],
    verified_anchors: &[VerifiedReceiptAnchor],
    scoped_project_goals: &[(String, String, Option<String>)],
) -> String {
    let project_names: HashMap<&str, &str> = scoped_project_goals
        .iter()
        .map(|(pid, pname, _)| (pid.as_str(), pname.as_str()))
        .collect();
    let mut anchors_by_project: HashMap<&str, &VerifiedReceiptAnchor> = HashMap::new();
    for a in verified_anchors {
        anchors_by_project.insert(a.project_id.as_str(), a);
    }

    let mut sections: Vec<String> = Vec::with_capacity(group.len() + 1);
    for item in group {
        let project_label = item.project_id.as_deref().map(|pid| {
            project_names
                .get(pid)
                .copied()
                .unwrap_or(pid)
                .to_string()
        });
        let anchor_note = item
            .project_id
            .as_deref()
            .and_then(|pid| anchors_by_project.remove(pid))
            .map(|a| {
                format!(
                    "{} ({})",
                    a.status.display_label(),
                    a.next_step
                )
            });

        let mut lines: Vec<String> = Vec::new();
        let header = match (&project_label, item.kind) {
            (Some(name), OutboundKind::Blocker) => format!("**{name}** (blocker):"),
            (Some(name), OutboundKind::Question) => format!("**{name}** (needs reply):"),
            (Some(name), _) => format!("**{name}**:"),
            (None, OutboundKind::Question) => "**Clarification needed:**".to_string(),
            (None, OutboundKind::Blocker) => "**Blocker:**".to_string(),
            (None, _) => "**Update:**".to_string(),
        };

        let mut detail_parts: Vec<String> = Vec::new();
        if let Some(sub) = item
            .facts
            .subject
            .as_deref()
            .map(|s| sanitize_plain_text(s, 100))
            .filter(|s| !s.is_empty())
        {
            detail_parts.push(sub);
        }
        if let Some(b) = item
            .facts
            .blocker
            .as_deref()
            .map(|s| sanitize_plain_text(s, 420))
            .filter(|s| !s.is_empty())
        {
            detail_parts.push(format!("Blocked: {b}."));
        }
        for raw_fact in &item.facts.facts {
            let clean = sanitize_plain_text(raw_fact, 420);
            if !clean.is_empty() {
                detail_parts.push(clean);
            }
        }
        if let Some(status_line) = anchor_note {
            detail_parts.push(format!("Status: {status_line}."));
        }
        if let Some(q) = item
            .facts
            .question
            .as_deref()
            .map(|s| sanitize_plain_text(s, 240))
            .filter(|s| !s.is_empty())
        {
            detail_parts.push(q);
        } else if item.kind == OutboundKind::Blocker
            && item.requires_reply
            && !detail_parts.iter().any(|part| contains_actionable_ask(part))
        {
            detail_parts.push("How would you like to proceed?".to_string());
        }
        if !item.facts.choices.is_empty() {
            let clean_choices: Vec<String> = item
                .facts
                .choices
                .iter()
                .map(|c| sanitize_plain_text(c, 80))
                .filter(|c| !c.is_empty())
                .collect();
            if !clean_choices.is_empty() {
                detail_parts.push(format!("Options: {}.", clean_choices.join(" / ")));
            }
        }

        if detail_parts.is_empty() {
            // Item carried no structured facts and no verified stack anchor — never forward raw `item.content`!
            if item.requires_reply {
                detail_parts.push(format!(
                    "Reported a {} that needs your input (formatted details temporarily unavailable while the reply composer recovers—please reply or retry).",
                    item.kind.human_label()
                ));
            } else {
                detail_parts.push(format!(
                    "Reported a {} (formatted summary temporarily unavailable while the reply composer recovers).",
                    item.kind.human_label()
                ));
            }
        }

        lines.push(format!("{header} {}", detail_parts.join(" ")));
        sections.push(lines.join("\n"));
    }

    // Include any verified anchors that didn't match an individual item's project_id directly.
    for (_, anchor) in anchors_by_project {
        sections.push(format!(
            "**{}**: {} ({}).",
            anchor.project_name,
            anchor.status.display_label(),
            anchor.next_step
        ));
    }

    sections.join("\n\n")
}

async fn build_verified_anchors_with_dup_info(
    group: &[OutboundItem],
    destination: &OutboundDestination,
    verifier: Option<&dyn StackReceiptVerifier>,
    prior_ledger: &[ReceiptLedgerEntry],
) -> (Vec<VerifiedReceiptAnchor>, usize) {
    let Some(verifier) = verifier else {
        return (Vec::new(), 0);
    };

    // Fold all StackReceiptHints in this batch by `(project_id, is_completed)` so multi-clause /
    // multi-work-item bursts produce at most ONE open-queue anchor and ONE completion anchor per project.
    let mut folded: BTreeMap<(String, bool), (Vec<String>, ReceiptActionKind, Option<String>)> =
        BTreeMap::new();
    for item in group {
        let Some(hint) = &item.receipt_hint else {
            continue;
        };
        let pid = hint.project_id.trim();
        if pid.is_empty() || hint.work_ids.is_empty() {
            continue;
        }
        let is_completed = hint.action == ReceiptActionKind::Completed;
        let entry = folded
            .entry((pid.to_string(), is_completed))
            .or_insert_with(|| (Vec::new(), hint.action, item.burst_id.clone()));
        entry.0.extend(hint.work_ids.iter().cloned());
        if !is_completed && hint.action == ReceiptActionKind::Enqueued {
            entry.1 = ReceiptActionKind::Enqueued;
        }
        if entry.2.is_none() {
            entry.2 = item.burst_id.clone();
        }
    }

    let mut anchors = Vec::new();
    let mut skipped_exact_dup_completions = 0usize;
    for (idx, ((project_id, is_completed), (work_ids, action, burst_id))) in
        folded.into_iter().enumerate()
    {
        let hint = StackReceiptHint {
            project_id: project_id.clone(),
            work_ids,
            action,
        };
        let Some(verified) = verifier.verify_receipt_hint(&hint).await else {
            continue;
        };

        // Dedup against recent receipt ledger in this exact destination:
        let exact_dup = prior_ledger.iter().any(|prev| {
            prev.project_id == verified.project_id
                && prev.stack_revision == verified.stack_revision
                && prev.work_ids == verified.verified_open_work_ids
                && prev.status.is_none_or(|st| st == verified.status)
        });
        if exact_dup {
            if is_completed {
                skipped_exact_dup_completions += 1;
            }
            continue;
        }

        let overlapping_prior = prior_ledger.iter().rev().find(|prev| {
            prev.project_id == verified.project_id
                && prev
                    .work_ids
                    .iter()
                    .any(|wid| verified.verified_open_work_ids.contains(wid))
        });

        let (status, supersedes_key, prior_goal) = match overlapping_prior {
            Some(prev) => (
                if verified.status == QueueReceiptStatus::Completed {
                    QueueReceiptStatus::Completed
                } else {
                    QueueReceiptStatus::Updated
                },
                Some(prev.receipt_key.clone()),
                Some(prev.goal.clone()),
            ),
            None => (verified.status, None, None),
        };

        let key_basis = burst_id
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| verified.verified_open_work_ids.join("+"));
        let status_suffix = if is_completed { ":done" } else { "" };
        let receipt_key = format!(
            "{}:{}:{}:r{}{}",
            destination.key(),
            verified.project_id,
            key_basis,
            verified.stack_revision,
            status_suffix
        );

        // AA-015: Also harvest verbatim, untruncated `Warning:`, `Caveat:`, `Limitation:`, and
        // `Dependency:` advisories from the originating OutboundItem prose for this project so
        // important technical caveats emitted by the PM/builder are never lost or truncated.
        let mut merged_warnings = verified.warnings;
        let mut merged_dep_issues = verified.dependency_issues;
        let mut merged_caveats = verified.technical_caveats;
        for item in group {
            let matches_project = item
                .project_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|p| p == verified.project_id)
                || item
                    .receipt_hint
                    .as_ref()
                    .is_some_and(|h| h.project_id.trim() == verified.project_id);
            if !matches_project {
                continue;
            }
            for raw_line in item.content.lines() {
                let line = raw_line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
                if line.is_empty() {
                    continue;
                }
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("caveat:")
                    || lower.starts_with("limitation:")
                    || lower.starts_with("trade-off:")
                    || lower.starts_with("tradeoff:")
                    || lower.starts_with("durability:")
                {
                    if !merged_caveats.iter().any(|c| c == line) {
                        merged_caveats.push(line.to_string());
                    }
                } else if lower.starts_with("warning:") || lower.starts_with("warn:") {
                    if !merged_warnings.iter().any(|w| w == line) {
                        merged_warnings.push(line.to_string());
                    }
                } else if lower.starts_with("dependency:")
                    || lower.starts_with("missing dependency:")
                    || lower.contains("yanked")
                {
                    if !merged_dep_issues.iter().any(|d| d == line) {
                        merged_dep_issues.push(line.to_string());
                    }
                }
            }
        }

        anchors.push(VerifiedReceiptAnchor {
            anchor_id: format!("rcpt_{idx}"),
            destination: destination.clone(),
            receipt_key,
            supersedes_key,
            prior_goal,
            project_id: verified.project_id,
            project_name: verified.project_name,
            status,
            next_step: verified.next_step,
            stack_revision: verified.stack_revision,
            verified_work_ids: verified.verified_open_work_ids,
            active_work_item_id: verified.active_work_item_id,
            verified_items: verified.verified_items,
            executing_node: verified.executing_node,
            project_remaining_active: verified.project_remaining_active,
            project_remaining_queued: verified.project_remaining_queued,
            cluster_remaining_active: verified.cluster_remaining_active,
            cluster_remaining_queued: verified.cluster_remaining_queued,
            cluster_active_projects: verified.cluster_active_projects,
            warnings: merged_warnings,
            dependency_issues: merged_dep_issues,
            technical_caveats: merged_caveats,
            files_modified: verified.files_modified,
            verification_evidence: verified.verification_evidence,
            artifact_paths: verified.artifact_paths,
        });
    }

    (anchors, skipped_exact_dup_completions)
}

async fn build_scoped_project_goals(
    group: &[OutboundItem],
    verifier: Option<&dyn StackReceiptVerifier>,
    prior_ledger: &[ReceiptLedgerEntry],
    anchors: &[VerifiedReceiptAnchor],
) -> Vec<(String, String, Option<String>)> {
    let mut touched_projects: BTreeSet<String> = BTreeSet::new();
    for item in group {
        if let Some(pid) = item
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            touched_projects.insert(pid.to_string());
        }
    }
    for a in anchors {
        touched_projects.insert(a.project_id.clone());
    }

    let mut out = Vec::new();
    for pid in touched_projects {
        let recent_goal = prior_ledger
            .iter()
            .rev()
            .find(|e| e.project_id == pid)
            .map(|e| e.goal.clone());
        if let Some(a) = anchors.iter().find(|a| a.project_id == pid) {
            out.push((
                pid,
                a.project_name.clone(),
                recent_goal.or(a.prior_goal.clone()),
            ));
            continue;
        }
        if let Some(v) = verifier
            && let Some((pname, active_goal)) = v.project_goal_context(&pid).await
        {
            out.push((pid, pname, recent_goal.or(active_goal)));
        } else {
            out.push((pid.clone(), pid, recent_goal));
        }
    }
    out
}

fn validate_and_assemble_widgets(
    anchors: &[VerifiedReceiptAnchor],
    drafts: &[StrictReceiptDraft],
) -> (Vec<ChatWidget>, Vec<ReceiptLedgerEntry>, usize) {
    let mut by_id: HashMap<&str, &VerifiedReceiptAnchor> = HashMap::new();
    for a in anchors {
        by_id.insert(a.anchor_id.as_str(), a);
    }

    let mut seen_anchors: BTreeSet<String> = BTreeSet::new();
    let mut widgets = Vec::new();
    let mut ledger = Vec::new();
    let mut rejected = 0usize;

    for draft in drafts {
        let aid = draft.anchor_id.trim();
        let Some(anchor) = by_id.get(aid) else {
            rejected += 1;
            continue;
        };
        if !seen_anchors.insert(aid.to_string()) {
            rejected += 1;
            continue;
        }

        let goal = sanitize_plain_text(&draft.goal, 120);
        let understood = sanitize_plain_text(&draft.understood, 480);
        if goal.is_empty() || understood.is_empty() {
            rejected += 1;
            continue;
        }

        ledger.push(ReceiptLedgerEntry {
            receipt_key: anchor.receipt_key.clone(),
            project_id: anchor.project_id.clone(),
            goal: goal.clone(),
            work_ids: anchor.verified_work_ids.clone(),
            stack_revision: anchor.stack_revision,
            status: Some(anchor.status),
        });

        widgets.push(ChatWidget::ProjectQueueReceipt(ProjectQueueReceiptWidget {
            version: 1,
            receipt_key: anchor.receipt_key.clone(),
            supersedes_key: anchor.supersedes_key.clone(),
            project_id: anchor.project_id.clone(),
            project_name: anchor.project_name.clone(),
            status: anchor.status,
            goal,
            understood,
            next_step: anchor.next_step.clone(),
            stack_revision: anchor.stack_revision,
            items: anchor.verified_items.clone(),
            work_item_ids: anchor.verified_work_ids.clone(),
            active_work_item_id: anchor.active_work_item_id.clone(),
            executing_node: anchor.executing_node.clone(),
            project_remaining_active: anchor.project_remaining_active,
            project_remaining_queued: anchor.project_remaining_queued,
            cluster_remaining_active: anchor.cluster_remaining_active,
            cluster_remaining_queued: anchor.cluster_remaining_queued,
            cluster_active_projects: anchor.cluster_active_projects.clone(),
            warnings: anchor.warnings.clone(),
            dependency_issues: anchor.dependency_issues.clone(),
            technical_caveats: anchor.technical_caveats.clone(),
            files_modified: anchor.files_modified.clone(),
            verification_evidence: anchor.verification_evidence.clone(),
            artifact_paths: anchor.artifact_paths.clone(),
        }));
    }

    // For verified `Completed` anchors, always ensure a closed-out completion receipt is emitted
    // (using app-verified goal/titles if the composer omitted the draft) so queued cards always
    // come back completed. For non-completion anchors that the model deliberately omitted, still
    // record `prior_goal` in `receipt_ledger` so future repeats stay deduped.
    for anchor in anchors {
        if seen_anchors.contains(&anchor.anchor_id) {
            continue;
        }
        if anchor.status == QueueReceiptStatus::Completed {
            let (widget, entry) = build_verified_completion_widget(anchor);
            ledger.push(entry);
            widgets.push(widget);
        } else if let Some(prev_goal) = &anchor.prior_goal {
            ledger.push(ReceiptLedgerEntry {
                receipt_key: anchor.receipt_key.clone(),
                project_id: anchor.project_id.clone(),
                goal: prev_goal.clone(),
                work_ids: anchor.verified_work_ids.clone(),
                stack_revision: anchor.stack_revision,
                status: Some(anchor.status),
            });
        }
    }

    (widgets, ledger, rejected)
}

fn build_verified_completion_widget(
    anchor: &VerifiedReceiptAnchor,
) -> (ChatWidget, ReceiptLedgerEntry) {
    let completed_titles: Vec<&str> = anchor
        .verified_items
        .iter()
        .filter(|it| it.status == QueueReceiptStatus::Completed)
        .map(|it| it.title.as_str())
        .collect();
    let raw_goal = anchor
        .prior_goal
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            if completed_titles.len() == 1 {
                Some(completed_titles[0].to_string())
            } else if !completed_titles.is_empty() {
                Some(format!(
                    "Completed {} tasks on {}",
                    completed_titles.len(),
                    anchor.project_name
                ))
            } else {
                None
            }
        })
        .unwrap_or_else(|| format!("Completed work on {}", anchor.project_name));
    let goal = sanitize_plain_text(&raw_goal, 120);
    let node_suffix = anchor
        .executing_node
        .as_deref()
        .map(|n| format!(" on {n}"))
        .unwrap_or_default();
    let raw_understood = if completed_titles.len() == 1 {
        format!("Finished {}{node_suffix}.", completed_titles[0])
    } else if completed_titles.len() > 1 {
        format!(
            "Finished {} verified tasks on {}{node_suffix}.",
            completed_titles.len(),
            anchor.project_name
        )
    } else {
        format!("Finished requested work on {}{node_suffix}.", anchor.project_name)
    };
    let understood = sanitize_plain_text(&raw_understood, 480);

    let entry = ReceiptLedgerEntry {
        receipt_key: anchor.receipt_key.clone(),
        project_id: anchor.project_id.clone(),
        goal: goal.clone(),
        work_ids: anchor.verified_work_ids.clone(),
        stack_revision: anchor.stack_revision,
        status: Some(anchor.status),
    };
    let widget = ChatWidget::ProjectQueueReceipt(ProjectQueueReceiptWidget {
        version: 1,
        receipt_key: anchor.receipt_key.clone(),
        supersedes_key: anchor.supersedes_key.clone(),
        project_id: anchor.project_id.clone(),
        project_name: anchor.project_name.clone(),
        status: QueueReceiptStatus::Completed,
        goal,
        understood,
        next_step: anchor.next_step.clone(),
        stack_revision: anchor.stack_revision,
        items: anchor.verified_items.clone(),
        work_item_ids: anchor.verified_work_ids.clone(),
        active_work_item_id: anchor.active_work_item_id.clone(),
        executing_node: anchor.executing_node.clone(),
        project_remaining_active: anchor.project_remaining_active,
        project_remaining_queued: anchor.project_remaining_queued,
        cluster_remaining_active: anchor.cluster_remaining_active,
        cluster_remaining_queued: anchor.cluster_remaining_queued,
        cluster_active_projects: anchor.cluster_active_projects.clone(),
        warnings: anchor.warnings.clone(),
        dependency_issues: anchor.dependency_issues.clone(),
        technical_caveats: anchor.technical_caveats.clone(),
        files_modified: anchor.files_modified.clone(),
        verification_evidence: anchor.verification_evidence.clone(),
        artifact_paths: anchor.artifact_paths.clone(),
    });
    (widget, entry)
}

fn synthesize_completion_widgets(
    anchors: &[VerifiedReceiptAnchor],
) -> (Vec<ChatWidget>, Vec<ReceiptLedgerEntry>) {
    let mut widgets = Vec::new();
    let mut ledger = Vec::new();
    for anchor in anchors {
        if anchor.status == QueueReceiptStatus::Completed {
            let (w, e) = build_verified_completion_widget(anchor);
            widgets.push(w);
            ledger.push(e);
        }
    }
    (widgets, ledger)
}

fn extract_receipt_ledger(history: &[StoredMessage]) -> Vec<ReceiptLedgerEntry> {
    let mut entries = Vec::new();
    for msg in history {
        if let Some(val) = msg.metadata.get("receipt_ledger")
            && let Ok(mut parsed) = serde_json::from_value::<Vec<ReceiptLedgerEntry>>(val.clone())
        {
            entries.append(&mut parsed);
        }
    }
    entries
}

fn contains_actionable_ask(text: &str) -> bool {
    if text.contains('?') {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    [
        "should i",
        "would you",
        "could you",
        "let me know",
        "please confirm",
        "please reply",
        "reply with",
        "which ",
        "options:",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Strip ANSI escapes, HTML angle brackets, control chars, newlines, and internal `wi-N` / `lease-*` tokens.
pub fn sanitize_plain_text(raw: &str, max_chars: usize) -> String {
    let stripped_ansi = strip_ansi_escapes(raw);
    let mut clean = String::with_capacity(stripped_ansi.len());
    for ch in stripped_ansi.chars() {
        if ch == '<' || ch == '>' {
            continue;
        }
        if ch.is_control() {
            clean.push(' ');
        } else {
            clean.push(ch);
        }
    }
    let scrubbed = scrub_internal_ids(&clean);
    let collapsed = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        truncate_preserving_links(&collapsed, max_chars)
    }
}

/// Truncate `text` to roughly `max_chars` without ever slicing through the middle of a
/// markdown link (`[label](url)`) or raw `http(s)://...` URL, preserving clickable OAuth /
/// handoff URLs cleanly at word boundaries.
fn truncate_preserving_links(text: &str, max_chars: usize) -> String {
    let target = max_chars.saturating_sub(1);
    let mut byte_idx = text
        .char_indices()
        .nth(target)
        .map(|(i, _)| i)
        .unwrap_or(text.len());

    // 1. Check if `byte_idx` lands inside a markdown link `[label](url)`
    let prefix = &text[..byte_idx];
    if let Some(open_bracket) = prefix.rfind('[') {
        let after_bracket = &text[open_bracket..];
        let closed_before_cut = prefix[open_bracket..].contains("](")
            && prefix[open_bracket..].rfind(')').is_some_and(|p| {
                prefix[open_bracket..]
                    .find("](")
                    .is_some_and(|mid| p > mid)
            });
        if !closed_before_cut
            && let Some(mid) = after_bracket.find("](")
            && let Some(rel_close) = after_bracket[mid + 2..].find(')')
        {
            let link_end = open_bracket + mid + 2 + rel_close + 1;
            if link_end <= text.len() {
                let extra_chars = text[byte_idx..link_end].chars().count();
                if extra_chars <= 260 {
                    byte_idx = link_end;
                } else {
                    byte_idx = open_bracket;
                }
            }
        }
    }

    // 2. Check if `byte_idx` lands inside a raw `http://` or `https://` token
    if byte_idx < text.len() && !text[byte_idx..].starts_with(char::is_whitespace) {
        let token_start = text[..byte_idx]
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0);
        let token_end = text[byte_idx..]
            .find(char::is_whitespace)
            .map(|rel| byte_idx + rel)
            .unwrap_or(text.len());
        let token = &text[token_start..token_end];
        if token.contains("http://") || token.contains("https://") {
            let extra_chars = text[byte_idx..token_end].chars().count();
            if extra_chars <= 260 {
                byte_idx = token_end;
            } else {
                byte_idx = token_start;
            }
        } else if token_start > 0 {
            // Avoid cutting mid-word when we aren't preserving a URL.
            byte_idx = token_start;
        }
    }

    if byte_idx >= text.len() {
        return text.to_string();
    }
    let trimmed = text[..byte_idx].trim_end();
    if trimmed.is_empty() {
        let fallback: String = text.chars().take(target).collect();
        format!("{fallback}…")
    } else {
        format!("{trimmed}…")
    }
}

fn strip_ansi_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn scrub_internal_ids(s: &str) -> String {
    s.split_whitespace()
        .filter(|tok| {
            let clean =
                tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
            let lower = clean.to_ascii_lowercase();
            let is_wi = lower
                .strip_prefix("wi-")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()));
            let is_lease = lower.starts_with("lease-");
            let is_stack_rev = lower.starts_with("stack_rev");
            !(is_wi || is_lease || is_stack_rev)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}

#[cfg(test)]
mod prompt_scoping_tests {
    use super::*;
    use anvil_messages::MessageId;

    fn mk_msg(id: &str, seq: u64, sender: Sender, content: &str) -> StoredMessage {
        StoredMessage {
            id: MessageId::from(id.to_string()),
            seq,
            sender,
            content: content.to_string(),
            created_at: Utc::now(),
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn composer_prompt_scopes_triggering_user_messages_and_shows_recent_assistant_messages() {
        let history = vec![
            mk_msg("msg-58", 58, Sender::Assistant, "Earlier world-economy update."),
            mk_msg(
                "msg-59",
                59,
                Sender::User,
                "Use smaller model for research and Neon+Astra for coding.",
            ),
            mk_msg(
                "msg-60",
                60,
                Sender::User,
                "Do you have the capability to do that?",
            ),
            mk_msg(
                "msg-61",
                61,
                Sender::Assistant,
                "Updated world-economy to split research and coding.",
            ),
        ];

        // Burst 1 item strictly tied to msg-59 must NOT see newer msg-60 ("Do you have the capability?").
        let burst1_item = OutboundItem::progress_report("project:world-economy", "Updated split")
            .with_project("world-economy")
            .with_source_message_ids(["msg-59"]);

        let ctx = OutboundComposeContext {
            destination: OutboundDestination::LocalChat,
            items: vec![burst1_item],
            history_tail: history.clone(),
            scoped_project_goals: Vec::new(),
            verified_anchors: Vec::new(),
        };
        let prompt = build_outbound_composer_prompt(&ctx);
        assert!(
            prompt.contains("Use smaller model for research"),
            "triggering user msg-59 should be included:\n{prompt}"
        );
        assert!(
            !prompt.contains("Do you have the capability to do that?"),
            "unrelated newer user msg-60 must NOT leak into Burst 1's composer prompt:\n{prompt}"
        );
        assert!(
            prompt.contains("Recently Sent Assistant Messages (Already Delivered In Chat — DO NOT REPEAT)"),
            "recent assistant section should be present:\n{prompt}"
        );
        assert!(
            prompt.contains("Updated world-economy to split research and coding."),
            "recent assistant reply must be visible for delta-only dedup:\n{prompt}"
        );

        // Async/background update (empty source_message_ids) sees NO user questions at all.
        let bg_item = OutboundItem::progress_report("worker:world-economy", "Build finished")
            .with_project("world-economy");
        let bg_ctx = OutboundComposeContext {
            destination: OutboundDestination::LocalChat,
            items: vec![bg_item],
            history_tail: history,
            scoped_project_goals: Vec::new(),
            verified_anchors: Vec::new(),
        };
        let bg_prompt = build_outbound_composer_prompt(&bg_ctx);
        assert!(
            bg_prompt.contains("async/background update"),
            "background update should declare no triggering user messages:\n{bg_prompt}"
        );
        assert!(
            !bg_prompt.contains("Do you have the capability to do that?")
                && !bg_prompt.contains("Use smaller model for research"),
            "background update must not expose unrelated user messages:\n{bg_prompt}"
        );
        assert!(
            bg_prompt.contains("Updated world-economy to split research and coding."),
            "background update still sees recent assistant replies for dedup:\n{bg_prompt}"
        );
    }

    #[test]
    fn strict_outbound_compose_schema_includes_suppress_in_required() {
        let schema = strict_openai_schema::<StrictOutboundCompose>();
        let props = schema["properties"].as_object().expect("properties object");
        assert!(props.contains_key("text"));
        assert!(props.contains_key("receipts"));
        assert!(props.contains_key("suppress"));
        let required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(required.contains(&"text"));
        assert!(required.contains(&"receipts"));
        assert!(required.contains(&"suppress"));
    }
}
