use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::RwLock;

use crate::error::{MessageError, Result};
use crate::store::HistoryStore;
use crate::types::{InboundMessage, MessageId, StoredMessage};

#[derive(Default)]
struct Inner {
    next_seq: u64,
    messages: Vec<StoredMessage>,
    by_id: HashMap<MessageId, usize>,
}

/// Thread-safe in-memory [`HistoryStore`] adapter (ideal for tests and ephemeral runs).
#[derive(Clone, Default)]
pub struct InMemoryHistoryStore {
    inner: Arc<RwLock<Inner>>,
}

impl InMemoryHistoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl HistoryStore for InMemoryHistoryStore {
    async fn append(&self, message: InboundMessage) -> Result<StoredMessage> {
        let mut guard = self.inner.write().await;
        if guard.by_id.contains_key(&message.id) {
            return Err(MessageError::Store(format!(
                "duplicate message id '{}'",
                message.id
            )));
        }
        guard.next_seq += 1;
        let stored = StoredMessage {
            seq: guard.next_seq,
            id: message.id,
            sender: message.sender,
            content: message.content,
            created_at: message.created_at,
            metadata: message.metadata,
        };
        let idx = guard.messages.len();
        guard.by_id.insert(stored.id.clone(), idx);
        guard.messages.push(stored.clone());
        Ok(stored)
    }

    async fn get(&self, id: &MessageId) -> Result<Option<StoredMessage>> {
        let guard = self.inner.read().await;
        Ok(guard.by_id.get(id).map(|&idx| guard.messages[idx].clone()))
    }

    async fn recent(&self, limit: usize) -> Result<Vec<StoredMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let guard = self.inner.read().await;
        let len = guard.messages.len();
        let start = len.saturating_sub(limit);
        Ok(guard.messages[start..].to_vec())
    }

    async fn range_after(&self, after_seq: u64, limit: usize) -> Result<Vec<StoredMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let guard = self.inner.read().await;
        let out = guard
            .messages
            .iter()
            .filter(|m| m.seq > after_seq)
            .take(limit)
            .cloned()
            .collect();
        Ok(out)
    }

    async fn count(&self) -> Result<u64> {
        let guard = self.inner.read().await;
        Ok(guard.messages.len() as u64)
    }
}
