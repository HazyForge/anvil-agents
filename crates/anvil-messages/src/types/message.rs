use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::id::MessageId;
use super::sender::Sender;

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
