use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{MessageError, Result};
use crate::store::HistoryStore;
use crate::types::{InboundMessage, MessageId, Sender, StoredMessage};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS history_messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT UNIQUE NOT NULL,
    sender TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}'
);
"#;

/// Local-first SQLite adapter implementing [`HistoryStore`].
#[derive(Clone)]
pub struct SqliteHistoryStore {
    conn: Arc<Mutex<Connection>>,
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

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
        )
        .map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA_SQL).map_err(sqlite_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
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

#[async_trait]
impl HistoryStore for SqliteHistoryStore {
    async fn append(&self, message: InboundMessage) -> Result<StoredMessage> {
        self.with_conn(move |conn| {
            let metadata_json = serde_json::to_string(&message.metadata)?;
            let sender_wire = message.sender.as_str().to_string();
            let created_at_str = message.created_at.to_rfc3339();
            conn.execute(
                "INSERT INTO history_messages (id, sender, content, created_at, metadata_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    message.id.as_str(),
                    sender_wire,
                    &message.content,
                    created_at_str,
                    metadata_json
                ],
            )
            .map_err(sqlite_err)?;
            let seq = conn.last_insert_rowid() as u64;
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
