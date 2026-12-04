use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anvil_messages::{HistoryStore, InboundMessage, Sender, StoredMessage};
use anvil_projects::{LeaseState, ProjectId, ProjectRegistry};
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
use crate::ports::SpeakerOutput;
use crate::types::strict_openai_schema;

/// Current version of the shared Output Bus user-facing guidance housed with this factory.
///
/// Bumping this version immediately invalidates any producer's cached fast-path stamp so
/// messages degrade safely into the instant cleanup pass until the producer updates.
pub const OUTBOUND_GUIDANCE_VERSION: &str = "outbound-guide/v1";

/// Versioned shared guidance housed with the Output Bus AI factory and injected into eligible
/// producers' static system prompts—strictly separate from per-chat history.
pub const OUTBOUND_SHARED_GUIDANCE: &str = r#"Shared Output Bus Guidance (outbound-guide/v1):
- Write directly to the end user in clear, natural, concise plain language.
- NEVER surface internal work item IDs (`wi-1`, `wi-2`), lease IDs (`lease-...`), `stack_rev`, or worker/harness names (`codex`, `pi`, `claude`) unless the user explicitly asked for them.
- Preserve every blocker, error condition, and actionable user question clearly with an explicit ask (`?`).
- Never claim work is queued unless a project stack actually accepted it; keep clarification turns honest that nothing is queued yet.
- Never invent outcomes, completed tests, or state changes not present in the source facts."#;

const OUTBOUND_COMPOSER_PROMPT: &str = r#"You are Anvil Agents' Output Bus AI Factory Composer.
Your job is fast, faithful user-facing relay into local Chat—combining or cleaning up typed outbound updates and deciding when an inline Project Queue Receipt widget adds value.

Rules:
1. ALWAYS produce a standalone readable `text` field (plain text / light Markdown, no raw tables) so non-widget surfaces, text fallback mode, and chat history stay completely clear.
2. NEVER mention internal work item IDs (`wi-1`, `wi-2`), lease IDs (`lease-...`), `stack_rev`, raw file/line tracebacks, or coding harness/worker names unless the user explicitly asked for them.
3. Group internal work items under the user's real goal. Do not fabricate completed work, passing tests, or queue states.
4. Preserve EVERY distinct blocker, failure reason, and actionable question the user needs to answer—never bury or soften a question.
5. Inline `receipts` decision:
   - You may ONLY emit a receipt referencing an `anchor_id` explicitly provided under `App-Verified Receipt Anchors` below.
   - If NO anchors are provided (e.g., independent worker progress/blocker updates, Q&A, or clarifications), ALWAYS return `"receipts": []`.
   - When an anchor IS provided and confirms a newly queued / active / waiting goal, emit ONE crisp receipt for that `anchor_id` (short `goal` title <= 72 chars + 1-sentence `understood` summary <= 160 chars) and keep `text` concise (1 natural lead-in sentence so it complements rather than duplicates the card).
   - For minor steering/amendment updates (`is_update=true`) where a card would add clutter, prefer plain text with `"receipts": []` unless scope materially changed.
   - Never contradict the anchor's verified status or next step."#;

/// Runtime-only provenance stamp proving an internal producer loaded [`OUTBOUND_SHARED_GUIDANCE`]
/// into its static system prompt. Not constructible from untrusted external JSON payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboundGuidanceStamp {
    version: &'static str,
}

impl OutboundGuidanceStamp {
    pub const CURRENT: Self = Self {
        version: OUTBOUND_GUIDANCE_VERSION,
    };

    pub const fn version(self) -> &'static str {
        self.version
    }
}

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

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::ProgressReport => "PROG",
            Self::Blocker => "BLOCK",
            Self::Question => "ASK",
            Self::Result => "RES",
        }
    }
}

/// Destination for outbound delivery. Only `LocalChat` exists in this iteration,
/// but all batching, history scoping, and dedup are keyed by `OutboundDestination`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDestination {
    #[default]
    LocalChat,
}

impl OutboundDestination {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LocalChat => "local_chat",
        }
    }
}

/// What kind of committed stack mutation a producer is hinting at (verified against `ProjectRegistry` at flush time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptActionKind {
    Enqueued,
    Updated,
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
}

impl QueueReceiptStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InProgress => "in_progress",
            Self::Updated => "updated",
            Self::WaitingToStart => "waiting_to_start",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::InProgress => "In progress",
            Self::Updated => "Updated",
            Self::WaitingToStart => "Queued · waiting",
        }
    }
}

