//! Durable SQLite daemon ledger (`daemon.db`):
//! - Ordered `(term, seq)` event log for gapless client replay & follower replication
//! - Idempotency key cache (dedup across mobile retries & leader failover)
//! - Durable paginated chat timeline & pending-reply inbox
//! - Device pairing codes, SHA-256 bearer token auth & revocation
//! - Notification hook registry & persisted election `(term, voted_for)` metadata

use std::path::Path;
use std::sync::{Arc, Mutex};

use anvil_protocol::{
    ChatTimelineEntry, ChatTimelinePage, ClaimedDeviceTokenDto, ClientSurface, DaemonEvent,
    DaemonEventEnvelope, DaemonWireFrame, EventCursor, NodeId, NotificationHookDto,
    NotificationHookTarget, PairedDeviceDto, PairingCodeDto, PendingReplyItem, SubscriptionTopic,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};

fn sqlite_err(err: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(err.to_string())
}

fn hash_token(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn parse_ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn format_ts(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339()
}

/// Thread-safe durable SQLite ledger backing `AnvilRuntime`.
#[derive(Clone)]
pub struct DaemonStore {
    conn: Arc<Mutex<Connection>>,
}

impl DaemonStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(sqlite_err)?;
        Self::init_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(sqlite_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(sqlite_err)?;
        conn.pragma_update(None, "busy_timeout", 5000i64)
            .map_err(sqlite_err)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cluster_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS daemon_events (
                seq INTEGER PRIMARY KEY,
                term INTEGER NOT NULL,
                origin_node TEXT NOT NULL,
                topic TEXT NOT NULL,
                destination TEXT,
                event_kind TEXT NOT NULL,
                envelope_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_daemon_events_topic_seq
                ON daemon_events(topic, seq);
            CREATE INDEX IF NOT EXISTS idx_daemon_events_dest_seq
                ON daemon_events(destination, seq);

            CREATE TABLE IF NOT EXISTS idempotency_keys (
                key TEXT PRIMARY KEY,
                response_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pending_replies (
                message_id TEXT PRIMARY KEY,
                seq INTEGER NOT NULL,
                destination TEXT NOT NULL,
                project_id TEXT,
                kind TEXT NOT NULL,
                title TEXT,
                content TEXT NOT NULL,
                question TEXT,
                choices_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                resolved INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_pending_replies_unresolved
                ON pending_replies(resolved, destination, seq);

            CREATE TABLE IF NOT EXISTS paired_devices (
                device_id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                surface_json TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                last_used_at TEXT,
                revoked_at TEXT
            );

            CREATE TABLE IF NOT EXISTS pairing_codes (
                code TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                surface_json TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                claimed_at TEXT
            );

            CREATE TABLE IF NOT EXISTS notification_hooks (
                hook_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );",
        )
        .map_err(sqlite_err)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with_conn<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> Result<R>,
    {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| RuntimeError::Storage("daemon store mutex poisoned".to_string()))?;
        f(&mut guard)
    }

    /// Return the latest persisted `(term, seq)` cursor in the durable event log.
    pub fn head_cursor(&self) -> Result<EventCursor> {
        self.with_conn(|conn| {
            let row: Option<(i64, i64)> = conn
                .query_row(
                    "SELECT term, seq FROM daemon_events ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(match row {
                Some((t, s)) => EventCursor::new(t.max(0) as u64, s.max(0) as u64),
                None => EventCursor::ZERO,
            })
        })
    }

    /// Count total persisted durable events in `daemon_events`.
    pub fn count_events(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM daemon_events", [], |r| r.get(0))
                .map_err(sqlite_err)?;
            Ok(count.max(0) as usize)
        })
    }

    /// Clear conversational runtime tables (`daemon_events`, `idempotency_keys`, `pending_replies`)
    /// for a clean-slate runtime reset while preserving `cluster_meta`, `paired_devices`,
    /// `pairing_codes`, and `notification_hooks`.
    pub fn clear_runtime_tables(&self) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "DELETE FROM daemon_events;
                 DELETE FROM idempotency_keys;
                 DELETE FROM pending_replies;",
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Load persisted election `(term, voted_for)` metadata across restarts.
    pub fn load_election_state(&self) -> Result<(u64, Option<NodeId>)> {
        self.with_conn(|conn| {
            let term: u64 = conn
                .query_row(
                    "SELECT value FROM cluster_meta WHERE key = 'term'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let voted_for = conn
                .query_row(
                    "SELECT value FROM cluster_meta WHERE key = 'voted_for'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .filter(|s| !s.is_empty())
                .map(NodeId::new);
            Ok((term, voted_for))
        })
    }

    /// Persist election `(term, voted_for)` atomically so restarts never double-vote in a term.
    pub fn save_election_state(&self, term: u64, voted_for: Option<&NodeId>) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            tx.execute(
                "INSERT INTO cluster_meta (key, value) VALUES ('term', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![term.to_string()],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "INSERT INTO cluster_meta (key, value) VALUES ('voted_for', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![voted_for.map(NodeId::as_str).unwrap_or("")],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Read a persistent key from `cluster_meta` (preserved across restarts and `ResetRuntime`).
    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT value FROM cluster_meta WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(sqlite_err)
        })
    }

    /// Upsert a persistent key into `cluster_meta`.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO cluster_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Append a new locally originated event to the durable log, assigning the next monotonic `seq`.
    pub fn append_event(
        &self,
        term: u64,
        origin_node: &NodeId,
        event: DaemonEvent,
    ) -> Result<DaemonEventEnvelope> {
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            let last_seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM daemon_events",
                    [],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            let next_seq = (last_seq.max(0) as u64) + 1;
            let now = Utc::now();
            let topic = event.topic();
            let destination = event.destination().map(ToString::to_string);
            let envelope = DaemonEventEnvelope {
                cursor: EventCursor::new(term, next_seq),
                origin_node: origin_node.clone(),
                timestamp: now,
                topic,
                destination: destination.clone(),
                event,
            };
            insert_envelope_tx(&tx, &envelope)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(envelope)
        })
    }

    /// Insert a replicated event envelope from the Leader preserving its exact `(term, seq)`.
    /// If a stale lower-term event occupies `seq` (e.g. a diverged local event from a former leader
    /// before failover), the higher-term Leader event authoritatively replaces it.
    /// Returns `Ok(true)` if newly inserted or replaced, `Ok(false)` if already present at `>= term`.
    pub fn insert_replicated_event(&self, envelope: &DaemonEventEnvelope) -> Result<bool> {
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            let existing_term: Option<i64> = tx
                .query_row(
                    "SELECT term FROM daemon_events WHERE seq = ?1",
                    params![envelope.cursor.seq as i64],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if let Some(prev_term) = existing_term {
                if (prev_term.max(0) as u64) >= envelope.cursor.term {
                    return Ok(false);
                }
                tx.execute(
                    "DELETE FROM daemon_events WHERE seq = ?1",
                    params![envelope.cursor.seq as i64],
                )
                .map_err(sqlite_err)?;
            }
            insert_envelope_tx(&tx, envelope)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(true)
        })
    }

    /// Insert a batch of replicated/restored event envelopes inside ONE atomic SQLite transaction
    /// (1000x faster than per-event commits during profile switching and snapshot restore).
    pub fn insert_replicated_events_batch(
        &self,
        envelopes: &[DaemonEventEnvelope],
    ) -> Result<Vec<DaemonEventEnvelope>> {
        if envelopes.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            let mut inserted = Vec::with_capacity(envelopes.len());
            for envelope in envelopes {
                let existing_term: Option<i64> = tx
                    .query_row(
                        "SELECT term FROM daemon_events WHERE seq = ?1",
                        params![envelope.cursor.seq as i64],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?;
                if let Some(prev_term) = existing_term {
                    if (prev_term.max(0) as u64) >= envelope.cursor.term {
                        continue;
                    }
                    tx.execute(
                        "DELETE FROM daemon_events WHERE seq = ?1",
                        params![envelope.cursor.seq as i64],
                    )
                    .map_err(sqlite_err)?;
                }
                insert_envelope_tx(&tx, envelope)?;
                inserted.push(envelope.clone());
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(inserted)
        })
    }

    /// Query durable events strictly after `after_seq`, filtered by `topics` and optional `destination`.
    pub fn events_after(
        &self,
        after_seq: u64,
        topics: &[SubscriptionTopic],
        destination: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        let cap = limit.clamp(1, 2000);
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT envelope_json FROM daemon_events
                     WHERE seq > ?1
                     ORDER BY seq ASC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![after_seq as i64, (cap * 4) as i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&raw)
                    && env.matches_filter(topics, destination)
                {
                    out.push(env);
                    if out.len() >= cap {
                        break;
                    }
                }
            }
            Ok(out)
        })
    }

    /// Query all durable events strictly after `after_seq` (used for follower peer replication).
    pub fn all_events_after(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        let cap = limit.clamp(1, 2000);
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT envelope_json FROM daemon_events
                     WHERE seq > ?1
                     ORDER BY seq ASC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![after_seq as i64, cap as i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&raw) {
                    out.push(env);
                }
            }
            Ok(out)
        })
    }

    /// Paginated durable chat timeline for mobile/TUI clients (user messages + composed assistant
    /// deliveries with inline `ChatWidgetDto` queue receipts).
    pub fn chat_timeline(
        &self,
        destination: &str,
        before_seq: Option<u64>,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Result<ChatTimelinePage> {
        let cap = limit.clamp(1, 200);
        let head_cursor = self.head_cursor()?;
        self.with_conn(|conn| {
            let fetch_limit = (cap + 1) as i64;
            let raw_rows: Vec<String> = if let Some(after) = after_seq {
                let mut stmt = conn
                    .prepare(
                        "SELECT envelope_json FROM daemon_events
                         WHERE topic = 'chat'
                           AND event_kind IN ('user_message_accepted', 'outbound_delivered')
                           AND destination = ?1
                           AND seq > ?2
                         ORDER BY seq ASC
                         LIMIT ?3",
                    )
                    .map_err(sqlite_err)?;
                let mapped = stmt
                    .query_map(params![destination, after as i64, fetch_limit], |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(sqlite_err)?;
                let mut list = Vec::new();
                for r in mapped {
                    list.push(r.map_err(sqlite_err)?);
                }
                list
            } else if let Some(before) = before_seq {
                let mut stmt = conn
                    .prepare(
                        "SELECT envelope_json FROM daemon_events
                         WHERE topic = 'chat'
                           AND event_kind IN ('user_message_accepted', 'outbound_delivered')
                           AND destination = ?1
                           AND seq < ?2
                         ORDER BY seq DESC
                         LIMIT ?3",
                    )
                    .map_err(sqlite_err)?;
                let mapped = stmt
                    .query_map(params![destination, before as i64, fetch_limit], |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(sqlite_err)?;
                let mut list = Vec::new();
                for r in mapped {
                    list.push(r.map_err(sqlite_err)?);
                }
                list
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT envelope_json FROM daemon_events
                         WHERE topic = 'chat'
                           AND event_kind IN ('user_message_accepted', 'outbound_delivered')
                           AND destination = ?1
                         ORDER BY seq DESC
                         LIMIT ?2",
                    )
                    .map_err(sqlite_err)?;
                let mapped = stmt
                    .query_map(params![destination, fetch_limit], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                let mut list = Vec::new();
                for r in mapped {
                    list.push(r.map_err(sqlite_err)?);
                }
                list
            };

            let has_more = raw_rows.len() > cap;
            let trimmed = if has_more {
                &raw_rows[..cap]
            } else {
                &raw_rows[..]
            };

            let mut entries = Vec::with_capacity(trimmed.len());
            for raw in trimmed {
                if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(raw)
                    && let Some(entry) = envelope_to_timeline_entry(&env)
                {
                    entries.push(entry);
                }
            }
            // Always return entries in chronological order (oldest -> newest).
            entries.sort_by_key(|e| e.seq);

            let oldest_seq = entries.first().map(|e| e.seq);
            let newest_seq = entries.last().map(|e| e.seq);
            Ok(ChatTimelinePage {
                destination: destination.to_string(),
                entries,
                has_more,
                oldest_seq,
                newest_seq,
                head_cursor,
            })
        })
    }

    /// List unresolved actionable blockers/questions awaiting user reply.
    pub fn list_pending_replies(
        &self,
        destination: Option<&str>,
    ) -> Result<Vec<PendingReplyItem>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            let mapper = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PendingReplyItem> {
                let choices_json: String = r.get(8)?;
                let choices: Vec<String> = serde_json::from_str(&choices_json).unwrap_or_default();
                let created_raw: String = r.get(9)?;
                let resolved_int: i64 = r.get(10)?;
                Ok(PendingReplyItem {
                    message_id: r.get(0)?,
                    seq: r.get::<_, i64>(1)?.max(0) as u64,
                    destination: r.get(2)?,
                    project_id: r.get(3)?,
                    kind: r.get(4)?,
                    title: r.get(5)?,
                    content: r.get(6)?,
                    question: r.get(7)?,
                    choices,
                    created_at: parse_ts(&created_raw),
                    resolved: resolved_int != 0,
                })
            };

            if let Some(dest) = destination {
                let mut stmt = conn
                    .prepare(
                        "SELECT message_id, seq, destination, project_id, kind, title, content,
                                question, choices_json, created_at, resolved
                         FROM pending_replies
                         WHERE resolved = 0 AND destination = ?1
                         ORDER BY seq ASC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt.query_map(params![dest], mapper).map_err(sqlite_err)?;
                for r in rows {
                    out.push(r.map_err(sqlite_err)?);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT message_id, seq, destination, project_id, kind, title, content,
                                question, choices_json, created_at, resolved
                         FROM pending_replies
                         WHERE resolved = 0
                         ORDER BY seq ASC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt.query_map([], mapper).map_err(sqlite_err)?;
                for r in rows {
                    out.push(r.map_err(sqlite_err)?);
                }
            }
            Ok(out)
        })
    }

    pub fn upsert_pending_reply(&self, item: &PendingReplyItem) -> Result<()> {
        self.with_conn(|conn| {
            let choices_json = serde_json::to_string(&item.choices)?;
            conn.execute(
                "INSERT INTO pending_replies (
                    message_id, seq, destination, project_id, kind, title, content,
                    question, choices_json, created_at, resolved
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(message_id) DO UPDATE SET
                    resolved = excluded.resolved,
                    content = excluded.content",
                params![
                    &item.message_id,
                    item.seq as i64,
                    &item.destination,
                    &item.project_id,
                    &item.kind,
                    &item.title,
                    &item.content,
                    &item.question,
                    choices_json,
                    format_ts(&item.created_at),
                    if item.resolved { 1i64 } else { 0i64 },
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn resolve_pending_reply(&self, message_id: &str) -> Result<Option<String>> {
        self.with_conn(|conn| {
            let dest: Option<String> = conn
                .query_row(
                    "SELECT destination FROM pending_replies WHERE message_id = ?1 AND resolved = 0",
                    params![message_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if dest.is_some() {
                conn.execute(
                    "UPDATE pending_replies SET resolved = 1 WHERE message_id = ?1",
                    params![message_id],
                )
                .map_err(sqlite_err)?;
            }
            Ok(dest)
        })
    }

    /// Look up a cached idempotent wire response by `idempotency_key`.
    pub fn get_idempotency(&self, key: &str) -> Result<Option<DaemonWireFrame>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT response_json FROM idempotency_keys WHERE key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(s) => Ok(Some(serde_json::from_str(&s)?)),
                None => Ok(None),
            }
        })
    }

    /// Record an idempotent wire response so retries return the exact original outcome.
    pub fn put_idempotency(&self, key: &str, frame: &DaemonWireFrame) -> Result<()> {
        let json = serde_json::to_string(frame)?;
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO idempotency_keys (key, response_json, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO NOTHING",
                params![key, json, now],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    // --- Device Pairing & Scoped Bearer Tokens ---

    pub fn create_pairing_code(
        &self,
        label: String,
        surface: ClientSurface,
        ttl_secs: u64,
        endpoint_hint: Option<String>,
    ) -> Result<PairingCodeDto> {
        let raw_uuid = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
        let code = format!("{}-{}", &raw_uuid[..4], &raw_uuid[4..8]);
        let expires_at = Utc::now() + Duration::seconds(ttl_secs.clamp(30, 86_400) as i64);
        let surface_json = serde_json::to_string(&surface)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO pairing_codes (code, label, surface_json, expires_at, claimed_at)
                 VALUES (?1, ?2, ?3, ?4, NULL)",
                params![&code, &label, surface_json, format_ts(&expires_at)],
            )
            .map_err(sqlite_err)?;
            Ok(PairingCodeDto {
                code,
                label,
                surface,
                expires_at,
                endpoint_hint,
            })
        })
    }

    pub fn claim_pairing_code(
        &self,
        code: &str,
        label_override: Option<String>,
        surface_override: Option<ClientSurface>,
    ) -> Result<ClaimedDeviceTokenDto> {
        let normalized = code.trim().to_ascii_uppercase();
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            let row: Option<(String, String, String, Option<String>)> = tx
                .query_row(
                    "SELECT label, surface_json, expires_at, claimed_at
                     FROM pairing_codes WHERE code = ?1",
                    params![&normalized],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(sqlite_err)?;

            let Some((stored_label, surface_json, expires_raw, claimed_at)) = row else {
                return Err(RuntimeError::Unauthorized(
                    "invalid pairing code".to_string(),
                ));
            };
            if claimed_at.is_some() {
                return Err(RuntimeError::Unauthorized(
                    "pairing code has already been claimed".to_string(),
                ));
            }
            if Utc::now() > parse_ts(&expires_raw) {
                return Err(RuntimeError::Unauthorized(
                    "pairing code has expired".to_string(),
                ));
            }

            let now = Utc::now();
            tx.execute(
                "UPDATE pairing_codes SET claimed_at = ?2 WHERE code = ?1",
                params![&normalized, format_ts(&now)],
            )
            .map_err(sqlite_err)?;

            let surface = surface_override.unwrap_or_else(|| {
                serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile)
            });
            let label = label_override
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or(stored_label);
            let device_id = format!("dev-{}", &Uuid::new_v4().simple().to_string()[..12]);
            let raw_token = format!(
                "anv_{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            );
            let token_hash = hash_token(&raw_token);
            let final_surface_json = serde_json::to_string(&surface)?;

            tx.execute(
                "INSERT INTO paired_devices (
                    device_id, label, surface_json, token_hash, created_at, last_used_at, revoked_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL)",
                params![
                    &device_id,
                    &label,
                    final_surface_json,
                    token_hash,
                    format_ts(&now),
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;

            Ok(ClaimedDeviceTokenDto {
                device: PairedDeviceDto {
                    device_id,
                    label,
                    surface,
                    created_at: now,
                    last_used_at: None,
                    revoked_at: None,
                },
                token: raw_token,
            })
        })
    }

    pub fn verify_device_token(&self, raw_token: &str) -> Result<Option<PairedDeviceDto>> {
        type DeviceRow = (String, String, String, String, Option<String>, Option<String>);
        let token_hash = hash_token(raw_token.trim());
        self.with_conn(|conn| {
            let row: Option<DeviceRow> =
                conn.query_row(
                    "SELECT device_id, label, surface_json, created_at, last_used_at, revoked_at
                     FROM paired_devices WHERE token_hash = ?1",
                    params![token_hash],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(sqlite_err)?;

            let Some((device_id, label, surface_json, created_raw, _last_used, revoked_raw)) = row
            else {
                return Ok(None);
            };
            if revoked_raw.is_some() {
                return Ok(None);
            }
            let now = Utc::now();
            let _ = conn.execute(
                "UPDATE paired_devices SET last_used_at = ?2 WHERE device_id = ?1",
                params![&device_id, format_ts(&now)],
            );
            Ok(Some(PairedDeviceDto {
                device_id,
                label,
                surface: serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile),
                created_at: parse_ts(&created_raw),
                last_used_at: Some(now),
                revoked_at: None,
            }))
        })
    }

    pub fn list_devices(&self) -> Result<Vec<PairedDeviceDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT device_id, label, surface_json, created_at, last_used_at, revoked_at
                     FROM paired_devices ORDER BY created_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    let surface_json: String = r.get(2)?;
                    let created_raw: String = r.get(3)?;
                    let last_raw: Option<String> = r.get(4)?;
                    let revoked_raw: Option<String> = r.get(5)?;
                    Ok(PairedDeviceDto {
                        device_id: r.get(0)?,
                        label: r.get(1)?,
                        surface: serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile),
                        created_at: parse_ts(&created_raw),
                        last_used_at: last_raw.as_deref().map(parse_ts),
                        revoked_at: revoked_raw.as_deref().map(parse_ts),
                    })
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool> {
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE paired_devices SET revoked_at = ?2 WHERE device_id = ?1 AND revoked_at IS NULL",
                    params![device_id, now],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
    }

    // --- Notification Hooks ---

    pub fn register_notification_hook(
        &self,
        label: String,
        target: NotificationHookTarget,
        kinds: Vec<String>,
        requires_reply_only: bool,
    ) -> Result<NotificationHookDto> {
        let hook = NotificationHookDto {
            hook_id: format!("hook-{}", &Uuid::new_v4().simple().to_string()[..10]),
            label,
            target,
            kinds,
            requires_reply_only,
            enabled: true,
        };
        let json = serde_json::to_string(&hook)?;
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO notification_hooks (hook_id, config_json, created_at)
                 VALUES (?1, ?2, ?3)",
                params![&hook.hook_id, json, now],
            )
            .map_err(sqlite_err)?;
            Ok(hook)
        })
    }

    pub fn list_notification_hooks(&self) -> Result<Vec<NotificationHookDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT config_json FROM notification_hooks ORDER BY created_at ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(h) = serde_json::from_str::<NotificationHookDto>(&raw) {
                    out.push(h);
                }
            }
            Ok(out)
        })
    }

    pub fn remove_notification_hook(&self, hook_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "DELETE FROM notification_hooks WHERE hook_id = ?1",
                    params![hook_id],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
    }
}

