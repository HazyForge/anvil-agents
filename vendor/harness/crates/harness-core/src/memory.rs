use async_trait::async_trait;

use crate::error::Result;
use crate::types::Message;

/// Persistence backend for multi-turn conversation sessions.
///
/// Implement this trait to back sessions with SQLite, Postgres, Redis,
/// filesystem files, or any custom storage layer.
#[async_trait]
pub trait SessionStore: Send + Sync {
    /// Load prior messages for `session_id`, or return an empty `Vec` if none exist.
    async fn load(&self, session_id: &str) -> Result<Vec<Message>>;

    /// Save the updated message history for `session_id`.
    async fn save(&self, session_id: &str, messages: &[Message]) -> Result<()>;

    /// Delete stored history for `session_id`.
    async fn clear(&self, session_id: &str) -> Result<()>;
}