/// Validated, inert, read-only inline queue receipt rendered by Chat.
///
/// Project identity, status, next step, and stack revision are strictly app-supplied from
/// `ProjectRegistry`; only `goal` and `understood` are model-worded (and sanitized by Rust).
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
}

/// Strictly typed outbound Chat widget union (pure inert data—zero executable UI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatWidget {
    ProjectQueueReceipt(ProjectQueueReceiptWidget),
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
    /// Required readable plain-text / Markdown reply (universal text fallback).
    pub text: String,
    /// Optional inline queue receipts referencing app-provided `anchor_id`s; empty for plain text.
    pub receipts: Vec<StrictReceiptDraft>,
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
    pub is_single_cleanup: bool,
}

/// Structured output returned by an [`OutboundComposer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedOutboundOutput {
    pub content: String,
    pub receipt_drafts: Vec<StrictReceiptDraft>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Live verified stack summary returned by [`StackReceiptVerifier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProjectStackInfo {
    pub project_id: String,
    pub project_name: String,
    pub stack_revision: u64,
    pub verified_open_work_ids: Vec<String>,
    pub status: QueueReceiptStatus,
    pub next_step: String,
    pub active_goal_hint: Option<String>,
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
        let lease = self.get_active_lease(&pid).await.ok().flatten();

        let mut open_set: BTreeSet<String> = BTreeSet::new();
        if let Some(active) = &snap.stack.active {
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

        let any_active = snap
            .stack
            .active
            .as_ref()
            .is_some_and(|a| verified_open.iter().any(|id| id == a.id.as_str()));
        let lease_waiting = lease
            .as_ref()
            .is_some_and(|l| l.state == LeaseState::WaitingForUser);
        let git_missing = snap.project.properties.git_repo.is_missing();
        let paused = snap.project.properties.builder_paused;

        let (status, next_step) = if hint.action == ReceiptActionKind::Updated {
            let step = if any_active {
                "Applied to the work currently running"
            } else if paused {
                "Updated on the stack (project paused)"
            } else if git_missing {
                "Updated on the stack — needs a repo folder or scratch workspace to start"
            } else {
                "Updated on the stack for when it runs next"
            };
            (QueueReceiptStatus::Updated, step.to_string())
        } else if any_active {
            if lease_waiting {
                (
                    QueueReceiptStatus::WaitingToStart,
                    "Paused — waiting for your confirmation".to_string(),
                )
            } else {
                (
                    QueueReceiptStatus::InProgress,
                    "Working on it now".to_string(),
                )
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
            let step = match (snap.stack.active.is_some(), earliest_idx) {
                (true, 0) => "Up next once current work finishes",
                (true, _) => "Queued behind current work",
                (false, 0) => "Up next on the stack",
                (false, _) => "Queued behind earlier stack work",
            };
            (QueueReceiptStatus::Queued, step.to_string())
        };

        let active_goal_hint = snap
            .stack
            .active
            .as_ref()
            .map(|w| sanitize_plain_text(&w.title, 96));

        Some(VerifiedProjectStackInfo {
            project_id: snap.project.id.to_string(),
            project_name: snap.project.name,
            stack_revision: snap.project.stack_revision,
            verified_open_work_ids: verified_open,
            status,
            next_step,
            active_goal_hint,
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
    6000
}

/// A typed outbound item published by any Anvil component (General `Q`, `?` Lookback,
/// Project AI, Router, coding agent, or independent background worker) onto the shared bus.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    pub kind: OutboundKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    #[serde(default)]
    pub requires_reply: bool,
    #[serde(default)]
    pub destination: OutboundDestination,
    /// Whether this item may be grouped with other compatible items arriving in the same batching window.
    #[serde(default = "default_true")]
    pub batchable: bool,
    /// Runtime-stamped shared guidance version when an eligible producer loaded [`OUTBOUND_SHARED_GUIDANCE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance_version: Option<String>,
    /// Internal stack-acceptance hint verified against `ProjectRegistry` at flush time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_hint: Option<StackReceiptHint>,
    pub created_at: DateTime<Utc>,
}

