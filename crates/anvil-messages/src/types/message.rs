use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::id::MessageId;
use super::sender::Sender;

/// Default chat stack destination identifier for the primary chat stream.
pub const DEFAULT_CHAT_DESTINATION: &str = "local_chat";

/// Normalize an optional chat destination/stack ID, defaulting empty/missing values to `"local_chat"`.
pub fn normalize_destination(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CHAT_DESTINATION)
        .to_string()
}

/// Compact metadata summary of one persisted chat stack (`destination`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatStackSummary {
    pub destination: String,
    pub title: String,
    pub message_count: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub last_preview: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One ranked search hit from the persisted global chat archive (`history_messages`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatArchiveSearchHit {
    pub seq: u64,
    pub id: MessageId,
    pub destination: String,
    pub sender: Sender,
    pub content: String,
    pub snippet: String,
    pub created_at: DateTime<Utc>,
    pub score: f64,
}

/// Unpersisted message entering the ingress boundary before being committed to `HistoryStore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundMessage {
    pub id: MessageId,
    pub sender: Sender,
    /// Raw verbatim message content (never rewritten on storage).
    pub content: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl InboundMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Sender::User, content)
    }

    pub fn new(sender: Sender, content: impl Into<String>) -> Self {
        Self {
            id: MessageId::generate(),
            sender,
            content: content.into(),
            created_at: Utc::now(),
            metadata: BTreeMap::new(),
        }
    }

    pub fn with_id(mut self, id: impl Into<MessageId>) -> Self {
        self.id = id.into();
        self
    }

    pub fn with_timestamp(mut self, created_at: DateTime<Utc>) -> Self {
        self.created_at = created_at;
        self
    }

    pub fn with_metadata(mut self, key: impl Into<String>, value: Value) -> Self {
        self.metadata.insert(key.into(), value);
        self
    }

    /// Chat stack destination key for this inbound message (defaults to `"local_chat"`).
    pub fn destination(&self) -> &str {
        self.metadata
            .get("destination")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_CHAT_DESTINATION)
    }
}

/// Durably persisted message on the `history stack`, carrying a strictly monotonic `seq`.
///
/// Only `HistoryStore::append` constructs a `StoredMessage` (or loads one from storage),
/// guaranteeing at the type level that messages entering a burst crate have already been
/// written to the durable history stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub seq: u64,
    pub id: MessageId,
    pub sender: Sender,
    /// Raw verbatim text exactly as received.
    pub content: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl StoredMessage {
    /// Chat stack destination key for this persisted message (defaults to `"local_chat"`).
    pub fn destination(&self) -> &str {
        self.metadata
            .get("destination")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_CHAT_DESTINATION)
    }
}
