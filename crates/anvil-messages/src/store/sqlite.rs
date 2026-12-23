use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::error::{MessageError, Result};
use crate::store::{
    HistoryStore, build_search_snippet, default_chat_title, tokenize_search_terms,
    truncate_preview,
};
use crate::types::{
    ChatArchiveSearchHit, ChatStackSummary, DEFAULT_CHAT_DESTINATION, InboundMessage, MessageId,
    Sender, StoredMessage, normalize_destination,
};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS history_messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT UNIQUE NOT NULL,
    sender TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    destination TEXT NOT NULL DEFAULT 'local_chat'
);

CREATE TABLE IF NOT EXISTS chat_stacks (
    destination TEXT PRIMARY KEY,
    title TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

/// Local-first SQLite adapter implementing [`HistoryStore`] with per-chat stack indexing
/// and FTS5-accelerated global chat archive search.
#[derive(Clone)]
pub struct SqliteHistoryStore {
    conn: Arc<Mutex<Connection>>,
    fts_enabled: bool,
}

impl SqliteHistoryStore {
    /// Open or create a SQLite database file at `path` (creating parent directories if needed).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(sqlite_err)?;
        Self::init(conn)
    }

    /// Create an ephemeral in-memory SQLite history store.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        // M7: Set busy_timeout BEFORE journal_mode = WAL so concurrent openers don't fail immediately.
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;",
        )
        .map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA_SQL).map_err(sqlite_err)?;

        // Non-destructive migration for pre-existing `messages.db` files created before `destination`.
        let has_dest_col: bool = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(history_messages)")
                .map_err(sqlite_err)?;
            let names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(sqlite_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            names.iter().any(|n| n.eq_ignore_ascii_case("destination"))
        };
        if !has_dest_col {
            conn.execute(
                "ALTER TABLE history_messages ADD COLUMN destination TEXT NOT NULL DEFAULT 'local_chat'",
                [],
            )
            .map_err(sqlite_err)?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_history_messages_dest_seq
                 ON history_messages (destination, seq DESC);",
        )
        .map_err(sqlite_err)?;

        // Backfill `destination` from `metadata_json` for any legacy rows whose destination differs.
        backfill_destinations(&mut conn)?;

        // Enable SQLite FTS5 full-text search index over `history_messages.content` if compiled in.
        let fts_enabled = init_fts5_index(&conn);

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            fts_enabled,
        })
    }

    async fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| MessageError::Store("sqlite connection mutex poisoned".to_string()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| MessageError::Store(format!("sqlite worker join error: {e}")))?
    }
}

fn backfill_destinations(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite_err)?;
    let updates: Vec<(i64, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT seq, metadata_json FROM history_messages
                 WHERE destination = 'local_chat' AND metadata_json LIKE '%destination%'",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(sqlite_err)?;
        let mut out: Vec<(i64, String)> = Vec::new();
        for row in rows {
            let (seq, meta_raw) = row.map_err(sqlite_err)?;
            if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&meta_raw)
                && let Some(dest) = meta
                    .get("destination")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != DEFAULT_CHAT_DESTINATION)
            {
                out.push((seq, dest.to_string()));
            }
        }
        out
    };
    for (seq, dest) in updates {
        tx.execute(
            "UPDATE history_messages SET destination = ?1 WHERE seq = ?2",
            params![dest, seq],
        )
        .map_err(sqlite_err)?;
    }
    tx.commit().map_err(sqlite_err)?;
    Ok(())
}

fn init_fts5_index(conn: &Connection) -> bool {
    let created = conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS history_messages_fts
             USING fts5(content, content='history_messages', content_rowid='seq', tokenize='porter unicode61');",
    );
    if created.is_err() {
        return false;
    }
    // M7: For external-content FTS5 (`content='history_messages'`), `COUNT(*) FROM history_messages_fts`
    // reads the backing table instead of the FTS index; check `history_messages_fts_docsize` instead!
    let msg_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM history_messages", [], |r| r.get(0))
        .unwrap_or(0);
    let fts_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM history_messages_fts_docsize",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if msg_count > 0 && fts_count != msg_count {
        let _ = conn.execute(
            "INSERT INTO history_messages_fts(history_messages_fts) VALUES('rebuild')",
            [],
        );
    }
    true
}

