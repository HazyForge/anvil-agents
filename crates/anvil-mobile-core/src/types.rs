//! Canonical mobile chat data model shared across UniFFI (`native` -> SwiftUI/Kotlin)
//! and WASM (`wasm` -> local React iOS simulator).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error surface returned across the UniFFI boundary to Swift/Kotlin callers.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Error))]
pub enum MobileClientError {
    #[error("invalid input: {message}")]
    InvalidInput { message: String },
    #[error("unauthorized: {message}")]
    Unauthorized { message: String },
    #[error("network error: {message}")]
    Network { message: String },
    #[error("protocol error: {message}")]
    Protocol { message: String },
}

/// High-level connection lifecycle state displayed by the thin visual shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileConnectionPhase {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    AuthFailed,
}

/// Live chat activity indicator mirrored from the Leader (even when connected to a Follower).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileChatActivity {
    Idle,
    Buffering { count: u32 },
    Thinking { summary: String },
    Composing,
    Failed { stage: String, summary: String },
}

/// Delivery status for user-authored chat messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileDeliveryState {
    Sending,
    Sent,
    Failed { reason: String },
}

/// Sender role for message alignment and styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "native", derive(uniffi::Enum))]
pub enum MobileSenderKind {
    User,
    Assistant,
    System,
}

/// One row inside an inline project queue receipt card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileReceiptItem {
    pub title: String,
    pub status: String,
}

/// Structured, read-only inline project queue receipt attached to an assistant reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileQueueReceipt {
    pub receipt_key: String,
    pub supersedes_key: Option<String>,
    pub project_id: String,
    pub project_name: String,
    pub goal: String,
    pub understood: String,
    pub status: String,
    pub next_step: Option<String>,
    pub stack_revision: u64,
    pub items: Vec<MobileReceiptItem>,
}

/// One selectable option inside a structured interactive question card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileQuestionOption {
    pub label: String,
    pub description: Option<String>,
    pub recommended: bool,
}

/// One structured question inside a [`MobileQuestionPrompt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileStructuredQuestion {
    pub id: String,
    pub header: Option<String>,
    pub question: String,
    pub options: Vec<MobileQuestionOption>,
    pub multi_select: bool,
    pub allow_other: bool,
    pub is_secret: bool,
}

/// User- or PM-submitted answer for one question inside a [`MobileQuestionPrompt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileQuestionAnswer {
    pub question_id: String,
    pub selected: Vec<String>,
    pub other_text: Option<String>,
}

/// Inline interactive single-choice / multi-choice / multi-question card attached to an assistant message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileQuestionPrompt {
    pub prompt_id: String,
    /// `"anvil_agent"` or `"builder_harness"`.
    pub source: String,
    pub title: String,
    pub summary: Option<String>,
    pub project_id: Option<String>,
    pub harness: Option<String>,
    pub worker_id: Option<String>,
    pub thread_id: Option<String>,
    pub destination: Option<String>,
    pub questions: Vec<MobileStructuredQuestion>,
    /// `"pending"`, `"answered"`, `"answered_by_pm"`, `"dismissed"`, or `"expired"`.
    pub status: String,
    pub answers: Vec<MobileQuestionAnswer>,
    pub resolved_by: Option<String>,
    pub created_at_epoch_ms: i64,
    pub resolved_at_epoch_ms: Option<i64>,
    /// Present when this card is a per-change / per-conflict `docs/PRODUCT_SPEC.md` proposal.
    #[serde(default)]
    pub product_spec_change: Option<crate::product_spec::MobileProductSpecChange>,
}

/// One media/file item inside an interactive [`MobileArtifactGallery`] attached to a chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileArtifactItem {
    pub artifact_id: String,
    pub project_id: String,
    pub title: String,
    pub caption: Option<String>,
    pub artifact_kind: String,
    pub mime_type: String,
    pub url: String,
    pub size_bytes: u64,
    pub source_kind: String,
    pub retention: String,
    pub expires_at: Option<String>,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub viewed_at: Option<String>,
    #[serde(default)]
    pub view_count: u64,
}

/// Interactive media gallery card attached to an assistant message so mobile clients can play
/// videos, preview images, and mark artifacts read upon opening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileArtifactGallery {
    pub project_id: String,
    pub title: String,
    pub summary: Option<String>,
    pub artifacts: Vec<MobileArtifactItem>,
}