impl OutboundItem {
    pub fn new(
        source_component: impl Into<String>,
        kind: OutboundKind,
        content: impl Into<String>,
    ) -> Self {
        let src = source_component.into();
        let lane = if src == "general_q" {
            "general".to_string()
        } else if src == "lookback_ai" {
            "unsure".to_string()
        } else if src.starts_with("project:") {
            "project".to_string()
        } else {
            "background".to_string()
        };
        let requires_reply = matches!(kind, OutboundKind::Question | OutboundKind::Blocker);
        Self {
            id: format!("out-{}", &Uuid::new_v4().simple().to_string()[..12]),
            source_component: src,
            lane,
            project_id: None,
            burst_id: None,
            work_id: None,
            kind,
            title: None,
            content: content.into(),
            requires_reply,
            destination: OutboundDestination::LocalChat,
            batchable: true,
            guidance_version: None,
            receipt_hint: None,
            created_at: Utc::now(),
        }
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

    pub fn with_work(mut self, work_id: impl Into<String>) -> Self {
        self.work_id = Some(work_id.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_requires_reply(mut self, requires_reply: bool) -> Self {
        self.requires_reply = requires_reply;
        self
    }

    pub fn with_batchable(mut self, batchable: bool) -> Self {
        self.batchable = batchable;
        self
    }

    /// Stamp trusted runtime guidance provenance proving the producer received [`OUTBOUND_SHARED_GUIDANCE`].
    pub fn with_guidance_stamp(mut self, stamp: OutboundGuidanceStamp) -> Self {
        self.guidance_version = Some(stamp.version().to_string());
        self
    }

    /// Attach a committed stack-mutation claim hint to be verified live against `ProjectRegistry`.
    pub fn with_receipt_hint(mut self, hint: StackReceiptHint) -> Self {
        self.receipt_hint = Some(hint);
        self
    }

    /// Two outbound items are compatible for grouping when both opt into batching
    /// and target the same destination (`LocalChat`), even across different components or kinds.
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        self.batchable && other.batchable && self.destination == other.destination
    }
}

/// How an outbound batch was delivered into local Chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboundDeliveryMode {
    /// Legacy solo passthrough (when no composer is configured or raw single cleanup is disabled).
    Passthrough,
    /// Solo guidance-stamped item passed bus validation — 0 extra LLM calls while still bus-owned.
    ValidatedFastPath,
    /// Solo raw/uninstructed, validator-downgraded, or receipt-eligible item relayed by the instant model.
    InstantCleanup,
    /// Two or more compatible items grouped and composed via one instant-model call.
    Composed,
    /// Composer call exceeded `compose_timeout_ms` — sanitized deterministic fallback delivered.
    TimeoutFallback,
    /// Composer LLM call errored or unavailable — originals delivered with deterministic sanitation.
    FallbackOriginals,
}

impl OutboundDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::ValidatedFastPath => "validated_fast_path",
            Self::InstantCleanup => "instant_cleanup",
            Self::Composed => "composed",
            Self::TimeoutFallback => "timeout_fallback",
            Self::FallbackOriginals => "fallback_originals",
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
    /// Hard wall-clock timeout for Output Bus instant-model cleanup/compose before deterministic fallback.
    #[serde(default = "default_compose_timeout_ms")]
    pub compose_timeout_ms: u64,
    /// Default raw/uninstructed solo items to an instant-model cleanup pass when a composer is configured.
    #[serde(default = "default_true")]
    pub instant_cleanup_raw_singles: bool,
}

impl Default for OutboundBatchConfig {
    fn default() -> Self {
        Self {
            quiet_window_ms: 800,
            max_window_ms: 2000,
            max_items: 6,
            compose_timeout_ms: default_compose_timeout_ms(),
            instant_cleanup_raw_singles: true,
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

/// Delivery receipt emitted when an outbound reply reaches Chat.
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
    pub message_id: String,
    pub seq: u64,
    pub lane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_id: Option<String>,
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
    /// One or more items entered the Output Bus AI factory (instant cleanup or multi-item compose).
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
        item_count: usize,
        output_preview: String,
    },
    /// Composer LLM call timed out or failed; the bus falls back to sanitized originals.
    ComposeFailed {
        batch_id: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        error: String,
        item_count: usize,
    },
    /// Outbound update persisted directly to local Chat (`HistoryStore`) without entering input ingress.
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

/// Shared publish abstraction implemented by [`OutboundChatBus`] so any Anvil component
/// (pipeline handlers, background project agents, monitors, HTTP endpoints) can publish
/// typed updates to local Chat independently of user requests finishing.
#[async_trait]
pub trait OutboundPublisher: Send + Sync {
    async fn publish(&self, item: OutboundItem) -> Result<String>;
}

/// Pluggable LLM composer invoked by the Output Bus AI factory for instant cleanup,
/// verified receipt composition, and multi-item same-chat grouping.
#[async_trait]
pub trait OutboundComposer: Send + Sync {
    /// Configured model identifier if known (`None` renders explicitly as `unknown`).
    fn model_name(&self) -> Option<&str> {
        None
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
            model: plain.model,
            input_tokens: plain.input_tokens,
            output_tokens: plain.output_tokens,
        })
    }
}

