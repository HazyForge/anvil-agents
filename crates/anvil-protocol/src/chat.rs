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
}

/// Structured chat widget carried on outbound deliveries for mobile/TUI/desktop rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "widget", rename_all = "snake_case")]
pub enum ChatWidgetDto {
    QueueReceipt(ChatReceiptDto),
    GoalDispatchNotice(GoalDispatchNoticeDto),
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
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub resolved: bool,
}

/// Lightweight real-time chat indicator for mobile/TUI clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ChatActivityState {
    Idle,
    Buffering { count: usize },
    Thinking { summary: String },
    Composing,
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