fn event_kind_name(event: &DaemonEvent) -> &'static str {
    match event {
        DaemonEvent::UserMessageAccepted { .. } => "user_message_accepted",
        DaemonEvent::BurstFlushed { .. } => "burst_flushed",
        DaemonEvent::OutboundDelivered { .. } => "outbound_delivered",
        DaemonEvent::ChatActivityChanged { .. } => "chat_activity_changed",
        DaemonEvent::PendingReplyResolved { .. } => "pending_reply_resolved",
        DaemonEvent::ProjectUpserted { .. } => "project_upserted",
        DaemonEvent::WorkItemChanged { .. } => "work_item_changed",
        DaemonEvent::LeaseChanged { .. } => "lease_changed",
        DaemonEvent::SpecialistAgentUpdated { .. } => "specialist_agent_updated",
        DaemonEvent::ProjectSignalEmitted { .. } => "project_signal_emitted",
        DaemonEvent::AgentProfileChanged { .. } => "agent_profile_changed",
        DaemonEvent::ComposableContextChanged { .. } => "composable_context_changed",
        DaemonEvent::ScheduledTaskChanged { .. } => "scheduled_task_changed",
        DaemonEvent::SchedulerPingedAgent { .. } => "scheduler_pinged_agent",
        DaemonEvent::PmInboxUpdated { .. } => "pm_inbox_updated",
        DaemonEvent::ReadOnlyPmConsultUpdated { .. } => "read_only_pm_consult_updated",
        DaemonEvent::WorkspaceHostStatusChanged { .. } => "workspace_host_status_changed",
        DaemonEvent::WorkspaceReplicated { .. } => "workspace_replicated",
        DaemonEvent::KbDocWritten { .. } => "kb_doc_written",
        DaemonEvent::BuilderThreadChanged { .. } => "builder_thread_changed",
        DaemonEvent::BuilderToolActivity { .. } => "builder_tool_activity",
        DaemonEvent::BuilderPlanUpdated { .. } => "builder_plan_updated",
        DaemonEvent::BuilderTokenUsage { .. } => "builder_token_usage",
        DaemonEvent::LlmUsageRecorded { .. } => "llm_usage_recorded",
        DaemonEvent::LeadershipChanged { .. } => "leadership_changed",
        DaemonEvent::PeerStatusChanged { .. } => "peer_status_changed",
        DaemonEvent::OpsCodeStarted { .. } => "ops_code_started",
        DaemonEvent::OpsCodeChunk { .. } => "ops_code_chunk",
        DaemonEvent::OpsCodeFinished { .. } => "ops_code_finished",
        DaemonEvent::BrowserHandoffUpdated { .. } => "browser_handoff_updated",
        DaemonEvent::VizTelemetry { .. } => "viz_telemetry",
        DaemonEvent::RuntimeReset => "runtime_reset",
        DaemonEvent::RuntimeStateLoaded { .. } => "runtime_state_loaded",
        DaemonEvent::ProfilesCatalogChanged => "profiles_catalog_changed",
        DaemonEvent::BurstConfigUpdated { .. } => "burst_config_updated",
        DaemonEvent::BuildingModelsUpdated { .. } => "building_models_updated",
    }
}