fn build_fts5_match_expr(terms: &[String]) -> Option<String> {
    let safe_terms: Vec<String> = terms
        .iter()
        .filter_map(|t| {
            let cleaned: String = t
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if cleaned.len() >= 2 {
                Some(format!("\"{cleaned}\"*"))
            } else {
                None
            }
        })
        .collect();
    if safe_terms.is_empty() {
        None
    } else if safe_terms.len() == 1 {
        Some(safe_terms[0].clone())
    } else {
        // Prefer matching terms via OR so multi-word natural queries rank higher when more terms hit via BM25.
        Some(safe_terms.join(" OR "))
    }
}

#[async_trait]
impl HistoryStore for SqliteHistoryStore {
    async fn append(&self, message: InboundMessage) -> Result<StoredMessage> {
        let fts_enabled = self.fts_enabled;
        self.with_conn(move |conn| {
            let dest = message.destination().to_string();
            let metadata_json = serde_json::to_string(&message.metadata)?;
            let sender_wire = message.sender.as_str().to_string();
            let created_at_str = message.created_at.to_rfc3339();
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute(
                "INSERT INTO history_messages (id, sender, content, created_at, metadata_json, destination)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    message.id.as_str(),
                    sender_wire,
                    &message.content,
                    created_at_str,
                    metadata_json,
                    &dest
                ],
            )
            .map_err(sqlite_err)?;
            let seq = tx.last_insert_rowid() as u64;
            if fts_enabled {
                tx.execute(
                    "INSERT INTO history_messages_fts (rowid, content) VALUES (?1, ?2)",
                    params![seq as i64, &message.content],
                )
                .map_err(sqlite_err)?;
            }
            tx.execute(
                "INSERT INTO chat_stacks (destination, title, created_at, updated_at)
                 VALUES (?1, '', ?2, ?2)
                 ON CONFLICT(destination) DO UPDATE SET updated_at = excluded.updated_at",
                params![&dest, &created_at_str],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(StoredMessage {
                seq,
                id: message.id,
                sender: message.sender,
                content: message.content,
                created_at: message.created_at,
                metadata: message.metadata,
            })
        })
        .await
    }