/// Real LLM-backed [`OutboundComposer`] built on bare [`harness::Harness`] + [`JsonSchemaHook`].
pub struct HarnessOutboundComposer<M: Model + Clone + 'static> {
    model: M,
    schema: serde_json::Value,
}

impl<M: Model + Clone + 'static> HarnessOutboundComposer<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            schema: strict_openai_schema::<StrictOutboundCompose>(),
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

        let system_prompt = format!("{OUTBOUND_COMPOSER_PROMPT}\n\n{OUTBOUND_SHARED_GUIDANCE}");
        let mut builder = Harness::builder(self.model.clone())
            .system_prompt(system_prompt)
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
            .or_else(|| {
                let configured = self.model.name().trim();
                if configured.is_empty() {
                    None
                } else {
                    Some(configured)
                }
            })
            .map(str::to_string);

        let raw = out.final_message.content.trim();
        let json_str = strip_markdown_json_fence(raw);
        let parsed: StrictOutboundCompose = serde_json::from_str(json_str).map_err(|e| {
            CategorizerError::Parse(format!(
                "outbound composer schema parse failed: {e}; snippet={}",
                raw.chars().take(180).collect::<String>()
            ))
        })?;

        Ok(ComposedOutboundOutput {
            content: parsed.text.trim().to_string(),
            receipt_drafts: parsed.receipts,
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
        })
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> OutboundComposer for HarnessOutboundComposer<M> {
    fn model_name(&self) -> Option<&str> {
        let name = self.model.name().trim();
        if name.is_empty() { None } else { Some(name) }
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
            is_single_cleanup: items.len() == 1,
        };
        let res = self.run_structured_compose(&ctx, "compose", None).await?;
        Ok(SpeakerOutput {
            content: res.content,
            model: res.model,
            input_tokens: res.input_tokens,
            output_tokens: res.output_tokens,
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
            is_single_cleanup: items.len() == 1,
        };
        let res = self.run_structured_compose(&ctx, call_id, events).await?;
        Ok(SpeakerOutput {
            content: res.content,
            model: res.model,
            input_tokens: res.input_tokens,
            output_tokens: res.output_tokens,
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
        "## Destination Scope\nchat_destination=`{}` | mode=`{}`\n\n",
        ctx.destination.as_str(),
        if ctx.is_single_cleanup {
            "instant_cleanup"
        } else {
            "grouped_compose"
        }
    ));

    if !ctx.history_tail.is_empty() {
        prompt.push_str("## Recent Same-Chat Context (most relevant prior turns)\n");
        for m in ctx.history_tail.iter().rev().take(4).rev() {
            prompt.push_str(&format!("- [{}] {}\n", m.sender, m.content.trim()));
        }
        prompt.push('\n');
    }

    if !ctx.scoped_project_goals.is_empty() {
        prompt.push_str("## Current Goal Context (ONLY for projects in this batch)\n");
        for (pid, pname, goal) in &ctx.scoped_project_goals {
            match goal {
                Some(g) => prompt.push_str(&format!("- {pname} (`{pid}`): current goal = \"{g}\"\n")),
                None => prompt.push_str(&format!("- {pname} (`{pid}`)\n")),
            }
        }
        prompt.push('\n');
    }

    prompt.push_str(&format!(
        "## Outbound Items To Relay ({} item(s))\n",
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
        if let Some(title) = &item.title {
            prompt.push_str(&format!(" title=\"{title}\""));
        }
        prompt.push('\n');
        prompt.push_str(item.content.trim());
        prompt.push_str("\n\n");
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
            prompt.push('\n');
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "Return strict JSON `{ \"text\": ..., \"receipts\": [...] }`: crisp, human-friendly relay with zero internal work/lease/worker IDs, preserving every blocker and user question faithfully.",
    );
    prompt
}

enum OutboundCommand {
    Publish(OutboundItem),
    Flush(oneshot::Sender<Vec<OutboundDelivery>>),
    Shutdown(oneshot::Sender<Vec<OutboundDelivery>>),
}

/// Shared Outbound Chat Bus & Output Bus AI Factory orchestrator:
/// - Owns destination partitioning, per-destination ordering, bounded batching, validation,
///   verified queue-receipt anchoring, persistence to [`HistoryStore`], and delivery events.
/// - Never blocks producers (`publish()` returns immediately via unbounded channel).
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

        tokio::spawn(run_outbound_bus_loop(
            history,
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
        if item.content.trim().is_empty() {
            return Err(CategorizerError::Outbound(
                "outbound item content must not be empty".to_string(),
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
/// All `batchable` items sharing the same destination group together; different destinations never mix.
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
    history: Arc<dyn HistoryStore>,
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
                            &history,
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
                    &history,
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
                                &history,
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
                            &history,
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
                            &history,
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
                            &history,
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

/// Deterministic bus-side validator guarding the narrow fast path.
/// A self-declared flag alone is never sufficient: provenance must match `OUTBOUND_GUIDANCE_VERSION`
/// AND content must pass leak/fidelity checks.
pub fn validate_fast_path_item(item: &OutboundItem) -> std::result::Result<(), &'static str> {
    if item.guidance_version.as_deref() != Some(OUTBOUND_GUIDANCE_VERSION) {
        return Err("uninstructed_or_stale_guidance");
    }
    if item.receipt_hint.is_some() {
        return Err("has_receipt_hint");
    }
    let text = item.content.trim();
    let char_len = text.chars().count();
    if text.is_empty() || char_len > 1400 {
        return Err("length_out_of_bounds");
    }
    if contains_internal_leak(text) {
        return Err("leaked_internal_token");
    }
    if (item.kind == OutboundKind::Question || item.requires_reply) && !contains_actionable_ask(text)
    {
        return Err("missing_actionable_ask");
    }
    Ok(())
}

async fn deliver_pending(
    history: &Arc<dyn HistoryStore>,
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

        // 1. Read same-destination chat tail & prior receipt ledger (never cross-chat).
        let verify_started = Instant::now();
        let raw_recent = history.recent(12).await.unwrap_or_default();
        let same_dest_history: Vec<StoredMessage> = raw_recent
            .into_iter()
            .filter(|m| {
                m.metadata
                    .get("destination")
                    .and_then(serde_json::Value::as_str)
                    .map(|d| d == destination.as_str())
                    .unwrap_or(destination == OutboundDestination::LocalChat)
            })
            .collect();
        let prior_ledger = extract_receipt_ledger(&same_dest_history);

        // 2. Fold stack receipt hints per project and verify live against `ProjectRegistry`.
        let verified_anchors =
            build_verified_anchors(&group, &destination, verifier, &prior_ledger).await;
        let scoped_project_goals =
            build_scoped_project_goals(&group, verifier, &prior_ledger, &verified_anchors).await;
        let verify_ms = verify_started.elapsed().as_millis() as u64;

        // 3. Decide fast path vs. instant cleanup vs. multi-item compose.
        if group.len() == 1 && verified_anchors.is_empty() {
            let item = &group[0];
            match validate_fast_path_item(item) {
                Ok(()) => {
                    let item_owned = group.into_iter().next().expect("non-empty group");
                    let telemetry = OutboundDeliveryTelemetry {
                        queue_wait_ms,
                        verify_ms,
                        model_ms: 0,
                        end_to_end_ms: queue_wait_ms + flush_started.elapsed().as_millis() as u64,
                        fast_path_downgraded: false,
                        downgrade_reason: None,
                        anchors_offered: 0,
                        anchors_rejected: 0,
                        widgets_emitted: 0,
                        requires_reply_preserved: true,
                    };
                    if let Some(d) = deliver_single_unchanged(
                        history,
                        events,
                        batch_id,
                        item_owned,
                        OutboundDeliveryMode::ValidatedFastPath,
                        false,
                        None,
                        telemetry,
                    )
                    .await
                    {
                        out.push(d);
                    }
                    continue;
                }
                Err(reason) => {
                    let had_guidance_claim = item.guidance_version.is_some();
                    if composer.is_none() || !config.instant_cleanup_raw_singles {
                        let item_owned = group.into_iter().next().expect("non-empty group");
                        let telemetry = OutboundDeliveryTelemetry {
                            queue_wait_ms,
                            verify_ms,
                            model_ms: 0,
                            end_to_end_ms: queue_wait_ms
                                + flush_started.elapsed().as_millis() as u64,
                            fast_path_downgraded: had_guidance_claim,
                            downgrade_reason: had_guidance_claim.then(|| reason.to_string()),
                            anchors_offered: 0,
                            anchors_rejected: 0,
                            widgets_emitted: 0,
                            requires_reply_preserved: true,
                        };
                        if let Some(d) = deliver_single_unchanged(
                            history,
                            events,
                            batch_id,
                            item_owned,
                            OutboundDeliveryMode::Passthrough,
                            false,
                            None,
                            telemetry,
                        )
                        .await
                        {
                            out.push(d);
                        }
                        continue;
                    }
                    // Fall through to InstantCleanup via the Output Bus AI factory!
                    let delivered = run_composer_and_deliver(
                        history,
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
                        had_guidance_claim,
                        had_guidance_claim.then(|| reason.to_string()),
                    )
                    .await;
                    out.extend(delivered);
                    continue;
                }
            }
        }

        // 2+ compatible items OR >= 1 verified receipt anchor -> invoke Output Bus AI Composer!
        let delivered = run_composer_and_deliver(
            history,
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
            false,
            None,
        )
        .await;
        out.extend(delivered);
    }

    out
}

#[allow(clippy::too_many_arguments)]
async fn run_composer_and_deliver(
    history: &Arc<dyn HistoryStore>,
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
    fast_path_downgraded: bool,
    downgrade_reason: Option<String>,
) -> Vec<OutboundDelivery> {
    let is_single_cleanup = group.len() == 1;
    let call_id = format!("compose-{batch_id}");
    let configured_model = composer.and_then(|c| c.model_name()).map(str::to_string);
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
        scoped_project_goals,
        verified_anchors: verified_anchors.clone(),
        is_single_cleanup,
    };

    let model_started = Instant::now();
    let timeout_dur = Duration::from_millis(config.compose_timeout_ms.max(1));
    let compose_res: std::result::Result<ComposedOutboundOutput, (bool, String)> = match composer {
        Some(c) => match tokio::time::timeout(
            timeout_dur,
            c.compose_structured_with_events(&ctx, &call_id, Some(events)),
        )
        .await
        {
            Ok(Ok(out)) if !out.content.trim().is_empty() => Ok(out),
            Ok(Ok(_)) => Err((false, "outbound composer returned empty content".to_string())),
            Ok(Err(e)) => Err((false, e.to_string())),
            Err(_) => Err((
                true,
                format!("outbound composer timed out after {}ms", config.compose_timeout_ms),
            )),
        },
        None => Err((false, "no outbound composer LLM configured".to_string())),
    };
    let model_ms = model_started.elapsed().as_millis() as u64;

    match compose_res {
        Ok(composed) => {
            let actual_model = composed.model.or(configured_model);
            let content = composed.content.trim().to_string();
            let (widgets, ledger_entries, anchors_rejected) =
                validate_and_assemble_widgets(&verified_anchors, &composed.receipt_drafts);

            let _ = events.send(OutboundBusEvent::ComposeCompleted {
                batch_id: batch_id.clone(),
                call_id: call_id.clone(),
                model: actual_model.clone(),
                input_tokens: composed.input_tokens,
                output_tokens: composed.output_tokens,
                item_count: group.len(),
                output_preview: content.clone(),
            });

            let mut msg = InboundMessage::new(Sender::Assistant, content)
                .with_metadata("destination", serde_json::json!(destination.as_str()));
            if !widgets.is_empty()
                && let Ok(val) = serde_json::to_value(&widgets)
            {
                msg = msg.with_metadata("widgets", val);
            }
            if !ledger_entries.is_empty()
                && let Ok(val) = serde_json::to_value(&ledger_entries)
            {
                msg = msg.with_metadata("receipt_ledger", val);
            }

            if let Ok(stored) = history.append(msg).await {
                let any_requires_reply = group.iter().any(|i| i.requires_reply);
                let requires_reply_preserved =
                    !any_requires_reply || contains_actionable_ask(&stored.content);
                let unique_project = {
                    let first_pid = group.first().and_then(|i| i.project_id.clone());
                    if first_pid.is_some() && group.iter().all(|i| i.project_id == first_pid) {
                        first_pid
                    } else {
                        None
                    }
                };
                let burst_id = group.iter().find_map(|i| i.burst_id.clone());
                let lane = if is_single_cleanup {
                    group[0].lane.clone()
                } else if any_requires_reply {
                    "bus_clarify".to_string()
                } else {
                    "bus".to_string()
                };
                let mode = if is_single_cleanup {
                    OutboundDeliveryMode::InstantCleanup
                } else {
                    OutboundDeliveryMode::Composed
                };
                let telemetry = OutboundDeliveryTelemetry {
                    queue_wait_ms,
                    verify_ms,
                    model_ms,
                    end_to_end_ms: queue_wait_ms + flush_started.elapsed().as_millis() as u64,
                    fast_path_downgraded,
                    downgrade_reason,
                    anchors_offered,
                    anchors_rejected,
                    widgets_emitted: widgets.len(),
                    requires_reply_preserved,
                };

                let delivery = OutboundDelivery {
                    batch_id,
                    mode,
                    items: group,
                    composed: !is_single_cleanup,
                    fallback_used: false,
                    fallback_error: None,
                    model: actual_model,
                    input_tokens: composed.input_tokens,
                    output_tokens: composed.output_tokens,
                    message_id: stored.id.to_string(),
                    seq: stored.seq,
                    lane,
                    project_id: unique_project,
                    burst_id,
                    content: stored.content,
                    widgets,
                    telemetry,
                };
                let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
                return vec![delivery];
            }
            Vec::new()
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
                OutboundDeliveryMode::FallbackOriginals
            };

            // Deterministic fallback: sanitize raw ANSI/control chars, preserve all blockers/questions,
            // append app-verified plain-text status note if an anchor existed, and emit widgets: [].
            let mut anchor_by_project: HashMap<&str, &VerifiedReceiptAnchor> = HashMap::new();
            for a in &verified_anchors {
                anchor_by_project.insert(a.project_id.as_str(), a);
            }

            let mut out = Vec::new();
            for (idx, mut item) in group.into_iter().enumerate() {
                let fb_batch_id = if idx == 0 {
                    format!("{batch_id}-fb{idx}")
                } else {
                    format!("{batch_id}-fb{idx}")
                };
                item.content = sanitize_fallback_text(&item.content);
                if let Some(pid) = item.project_id.as_deref()
                    && let Some(anchor) = anchor_by_project.remove(pid)
                {
                    item.content.push_str(&format!(
                        "\n\n{} — {} ({}).",
                        anchor.project_name,
                        anchor.status.display_label(),
                        anchor.next_step
                    ));
                }
                let telemetry = OutboundDeliveryTelemetry {
                    queue_wait_ms,
                    verify_ms,
                    model_ms,
                    end_to_end_ms: queue_wait_ms + flush_started.elapsed().as_millis() as u64,
                    fast_path_downgraded,
                    downgrade_reason: downgrade_reason.clone(),
                    anchors_offered,
                    anchors_rejected: 0,
                    widgets_emitted: 0,
                    requires_reply_preserved: true,
                };
                if let Some(d) = deliver_single_unchanged(
                    history,
                    events,
                    fb_batch_id,
                    item,
                    mode,
                    true,
                    Some(err.clone()),
                    telemetry,
                )
                .await
                {
                    out.push(d);
                }
            }
            out
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn deliver_single_unchanged(
    history: &Arc<dyn HistoryStore>,
    events: &broadcast::Sender<OutboundBusEvent>,
    batch_id: String,
    item: OutboundItem,
    mode: OutboundDeliveryMode,
    fallback_used: bool,
    fallback_error: Option<String>,
    telemetry: OutboundDeliveryTelemetry,
) -> Option<OutboundDelivery> {
    // Persist directly to HistoryStore (Sender::Assistant) — NEVER feed back into MessageIngress!
    let msg = InboundMessage::new(Sender::Assistant, item.content.clone())
        .with_metadata("destination", serde_json::json!(item.destination.as_str()));
    let stored = history.append(msg).await.ok()?;

    let delivery = OutboundDelivery {
        batch_id,
        mode,
        lane: item.lane.clone(),
        project_id: item.project_id.clone(),
        burst_id: item.burst_id.clone(),
        items: vec![item],
        composed: false,
        fallback_used,
        fallback_error,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
        message_id: stored.id.to_string(),
        seq: stored.seq,
        content: stored.content,
        widgets: Vec::new(),
        telemetry,
    };
    let _ = events.send(OutboundBusEvent::BatchDelivered(delivery.clone()));
    Some(delivery)
}

async fn build_verified_anchors(
    group: &[OutboundItem],
    destination: &OutboundDestination,
    verifier: Option<&dyn StackReceiptVerifier>,
    prior_ledger: &[ReceiptLedgerEntry],
) -> Vec<VerifiedReceiptAnchor> {
    let Some(verifier) = verifier else {
        return Vec::new();
    };

    // Fold all StackReceiptHints in this batch by project_id so multi-clause / multi-work-item
    // bursts for the same project ALWAYS produce at most ONE verified receipt anchor.
    let mut folded: BTreeMap<String, (Vec<String>, ReceiptActionKind, Option<String>)> =
        BTreeMap::new();
    for item in group {
        let Some(hint) = &item.receipt_hint else {
            continue;
        };
        let pid = hint.project_id.trim();
        if pid.is_empty() || hint.work_ids.is_empty() {
            continue;
        }
        let entry = folded
            .entry(pid.to_string())
            .or_insert_with(|| (Vec::new(), hint.action, item.burst_id.clone()));
        entry.0.extend(hint.work_ids.iter().cloned());
        // If any item in the batch enqueued new work, prefer `Enqueued` over `Updated`.
        if hint.action == ReceiptActionKind::Enqueued {
            entry.1 = ReceiptActionKind::Enqueued;
        }
        if entry.2.is_none() {
            entry.2 = item.burst_id.clone();
        }
    }

    let mut anchors = Vec::new();
    for (idx, (project_id, (work_ids, action, burst_id))) in folded.into_iter().enumerate() {
        let hint = StackReceiptHint {
            project_id: project_id.clone(),
            work_ids,
            action,
        };
        let Some(verified) = verifier.verify_receipt_hint(&hint).await else {
            continue;
        };

        // Dedup against recent receipt ledger in this same destination:
        // 1) Exact same (project_id, verified_work_ids, stack_revision) -> suppress duplicate!
        let exact_dup = prior_ledger.iter().any(|prev| {
            prev.project_id == verified.project_id
                && prev.stack_revision == verified.stack_revision
                && prev.work_ids == verified.verified_open_work_ids
        });
        if exact_dup {
            continue;
        }

        // 2) Overlapping open work item on same project -> mark as Updated superseding prior receipt.
        let overlapping_prior = prior_ledger.iter().rev().find(|prev| {
            prev.project_id == verified.project_id
                && prev
                    .work_ids
                    .iter()
                    .any(|wid| verified.verified_open_work_ids.contains(wid))
        });

        let (status, supersedes_key, prior_goal) = match overlapping_prior {
            Some(prev) => (
                QueueReceiptStatus::Updated,
                Some(prev.receipt_key.clone()),
                Some(prev.goal.clone()),
            ),
            None => (verified.status, None, None),
        };

        let key_basis = burst_id
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| verified.verified_open_work_ids.join("+"));
        let receipt_key = format!(
            "{}:{}:{}:r{}",
            destination.as_str(),
            verified.project_id,
            key_basis,
            verified.stack_revision
        );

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
        });
    }

    anchors
}

async fn build_scoped_project_goals(
    group: &[OutboundItem],
    verifier: Option<&dyn StackReceiptVerifier>,
    prior_ledger: &[ReceiptLedgerEntry],
    anchors: &[VerifiedReceiptAnchor],
) -> Vec<(String, String, Option<String>)> {
    let mut touched_projects: BTreeSet<String> = BTreeSet::new();
    for item in group {
        if let Some(pid) = item.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
            out.push((pid, a.project_name.clone(), recent_goal.or(a.prior_goal.clone())));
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

        let goal = sanitize_plain_text(&draft.goal, 84);
        let understood = sanitize_plain_text(&draft.understood, 180);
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
        }));
    }

    // Even if the model deliberately chose plain text (omitted an anchor), record the verified
    // anchor's work_ids in `receipt_ledger` if it had a prior goal so future repeats stay deduped.
    for anchor in anchors {
        if !seen_anchors.contains(&anchor.anchor_id)
            && let Some(prev_goal) = &anchor.prior_goal
        {
            ledger.push(ReceiptLedgerEntry {
                receipt_key: anchor.receipt_key.clone(),
                project_id: anchor.project_id.clone(),
                goal: prev_goal.clone(),
                work_ids: anchor.verified_work_ids.clone(),
                stack_revision: anchor.stack_revision,
            });
        }
    }

    (widgets, ledger, rejected)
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

/// Detect internal scheduler/worker tokens that must not bypass the Output Bus cleanup pass.
pub fn contains_internal_leak(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if text.contains('\x1b')
        || lower.contains("lease-")
        || lower.contains("stack_rev")
        || lower.contains("tool_calls")
        || lower.contains("traceback (most recent")
        || text.trim_start().starts_with('{')
    {
        return true;
    }

    // Match word-bounded `wi-<digits>` (e.g. `wi-1`, `wi-12`, `[pulsecheck/wi-2]`).
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'w'
            && bytes[i + 1] == b'i'
            && bytes[i + 2] == b'-'
            && bytes[i + 3].is_ascii_digit()
        {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            if prev_ok {
                return true;
            }
        }
        i += 1;
    }
    false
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
        "reply with",
        "which ",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Strip HTML angle brackets, control chars, newlines, and accidental `wi-N` / `lease-*` tokens.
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
        let mut s: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn sanitize_fallback_text(raw: &str) -> String {
    let stripped = strip_ansi_escapes(raw);
    let filtered: String = stripped
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    filtered.trim().to_string()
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
            let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
            let lower = clean.to_ascii_lowercase();
            let is_wi = lower
                .strip_prefix("wi-")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()));
            let is_lease = lower.starts_with("lease-");
            !(is_wi || is_lease)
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