fn insert_envelope_tx(tx: &rusqlite::Transaction<'_>, envelope: &DaemonEventEnvelope) -> Result<()> {
    let json = serde_json::to_string(envelope)?;
    tx.execute(
        "INSERT INTO daemon_events (
            seq, term, origin_node, topic, destination, event_kind, envelope_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            envelope.cursor.seq as i64,
            envelope.cursor.term as i64,
            envelope.origin_node.as_str(),
            envelope.topic.as_str(),
            &envelope.destination,
            event_kind_name(&envelope.event),
            json,
            format_ts(&envelope.timestamp),
        ],
    )
    .map_err(sqlite_err)?;

    match &envelope.event {
        DaemonEvent::OutboundDelivered {
            message_id,
            destination,
            project_id,
            content,
            items,
            requires_reply,
            ..
        } if *requires_reply => {
            let primary = items
                .iter()
                .find(|i| i.requires_reply)
                .or_else(|| items.first());
            let kind = primary
                .map(|i| i.kind.clone())
                .unwrap_or_else(|| "question".to_string());
            let title = primary.and_then(|i| i.title.clone());
            let question = primary.and_then(|i| i.question.clone());
            let choices = primary.map(|i| i.choices.clone()).unwrap_or_default();
            let choices_json = serde_json::to_string(&choices)?;
            tx.execute(
                "INSERT INTO pending_replies (
                    message_id, seq, destination, project_id, kind, title, content,
                    question, choices_json, created_at, resolved
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)
                 ON CONFLICT(message_id) DO NOTHING",
                params![
                    message_id,
                    envelope.cursor.seq as i64,
                    destination,
                    project_id,
                    kind,
                    title,
                    content,
                    question,
                    choices_json,
                    format_ts(&envelope.timestamp),
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::PendingReplyResolved { message_id, .. } => {
            tx.execute(
                "UPDATE pending_replies SET resolved = 1 WHERE message_id = ?1",
                params![message_id],
            )
            .map_err(sqlite_err)?;
        }
        _ => {}
    }

    Ok(())
}

fn envelope_to_timeline_entry(env: &DaemonEventEnvelope) -> Option<ChatTimelineEntry> {
    match &env.event {
        DaemonEvent::UserMessageAccepted {
            message_id,
            sender,
            destination,
            content,
            source_surface,
            ..
        } => Some(ChatTimelineEntry {
            seq: env.cursor.seq,
            term: env.cursor.term,
            message_id: message_id.clone(),
            sender: sender.clone(),
            destination: destination.clone(),
            content: content.clone(),
            project_id: None,
            lane: None,
            widgets: Vec::new(),
            requires_reply: false,
            kind: Some("user_message".to_string()),
            source_surface: source_surface.clone(),
            origin_node: env.origin_node.clone(),
            created_at: env.timestamp,
        }),
        DaemonEvent::OutboundDelivered {
            message_id,
            destination,
            project_id,
            lane,
            content,
            widgets,
            items,
            requires_reply,
            ..
        } => Some(ChatTimelineEntry {
            seq: env.cursor.seq,
            term: env.cursor.term,
            message_id: message_id.clone(),
            sender: "assistant".to_string(),
            destination: destination.clone(),
            content: content.clone(),
            project_id: project_id.clone(),
            lane: Some(lane.clone()),
            widgets: widgets.clone(),
            requires_reply: *requires_reply,
            kind: items.first().map(|i| i.kind.clone()),
            source_surface: None,
            origin_node: env.origin_node.clone(),
            created_at: env.timestamp,
        }),
        _ => None,
    }
}