    async fn get(&self, id: &MessageId) -> Result<Option<StoredMessage>> {
        let id_str = id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, sender, content, created_at, metadata_json
                     FROM history_messages WHERE id = ?1",
                )
                .map_err(sqlite_err)?;
            stmt.query_row(params![id_str], map_row)
                .optional()
                .map_err(sqlite_err)?
                .transpose()
        })
        .await
    }

    async fn recent(&self, limit: usize) -> Result<Vec<StoredMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, sender, content, created_at, metadata_json
                     FROM history_messages
                     ORDER BY seq DESC
                     LIMIT ?1",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![limit as i64], map_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            out.reverse();
            Ok(out)
        })
        .await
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
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, sender, content, created_at, metadata_json
                     FROM history_messages
                     WHERE destination = ?1
                     ORDER BY seq DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![dest, limit as i64], map_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            out.reverse();
            Ok(out)
        })
        .await
    }

    async fn range_after(&self, after_seq: u64, limit: usize) -> Result<Vec<StoredMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, sender, content, created_at, metadata_json
                     FROM history_messages
                     WHERE seq > ?1
                     ORDER BY seq ASC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![after_seq as i64, limit as i64], map_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn count(&self) -> Result<u64> {
        self.with_conn(move |conn| {
            let cnt: i64 = conn
                .query_row("SELECT COUNT(*) FROM history_messages", [], |row| row.get(0))
                .map_err(sqlite_err)?;
            Ok(cnt.max(0) as u64)
        })
        .await
    }

    async fn bulk_restore(&self, mut messages: Vec<StoredMessage>) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        messages.sort_by_key(|m| m.seq);
        let fts_enabled = self.fts_enabled;
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            {
                let mut insert_msg = tx
                    .prepare(
                        "INSERT OR REPLACE INTO history_messages
                            (seq, id, sender, content, created_at, metadata_json, destination)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )
                    .map_err(sqlite_err)?;
                let mut upsert_stack = tx
                    .prepare(
                        "INSERT INTO chat_stacks (destination, title, created_at, updated_at)
                         VALUES (?1, '', ?2, ?2)
                         ON CONFLICT(destination) DO UPDATE SET
                           created_at = CASE WHEN excluded.created_at < chat_stacks.created_at THEN excluded.created_at ELSE chat_stacks.created_at END,
                           updated_at = CASE WHEN excluded.updated_at > chat_stacks.updated_at THEN excluded.updated_at ELSE chat_stacks.updated_at END",
                    )
                    .map_err(sqlite_err)?;
                for stored in &messages {
                    let dest = stored.destination();
                    let metadata_json = serde_json::to_string(&stored.metadata)?;
                    let created_at_str = stored.created_at.to_rfc3339();
                    insert_msg
                        .execute(params![
                            stored.seq as i64,
                            stored.id.as_str(),
                            stored.sender.as_str(),
                            &stored.content,
                            &created_at_str,
                            &metadata_json,
                            dest,
                        ])
                        .map_err(sqlite_err)?;
                    upsert_stack
                        .execute(params![dest, &created_at_str])
                        .map_err(sqlite_err)?;
                }
            }
            if fts_enabled {
                tx.execute(
                    "INSERT INTO history_messages_fts(history_messages_fts) VALUES('rebuild')",
                    [],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn clear_all(&self) -> Result<()> {
        let fts_enabled = self.fts_enabled;
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute("DELETE FROM history_messages", [])
                .map_err(sqlite_err)?;
            tx.execute("DELETE FROM chat_stacks", [])
                .map_err(sqlite_err)?;
            let _ = tx.execute(
                "DELETE FROM sqlite_sequence WHERE name = 'history_messages'",
                [],
            );
            if fts_enabled {
                tx.execute(
                    "INSERT INTO history_messages_fts(history_messages_fts) VALUES('rebuild')",
                    [],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn register_chat_stack(
        &self,
        destination: &str,
        title: Option<&str>,
    ) -> Result<ChatStackSummary> {
        let dest = normalize_destination(Some(destination));
        let clean_title = title.map(str::trim).unwrap_or("").to_string();
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO chat_stacks (destination, title, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(destination) DO UPDATE SET
                   title = CASE WHEN length(excluded.title) > 0 THEN excluded.title ELSE chat_stacks.title END,
                   updated_at = excluded.updated_at",
                params![&dest, &clean_title, &now_str],
            )
            .map_err(sqlite_err)?;
            load_chat_stack_summary(conn, &dest)
        })
        .await
    }

    async fn list_chat_stacks(&self, limit: usize) -> Result<Vec<ChatStackSummary>> {
        let cap = limit;
        self.with_conn(move |conn| {
            let mut dests: Vec<String> = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT destination FROM chat_stacks
                         UNION
                         SELECT DISTINCT destination FROM history_messages",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    dests.push(row.map_err(sqlite_err)?);
                }
            }
            if !dests.iter().any(|d| d == DEFAULT_CHAT_DESTINATION) {
                dests.push(DEFAULT_CHAT_DESTINATION.to_string());
            }
            let mut out = Vec::with_capacity(dests.len());
            for dest in dests {
                out.push(load_chat_stack_summary(conn, &dest)?);
            }
            out.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| b.last_seq.cmp(&a.last_seq))
                    .then_with(|| a.destination.cmp(&b.destination))
            });
            if cap > 0 && out.len() > cap {
                out.truncate(cap);
            }
            Ok(out)
        })
        .await
    }

    async fn search_archive(
        &self,
        query: &str,
        destination_filter: Option<&str>,
        exclude_destination: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ChatArchiveSearchHit>> {
        let q = query.trim().to_string();
        if q.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let terms = tokenize_search_terms(&q);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let dest_filter = destination_filter.map(|d| normalize_destination(Some(d)));
        let dest_exclude = exclude_destination.map(|d| normalize_destination(Some(d)));
        let fts_enabled = self.fts_enabled;

        self.with_conn(move |conn| {
            let mut hits: Vec<ChatArchiveSearchHit> = Vec::new();
            let mut seen_seqs: std::collections::HashSet<u64> = std::collections::HashSet::new();

            // 1. Primary indexed FTS5 BM25 search
            if fts_enabled && let Some(fts_expr) = build_fts5_match_expr(&terms) {
                let mut stmt = conn
                    .prepare(
                        "SELECT h.seq, h.id, h.sender, h.content, h.created_at, h.destination,
                                bm25(history_messages_fts) AS rank
                         FROM history_messages_fts
                         JOIN history_messages h ON h.seq = history_messages_fts.rowid
                         WHERE history_messages_fts MATCH ?1
                           AND (?2 IS NULL OR h.destination = ?2)
                           AND (?3 IS NULL OR h.destination != ?3)
                         ORDER BY rank ASC, h.seq DESC
                         LIMIT ?4",
                    )
                    .map_err(sqlite_err)?;
                if let Ok(rows) = stmt.query_map(
                    params![
                        &fts_expr,
                        dest_filter.as_deref(),
                        dest_exclude.as_deref(),
                        limit as i64
                    ],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, f64>(6)?,
                        ))
                    },
                ) {
                    for row in rows.flatten() {
                        let (seq_i, id, sender_raw, content, ts_raw, dest, rank) = row;
                        let seq = seq_i.max(0) as u64;
                        if !seen_seqs.insert(seq) {
                            continue;
                        }
                        let created_at = DateTime::parse_from_rfc3339(&ts_raw)
                            .map(|dt| dt.with_timezone(&Utc))
                            .unwrap_or_else(|_| Utc::now());
                        // bm25 returns more negative values for stronger matches; invert to positive score.
                        let score = (-rank).max(0.01) + 1.0;
                        hits.push(ChatArchiveSearchHit {
                            seq,
                            id: MessageId::new(id),
                            destination: dest,
                            sender: Sender::from_wire(&sender_raw),
                            snippet: build_search_snippet(&content, &terms, 220),
                            content,
                            created_at,
                            score,
                        });
                    }
                }
            }

            // 2. Substring LIKE fallback (catches paths, IDs, punctuation, or non-FTS builds)
            if hits.len() < limit {
                let remaining = (limit - hits.len()) as i64;
                let like_pattern = format!(
                    "%{}%",
                    q.replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                );
                let mut stmt = conn
                    .prepare(
                        "SELECT seq, id, sender, content, created_at, destination
                         FROM history_messages
                         WHERE LOWER(content) LIKE LOWER(?1) ESCAPE '\\'
                           AND (?2 IS NULL OR destination = ?2)
                           AND (?3 IS NULL OR destination != ?3)
                         ORDER BY seq DESC
                         LIMIT ?4",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(
                        params![
                            &like_pattern,
                            dest_filter.as_deref(),
                            dest_exclude.as_deref(),
                            remaining
                        ],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                            ))
                        },
                    )
                    .map_err(sqlite_err)?;
                for row in rows {
                    let (seq_i, id, sender_raw, content, ts_raw, dest) = row.map_err(sqlite_err)?;
                    let seq = seq_i.max(0) as u64;
                    if !seen_seqs.insert(seq) {
                        continue;
                    }
                    let created_at = DateTime::parse_from_rfc3339(&ts_raw)
                        .map(|dt| dt.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    hits.push(ChatArchiveSearchHit {
                        seq,
                        id: MessageId::new(id),
                        destination: dest,
                        sender: Sender::from_wire(&sender_raw),
                        snippet: build_search_snippet(&content, &terms, 220),
                        content,
                        created_at,
                        score: 0.5,
                    });
                }
            }

            Ok(hits)
        })
        .await
    }

    async fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        self.with_conn(move |conn| {
            let mode = if truncate { "TRUNCATE" } else { "PASSIVE" };
            conn.execute_batch(&format!("PRAGMA wal_checkpoint({mode});"))
                .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }
}

