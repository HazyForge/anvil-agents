pub mod memory;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "sqlite")]
pub mod sqlite;

use async_trait::async_trait;

use crate::error::Result;
use crate::types::{ChatArchiveSearchHit, ChatStackSummary, InboundMessage, MessageId, StoredMessage};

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

    /// Return up to `limit` most recent messages across all chats ordered oldest -> newest (`seq ASC`).
    async fn recent(&self, limit: usize) -> Result<Vec<StoredMessage>>;

    /// Return up to `limit` most recent messages strictly belonging to `destination`
    /// (current chat stack), ordered oldest -> newest (`seq ASC`).
    async fn recent_for_destination(
        &self,
        destination: &str,
        limit: usize,
    ) -> Result<Vec<StoredMessage>>;

    /// Return up to `limit` messages strictly after `after_seq`, ordered oldest -> newest (`seq ASC`).
    async fn range_after(&self, after_seq: u64, limit: usize) -> Result<Vec<StoredMessage>>;

    /// Total number of raw messages stored on the history stack.
    async fn count(&self) -> Result<u64>;

    /// Bulk-restore persisted messages atomically while preserving their exact `seq` values and
    /// advancing the sequence counter past the highest restored `seq`.
    async fn bulk_restore(&self, messages: Vec<StoredMessage>) -> Result<()>;

    /// Clear all stored messages and chat stack metadata (used by `ResetRuntime` and snapshot restore).
    async fn clear_all(&self) -> Result<()>;

    /// Register (or update the title of) a persistent chat stack (`destination`) so starting a new
    /// chat immediately isolates its active stack while older chats remain queryable.
    async fn register_chat_stack(
        &self,
        destination: &str,
        title: Option<&str>,
    ) -> Result<ChatStackSummary>;

    /// List persisted chat stacks ordered most-recently-active first.
    async fn list_chat_stacks(&self, limit: usize) -> Result<Vec<ChatStackSummary>>;

    /// Search across persisted chat history using indexed full-text / substring matching,
    /// optionally scoped to one `destination_filter` or excluding the current `exclude_destination`.
    async fn search_archive(
        &self,
        query: &str,
        destination_filter: Option<&str>,
        exclude_destination: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ChatArchiveSearchHit>>;

    /// Checkpoint the write-ahead log on SQLite-backed stores (no-op for in-memory/Postgres) (`M7`).
    async fn checkpoint_wal(&self, _truncate: bool) -> Result<()> {
        Ok(())
    }
}

pub use memory::InMemoryHistoryStore;
#[cfg(feature = "postgres")]
pub use postgres::PostgresHistoryStore;
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteHistoryStore;

pub(crate) fn default_chat_title(destination: &str) -> String {
    if destination == crate::types::DEFAULT_CHAT_DESTINATION {
        "Main Chat".to_string()
    } else {
        destination.to_string()
    }
}

pub(crate) fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let compact: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let head: String = compact.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

pub(crate) fn tokenize_search_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let clean = raw.trim_matches(|c: char| c == '-' || c == '_').to_ascii_lowercase();
        if clean.len() >= 2 && !terms.contains(&clean) {
            terms.push(clean);
        }
    }
    if terms.is_empty() {
        let trimmed = query.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            terms.push(trimmed);
        }
    }
    terms
}

/// Build a compact excerpt centered around the first matching query term (max ~220 chars).
pub(crate) fn build_search_snippet(content: &str, terms: &[String], max_chars: usize) -> String {
    let compact: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = compact.chars().collect();
    if chars.len() <= max_chars {
        return compact;
    }
    let lower = compact.to_ascii_lowercase();
    let match_byte = terms
        .iter()
        .filter_map(|t| lower.find(t.as_str()))
        .min();
    let start_char = match match_byte {
        Some(b) => {
            let char_idx = compact[..b].chars().count();
            char_idx.saturating_sub(max_chars / 3)
        }
        None => 0,
    };
    let end_char = (start_char + max_chars).min(chars.len());
    let mut out = String::new();
    if start_char > 0 {
        out.push('…');
    }
    for &ch in &chars[start_char..end_char] {
        out.push(ch);
    }
    if end_char < chars.len() {
        out.push('…');
    }
    out
}