/// One unified item in the mobile chat timeline (durable daemon message or optimistic local send).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileChatMessage {
    pub id: String,
    pub seq: u64,
    pub sender_kind: MobileSenderKind,
    pub sender_label: String,
    pub content: String,
    pub project_id: Option<String>,
    pub lane: Option<String>,
    pub receipts: Vec<MobileQueueReceipt>,
    #[serde(default)]
    pub question_prompts: Vec<MobileQuestionPrompt>,
    #[serde(default)]
    pub artifact_galleries: Vec<MobileArtifactGallery>,
    pub requires_reply: bool,
    pub delivery_state: MobileDeliveryState,
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub processing_error: Option<String>,
    #[serde(default)]
    pub failed_stage: Option<String>,
    #[serde(default)]
    pub actionable_hint: Option<String>,
    #[serde(default)]
    pub retryable: bool,
    pub created_at_epoch_ms: i64,
}

/// Unresolved actionable question or blocker awaiting a user tap/reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobilePendingReply {
    pub message_id: String,
    pub seq: u64,
    pub project_id: Option<String>,
    pub kind: String,
    pub title: Option<String>,
    pub content: String,
    pub question: Option<String>,
    pub choices: Vec<String>,
    #[serde(default)]
    pub question_prompt: Option<MobileQuestionPrompt>,
    pub created_at_epoch_ms: i64,
}

/// Cluster & daemon topology summary so the mobile header clearly reflects Follower -> Leader routing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileClusterSummary {
    pub target_url: String,
    pub node_id: String,
    pub node_label: String,
    pub role: String,
    pub term: u64,
    pub leader_id: Option<String>,
    pub leader_label: Option<String>,
    pub leader_addr: Option<String>,
    pub head_seq: u64,
    pub llm_provider: String,
    pub llm_model: String,
    pub llm_configured: bool,
    pub mesh_provider: String,
    pub mesh_online: bool,
    pub online_peer_count: u32,
}

/// Paired device credentials returned once after claiming a pairing code.
/// The thin SwiftUI shell persists these in iOS Keychain and passes them back to `connect()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileCredentials {
    pub base_url: String,
    pub bearer_token: String,
    pub device_id: String,
    pub device_label: String,
}

/// One cluster machine available to host/build project workspaces (e.g. `ubuntu-wsl`, `archlinux`, `mac-studio`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileWorkerHost {
    pub node_id: String,
    pub label: String,
    pub role: String,
    pub online: bool,
    pub is_self: bool,
    pub os: String,
    pub environment: String,
    pub capabilities: Vec<String>,
    pub platform_badge: String,
    pub harnesses: Vec<String>,
}

/// Event-log synchronization progress surfaced while paginated replay or gap recovery is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileSyncProgress {
    pub replayed_count: u64,
    pub total_to_replay: u64,
    pub last_replayed_seq: u64,
    pub is_syncing: bool,
}

/// Complete, immutable UI snapshot pushed from Rust to SwiftUI (or WASM React simulator) on every state change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileChatSnapshot {
    pub connection_phase: MobileConnectionPhase,
    pub server_url: String,
    pub destination: String,
    pub device_label: Option<String>,
    #[serde(default)]
    pub active_profile_id: String,
    #[serde(default)]
    pub active_profile_name: String,
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default)]
    pub draft_text: String,
    pub cluster: Option<MobileClusterSummary>,
    pub available_workers: Vec<MobileWorkerHost>,
    pub selected_worker: Option<String>,
    pub activity: MobileChatActivity,
    #[serde(default)]
    pub sync_progress: Option<MobileSyncProgress>,
    pub messages: Vec<MobileChatMessage>,
    pub pending_replies: Vec<MobilePendingReply>,
    #[serde(default)]
    pub execution_inbox: Option<MobileExecutionInbox>,
    #[serde(default)]
    pub push_status: Option<MobilePushStatus>,
    pub has_more_history: bool,
    pub is_loading_history: bool,
    pub last_error: Option<String>,
}

/// Callback implemented by the thin SwiftUI/Kotlin shell to receive immutable state snapshots.
#[cfg(feature = "native")]
#[uniffi::export(callback_interface)]
pub trait MobileChatObserver: Send + Sync {
    fn on_state_changed(&self, snapshot: MobileChatSnapshot);
}

/// Anchor linking a mobile in-chat Aside conversation to a specific message, question card,
/// inbox entry, conflict, or general chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileChatAsideAnchor {
    pub kind: String,
    pub message_id: Option<String>,
    pub prompt_id: Option<String>,
    pub entry_id: Option<String>,
    pub project_id: Option<String>,
    pub title: Option<String>,
    pub excerpt: Option<String>,
}