fn load_chat_stack_summary(conn: &Connection, dest: &str) -> Result<ChatStackSummary> {
    let meta: Option<(String, String, String)> = conn
        .query_row(
            "SELECT title, created_at, updated_at FROM chat_stacks WHERE destination = ?1",
            params![dest],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sqlite_err)?;

    let stats: (i64, i64, i64, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MIN(seq), 0), COALESCE(MAX(seq), 0),
                    MIN(created_at), MAX(created_at)
             FROM history_messages
             WHERE destination = ?1",
            params![dest],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(sqlite_err)?;

    let last_content: Option<String> = conn
        .query_row(
            "SELECT content FROM history_messages
             WHERE destination = ?1
             ORDER BY seq DESC
             LIMIT 1",
            params![dest],
            |r| r.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;

    let first_user_content: Option<String> = conn
        .query_row(
            "SELECT content FROM history_messages
             WHERE destination = ?1 AND sender = 'user'
             ORDER BY seq ASC
             LIMIT 1",
            params![dest],
            |r| r.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;

    let now = Utc::now();
    let parse_ts = |raw: Option<&str>| -> Option<DateTime<Utc>> {
        raw.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
    };

    let explicit_title = meta
        .as_ref()
        .map(|(t, _, _)| t.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = explicit_title
        .or_else(|| {
            if dest == DEFAULT_CHAT_DESTINATION {
                Some("Main Chat".to_string())
            } else {
                first_user_content
                    .as_deref()
                    .map(|c| truncate_preview(c, 56))
            }
        })
        .unwrap_or_else(|| default_chat_title(dest));

    let created_at = parse_ts(meta.as_ref().map(|(_, c, _)| c.as_str()))
        .or_else(|| parse_ts(stats.3.as_deref()))
        .unwrap_or(now);
    let updated_at = parse_ts(stats.4.as_deref())
        .into_iter()
        .chain(parse_ts(meta.as_ref().map(|(_, _, u)| u.as_str())))
        .max()
        .unwrap_or(created_at);

    Ok(ChatStackSummary {
        destination: dest.to_string(),
        title,
        message_count: stats.0.max(0) as u64,
        first_seq: stats.1.max(0) as u64,
        last_seq: stats.2.max(0) as u64,
        last_preview: last_content
            .as_deref()
            .map(|c| truncate_preview(c, 110))
            .unwrap_or_default(),
        created_at,
        updated_at,
    })
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredMessage>> {
    let seq: i64 = row.get(0)?;
    let id: String = row.get(1)?;
    let sender: String = row.get(2)?;
    let content: String = row.get(3)?;
    let created_at: String = row.get(4)?;
    let metadata_json: String = row.get(5)?;

    Ok((|| -> Result<StoredMessage> {
        let parsed_ts = DateTime::parse_from_rfc3339(&created_at)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| MessageError::Store(format!("invalid RFC3339 timestamp: {e}")))?;
        let metadata = serde_json::from_str(&metadata_json)?;
        Ok(StoredMessage {
            seq: seq.max(0) as u64,
            id: MessageId::new(id),
            sender: Sender::from_wire(&sender),
            content,
            created_at: parsed_ts,
            metadata,
        })
    })())
}

fn sqlite_err(err: rusqlite::Error) -> MessageError {
    MessageError::Store(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn sqlite_isolates_chat_stacks_and_searches_archive_with_fts5() {
        let store = SqliteHistoryStore::in_memory().unwrap();
        assert!(store.fts_enabled, "bundled sqlite should support FTS5");

        store
            .append(
                InboundMessage::user("We decided to use ZITADEL for OAuth and keep SQLite local.")
                    .with_metadata("destination", json!("local_chat")),
            )
            .await
            .unwrap();
        store
            .append(
                InboundMessage::new(Sender::Assistant, "Recorded ZITADEL OAuth decision in Main Chat.")
                    .with_metadata("destination", json!("local_chat")),
            )
            .await
            .unwrap();

        let new_chat = store
            .register_chat_stack("chat-alpha", Some("UI Refresh"))
            .await
            .unwrap();
        assert_eq!(new_chat.destination, "chat-alpha");
        assert_eq!(new_chat.title, "UI Refresh");
        assert_eq!(new_chat.message_count, 0);

        store
            .append(
                InboundMessage::user("Polish the canvas top bar spacing")
                    .with_metadata("destination", json!("chat-alpha")),
            )
            .await
            .unwrap();

        // Active tail for `chat-alpha` must NEVER include `local_chat` messages.
        let alpha_tail = store.recent_for_destination("chat-alpha", 12).await.unwrap();
        assert_eq!(alpha_tail.len(), 1);
        assert!(alpha_tail[0].content.contains("canvas top bar"));

        // Archive search excluding current `chat-alpha` finds older `local_chat` discussions.
        let hits = store
            .search_archive("ZITADEL OAuth", None, Some("chat-alpha"), 10)
            .await
            .unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.destination == "local_chat"));
        assert!(hits[0].snippet.to_ascii_lowercase().contains("zitadel"));

        let stacks = store.list_chat_stacks(20).await.unwrap();
        assert_eq!(stacks.len(), 2);
        assert!(stacks.iter().any(|s| s.destination == "local_chat" && s.message_count == 2));
        assert!(stacks.iter().any(|s| s.destination == "chat-alpha" && s.message_count == 1));
    }

    #[tokio::test]
    async fn phase_d_m7_fts5_external_content_rebuild_and_like_escape() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-messages-m7-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("history.db");

        // 1. Seed a file-backed DB and drop its FTS5 index contents to simulate a pre-FTS5 legacy DB.
        {
            let store = SqliteHistoryStore::open(&db_path).unwrap();
            store
                .append(
                    InboundMessage::user(r"Search path C:\temp\100%_report and unique_token_m7")
                        .with_metadata("destination", json!("local_chat")),
                )
                .await
                .unwrap();
            // Wipe external-content FTS5 shadow tables while leaving `history_messages` intact.
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch("INSERT INTO history_messages_fts(history_messages_fts) VALUES('delete-all');")
                .unwrap();
            let docsize: i64 = conn
                .query_row("SELECT COUNT(*) FROM history_messages_fts_docsize", [], |r| r.get(0))
                .unwrap();
            assert_eq!(docsize, 0, "precondition: FTS5 docsize should be empty before reopen");
        }

        // 2. Reopening MUST detect empty `history_messages_fts_docsize` and rebuild FTS5!
        let reopened = SqliteHistoryStore::open(&db_path).unwrap();
        let hits = reopened
            .search_archive("unique_token_m7", None, None, 10)
            .await
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "M7: reopening must rebuild external-content FTS5 when docsize is 0"
        );

        // 3. Test LIKE fallback escaping `\` before `%`/`_` by querying punctuation-heavy literal.
        let store_no_fts = SqliteHistoryStore {
            conn: reopened.conn.clone(),
            fts_enabled: false,
        };
        let escaped_hits = store_no_fts
            .search_archive(r"C:\temp\100%_report", None, None, 10)
            .await
            .unwrap();
        assert_eq!(escaped_hits.len(), 1, "M7: literal backslash + % + _ must match");
        let non_match = store_no_fts
            .search_archive(r"C:\temp\100X_report", None, None, 10)
            .await
            .unwrap();
        assert!(
            non_match.is_empty(),
            "M7: unescaped % must NOT wildcard-match arbitrary characters"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
