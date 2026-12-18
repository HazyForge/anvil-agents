use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::RwLock;

use crate::error::{MessageError, Result};
use crate::store::{
    HistoryStore, build_search_snippet, default_chat_title, tokenize_search_terms,
    truncate_preview,
};
use crate::types::{
    ChatArchiveSearchHit, ChatStackSummary, DEFAULT_CHAT_DESTINATION, InboundMessage, MessageId,
    StoredMessage, normalize_destination,
};

#[derive(Debug, Clone)]
struct ChatStackMeta {
    title: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Default)]
struct Inner {
    next_seq: u64,
    messages: Vec<StoredMessage>,
    by_id: HashMap<MessageId, usize>,
    chat_stacks: HashMap<String, ChatStackMeta>,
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

fn summarize_chat_stack(
    destination: &str,
    meta: Option<&ChatStackMeta>,
    messages: &[StoredMessage],
) -> ChatStackSummary {
    let mut message_count = 0u64;
    let mut first_seq = 0u64;
    let mut last_seq = 0u64;
    let mut first_user_preview: Option<String> = None;
    let mut last_preview = String::new();
    let mut first_at: Option<DateTime<Utc>> = None;
    let mut last_at: Option<DateTime<Utc>> = None;

    for m in messages {
        if m.destination() != destination {
            continue;
        }
        message_count += 1;
        if first_seq == 0 {
            first_seq = m.seq;
            first_at = Some(m.created_at);
        }
        last_seq = m.seq;
        last_at = Some(m.created_at);
        last_preview = truncate_preview(&m.content, 110);
        if first_user_preview.is_none() && m.sender == crate::types::Sender::User {
            first_user_preview = Some(truncate_preview(&m.content, 56));
        }
    }

    let now = Utc::now();
    let explicit_title = meta
        .map(|m| m.title.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = explicit_title
        .or_else(|| {
            if destination == DEFAULT_CHAT_DESTINATION {
                Some("Main Chat".to_string())
            } else {
                first_user_preview
            }
        })
        .unwrap_or_else(|| default_chat_title(destination));
    let created_at = meta
        .map(|m| m.created_at)
        .or(first_at)
        .unwrap_or(now);
    let updated_at = last_at
        .into_iter()
        .chain(meta.map(|m| m.updated_at))
        .max()
        .unwrap_or(created_at);

    ChatStackSummary {
        destination: destination.to_string(),
        title,
        message_count,
        first_seq,
        last_seq,
        last_preview,
        created_at,
        updated_at,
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
        let dest = stored.destination().to_string();
        let ts = stored.created_at;
        let entry = guard.chat_stacks.entry(dest).or_insert_with(|| ChatStackMeta {
            title: String::new(),
            created_at: ts,
            updated_at: ts,
        });
        if ts > entry.updated_at {
            entry.updated_at = ts;
        }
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

    async fn recent_for_destination(
        &self,
        destination: &str,
        limit: usize,
    ) -> Result<Vec<StoredMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let dest = normalize_destination(Some(destination));
        let guard = self.inner.read().await;
        let mut matched: Vec<StoredMessage> = guard
            .messages
            .iter()
            .rev()
            .filter(|m| m.destination() == dest)
            .take(limit)
            .cloned()
            .collect();
        matched.reverse();
        Ok(matched)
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

    async fn bulk_restore(&self, mut messages: Vec<StoredMessage>) -> Result<()> {
        messages.sort_by_key(|m| m.seq);
        let mut guard = self.inner.write().await;
        for stored in messages {
            if guard.by_id.contains_key(&stored.id) {
                continue;
            }
            if stored.seq > guard.next_seq {
                guard.next_seq = stored.seq;
            }
            let dest = stored.destination().to_string();
            let ts = stored.created_at;
            let entry = guard.chat_stacks.entry(dest).or_insert_with(|| ChatStackMeta {
                title: String::new(),
                created_at: ts,
                updated_at: ts,
            });
            if ts < entry.created_at {
                entry.created_at = ts;
            }
            if ts > entry.updated_at {
                entry.updated_at = ts;
            }
            let idx = guard.messages.len();
            guard.by_id.insert(stored.id.clone(), idx);
            guard.messages.push(stored);
        }
        Ok(())
    }

    async fn clear_all(&self) -> Result<()> {
        let mut guard = self.inner.write().await;
        guard.next_seq = 0;
        guard.messages.clear();
        guard.by_id.clear();
        guard.chat_stacks.clear();
        Ok(())
    }

    async fn register_chat_stack(
        &self,
        destination: &str,
        title: Option<&str>,
    ) -> Result<ChatStackSummary> {
        let dest = normalize_destination(Some(destination));
        let clean_title = title.map(str::trim).filter(|s| !s.is_empty());
        let now = Utc::now();
        let mut guard = self.inner.write().await;
        let entry = guard.chat_stacks.entry(dest.clone()).or_insert_with(|| ChatStackMeta {
            title: clean_title.map(str::to_string).unwrap_or_default(),
            created_at: now,
            updated_at: now,
        });
        if let Some(t) = clean_title {
            entry.title = t.to_string();
        }
        entry.updated_at = now;
        let meta_clone = entry.clone();
        Ok(summarize_chat_stack(&dest, Some(&meta_clone), &guard.messages))
    }

    async fn list_chat_stacks(&self, limit: usize) -> Result<Vec<ChatStackSummary>> {
        let guard = self.inner.read().await;
        let mut keys: Vec<String> = guard.chat_stacks.keys().cloned().collect();
        for m in &guard.messages {
            let d = m.destination().to_string();
            if !keys.contains(&d) {
                keys.push(d);
            }
        }
        if !keys.iter().any(|k| k == DEFAULT_CHAT_DESTINATION) {
            keys.push(DEFAULT_CHAT_DESTINATION.to_string());
        }
        let mut out: Vec<ChatStackSummary> = keys
            .iter()
            .map(|dest| summarize_chat_stack(dest, guard.chat_stacks.get(dest), &guard.messages))
            .collect();
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.last_seq.cmp(&a.last_seq))
                .then_with(|| a.destination.cmp(&b.destination))
        });
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    async fn search_archive(
        &self,
        query: &str,
        destination_filter: Option<&str>,
        exclude_destination: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ChatArchiveSearchHit>> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let terms = tokenize_search_terms(q);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let q_lower = q.to_ascii_lowercase();
        let dest_filter = destination_filter.map(|d| normalize_destination(Some(d)));
        let dest_exclude = exclude_destination.map(|d| normalize_destination(Some(d)));

        let guard = self.inner.read().await;
        let mut hits: Vec<ChatArchiveSearchHit> = Vec::new();
        for m in &guard.messages {
            let dest = m.destination();
            if let Some(ref only) = dest_filter
                && dest != only
            {
                continue;
            }
            if let Some(ref excl) = dest_exclude
                && dest == excl
            {
                continue;
            }
            let lower = m.content.to_ascii_lowercase();
            let mut matched_terms = 0usize;
            let mut total_occurrences = 0usize;
            for term in &terms {
                let occ = lower.matches(term.as_str()).count();
                if occ > 0 {
                    matched_terms += 1;
                    total_occurrences += occ;
                }
            }
            if matched_terms == 0 && !lower.contains(&q_lower) {
                continue;
            }
            let phrase_bonus = if lower.contains(&q_lower) { 4.0 } else { 0.0 };
            let coverage = (matched_terms as f64) / (terms.len() as f64);
            let score = phrase_bonus + coverage * 10.0 + (total_occurrences as f64).min(8.0) * 0.5;
            hits.push(ChatArchiveSearchHit {
                seq: m.seq,
                id: m.id.clone(),
                destination: dest.to_string(),
                sender: m.sender.clone(),
                content: m.content.clone(),
                snippet: build_search_snippet(&m.content, &terms, 220),
                created_at: m.created_at,
                score,
            });
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.seq.cmp(&a.seq))
        });
        hits.truncate(limit);
        Ok(hits)
    }
}
