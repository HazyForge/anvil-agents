use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::{BurstId, MessageId};
use super::message::StoredMessage;

/// Why a burst crate closed and flushed downstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlushReason {
    /// Quiet period elapsed since the last message in this crate.
    QuietWindow,
    /// Upper-bound burst duration reached while messages kept arriving.
    MaxWindow,
    /// Maximum message count per burst crate reached.
    MaxMessages,
    /// Caller explicitly invoked `flush_now()`.
    ManualFlush,
    /// Burst controller shut down and drained remaining messages.
    Shutdown,
}

/// A coalesced crate of one or more durably stored messages ready for downstream cutting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageBurst {
    pub id: BurstId,
    /// Ordered verbatim messages (`seq` ascending). Always non-empty.
    pub messages: Vec<StoredMessage>,
    pub flush_reason: FlushReason,
    pub started_at: DateTime<Utc>,
    pub flushed_at: DateTime<Utc>,
}

impl MessageBurst {
    pub(crate) fn from_stored(messages: Vec<StoredMessage>, flush_reason: FlushReason) -> Self {
        debug_assert!(!messages.is_empty(), "MessageBurst must be non-empty");
        let started_at = messages
            .first()
            .map(|m| m.created_at)
            .unwrap_or_else(Utc::now);
        Self {
            id: BurstId::generate(),
            messages,
            flush_reason,
            started_at,
            flushed_at: Utc::now(),
        }
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn message_ids(&self) -> Vec<MessageId> {
        self.messages.iter().map(|m| m.id.clone()).collect()
    }

    /// Inclusive `(first_seq, last_seq)` sequence span covered by this burst.
    pub fn seq_range(&self) -> Option<(u64, u64)> {
        let first = self.messages.first()?.seq;
        let last = self.messages.last()?.seq;
        Some((first, last))
    }

    /// Combined text view of the burst (`\n`-separated trimmed turns).
    /// Downstream consumers that need per-turn boundaries should inspect `self.messages`.
    pub fn coalesced_text(&self) -> String {
        self.messages
            .iter()
            .map(|m| m.content.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}