/// One user or advisor turn inside a persisted mobile Chat Aside thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileChatAsideTurn {
    pub turn_id: String,
    pub role: String,
    pub content: String,
    pub inspected_sources: Vec<String>,
    pub model: Option<String>,
    pub duration_ms: Option<u64>,
    pub created_at_ms: i64,
}

/// Persisted cross-device in-chat Aside thread returned to SwiftUI/Kotlin clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileChatAsideThread {
    pub thread_id: String,
    pub destination: String,
    pub anchor: MobileChatAsideAnchor,
    pub turns: Vec<MobileChatAsideTurn>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// One executable action button on an Execution Inbox card (payload stays opaque JSON for Rust).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxAction {
    pub kind: String,
    pub label: String,
    /// `"primary"`, `"danger"`, or `"secondary"`.
    pub style: String,
    pub payload_json: String,
}

/// One member inside a Steward-bundled Execution Inbox card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxBundleMember {
    pub id: String,
    pub title: String,
    pub summary: String,
}

/// Operator-friendly plain-English brief attached to a mobile Reels inbox card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxOperatorBrief {
    pub headline: String,
    pub what_was_done: String,
    pub why_it_matters: String,
    pub results: Vec<String>,
    pub risks: Vec<String>,
    /// `"informational"`, `"review_recommended"`, or `"decision_required"`.
    pub attention_level: String,
    pub attention_label: String,
    pub attention_reason: String,
    pub whats_next: Option<String>,
    pub technical_details: Option<String>,
    pub generated_by: String,
}

/// One actionable Execution Inbox entry pre-shaped for mobile Reels swipe triage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxEntry {
    pub id: String,
    pub category: String,
    pub category_label: String,
    pub severity: String,
    pub title: String,
    pub summary: String,
    pub detail: Option<String>,
    pub project_id: Option<String>,
    pub work_item_id: Option<String>,
    pub created_at_epoch_ms: i64,
    pub curation_note: Option<String>,
    pub operator_brief: Option<MobileInboxOperatorBrief>,
    pub bundled_count: u32,
    pub superseded_count: u32,
    pub bundle_members: Vec<MobileInboxBundleMember>,
    pub actions: Vec<MobileInboxAction>,
    pub question_prompt: Option<MobileQuestionPrompt>,
    pub pending_reply: Option<MobilePendingReply>,
    pub discuss_target_entity_id: String,
    pub discuss_target_label: String,
    pub supports_direct_discuss: bool,
    pub can_reopen_work: bool,
    pub fingerprint: Option<String>,
}

/// One Steward-curated (hidden/merged/snoozed) inbox record that the operator can restore in 1 tap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxCuratedEntry {
    pub entry_id: String,
    pub decision_kind: String,
    pub title: String,
    pub reason: String,
    pub law_id: Option<String>,
}

/// Concise status summary for the LLM Inbox Steward shown inside mobile Reels Inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileInboxStewardStatus {
    pub enabled: bool,
    pub running: bool,
    pub active_model: Option<String>,
    pub last_summary: Option<String>,
    pub active_curations_count: u32,
}

/// Curated Execution Inbox snapshot pushed to SwiftUI/Kotlin clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileExecutionInbox {
    pub total_count: u32,
    pub critical_count: u32,
    pub entries: Vec<MobileInboxEntry>,
    pub curated_entries: Vec<MobileInboxCuratedEntry>,
    pub steward_status: Option<MobileInboxStewardStatus>,
    pub generated_at_epoch_ms: i64,
}

/// Per-device push notification preferences mirrored across UniFFI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobilePushPreferences {
    pub enabled: bool,
    pub categories: Vec<String>,
    pub min_severity: String,
    pub include_chat_messages: bool,
}

/// Combined daemon APNs status + calling device push registration state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobilePushStatus {
    pub apns_configured: bool,
    pub apns_environment: String,
    pub bundle_id: String,
    pub registered_on_daemon: bool,
    pub token_suffix: Option<String>,
    pub last_pushed_at_epoch_ms: Option<i64>,
    pub last_error: Option<String>,
    pub preferences: MobilePushPreferences,
}

/// Response from direct inter-agent Discuss on a Question Card / Inbox Reel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "native", derive(uniffi::Record))]
pub struct MobileDiscussReply {
    pub target_entity_id: String,
    pub target_label: String,
    pub response_text: String,
    pub status: String,
}
