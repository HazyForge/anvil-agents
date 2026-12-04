pub mod memory;
#[cfg(feature = "sqlite")]
pub mod sqlite;

use async_trait::async_trait;

use crate::error::Result;
use crate::types::{InboundMessage, MessageId, StoredMessage};

/// Swappable persistence adapter for the raw `history stack`.
///
/// Every inbound message must be appended verbatim via [`Self::append`] before
/// entering downstream burst coalescing or classification.
#[async_trait]
pub trait HistoryStore: Send + Sync {
    /// Persist `message` verbatim and return a [`StoredMessage`] with a strictly monotonic `seq`.
    async fn append(&self, message: InboundMessage) -> Result<StoredMessage>;

    /// Look up a stored message by its [`MessageId`].
    async fn get(&self, id: &MessageId) -> Result<Option<StoredMessage>>;

    /// Return up to `limit` most recent messages ordered oldest -> newest (`seq ASC`).
    async fn recent(&self, limit: usize) -> Result<Vec<StoredMessage>>;

    /// Return up to `limit` messages strictly after `after_seq`, ordered oldest -> newest (`seq ASC`).
    async fn range_after(&self, after_seq: u64, limit: usize) -> Result<Vec<StoredMessage>>;

    /// Total number of raw messages stored on the history stack.
    async fn count(&self) -> Result<u64>;
}

pub use memory::InMemoryHistoryStore;
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteHistoryStore;
