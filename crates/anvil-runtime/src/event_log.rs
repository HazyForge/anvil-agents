//! Durable SQLite daemon ledger (`daemon.db`):
//! - Ordered `(term, seq)` event log for gapless client replay & follower replication
//! - Idempotency key cache (dedup across mobile retries & leader failover)
//! - Durable paginated chat timeline & pending-reply inbox
//! - Device pairing codes, SHA-256 bearer token auth & revocation
//! - Notification hook registry & persisted election `(term, voted_for)` metadata

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anvil_projects::{ProjectId, ProjectSignalPacket};
use anvil_protocol::{
    ApnsEnvironment, AuthScope, ChatTimelineEntry, ChatTimelinePage, ChatWidgetDto,
    ClaimedDeviceTokenDto, ClientSurface, DEFAULT_IOS_BUNDLE_ID, DaemonEvent, DaemonEventEnvelope,
    DaemonWireFrame, DailyModelUsageDto, DailyProviderUsageDto, DailyUsageAnalyticsDto,
    DevicePushRegistrationDto, EventCursor, ExecutionCheckpointDto, ExecutionSpanDto,
    GlobalGoalDto, GlobalGoalStatus, GoalDispatchDto, GoalDispatchStatus, InboxCategory,
    InboxCurationDecisionKind, InboxCurationRecordDto, InboxSeverity, InterventionRecordDto,
    NodeId, NotificationHookDto, NotificationHookTarget, PairedDeviceDto, PairingCodeDto,
    PendingReplyItem, PlacementDecisionRecordDto, ProviderPaceInsightDto, PushPlatform,
    PushPreferencesDto, QuestionPromptDto, QuestionPromptStatus, QuotaDrainCampaignDto,
    QuotaEntropyPosture, SubscriptionQuotasSnapshot, SubscriptionTopic,
};
use chrono::{DateTime, Duration, Timelike, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};
use crate::sql_backend::{
    DbBackend, DbConn as Connection, DbError, DbExec, DbOptionalExtension as OptionalExtension,
    DbResult, DbRow, DbTx as Transaction, DbTxBehavior as TransactionBehavior, DbValue, PgSyncPool,
    db_params as params, params_from_iter,
};

// Only the matching dispatches need decoding. Both database backends store the same
// compact serde JSON. No separate, unreplicated metadata or time-limited page of results.
const REVIEW_HISTORY_SQL: &str = r#"SELECT dispatch_json FROM goal_dispatches
    WHERE dispatch_json LIKE '%"review_commit"%' OR dispatch_json LIKE '%"qa_pass"%'"#;

/// Directory polling needs counters, never full prompts or tool transcripts.
#[derive(serde::Deserialize)]
pub(crate) struct DirectorySpan {
    span_id: String,
    project_id: Option<String>,
    pub building_id: String,
    pub status: String,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
}

// The built-in Trier has two views of the same calls. Older runs have only
// a control-plane receipt. Prefer that receipt over a matching Hall mirror,
// keeping standalone profile calls and never merging by title or timestamp.
fn trier_window<T>(
    mut rows: Vec<T>,
    limit: usize,
    fields: impl Fn(&T) -> (&str, &str, Option<&str>, DateTime<Utc>),
) -> Vec<T> {
    let responders: std::collections::HashSet<_> = rows
        .iter()
        .filter_map(|row| {
            let (building, id, _, _) = fields(row);
            (building == "human_trier").then(|| id.to_owned())
        })
        .collect();
    rows.retain(|row| {
        let ("agent_hall:human-trier", id, Some(project), _) = fields(row) else {
            return true;
        };
        let Some((call, suffix)) = id
            .strip_prefix(&format!("specialist-{project}-human-trier-"))
            .and_then(|s| s.rsplit_once('-'))
        else {
            return true;
        };
        suffix.len() != 6
            || !suffix.bytes().all(|b| b.is_ascii_hexdigit())
            || !responders.contains(&format!("resp-{call}"))
    });
    rows.sort_by(|a, b| {
        let (_, a_id, _, a_time) = fields(a);
        let (_, b_id, _, b_time) = fields(b);
        (b_time, b_id).cmp(&(a_time, a_id))
    });
    rows.truncate(limit);
    rows
}

/// Lightweight raw row from `daemon_events` for fast filtered diagnostic inspection.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredDaemonEventRow {
    pub seq: u64,
    pub term: u64,
    pub topic: String,
    pub destination: String,
    pub event_kind: String,
    pub created_at: String,
    pub envelope_json: String,
}

/// Result of a paginated durable event query (`ANV-08`).
#[derive(Debug, Clone)]
pub struct EventsPageResult {
    pub events: Vec<DaemonEventEnvelope>,
    pub next_after_seq: u64,
    pub has_more: bool,
    pub total_matching: u64,
    pub head_cursor: EventCursor,
}

/// Outcome of an atomic SQLite compare-and-swap claim on a staged Goal Director dispatch (`ANV-06`).
#[derive(Debug, Clone)]
pub enum GoalDispatchClaimOutcome {
    Claimed(GoalDispatchDto),
    NotFound,
    AlreadyResolved(GoalDispatchDto),
    ParentGoalInactive(GoalDispatchDto),
    DuplicateInFlight(GoalDispatchDto),
    AdmissionDenied(GoalDispatchDto),
}

/// Internal persisted mobile push registration (includes full APNs device token).
#[derive(Debug, Clone)]
pub struct StoredPushDevice {
    pub device_id: String,
    pub device_label: String,
    pub platform: PushPlatform,
    pub push_token: String,
    pub bundle_id: String,
    pub environment: ApnsEnvironment,
    pub preferences: PushPreferencesDto,
    pub registered_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_pushed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub invalidated_at: Option<DateTime<Utc>>,
    pub last_badge_count: Option<u32>,
}

impl StoredPushDevice {
    pub fn to_public_dto(&self) -> DevicePushRegistrationDto {
        let len = self.push_token.len();
        let suffix = if len > 8 {
            self.push_token[len - 8..].to_string()
        } else {
            self.push_token.clone()
        };
        DevicePushRegistrationDto {
            device_id: self.device_id.clone(),
            device_label: self.device_label.clone(),
            platform: self.platform,
            token_suffix: suffix,
            bundle_id: self.bundle_id.clone(),
            environment: self.environment,
            preferences: self.preferences.clone(),
            registered_at: self.registered_at,
            updated_at: self.updated_at,
            last_pushed_at: self.last_pushed_at,
            last_error: self.last_error.clone(),
            invalidated: self.invalidated_at.is_some(),
        }
    }
}

pub(crate) fn normalize_push_token(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '<' && *c != '>')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Persisted specialist report handoff awaiting durable PM receipt.
///
/// Keyed by `delivery_id` (`packet.signal_id`), which is uniquely generated per specialist
/// delivery so distinct runs with identical reports each deliver independently while replays
/// of the same delivery remain strictly idempotent across restarts and retries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpecialistReportHandoffRecord {
    pub delivery_id: String,
    pub project_id: ProjectId,
    pub packet: ProjectSignalPacket,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_dispatch_id: Option<String>,
    /// `"pending"` before PM receipt, `"received"` in the durable inbox,
    /// and `"delivered"` after PM processing.
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<DateTime<Utc>>,
}

/// Persisted idempotency cache row exported inside complete runtime snapshots (`ANV-03`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredIdempotencyRow {
    pub key: String,
    pub response_json: String,
    pub created_at: String,
}

/// Persisted question prompt row (including optional `message_id` link) for complete snapshots (`ANV-03`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredQuestionPromptRow {
    pub prompt: QuestionPromptDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// Recent user message whose processing failed and has not yet been retried (`ANV-16`).
#[derive(Debug, Clone)]
pub struct UnresolvedFailedMessage {
    pub message_id: String,
    pub destination: String,
    pub stage: String,
    pub error: String,
    pub actionable_hint: String,
    pub retryable: bool,
    pub failed_seq: u64,
    pub failed_at: DateTime<Utc>,
}

fn sqlite_err(err: DbError) -> RuntimeError {
    RuntimeError::Storage(err.to_string())
}

fn raw_sqlite_err(err: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(err.to_string())
}

/// M8: Check `PRAGMA table_info(<table>)` before running SQLite `ALTER TABLE ... ADD COLUMN`
/// so real I/O/corruption errors are propagated instead of swallowed via `let _ =`.
fn sqlite_ensure_column(
    conn: &rusqlite::Connection,
    table: &str,
    column: &str,
    alter_sql: &str,
) -> Result<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(raw_sqlite_err)?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(raw_sqlite_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(raw_sqlite_err)?;
    if cols.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        return Ok(());
    }
    match conn.execute(alter_sql, []) {
        Ok(_) => Ok(()),
        Err(err) if err.to_string().to_ascii_lowercase().contains("duplicate column name") => Ok(()),
        Err(err) => Err(raw_sqlite_err(err)),
    }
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

fn contains_exact_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let left_ok = idx == 0 || !is_id_byte(bytes[idx - 1]);
        let right_idx = idx + nlen;
        let right_ok = right_idx >= bytes.len() || !is_id_byte(bytes[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn format_ts(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339()
}

const POSTGRES_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS cluster_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS daemon_events (
    seq BIGINT PRIMARY KEY,
    term BIGINT NOT NULL,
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
CREATE INDEX IF NOT EXISTS idx_daemon_events_kind_seq
    ON daemon_events(event_kind, seq);
CREATE INDEX IF NOT EXISTS idx_daemon_events_term_seq
    ON daemon_events(term, seq);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    key TEXT PRIMARY KEY,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS pending_replies (
    message_id TEXT PRIMARY KEY,
    seq BIGINT NOT NULL,
    destination TEXT NOT NULL,
    project_id TEXT,
    kind TEXT NOT NULL,
    title TEXT,
    content TEXT NOT NULL,
    question TEXT,
    choices_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    resolved BIGINT NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_pending_replies_unresolved
    ON pending_replies(resolved, destination, seq);

CREATE TABLE IF NOT EXISTS question_prompts (
    prompt_id TEXT PRIMARY KEY,
    message_id TEXT,
    destination TEXT NOT NULL,
    project_id TEXT,
    status TEXT NOT NULL,
    prompt_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    topic_key TEXT,
    fingerprint TEXT
);
ALTER TABLE question_prompts ADD COLUMN IF NOT EXISTS topic_key TEXT;
ALTER TABLE question_prompts ADD COLUMN IF NOT EXISTS fingerprint TEXT;
CREATE INDEX IF NOT EXISTS idx_question_prompts_dest_status
    ON question_prompts(destination, status, created_at);
CREATE INDEX IF NOT EXISTS idx_question_prompts_msg
    ON question_prompts(message_id);
CREATE INDEX IF NOT EXISTS idx_question_prompts_topic
    ON question_prompts(project_id, topic_key, status);

CREATE TABLE IF NOT EXISTS paired_devices (
    device_id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    surface_json TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    scopes_json TEXT NOT NULL DEFAULT '["view","execute"]',
    created_at TEXT NOT NULL,
    last_used_at TEXT,
    expires_at TEXT,
    revoked_at TEXT
);
ALTER TABLE paired_devices ADD COLUMN IF NOT EXISTS scopes_json TEXT NOT NULL DEFAULT '["view","execute"]';
ALTER TABLE paired_devices ADD COLUMN IF NOT EXISTS expires_at TEXT;

CREATE TABLE IF NOT EXISTS pairing_codes (
    code TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    surface_json TEXT NOT NULL,
    scopes_json TEXT NOT NULL DEFAULT '["view","execute"]',
    expires_at TEXT NOT NULL,
    claimed_at TEXT
);
ALTER TABLE pairing_codes ADD COLUMN IF NOT EXISTS scopes_json TEXT NOT NULL DEFAULT '["view","execute"]';

CREATE TABLE IF NOT EXISTS notification_hooks (
    hook_id TEXT PRIMARY KEY,
    config_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS global_goals (
    id TEXT PRIMARY KEY,
    goal_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS goal_dispatches (
    id TEXT PRIMARY KEY,
    goal_id TEXT NOT NULL,
    status TEXT NOT NULL,
    execute_at TEXT,
    dispatch_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_goal_dispatches_status_exec
    ON goal_dispatches(status, execute_at);
CREATE INDEX IF NOT EXISTS idx_goal_dispatches_goal_created
    ON goal_dispatches(goal_id, created_at DESC);

CREATE TABLE IF NOT EXISTS quota_usage_samples (
    id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    date_utc TEXT NOT NULL,
    sampled_at TEXT NOT NULL,
    provider TEXT NOT NULL,
    window_id TEXT NOT NULL,
    window_kind TEXT NOT NULL,
    remaining_percent DOUBLE PRECISION NOT NULL,
    used_percent DOUBLE PRECISION NOT NULL,
    resets_at TEXT,
    reset_after_secs BIGINT
);
CREATE INDEX IF NOT EXISTS idx_quota_samples_lookup
    ON quota_usage_samples(provider, window_id, sampled_at DESC);

CREATE TABLE IF NOT EXISTS quota_daily_rollup (
    date_utc TEXT NOT NULL,
    provider TEXT NOT NULL,
    window_id TEXT NOT NULL,
    window_kind TEXT NOT NULL,
    samples_count BIGINT NOT NULL,
    min_remaining DOUBLE PRECISION NOT NULL,
    max_remaining DOUBLE PRECISION NOT NULL,
    last_remaining DOUBLE PRECISION NOT NULL,
    estimated_used_delta DOUBLE PRECISION NOT NULL,
    resets_detected BIGINT NOT NULL,
    latest_resets_at TEXT,
    latest_reset_after_secs BIGINT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (date_utc, provider, window_id)
);
CREATE INDEX IF NOT EXISTS idx_quota_daily_rollup_date
    ON quota_daily_rollup(date_utc DESC);

CREATE TABLE IF NOT EXISTS model_daily_usage (
    date_utc TEXT NOT NULL,
    provider TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    runs_count BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL,
    cached_input_tokens BIGINT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (date_utc, provider, harness, model)
);
CREATE INDEX IF NOT EXISTS idx_model_daily_usage_date
    ON model_daily_usage(date_utc DESC);

CREATE TABLE IF NOT EXISTS project_daily_usage (
    date_utc TEXT NOT NULL,
    project_id TEXT NOT NULL,
    runs_count BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL,
    cached_input_tokens BIGINT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (date_utc, project_id)
);
CREATE INDEX IF NOT EXISTS idx_project_daily_usage_date
    ON project_daily_usage(date_utc DESC);

CREATE TABLE IF NOT EXISTS usage_event_sources (
    seq BIGINT PRIMARY KEY,
    term BIGINT NOT NULL,
    usage_key TEXT NOT NULL,
    date_utc TEXT NOT NULL,
    counted BIGINT NOT NULL,
    contribution_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_usage_event_sources_key ON usage_event_sources(usage_key, seq);
CREATE INDEX IF NOT EXISTS idx_usage_event_sources_date ON usage_event_sources(date_utc);

CREATE TABLE IF NOT EXISTS recorded_usage_events (
    usage_key TEXT PRIMARY KEY,
    date_utc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_recorded_usage_events_date
    ON recorded_usage_events(date_utc DESC);

CREATE TABLE IF NOT EXISTS execution_spans (
    span_id TEXT PRIMARY KEY,
    building_id TEXT NOT NULL,
    project_id TEXT,
    work_item_id TEXT,
    burst_id TEXT,
    status TEXT NOT NULL,
    started_at TEXT NOT NULL,
    span_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_execution_spans_building_started
    ON execution_spans(building_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_execution_spans_project_started
    ON execution_spans(project_id, started_at DESC);

CREATE TABLE IF NOT EXISTS execution_checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    checkpoint_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_execution_checkpoints_project_created
    ON execution_checkpoints(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS interventions (
    intervention_id TEXT PRIMARY KEY,
    project_id TEXT,
    created_at TEXT NOT NULL,
    intervention_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_interventions_project_created
    ON interventions(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS placement_decisions (
    decision_id TEXT PRIMARY KEY,
    project_id TEXT,
    chosen_node_id TEXT,
    created_at TEXT NOT NULL,
    decision_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_placement_decisions_created
    ON placement_decisions(created_at DESC);

CREATE TABLE IF NOT EXISTS burst_traces (
    burst_id TEXT PRIMARY KEY,
    clauses_json TEXT NOT NULL DEFAULT '[]',
    routes_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace_sync_conflicts (
    conflict_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    detected_at TEXT NOT NULL,
    conflict_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_workspace_sync_conflicts_project
    ON workspace_sync_conflicts(project_id, detected_at DESC);

CREATE TABLE IF NOT EXISTS completion_notifications (
    dedup_key TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    work_item_id TEXT NOT NULL,
    message_id TEXT,
    delivered_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS inbox_dismissals (
    entry_id TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL DEFAULT '',
    expires_at TEXT,
    dismissed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS watcher_cooldowns (
    watcher_id TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    notified_at TEXT NOT NULL,
    cooldown_until TEXT NOT NULL,
    PRIMARY KEY (watcher_id, scope_key)
);

CREATE TABLE IF NOT EXISTS inbox_curation_decisions (
    entry_id TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL DEFAULT '',
    decision_kind TEXT NOT NULL,
    canonical_entry_id TEXT,
    group_key TEXT,
    override_title TEXT,
    override_summary TEXT,
    override_severity TEXT,
    operator_brief_json TEXT,
    original_title TEXT,
    original_category TEXT,
    project_id TEXT,
    reason TEXT NOT NULL,
    law_id TEXT,
    curated_by TEXT NOT NULL,
    expires_at TEXT,
    user_restored BIGINT NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_inbox_curation_kind
    ON inbox_curation_decisions(decision_kind, user_restored);
ALTER TABLE inbox_curation_decisions ADD COLUMN IF NOT EXISTS operator_brief_json TEXT;
CREATE INDEX IF NOT EXISTS idx_inbox_curation_expires
    ON inbox_curation_decisions(expires_at);
CREATE INDEX IF NOT EXISTS idx_execution_spans_started
    ON execution_spans(started_at);
CREATE INDEX IF NOT EXISTS idx_idempotency_keys_created
    ON idempotency_keys(created_at);
CREATE INDEX IF NOT EXISTS idx_goal_dispatches_status_updated
    ON goal_dispatches(status, updated_at);
CREATE INDEX IF NOT EXISTS idx_burst_traces_updated
    ON burst_traces(updated_at);
CREATE INDEX IF NOT EXISTS idx_completion_notifications_delivered
    ON completion_notifications(delivered_at);
CREATE INDEX IF NOT EXISTS idx_quota_samples_sampled_at
    ON quota_usage_samples(sampled_at);

CREATE TABLE IF NOT EXISTS specialist_report_handoffs (
    delivery_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    packet_json TEXT NOT NULL,
    quota_dispatch_id TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_specialist_report_handoffs_pending
    ON specialist_report_handoffs(status, created_at);

CREATE TABLE IF NOT EXISTS device_push_tokens (
    device_id TEXT PRIMARY KEY,
    device_label TEXT NOT NULL,
    platform TEXT NOT NULL DEFAULT 'apns',
    push_token TEXT NOT NULL,
    bundle_id TEXT NOT NULL,
    environment TEXT NOT NULL DEFAULT 'production',
    preferences_json TEXT NOT NULL,
    registered_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_pushed_at TEXT,
    last_error TEXT,
    invalidated_at TEXT,
    last_badge_count BIGINT
);
CREATE INDEX IF NOT EXISTS idx_device_push_tokens_token
    ON device_push_tokens(platform, push_token);
CREATE INDEX IF NOT EXISTS idx_device_push_tokens_invalidated
    ON device_push_tokens(invalidated_at);

CREATE TABLE IF NOT EXISTS inbox_push_receipts (
    receipt_key TEXT PRIMARY KEY,
    device_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    pushed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_inbox_push_receipts_pushed_at
    ON inbox_push_receipts(pushed_at);
"#;

/// Additional runtime tables exported/restored atomically across snapshots & rollbacks (`C7`).
#[derive(Debug, Clone, Default)]
pub struct ExtraDaemonRuntimeRows {
    pub burst_traces: Vec<serde_json::Value>,
    pub inbox_dismissals: Vec<serde_json::Value>,
    pub watcher_cooldowns: Vec<serde_json::Value>,
    pub inbox_curation_decisions: Vec<serde_json::Value>,
}

/// Summary of expired/capped rows removed during a [`DaemonStore::prune_operational_tables`] pass (`M7`/`H4`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationalPruneSummary {
    pub execution_spans: usize,
    pub idempotency_keys: usize,
    pub pairing_codes: usize,
    pub pending_replies: usize,
    pub question_prompts: usize,
    pub goal_dispatches: usize,
    pub specialist_report_handoffs: usize,
    pub inbox_dismissals: usize,
    pub watcher_cooldowns: usize,
    pub burst_traces: usize,
    pub placement_decisions: usize,
    pub execution_checkpoints: usize,
    pub(crate) expired_pins: Vec<(String, String, String, String)>,
    pub interventions: usize,
    pub completion_notifications: usize,
    pub inbox_curation_decisions: usize,
    pub device_push_tokens: usize,
    pub quota_usage_samples: usize,
}

impl OperationalPruneSummary {
    pub fn total(&self) -> usize {
        self.execution_spans
            + self.idempotency_keys
            + self.pairing_codes
            + self.pending_replies
            + self.question_prompts
            + self.goal_dispatches
            + self.specialist_report_handoffs
            + self.inbox_dismissals
            + self.watcher_cooldowns
            + self.burst_traces
            + self.placement_decisions
            + self.execution_checkpoints
            + self.interventions
            + self.completion_notifications
            + self.inbox_curation_decisions
            + self.device_push_tokens
            + self.quota_usage_samples
    }
}

/// Minimum interval between `paired_devices.last_used_at` DB updates per device (`H16`).
const DEVICE_LAST_USED_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(60);

/// `cluster_meta` key storing the durable JSON [`anvil_protocol::GlobalPauseStateDto`] (`wi-56` / `wi-67` H7).
pub const META_GLOBAL_PAUSE_STATE: &str = "runtime:global_pause_state_json";

/// `cluster_meta` key storing durable JSON `Vec<QuotaDrainCampaignDto>`.
pub const META_QUOTA_DRAINS: &str = "runtime:quota_drains_json";

/// Thread-safe durable ledger backing `AnvilRuntime` (SQLite by default, or PostgreSQL when
/// configured via `--database-url` / `ANVIL_DATABASE_URL`).
#[derive(Clone)]
pub struct DaemonStore {
    backend: DbBackend,
    pair_claim_failures: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
    device_last_used_throttle: Arc<Mutex<HashMap<String, Instant>>>,
    #[cfg(test)]
    test_fail_global_pause_meta_write: Arc<std::sync::atomic::AtomicBool>,
}

impl DaemonStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = rusqlite::Connection::open(path).map_err(raw_sqlite_err)?;
        Self::init_sqlite_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = rusqlite::Connection::open_in_memory().map_err(raw_sqlite_err)?;
        Self::init_sqlite_conn(conn)
    }

    /// Connect to a PostgreSQL database and initialize all 29 daemon ledger tables & indexes.
    pub fn open_postgres(database_url: &str) -> Result<Self> {
        let pool = PgSyncPool::connect(database_url, 16).map_err(sqlite_err)?;
        let store = Self {
            backend: DbBackend::Postgres(Arc::new(pool)),
            pair_claim_failures: Arc::new(Mutex::new(HashMap::new())),
            device_last_used_throttle: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            test_fail_global_pause_meta_write: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        store.with_conn(|conn| {
            conn.execute_batch(POSTGRES_SCHEMA_SQL).map_err(sqlite_err)?;
            Ok(())
        })?;
        store.reconcile_hall_receipts()?;
        Ok(store)
    }

    /// Returns `true` when this store is backed by PostgreSQL rather than SQLite.
    pub fn is_postgres(&self) -> bool {
        self.backend.is_postgres()
    }

    /// Borrow the underlying PostgreSQL connection pool (if backed by PostgreSQL) (`H1`).
    pub(crate) fn postgres_pool(&self) -> Option<&deadpool_postgres::Pool> {
        self.backend.postgres_pool()
    }

    /// Synchronize PostgreSQL identity sequences (`quota_usage_samples.id`) after bulk import.
    pub fn sync_postgres_sequences(&self) -> Result<()> {
        if !self.is_postgres() {
            return Ok(());
        }
        self.with_conn(|conn| {
            conn.execute(
                "SELECT setval(
                    pg_get_serial_sequence('quota_usage_samples', 'id'),
                    COALESCE((SELECT MAX(id) FROM quota_usage_samples), 1),
                    (SELECT COUNT(*) > 0 FROM quota_usage_samples)
                 )",
                [],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    fn init_sqlite_conn(conn: rusqlite::Connection) -> Result<Self> {
        conn.pragma_update(None, "busy_timeout", 5000i64)
            .map_err(raw_sqlite_err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(raw_sqlite_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(raw_sqlite_err)?;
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
            CREATE INDEX IF NOT EXISTS idx_daemon_events_kind_seq
                ON daemon_events(event_kind, seq);
            CREATE INDEX IF NOT EXISTS idx_daemon_events_term_seq
                ON daemon_events(term, seq);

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

            CREATE TABLE IF NOT EXISTS question_prompts (
                prompt_id TEXT PRIMARY KEY,
                message_id TEXT,
                destination TEXT NOT NULL,
                project_id TEXT,
                status TEXT NOT NULL,
                prompt_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                topic_key TEXT,
                fingerprint TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_question_prompts_dest_status
                ON question_prompts(destination, status, created_at);
            CREATE INDEX IF NOT EXISTS idx_question_prompts_msg
                ON question_prompts(message_id);

            CREATE TABLE IF NOT EXISTS paired_devices (
                device_id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                surface_json TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                scopes_json TEXT NOT NULL DEFAULT '[\"view\",\"execute\"]',
                created_at TEXT NOT NULL,
                last_used_at TEXT,
                expires_at TEXT,
                revoked_at TEXT
            );

            CREATE TABLE IF NOT EXISTS pairing_codes (
                code TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                surface_json TEXT NOT NULL,
                scopes_json TEXT NOT NULL DEFAULT '[\"view\",\"execute\"]',
                expires_at TEXT NOT NULL,
                claimed_at TEXT
            );

            CREATE TABLE IF NOT EXISTS notification_hooks (
                hook_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS global_goals (
                id TEXT PRIMARY KEY,
                goal_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS goal_dispatches (
                id TEXT PRIMARY KEY,
                goal_id TEXT NOT NULL,
                status TEXT NOT NULL,
                execute_at TEXT,
                dispatch_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_goal_dispatches_status_exec
                ON goal_dispatches(status, execute_at);
            CREATE INDEX IF NOT EXISTS idx_goal_dispatches_goal_created
                ON goal_dispatches(goal_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS quota_usage_samples (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                date_utc TEXT NOT NULL,
                sampled_at TEXT NOT NULL,
                provider TEXT NOT NULL,
                window_id TEXT NOT NULL,
                window_kind TEXT NOT NULL,
                remaining_percent REAL NOT NULL,
                used_percent REAL NOT NULL,
                resets_at TEXT,
                reset_after_secs INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_quota_samples_lookup
                ON quota_usage_samples(provider, window_id, sampled_at DESC);

            CREATE TABLE IF NOT EXISTS quota_daily_rollup (
                date_utc TEXT NOT NULL,
                provider TEXT NOT NULL,
                window_id TEXT NOT NULL,
                window_kind TEXT NOT NULL,
                samples_count INTEGER NOT NULL,
                min_remaining REAL NOT NULL,
                max_remaining REAL NOT NULL,
                last_remaining REAL NOT NULL,
                estimated_used_delta REAL NOT NULL,
                resets_detected INTEGER NOT NULL,
                latest_resets_at TEXT,
                latest_reset_after_secs INTEGER,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (date_utc, provider, window_id)
            );
            CREATE INDEX IF NOT EXISTS idx_quota_daily_rollup_date
                ON quota_daily_rollup(date_utc DESC);

            CREATE TABLE IF NOT EXISTS model_daily_usage (
                date_utc TEXT NOT NULL,
                provider TEXT NOT NULL,
                harness TEXT NOT NULL,
                model TEXT NOT NULL,
                runs_count INTEGER NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_input_tokens INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (date_utc, provider, harness, model)
            );
            CREATE INDEX IF NOT EXISTS idx_model_daily_usage_date
                ON model_daily_usage(date_utc DESC);

            CREATE TABLE IF NOT EXISTS project_daily_usage (
                date_utc TEXT NOT NULL,
                project_id TEXT NOT NULL,
                runs_count INTEGER NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_input_tokens INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (date_utc, project_id)
            );
            CREATE INDEX IF NOT EXISTS idx_project_daily_usage_date
                ON project_daily_usage(date_utc DESC);

            CREATE TABLE IF NOT EXISTS usage_event_sources (
                seq INTEGER PRIMARY KEY,
                term INTEGER NOT NULL,
                usage_key TEXT NOT NULL,
                date_utc TEXT NOT NULL,
                counted INTEGER NOT NULL,
                contribution_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_usage_event_sources_key ON usage_event_sources(usage_key, seq);
            CREATE INDEX IF NOT EXISTS idx_usage_event_sources_date ON usage_event_sources(date_utc);

            CREATE TABLE IF NOT EXISTS recorded_usage_events (
                usage_key TEXT PRIMARY KEY,
                date_utc TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_recorded_usage_events_date
                ON recorded_usage_events(date_utc DESC);

            CREATE TABLE IF NOT EXISTS execution_spans (
                span_id TEXT PRIMARY KEY,
                building_id TEXT NOT NULL,
                project_id TEXT,
                work_item_id TEXT,
                burst_id TEXT,
                status TEXT NOT NULL,
                started_at TEXT NOT NULL,
                span_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_execution_spans_building_started
                ON execution_spans(building_id, started_at DESC);
            CREATE INDEX IF NOT EXISTS idx_execution_spans_project_started
                ON execution_spans(project_id, started_at DESC);

            CREATE TABLE IF NOT EXISTS execution_checkpoints (
                checkpoint_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL,
                checkpoint_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_execution_checkpoints_project_created
                ON execution_checkpoints(project_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS interventions (
                intervention_id TEXT PRIMARY KEY,
                project_id TEXT,
                created_at TEXT NOT NULL,
                intervention_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_interventions_project_created
                ON interventions(project_id, created_at DESC);

            CREATE TABLE IF NOT EXISTS placement_decisions (
                decision_id TEXT PRIMARY KEY,
                project_id TEXT,
                chosen_node_id TEXT,
                created_at TEXT NOT NULL,
                decision_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_placement_decisions_created
                ON placement_decisions(created_at DESC);

            CREATE TABLE IF NOT EXISTS burst_traces (
                burst_id TEXT PRIMARY KEY,
                clauses_json TEXT NOT NULL DEFAULT '[]',
                routes_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS workspace_sync_conflicts (
                conflict_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                detected_at TEXT NOT NULL,
                conflict_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_workspace_sync_conflicts_project
                ON workspace_sync_conflicts(project_id, detected_at DESC);

            CREATE TABLE IF NOT EXISTS completion_notifications (
                dedup_key TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                work_item_id TEXT NOT NULL,
                message_id TEXT,
                delivered_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS inbox_dismissals (
                entry_id TEXT PRIMARY KEY,
                fingerprint TEXT NOT NULL DEFAULT '',
                expires_at TEXT,
                dismissed_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS watcher_cooldowns (
                watcher_id TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                notified_at TEXT NOT NULL,
                cooldown_until TEXT NOT NULL,
                PRIMARY KEY (watcher_id, scope_key)
            );

            CREATE TABLE IF NOT EXISTS inbox_curation_decisions (
                entry_id TEXT PRIMARY KEY,
                fingerprint TEXT NOT NULL DEFAULT '',
                decision_kind TEXT NOT NULL,
                canonical_entry_id TEXT,
                group_key TEXT,
                override_title TEXT,
                override_summary TEXT,
                override_severity TEXT,
                operator_brief_json TEXT,
                original_title TEXT,
                original_category TEXT,
                project_id TEXT,
                reason TEXT NOT NULL,
                law_id TEXT,
                curated_by TEXT NOT NULL,
                expires_at TEXT,
                user_restored INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_inbox_curation_kind
                ON inbox_curation_decisions(decision_kind, user_restored);

            CREATE TABLE IF NOT EXISTS specialist_report_handoffs (
                delivery_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                packet_json TEXT NOT NULL,
                quota_dispatch_id TEXT,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                delivered_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_specialist_report_handoffs_pending
                ON specialist_report_handoffs(status, created_at);

            CREATE TABLE IF NOT EXISTS device_push_tokens (
                device_id TEXT PRIMARY KEY,
                device_label TEXT NOT NULL,
                platform TEXT NOT NULL DEFAULT 'apns',
                push_token TEXT NOT NULL,
                bundle_id TEXT NOT NULL,
                environment TEXT NOT NULL DEFAULT 'production',
                preferences_json TEXT NOT NULL,
                registered_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                last_pushed_at TEXT,
                last_error TEXT,
                invalidated_at TEXT,
                last_badge_count INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_device_push_tokens_token
                ON device_push_tokens(platform, push_token);

            CREATE TABLE IF NOT EXISTS inbox_push_receipts (
                receipt_key TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                entry_id TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                pushed_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_inbox_push_receipts_pushed_at
                ON inbox_push_receipts(pushed_at);",
        )
        .map_err(raw_sqlite_err)?;

        // Non-destructive column backfills for existing `daemon.db` files (M8: check PRAGMA table_info
        // and propagate genuine SQLite errors rather than swallowing with `let _ =`).
        sqlite_ensure_column(
            &conn,
            "paired_devices",
            "scopes_json",
            "ALTER TABLE paired_devices ADD COLUMN scopes_json TEXT NOT NULL DEFAULT '[\"view\",\"execute\"]'",
        )?;
        sqlite_ensure_column(
            &conn,
            "paired_devices",
            "expires_at",
            "ALTER TABLE paired_devices ADD COLUMN expires_at TEXT",
        )?;
        sqlite_ensure_column(
            &conn,
            "pairing_codes",
            "scopes_json",
            "ALTER TABLE pairing_codes ADD COLUMN scopes_json TEXT NOT NULL DEFAULT '[\"view\",\"execute\"]'",
        )?;
        sqlite_ensure_column(
            &conn,
            "question_prompts",
            "topic_key",
            "ALTER TABLE question_prompts ADD COLUMN topic_key TEXT",
        )?;
        sqlite_ensure_column(
            &conn,
            "question_prompts",
            "fingerprint",
            "ALTER TABLE question_prompts ADD COLUMN fingerprint TEXT",
        )?;
        sqlite_ensure_column(
            &conn,
            "inbox_curation_decisions",
            "operator_brief_json",
            "ALTER TABLE inbox_curation_decisions ADD COLUMN operator_brief_json TEXT",
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_question_prompts_topic
                ON question_prompts(project_id, topic_key, status);
             CREATE INDEX IF NOT EXISTS idx_execution_spans_started
                ON execution_spans(started_at);
             CREATE INDEX IF NOT EXISTS idx_idempotency_keys_created
                ON idempotency_keys(created_at);
             CREATE INDEX IF NOT EXISTS idx_goal_dispatches_status_updated
                ON goal_dispatches(status, updated_at);
             CREATE INDEX IF NOT EXISTS idx_burst_traces_updated
                ON burst_traces(updated_at);
             CREATE INDEX IF NOT EXISTS idx_completion_notifications_delivered
                ON completion_notifications(delivered_at);
             CREATE INDEX IF NOT EXISTS idx_inbox_curation_expires
                ON inbox_curation_decisions(expires_at);
             CREATE INDEX IF NOT EXISTS idx_quota_samples_sampled_at
                ON quota_usage_samples(sampled_at);
             CREATE INDEX IF NOT EXISTS idx_device_push_tokens_invalidated
                ON device_push_tokens(invalidated_at);",
        )
        .map_err(raw_sqlite_err)?;

        let store = Self {
            backend: DbBackend::Sqlite(Arc::new(Mutex::new(conn))),
            pair_claim_failures: Arc::new(Mutex::new(HashMap::new())),
            device_last_used_throttle: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(test)]
            test_fail_global_pause_meta_write: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        store.reconcile_hall_receipts()?;
        Ok(store)
    }

    /// Older daemons emitted a synthetic Hall receipt for every responder
    /// completion. Repair only retained, attributable pairs. This also handles
    /// databases imported from versions predating usage_event_sources.
    fn reconcile_hall_receipts(&self) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sqlite_err)?;
            // Fresh stores (and stores with no outstanding legacy receipts)
            // must not scan the event history on startup.
            if tx.query_row(
                "SELECT 1 FROM recorded_usage_events WHERE usage_key LIKE 'llm:call:agent_hall:%' LIMIT 1",
                [], |_| Ok(()),
            ).optional().map_err(sqlite_err)?.is_none() {
                return tx.commit().map_err(sqlite_err);
            }
            let mut after = 0i64;
            loop {
                let rows = {
                    let mut stmt = tx.prepare(
                        "SELECT e.seq, e.envelope_json FROM daemon_events e
                         LEFT JOIN usage_event_sources u ON u.seq = e.seq
                         WHERE e.event_kind = 'llm_usage_recorded' AND e.seq > ?1
                         AND (u.seq IS NULL OR u.usage_key LIKE 'llm:call:agent_hall:%')
                         AND e.envelope_json LIKE '%agent_hall%' ORDER BY e.seq LIMIT 128"
                    ).map_err(sqlite_err)?;
                    stmt.query_map(params![after], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                        .map_err(sqlite_err)?.collect::<DbResult<Vec<_>>>().map_err(sqlite_err)?
                };
                if rows.is_empty() { break; }
                for (seq, raw) in rows {
                    after = seq;
                    if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&raw) {
                        reconcile_hall_pair(&tx, &env)?;
                    }
                }
            }
            tx.commit().map_err(sqlite_err)
        })
    }

    #[cfg(test)]
    pub fn set_test_fail_global_pause_meta_write(&self, fail: bool) {
        self.test_fail_global_pause_meta_write
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    fn should_fail_global_pause_meta_write(&self) -> bool {
        #[cfg(test)]
        {
            self.test_fail_global_pause_meta_write
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn with_conn<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection<'_>) -> Result<R>,
    {
        self.backend.with_conn(f)
    }

    fn head_cursor_on_conn(conn: &Connection<'_>) -> Result<EventCursor> {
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
    }

    /// Return the latest persisted `(term, seq)` cursor in the durable event log.
    pub fn head_cursor(&self) -> Result<EventCursor> {
        self.with_conn(|conn| Self::head_cursor_on_conn(conn))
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

    /// Return the lowest persisted `seq` in `daemon_events` (used by `/v1/peer/events` to set
    /// `snapshot_required` whenever a long-offline peer's cursor fell behind the retained tail).
    pub fn min_event_seq(&self) -> Result<Option<u64>> {
        self.with_conn(|conn| {
            let min_seq: Option<i64> = conn
                .query_row("SELECT MIN(seq) FROM daemon_events", [], |r| r.get(0))
                .map_err(sqlite_err)?;
            Ok(min_seq.map(|s| s.max(0) as u64))
        })
    }

    /// Retain at least the newest `max_keep` events in `daemon_events` while never pruning any
    /// event at or above `min_protected_seq` (e.g. an online follower's `last_applied_seq`) or the
    /// current head event. Returns the number of rows deleted.
    pub fn prune_old_events(
        &self,
        max_keep: usize,
        min_protected_seq: Option<u64>,
    ) -> Result<usize> {
        let keep = max_keep.max(1) as i64;
        let offset = keep.saturating_sub(1);
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let cutoff: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM daemon_events ORDER BY seq DESC LIMIT 1 OFFSET ?1",
                    params![offset],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(cutoff_seq) = cutoff else {
                tx.commit().map_err(sqlite_err)?;
                return Ok(0);
            };
            let head_seq: i64 = tx
                .query_row(
                    "SELECT seq FROM daemon_events ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .unwrap_or(0);
            let mut effective = cutoff_seq.min(head_seq);
            if let Some(prot) = min_protected_seq
                && prot > 0
            {
                effective = effective.min(prot as i64);
            }
            if effective <= 1 {
                tx.commit().map_err(sqlite_err)?;
                return Ok(0);
            }
            let deleted = tx
                .execute(
                    "DELETE FROM daemon_events WHERE seq < ?1",
                    params![effective],
                )
                .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(deleted)
        })
    }

    /// Run a SQLite WAL checkpoint (`PASSIVE` or `TRUNCATE`) to keep `daemon.db-wal` bounded.
    /// No-op when backed by PostgreSQL (managed automatically by PostgreSQL's checkpointer).
    pub fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        if self.is_postgres() {
            return Ok(());
        }
        let pragma = if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE);"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE);"
        };
        self.with_conn(|conn| {
            conn.execute_batch(pragma).map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Prune expired/capped rows across high-churn operational tables inside one `Immediate`
    /// transaction so `daemon.db` and PostgreSQL tables stay bounded over months of uptime (`M7`).
    pub fn prune_operational_tables(
        &self,
        now: DateTime<Utc>,
    ) -> Result<OperationalPruneSummary> {
        const MAX_EXECUTION_SPANS: i64 = 2_000;
        const MAX_IDEMPOTENCY_KEYS: i64 = 10_000;
        const MAX_TERMINAL_GOAL_DISPATCHES: i64 = 1_000;
        const MAX_BURST_TRACES: i64 = 5_000;
        const MAX_PLACEMENT_DECISIONS: i64 = 5_000;
        const MAX_EXECUTION_CHECKPOINTS: i64 = 2_000;
        const MAX_INTERVENTIONS: i64 = 5_000;
        const MAX_COMPLETION_NOTIFICATIONS: i64 = 5_000;
        const MAX_QUOTA_USAGE_SAMPLES: i64 = 50_000;

        let now_str = format_ts(&now);
        let cutoff_24h = format_ts(&(now - Duration::hours(24)));
        let cutoff_7d = format_ts(&(now - Duration::days(7)));
        let cutoff_14d = format_ts(&(now - Duration::days(14)));
        let cutoff_30d = format_ts(&(now - Duration::days(30)));

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut summary = OperationalPruneSummary::default();

            // 1. execution_spans (H4): delete terminal spans >14d old + cap terminal spans at 2,000
            //    (never prune running/active in-flight spans!).
            summary.execution_spans += tx
                .execute(
                    "DELETE FROM execution_spans
                     WHERE status IN ('completed', 'failed', 'cancelled', 'error')
                       AND started_at < ?1",
                    params![&cutoff_14d],
                )
                .map_err(sqlite_err)?;
            summary.execution_spans += tx
                .execute(
                    "DELETE FROM execution_spans
                     WHERE status IN ('completed', 'failed', 'cancelled', 'error')
                       AND span_id NOT IN (
                           SELECT span_id FROM execution_spans
                           WHERE status IN ('completed', 'failed', 'cancelled', 'error')
                           ORDER BY started_at DESC
                           LIMIT ?1
                       )",
                    params![MAX_EXECUTION_SPANS],
                )
                .map_err(sqlite_err)?;

            // 2. idempotency_keys: delete >7d old + enforce 10,000-row cap.
            summary.idempotency_keys += tx
                .execute(
                    "DELETE FROM idempotency_keys WHERE created_at < ?1",
                    params![&cutoff_7d],
                )
                .map_err(sqlite_err)?;
            summary.idempotency_keys += tx
                .execute(
                    "DELETE FROM idempotency_keys
                     WHERE key NOT IN (
                         SELECT key FROM idempotency_keys
                         ORDER BY created_at DESC
                         LIMIT ?1
                     )",
                    params![MAX_IDEMPOTENCY_KEYS],
                )
                .map_err(sqlite_err)?;

            // 3. pairing_codes: delete claimed or expired >24h ago.
            summary.pairing_codes += tx
                .execute(
                    "DELETE FROM pairing_codes
                     WHERE (claimed_at IS NOT NULL AND claimed_at < ?1)
                        OR expires_at < ?1",
                    params![&cutoff_24h],
                )
                .map_err(sqlite_err)?;

            // 4. pending_replies: delete resolved >14d old.
            summary.pending_replies += tx
                .execute(
                    "DELETE FROM pending_replies WHERE resolved = 1 AND created_at < ?1",
                    params![&cutoff_14d],
                )
                .map_err(sqlite_err)?;

            // 5. question_prompts: delete closed (>30d old).
            summary.question_prompts += tx
                .execute(
                    "DELETE FROM question_prompts WHERE status != 'pending' AND updated_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;

            // Retain the last claimed review per project and unexpired QA state alongside
            // the normal terminal history. Pruning must not turn an old HEAD into a new one.
            let history = Self::read_review_history(tx.prepare(REVIEW_HISTORY_SQL).map_err(sqlite_err)?)?;
            let protected = history.protected_ids(now);
            let expired = {
                let mut stmt = tx.prepare(
                    "SELECT id, updated_at FROM goal_dispatches
                     WHERE status IN ('completed', 'failed', 'vetoed', 'skipped')
                     ORDER BY updated_at DESC, id DESC"
                ).map_err(sqlite_err)?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(sqlite_err)?;
                let mut ids = Vec::new();
                for (index, row) in rows.enumerate() {
                    let (id, updated) = row.map_err(sqlite_err)?;
                    if (updated < cutoff_30d || index >= MAX_TERMINAL_GOAL_DISPATCHES as usize)
                        && !protected.contains(id.as_str()) {
                        ids.push(id);
                    }
                }
                ids
            };
            for id in expired {
                summary.goal_dispatches += tx.execute(
                    "DELETE FROM goal_dispatches WHERE id = ?1 AND status IN ('completed', 'failed', 'vetoed', 'skipped')",
                    params![id],
                ).map_err(sqlite_err)?;
            }

            // 7. specialist_report_handoffs: delete delivered >14d old.
            summary.specialist_report_handoffs += tx
                .execute(
                    "DELETE FROM specialist_report_handoffs
                     WHERE status = 'delivered' AND updated_at < ?1",
                    params![&cutoff_14d],
                )
                .map_err(sqlite_err)?;

            // 8. inbox_dismissals: delete expired or >30d old.
            summary.inbox_dismissals += tx
                .execute(
                    "DELETE FROM inbox_dismissals
                     WHERE (expires_at IS NOT NULL AND expires_at < ?1)
                        OR dismissed_at < ?2",
                    params![&now_str, &cutoff_30d],
                )
                .map_err(sqlite_err)?;

            // 9. watcher_cooldowns: delete expired >7d ago.
            summary.watcher_cooldowns += tx
                .execute(
                    "DELETE FROM watcher_cooldowns WHERE cooldown_until < ?1",
                    params![&cutoff_7d],
                )
                .map_err(sqlite_err)?;

            // 10. burst_traces (H4): delete >14d old + cap at 5,000 newest.
            summary.burst_traces += tx
                .execute(
                    "DELETE FROM burst_traces WHERE updated_at < ?1",
                    params![&cutoff_14d],
                )
                .map_err(sqlite_err)?;
            summary.burst_traces += tx
                .execute(
                    "DELETE FROM burst_traces
                     WHERE burst_id NOT IN (
                         SELECT burst_id FROM burst_traces
                         ORDER BY updated_at DESC
                         LIMIT ?1
                     )",
                    params![MAX_BURST_TRACES],
                )
                .map_err(sqlite_err)?;

            // 11. placement_decisions (H4): delete >30d old + cap at 5,000 newest.
            summary.placement_decisions += tx
                .execute(
                    "DELETE FROM placement_decisions WHERE created_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;
            summary.placement_decisions += tx
                .execute(
                    "DELETE FROM placement_decisions
                     WHERE decision_id NOT IN (
                         SELECT decision_id FROM placement_decisions
                         ORDER BY created_at DESC
                         LIMIT ?1
                     )",
                    params![MAX_PLACEMENT_DECISIONS],
                )
                .map_err(sqlite_err)?;

            // 12. execution_checkpoints (H4): delete terminal checkpoints >30d old + cap terminal rows at 2,000 newest.
            // Return the exact pins committed by this transaction. Git I/O runs only after commit.
            {
                let mut stmt = tx.prepare(
                    "DELETE FROM execution_checkpoints
                     WHERE status NOT IN ('active', 'paused', 'running', 'pending', 'resumable')
                       AND (created_at < ?1 OR checkpoint_id NOT IN (
                           SELECT checkpoint_id FROM execution_checkpoints
                           WHERE status NOT IN ('active', 'paused', 'running', 'pending', 'resumable')
                           ORDER BY created_at DESC LIMIT ?2
                       )) RETURNING checkpoint_json"
                ).map_err(sqlite_err)?;
                let rows = stmt.query_map(params![&cutoff_30d, MAX_EXECUTION_CHECKPOINTS],
                    |row| row.get::<_, String>(0)).map_err(sqlite_err)?;
                for row in rows {
                    summary.execution_checkpoints += 1;
                    if let Ok(cp) = serde_json::from_str::<ExecutionCheckpointDto>(&row.map_err(sqlite_err)?)
                        && let (Some(path), Some(pin)) = (cp.workspace_path, cp.git_checkpoint_ref)
                    {
                        summary.expired_pins.push((cp.worker_id, cp.project_id, path, pin));
                    }
                }
            }

            // 13. interventions (H4): delete >30d old + cap at 5,000 newest.
            summary.interventions += tx
                .execute(
                    "DELETE FROM interventions WHERE created_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;
            summary.interventions += tx
                .execute(
                    "DELETE FROM interventions
                     WHERE intervention_id NOT IN (
                         SELECT intervention_id FROM interventions
                         ORDER BY created_at DESC
                         LIMIT ?1
                     )",
                    params![MAX_INTERVENTIONS],
                )
                .map_err(sqlite_err)?;

            // 14. completion_notifications (H4): delete >30d old + cap at 5,000 newest.
            summary.completion_notifications += tx
                .execute(
                    "DELETE FROM completion_notifications WHERE delivered_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;
            summary.completion_notifications += tx
                .execute(
                    "DELETE FROM completion_notifications
                     WHERE dedup_key NOT IN (
                         SELECT dedup_key FROM completion_notifications
                         ORDER BY delivered_at DESC
                         LIMIT ?1
                     )",
                    params![MAX_COMPLETION_NOTIFICATIONS],
                )
                .map_err(sqlite_err)?;

            // 15. inbox_curation_decisions (H4): prune non-user-restored rows expired >7d ago.
            summary.inbox_curation_decisions += tx
                .execute(
                    "DELETE FROM inbox_curation_decisions
                     WHERE user_restored = 0
                       AND expires_at IS NOT NULL
                       AND expires_at < ?1",
                    params![&cutoff_7d],
                )
                .map_err(sqlite_err)?;

            // 16. device_push_tokens (H4): prune tokens invalidated >30d ago.
            summary.device_push_tokens += tx
                .execute(
                    "DELETE FROM device_push_tokens
                     WHERE invalidated_at IS NOT NULL
                       AND invalidated_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;

            // 17. quota_usage_samples (H4): delete >30d old + cap at 50,000 newest.
            summary.quota_usage_samples += tx
                .execute(
                    "DELETE FROM quota_usage_samples WHERE sampled_at < ?1",
                    params![&cutoff_30d],
                )
                .map_err(sqlite_err)?;
            summary.quota_usage_samples += tx
                .execute(
                    "DELETE FROM quota_usage_samples
                     WHERE id NOT IN (
                         SELECT id FROM quota_usage_samples
                         ORDER BY sampled_at DESC, id DESC
                         LIMIT ?1
                     )",
                    params![MAX_QUOTA_USAGE_SAMPLES],
                )
                .map_err(sqlite_err)?;

            tx.commit().map_err(sqlite_err)?;
            Ok(summary)
        })
    }

    /// Return the persisted election term of the event at exact `seq` (used for split-brain divergence detection).
    pub fn event_term_at_seq(&self, seq: u64) -> Result<Option<u64>> {
        if seq == 0 {
            return Ok(Some(0));
        }
        self.with_conn(|conn| {
            let term: Option<i64> = conn
                .query_row(
                    "SELECT term FROM daemon_events WHERE seq = ?1",
                    params![seq as i64],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(term.map(|t| t.max(0) as u64))
        })
    }

    /// Return the smallest retained event `seq` recorded in `term`, if any.
    pub fn min_seq_for_term(&self, term: u64) -> Result<Option<u64>> {
        self.with_conn(|conn| {
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT MIN(seq) FROM daemon_events WHERE term = ?1",
                    params![term as i64],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .flatten();
            Ok(seq.map(|s| s.max(0) as u64))
        })
    }

    /// Scan **all** retained events with `seq >= min_seq_inclusive` (across all terms, with no
    /// row-count cap) and return `true` if any event is a durable state mutation (`AA-007`).
    /// Fails closed (`Ok(true)`) if any row cannot be decoded so diverged data is never silently wiped.
    pub fn has_durable_state_mutation_from_seq(&self, min_seq_inclusive: u64) -> Result<bool> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT envelope_json FROM daemon_events WHERE seq >= ?1 ORDER BY seq ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![min_seq_inclusive as i64], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                match serde_json::from_str::<DaemonEventEnvelope>(&raw) {
                    Ok(env) => {
                        if env.event.is_durable_state_mutation() {
                            return Ok(true);
                        }
                    }
                    Err(_) => return Ok(true),
                }
            }
            Ok(false)
        })
    }

    /// Clear conversational runtime tables (`daemon_events`, `idempotency_keys`, `pending_replies`)
    /// atomically inside one `Immediate` transaction for a clean-slate runtime reset while preserving
    /// `cluster_meta`, `paired_devices`, `pairing_codes`, and `notification_hooks` (`H4`).
    pub fn clear_runtime_tables(&self) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            clear_runtime_tables_on_tx(&tx)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Atomically replace all runtime tables inside ONE `Immediate` SQLite/Postgres transaction (`H1`).
    pub fn export_extra_runtime_rows(&self) -> Result<ExtraDaemonRuntimeRows> {
        self.with_conn(|conn| {
            let mut out = ExtraDaemonRuntimeRows::default();

            {
                let mut stmt = conn
                    .prepare("SELECT burst_id, clauses_json, routes_json, updated_at FROM burst_traces")
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(serde_json::json!({
                            "burst_id": r.get::<_, String>(0)?,
                            "clauses_json": r.get::<_, String>(1)?,
                            "routes_json": r.get::<_, String>(2)?,
                            "updated_at": r.get::<_, String>(3)?,
                        }))
                    })
                    .map_err(sqlite_err)?;
                for r in rows {
                    out.burst_traces.push(r.map_err(sqlite_err)?);
                }
            }

            {
                let mut stmt = conn
                    .prepare("SELECT entry_id, fingerprint, expires_at, dismissed_at FROM inbox_dismissals")
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(serde_json::json!({
                            "entry_id": r.get::<_, String>(0)?,
                            "fingerprint": r.get::<_, String>(1)?,
                            "expires_at": r.get::<_, Option<String>>(2)?,
                            "dismissed_at": r.get::<_, String>(3)?,
                        }))
                    })
                    .map_err(sqlite_err)?;
                for r in rows {
                    out.inbox_dismissals.push(r.map_err(sqlite_err)?);
                }
            }

            {
                let mut stmt = conn
                    .prepare("SELECT watcher_id, scope_key, fingerprint, notified_at, cooldown_until FROM watcher_cooldowns")
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(serde_json::json!({
                            "watcher_id": r.get::<_, String>(0)?,
                            "scope_key": r.get::<_, String>(1)?,
                            "fingerprint": r.get::<_, String>(2)?,
                            "notified_at": r.get::<_, String>(3)?,
                            "cooldown_until": r.get::<_, String>(4)?,
                        }))
                    })
                    .map_err(sqlite_err)?;
                for r in rows {
                    out.watcher_cooldowns.push(r.map_err(sqlite_err)?);
                }
            }

            {
                let mut stmt = conn
                    .prepare(
                        "SELECT entry_id, fingerprint, decision_kind, canonical_entry_id, group_key,
                                override_title, override_summary, override_severity, operator_brief_json,
                                original_title, original_category, project_id, reason, law_id,
                                curated_by, expires_at, user_restored, created_at, updated_at
                         FROM inbox_curation_decisions",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok(serde_json::json!({
                            "entry_id": r.get::<_, String>(0)?,
                            "fingerprint": r.get::<_, String>(1)?,
                            "decision_kind": r.get::<_, String>(2)?,
                            "canonical_entry_id": r.get::<_, Option<String>>(3)?,
                            "group_key": r.get::<_, Option<String>>(4)?,
                            "override_title": r.get::<_, Option<String>>(5)?,
                            "override_summary": r.get::<_, Option<String>>(6)?,
                            "override_severity": r.get::<_, Option<String>>(7)?,
                            "operator_brief_json": r.get::<_, Option<String>>(8)?,
                            "original_title": r.get::<_, Option<String>>(9)?,
                            "original_category": r.get::<_, Option<String>>(10)?,
                            "project_id": r.get::<_, Option<String>>(11)?,
                            "reason": r.get::<_, String>(12)?,
                            "law_id": r.get::<_, Option<String>>(13)?,
                            "curated_by": r.get::<_, String>(14)?,
                            "expires_at": r.get::<_, Option<String>>(15)?,
                            "user_restored": r.get::<_, i64>(16)?,
                            "created_at": r.get::<_, String>(17)?,
                            "updated_at": r.get::<_, String>(18)?,
                        }))
                    })
                    .map_err(sqlite_err)?;
                for r in rows {
                    out.inbox_curation_decisions.push(r.map_err(sqlite_err)?);
                }
            }

            Ok(out)
        })
    }

    /// Atomically replace all runtime tables inside one `Immediate` transaction (`ANV-03` / `C7`).
    #[allow(clippy::too_many_arguments)]
    pub fn replace_runtime_tables_atomic(
        &self,
        events: &[DaemonEventEnvelope],
        expected_events: u64,
        pending_replies: &[PendingReplyItem],
        question_prompts: &[StoredQuestionPromptRow],
        idempotency_keys: &[StoredIdempotencyRow],
        goals: &[GlobalGoalDto],
        dispatches: &[GoalDispatchDto],
        checkpoints: &[ExecutionCheckpointDto],
        spans: &[ExecutionSpanDto],
        interventions: &[InterventionRecordDto],
        placements: &[PlacementDecisionRecordDto],
        completion_notifs: &[serde_json::Value],
        conflicts: &[anvil_protocol::WorkspaceSyncConflictDto],
        extra_rows: &ExtraDaemonRuntimeRows,
    ) -> Result<Vec<anvil_protocol::WorkspaceSyncConflictDto>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let effective_conflicts = Self::replace_runtime_tables_on_tx(
                &tx,
                events,
                expected_events,
                pending_replies,
                question_prompts,
                idempotency_keys,
                goals,
                dispatches,
                checkpoints,
                spans,
                interventions,
                placements,
                completion_notifs,
                conflicts,
                extra_rows,
            )?;
            tx.commit().map_err(sqlite_err)?;
            Ok(effective_conflicts)
        })
    }

    /// Canonical single-transaction implementation of runtime-table replacement shared by both
    /// SQLite (`replace_runtime_tables_atomic`) and PostgreSQL (`run_combined_pg_tx`) (`H1` / `C7`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_runtime_tables_on_tx(
        tx: &Transaction<'_>,
        events: &[DaemonEventEnvelope],
        expected_events: u64,
        pending_replies: &[PendingReplyItem],
        question_prompts: &[StoredQuestionPromptRow],
        idempotency_keys: &[StoredIdempotencyRow],
        goals: &[GlobalGoalDto],
        dispatches: &[GoalDispatchDto],
        checkpoints: &[ExecutionCheckpointDto],
        spans: &[ExecutionSpanDto],
        interventions: &[InterventionRecordDto],
        placements: &[PlacementDecisionRecordDto],
        completion_notifs: &[serde_json::Value],
        conflicts: &[anvil_protocol::WorkspaceSyncConflictDto],
        extra_rows: &ExtraDaemonRuntimeRows,
    ) -> Result<Vec<anvil_protocol::WorkspaceSyncConflictDto>> {
        clear_runtime_tables_on_tx(tx)?;

        if std::env::var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE")
            .ok()
            .as_deref()
            == Some("after_daemon_clear")
        {
            return Err(RuntimeError::Storage(
                "injected fault at stage 'after_daemon_clear'".to_string(),
            ));
        }

        for envelope in events {
            if !prepare_replica_slot(tx, envelope)? {
                continue;
            }
            insert_envelope_tx(tx, envelope, false)?;
        }

        let restored_ev_count: i64 = tx
            .query_row("SELECT COUNT(*) FROM daemon_events", [], |r| r.get(0))
            .map_err(sqlite_err)?;
        if restored_ev_count.max(0) as u64 != expected_events {
            return Err(RuntimeError::Storage(format!(
                "restored event count mismatch: expected {expected_events}, got {restored_ev_count}"
            )));
        }

        for item in pending_replies {
            let choices_json = serde_json::to_string(&item.choices)?;
            tx.execute(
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
        }

        for qp_row in question_prompts {
            upsert_question_prompt_conn(tx, &qp_row.prompt, qp_row.message_id.as_deref())?;
        }

        for row in idempotency_keys {
            tx.execute(
                "INSERT INTO idempotency_keys (key, response_json, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET
                    response_json = excluded.response_json,
                    created_at = excluded.created_at",
                params![&row.key, &row.response_json, &row.created_at],
            )
            .map_err(sqlite_err)?;
        }

        for goal in goals {
            let json = serde_json::to_string(goal)?;
            tx.execute(
                "INSERT INTO global_goals (id, goal_json, updated_at) VALUES (?1, ?2, ?3)",
                params![&goal.id, json, format_ts(&goal.updated_at)],
            )
            .map_err(sqlite_err)?;
        }

        let now_s = format_ts(&Utc::now());
        for d in dispatches {
            let json = serde_json::to_string(d)?;
            let exec_at = d.execute_at.as_ref().map(format_ts);
            tx.execute(
                "INSERT INTO goal_dispatches (
                    id, goal_id, status, execute_at, dispatch_json, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    &d.id,
                    &d.goal_id,
                    d.status.as_str(),
                    exec_at,
                    json,
                    format_ts(&d.created_at),
                    &now_s,
                ],
            )
            .map_err(sqlite_err)?;
        }

        for cp in checkpoints {
            let json = serde_json::to_string(cp)?;
            let created = format_ts(&cp.created_at);
            tx.execute(
                "INSERT INTO execution_checkpoints (
                    checkpoint_id, project_id, status, created_at, checkpoint_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(checkpoint_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    status = excluded.status,
                    checkpoint_json = excluded.checkpoint_json",
                params![&cp.checkpoint_id, &cp.project_id, &cp.status, &created, &json],
            )
            .map_err(sqlite_err)?;
        }

        for sp in spans {
            let mut sp_norm = sp.clone();
            sp_norm.normalize_prompt_cache();
            let json = serde_json::to_string(&sp_norm)?;
            let started = format_ts(&sp_norm.started_at);
            tx.execute(
                "INSERT INTO execution_spans (
                    span_id, building_id, project_id, work_item_id, burst_id, status, started_at, span_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(span_id) DO UPDATE SET
                    building_id = excluded.building_id,
                    project_id = excluded.project_id,
                    work_item_id = excluded.work_item_id,
                    burst_id = excluded.burst_id,
                    status = excluded.status,
                    started_at = excluded.started_at,
                    span_json = excluded.span_json",
                params![
                    &sp_norm.span_id,
                    &sp_norm.building_id,
                    &sp_norm.project_id,
                    &sp_norm.work_item_id,
                    &sp_norm.burst_id,
                    &sp_norm.status,
                    &started,
                    &json,
                ],
            )
            .map_err(sqlite_err)?;
        }

        for iv in interventions {
            let json = serde_json::to_string(iv)?;
            let created = format_ts(&iv.created_at);
            tx.execute(
                "INSERT INTO interventions (
                    intervention_id, project_id, created_at, intervention_json
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(intervention_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    intervention_json = excluded.intervention_json",
                params![&iv.intervention_id, &iv.project_id, &created, &json],
            )
            .map_err(sqlite_err)?;
        }

        for pd in placements {
            let json = serde_json::to_string(pd)?;
            let created = format_ts(&pd.timestamp);
            tx.execute(
                "INSERT INTO placement_decisions (
                    decision_id, project_id, chosen_node_id, created_at, decision_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(decision_id) DO UPDATE SET
                    decision_json = excluded.decision_json",
                params![
                    &pd.decision_id,
                    &pd.project_id,
                    &pd.chosen_node_id,
                    &created,
                    &json,
                ],
            )
            .map_err(sqlite_err)?;
        }

        for notif in completion_notifs {
            if let (Some(pid), Some(wid)) = (
                notif.get("project_id").and_then(|v| v.as_str()),
                notif.get("work_item_id").and_then(|v| v.as_str()),
            ) {
                let mid = notif.get("message_id").and_then(|v| v.as_str());
                let ts = notif
                    .get("delivered_at")
                    .and_then(|v| v.as_str())
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(Utc::now);
                let dedup_key = format!("{pid}::{wid}");
                let ts_s = format_ts(&ts);
                tx.execute(
                    "INSERT INTO completion_notifications (
                        dedup_key, project_id, work_item_id, message_id, delivered_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(dedup_key) DO NOTHING",
                    params![&dedup_key, pid, wid, mid, &ts_s],
                )
                .map_err(sqlite_err)?;
            }
        }

        let effective_conflicts = if conflicts.is_empty() {
            let mut open: std::collections::BTreeMap<String, anvil_protocol::WorkspaceSyncConflictDto> =
                std::collections::BTreeMap::new();
            for env in events {
                match &env.event {
                    DaemonEvent::WorkspaceSyncConflictDetected { conflict } => {
                        open.insert(conflict.conflict_id.clone(), conflict.clone());
                    }
                    DaemonEvent::WorkspaceSyncConflictResolved { conflict_id, .. } => {
                        open.remove(conflict_id);
                    }
                    _ => {}
                }
            }
            open.into_values().collect()
        } else {
            conflicts.to_vec()
        };

        for conflict in &effective_conflicts {
            let json = serde_json::to_string(conflict)?;
            let detected = format_ts(&conflict.detected_at);
            tx.execute(
                "INSERT INTO workspace_sync_conflicts (
                    conflict_id, project_id, detected_at, conflict_json
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![
                    &conflict.conflict_id,
                    &conflict.project_id,
                    &detected,
                    &json
                ],
            )
            .map_err(sqlite_err)?;
        }

        // C7: Restore `burst_traces`, `inbox_dismissals`, `watcher_cooldowns`, and
        // `inbox_curation_decisions` inside the same ACID transaction.
        Self::merge_extra_rows(tx, extra_rows)?;
        if std::env::var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE")
            .ok()
            .as_deref()
            == Some("before_commit")
        {
            return Err(RuntimeError::Storage(
                "injected fault at stage 'before_commit'".to_string(),
            ));
        }

        Ok(effective_conflicts)
    }

    /// Load persisted election `(term, voted_for)` metadata atomically in a single query (`M6`).
    /// Fails closed if a non-empty `'term'` value cannot be parsed as `u64` or if storage fails.
    pub fn load_election_state(&self) -> Result<(u64, Option<NodeId>)> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT key, value FROM cluster_meta WHERE key IN ('term', 'voted_for')")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(sqlite_err)?;
            let mut raw_term: Option<String> = None;
            let mut raw_voted_for: Option<String> = None;
            for row in rows {
                let (k, v) = row.map_err(sqlite_err)?;
                match k.as_str() {
                    "term" => raw_term = Some(v),
                    "voted_for" => raw_voted_for = Some(v),
                    _ => {}
                }
            }
            let term = match raw_term.as_deref().map(str::trim) {
                None | Some("") => 0,
                Some(s) => s.parse::<u64>().map_err(|e| {
                    RuntimeError::Storage(format!(
                        "corrupt persisted election term '{s}' in cluster_meta: {e}"
                    ))
                })?,
            };
            let voted_for = raw_voted_for
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(NodeId::new);
            Ok((term, voted_for))
        })
    }

    /// Persist election `(term, voted_for)` atomically so restarts never double-vote in a term (`H4`).
    pub fn save_election_state(&self, term: u64, voted_for: Option<&NodeId>) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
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

    /// Load any persisted unresolved partition-divergence summary across restarts (`ANV-07`).
    pub fn load_pending_reconciliation(&self) -> Result<Option<anvil_protocol::ReconciliationSummaryDto>> {
        let Some(raw) = self.get_meta("runtime:pending_reconciliation_json")? else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| RuntimeError::Storage(format!("decode pending_reconciliation: {e}")))
    }

    /// Persist or clear the unresolved partition-divergence summary in `cluster_meta` (`ANV-07`).
    pub fn save_pending_reconciliation(
        &self,
        pending: Option<&anvil_protocol::ReconciliationSummaryDto>,
    ) -> Result<()> {
        match pending {
            Some(summary) => {
                let raw = serde_json::to_string(summary)
                    .map_err(|e| RuntimeError::Storage(format!("encode pending_reconciliation: {e}")))?;
                self.set_meta("runtime:pending_reconciliation_json", &raw)
            }
            None => self.with_conn(|conn| {
                conn.execute(
                    "DELETE FROM cluster_meta WHERE key = 'runtime:pending_reconciliation_json'",
                    [],
                )
                .map_err(sqlite_err)?;
                Ok(())
            }),
        }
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

    /// Atomically read-modify-write a JSON document stored in `cluster_meta` inside an
    /// `Immediate` database transaction, failing closed on corrupt JSON instead of silently
    /// overwriting it with defaults (`M5`).
    pub fn update_meta_json_tx<T, F, R>(&self, key: &str, f: F) -> Result<R>
    where
        T: serde::de::DeserializeOwned + serde::Serialize + Default,
        F: FnOnce(&mut T) -> Result<(bool, R)>,
    {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT value FROM cluster_meta WHERE key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let mut value: T = match raw {
                Some(ref s) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| {
                    RuntimeError::Storage(format!("corrupt cluster_meta JSON for '{key}': {e}"))
                })?,
                _ => T::default(),
            };
            let (changed, out) = f(&mut value)?;
            if changed {
                let encoded = serde_json::to_string(&value)?;
                tx.execute(
                    "INSERT INTO cluster_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, encoded],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(out)
        })
    }

    /// Atomically read-modify-write TWO related JSON documents stored in `cluster_meta` inside
    /// ONE `Immediate` database transaction (`H5`), failing closed on corrupt JSON and rolling
    /// back both keys if either serialization or write fails.
    pub fn update_meta_json_pair_tx<T1, T2, F, R>(&self, key1: &str, key2: &str, f: F) -> Result<R>
    where
        T1: serde::de::DeserializeOwned + serde::Serialize + Default,
        T2: serde::de::DeserializeOwned + serde::Serialize + Default,
        F: FnOnce(&mut T1, &mut T2) -> Result<(bool, bool, R)>,
    {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw1: Option<String> = tx
                .query_row(
                    "SELECT value FROM cluster_meta WHERE key = ?1",
                    params![key1],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let raw2: Option<String> = tx
                .query_row(
                    "SELECT value FROM cluster_meta WHERE key = ?1",
                    params![key2],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let mut val1: T1 = match raw1 {
                Some(ref s) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| {
                    RuntimeError::Storage(format!("corrupt cluster_meta JSON for '{key1}': {e}"))
                })?,
                _ => T1::default(),
            };
            let mut val2: T2 = match raw2 {
                Some(ref s) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| {
                    RuntimeError::Storage(format!("corrupt cluster_meta JSON for '{key2}': {e}"))
                })?,
                _ => T2::default(),
            };
            let (changed1, changed2, out) = f(&mut val1, &mut val2)?;
            if changed1 {
                let encoded1 = serde_json::to_string(&val1)?;
                tx.execute(
                    "INSERT INTO cluster_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key1, encoded1],
                )
                .map_err(sqlite_err)?;
            }
            if changed2 {
                let encoded2 = serde_json::to_string(&val2)?;
                tx.execute(
                    "INSERT INTO cluster_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key2, encoded2],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(out)
        })
    }

    /// Read and strictly decode a JSON document stored in `cluster_meta`, surfacing parse errors
    /// instead of silently discarding corrupt metadata (`M5`).
    pub fn get_meta_json<T>(&self, key: &str) -> Result<Option<T>>
    where
        T: serde::de::DeserializeOwned,
    {
        let Some(raw) = self.get_meta(key)? else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| RuntimeError::Storage(format!("corrupt cluster_meta JSON for '{key}': {e}")))
    }

    /// Append a new locally originated event to the durable log, assigning the next monotonic `seq`.
    pub fn append_event(
        &self,
        term: u64,
        origin_node: &NodeId,
        event: DaemonEvent,
    ) -> Result<DaemonEventEnvelope> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let envelope = self.append_event_tx(&tx, term, origin_node, event)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(envelope)
        })
    }

    fn append_event_tx(
        &self,
        tx: &Transaction<'_>,
        term: u64,
        origin_node: &NodeId,
        event: DaemonEvent,
    ) -> Result<DaemonEventEnvelope> {
        let last_seq: i64 = tx
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM daemon_events", [], |r| {
                r.get(0)
            })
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
        insert_envelope_tx(tx, &envelope, self.should_fail_global_pause_meta_write())?;
        Ok(envelope)
    }

    /// Insert a replicated event envelope from the Leader preserving its exact `(term, seq)`.
    /// If a stale lower-term event occupies `seq` (e.g. a diverged local event from a former leader
    /// before failover), the higher-term Leader event authoritatively replaces it.
    /// Returns `Ok(true)` if newly inserted or replaced, `Ok(false)` if already present at `>= term`.
    pub(crate) fn restore_extra_rows(&self, rows: &ExtraDaemonRuntimeRows) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            Self::merge_extra_rows(&tx, rows)?;
            tx.commit().map_err(sqlite_err)
        })
    }

    fn merge_extra_rows(tx: &Transaction<'_>, extra_rows: &ExtraDaemonRuntimeRows) -> Result<()> {
        for row in &extra_rows.burst_traces {
            if let (Some(bid), Some(cj), Some(rj), Some(ua)) = (
                row.get("burst_id").and_then(|v| v.as_str()),
                row.get("clauses_json").and_then(|v| v.as_str()),
                row.get("routes_json").and_then(|v| v.as_str()),
                row.get("updated_at").and_then(|v| v.as_str()),
            ) {
                tx.execute(
                    "INSERT INTO burst_traces (burst_id, clauses_json, routes_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(burst_id) DO UPDATE SET
                        clauses_json = excluded.clauses_json,
                        routes_json = excluded.routes_json,
                        updated_at = excluded.updated_at",
                    params![bid, cj, rj, ua],
                )
                .map_err(sqlite_err)?;
            } else {
                return Err(RuntimeError::Storage(
                    "malformed snapshot domain row".into(),
                ));
            }
        }
        for row in &extra_rows.inbox_dismissals {
            if let (Some(eid), Some(fp), Some(da)) = (
                row.get("entry_id").and_then(|v| v.as_str()),
                row.get("fingerprint").and_then(|v| v.as_str()),
                row.get("dismissed_at").and_then(|v| v.as_str()),
            ) {
                let exp = row.get("expires_at").and_then(|v| v.as_str());
                tx.execute(
                    "INSERT INTO inbox_dismissals (entry_id, fingerprint, expires_at, dismissed_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(entry_id) DO UPDATE SET
                        fingerprint = excluded.fingerprint,
                        expires_at = excluded.expires_at,
                        dismissed_at = excluded.dismissed_at",
                    params![eid, fp, exp, da],
                )
                .map_err(sqlite_err)?;
            } else {
                return Err(RuntimeError::Storage(
                    "malformed snapshot domain row".into(),
                ));
            }
        }
        for row in &extra_rows.watcher_cooldowns {
            if let (Some(wid), Some(sk), Some(fp), Some(na), Some(cu)) = (
                row.get("watcher_id").and_then(|v| v.as_str()),
                row.get("scope_key").and_then(|v| v.as_str()),
                row.get("fingerprint").and_then(|v| v.as_str()),
                row.get("notified_at").and_then(|v| v.as_str()),
                row.get("cooldown_until").and_then(|v| v.as_str()),
            ) {
                tx.execute(
                    "INSERT INTO watcher_cooldowns (watcher_id, scope_key, fingerprint, notified_at, cooldown_until)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(watcher_id, scope_key) DO UPDATE SET
                        fingerprint = excluded.fingerprint,
                        notified_at = excluded.notified_at,
                        cooldown_until = excluded.cooldown_until",
                    params![wid, sk, fp, na, cu],
                )
                .map_err(sqlite_err)?;
            } else {
                return Err(RuntimeError::Storage(
                    "malformed snapshot domain row".into(),
                ));
            }
        }
        for row in &extra_rows.inbox_curation_decisions {
            if let (Some(eid), Some(fp), Some(dk), Some(reason), Some(cb), Some(ca), Some(ua)) = (
                row.get("entry_id").and_then(|v| v.as_str()),
                row.get("fingerprint").and_then(|v| v.as_str()),
                row.get("decision_kind").and_then(|v| v.as_str()),
                row.get("reason").and_then(|v| v.as_str()),
                row.get("curated_by").and_then(|v| v.as_str()),
                row.get("created_at").and_then(|v| v.as_str()),
                row.get("updated_at").and_then(|v| v.as_str()),
            ) {
                let ur = row
                    .get("user_restored")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                tx.execute(
                    "INSERT INTO inbox_curation_decisions (
                        entry_id, fingerprint, decision_kind, canonical_entry_id, group_key,
                        override_title, override_summary, override_severity, operator_brief_json,
                        original_title, original_category, project_id, reason, law_id,
                        curated_by, expires_at, user_restored, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                     ON CONFLICT(entry_id) DO UPDATE SET
                        fingerprint = excluded.fingerprint,
                        decision_kind = excluded.decision_kind,
                        canonical_entry_id = excluded.canonical_entry_id,
                        group_key = excluded.group_key,
                        override_title = excluded.override_title,
                        override_summary = excluded.override_summary,
                        override_severity = excluded.override_severity,
                        operator_brief_json = excluded.operator_brief_json,
                        original_title = excluded.original_title,
                        original_category = excluded.original_category,
                        project_id = excluded.project_id,
                        reason = excluded.reason,
                        law_id = excluded.law_id,
                        curated_by = excluded.curated_by,
                        expires_at = excluded.expires_at,
                        user_restored = excluded.user_restored,
                        updated_at = excluded.updated_at",
                    params![
                        eid,
                        fp,
                        dk,
                        row.get("canonical_entry_id").and_then(|v| v.as_str()),
                        row.get("group_key").and_then(|v| v.as_str()),
                        row.get("override_title").and_then(|v| v.as_str()),
                        row.get("override_summary").and_then(|v| v.as_str()),
                        row.get("override_severity").and_then(|v| v.as_str()),
                        row.get("operator_brief_json").and_then(|v| v.as_str()),
                        row.get("original_title").and_then(|v| v.as_str()),
                        row.get("original_category").and_then(|v| v.as_str()),
                        row.get("project_id").and_then(|v| v.as_str()),
                        reason,
                        row.get("law_id").and_then(|v| v.as_str()),
                        cb,
                        row.get("expires_at").and_then(|v| v.as_str()),
                        ur,
                        ca,
                        ua,
                    ],
                )
                .map_err(sqlite_err)?;
            } else {
                return Err(RuntimeError::Storage(
                    "malformed snapshot domain row".into(),
                ));
            }
        }

        Ok(())
    }

    pub fn insert_replicated_event(&self, envelope: &DaemonEventEnvelope) -> Result<bool> {
        let fail_gp_meta = self.should_fail_global_pause_meta_write();
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            if !prepare_replica_slot(&tx, envelope)? {
                return Ok(false);
            }
            insert_envelope_tx(&tx, envelope, fail_gp_meta)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(true)
        })
    }

    /// Insert a batch of replicated/restored event envelopes inside ONE atomic `Immediate`
    /// transaction (1000x faster than per-event commits during profile switching and snapshot restore).
    pub fn insert_replicated_events_batch(
        &self,
        envelopes: &[DaemonEventEnvelope],
    ) -> Result<Vec<DaemonEventEnvelope>> {
        if envelopes.is_empty() {
            return Ok(Vec::new());
        }
        let fail_gp_meta = self.should_fail_global_pause_meta_write();
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut inserted = Vec::with_capacity(envelopes.len());
            for envelope in envelopes {
                if !prepare_replica_slot(&tx, envelope)? {
                    continue;
                }
                insert_envelope_tx(&tx, envelope, fail_gp_meta)?;
                inserted.push(envelope.clone());
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(inserted)
        })
    }

    /// Query durable events strictly after `after_seq`, filtered in SQL by `topics` and optional
    /// `destination`, returning exact pagination metadata (`has_more`, `total_matching`, `next_after_seq`).
    pub fn events_after_paginated(
        &self,
        after_seq: u64,
        topics: &[SubscriptionTopic],
        destination: Option<&str>,
        limit: usize,
    ) -> Result<EventsPageResult> {
        let cap = limit.clamp(1, 5000);
        self.with_conn(|conn| {
            let head_cursor = Self::head_cursor_on_conn(conn)?;
            let mut where_clauses = vec![
                "seq > ?1".to_string(),
                "event_kind != 'idempotency_recorded'".to_string(),
            ];
            let mut sql_params: Vec<DbValue> = vec![DbValue::Int(after_seq as i64)];

            if !topics.is_empty() {
                let mut placeholders = Vec::with_capacity(topics.len());
                for t in topics {
                    sql_params.push(DbValue::Text(t.as_str().to_string()));
                    placeholders.push(format!("?{}", sql_params.len()));
                }
                where_clauses.push(format!("topic IN ({})", placeholders.join(", ")));
            }
            if let Some(dest) = destination {
                sql_params.push(DbValue::Text(dest.to_string()));
                let idx = sql_params.len();
                where_clauses.push(format!("(destination IS NULL OR destination = ?{idx})"));
            }

            let where_sql = where_clauses.join(" AND ");
            let count_sql = format!("SELECT COUNT(*) FROM daemon_events WHERE {where_sql}");
            let total_matching: i64 = conn
                .query_row(
                    &count_sql,
                    params_from_iter(sql_params.iter()),
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;

            let mut page_params = sql_params;
            page_params.push(DbValue::Int((cap + 1) as i64));
            let limit_idx = page_params.len();
            let page_sql = format!(
                "SELECT seq, envelope_json FROM daemon_events
                 WHERE {where_sql}
                 ORDER BY seq ASC
                 LIMIT ?{limit_idx}"
            );
            let mut stmt = conn.prepare(&page_sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params_from_iter(page_params.iter()), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(sqlite_err)?;

            let mut events = Vec::with_capacity(cap);
            let mut has_more = false;
            let mut last_seq = after_seq;
            for row in rows {
                let (seq_i, raw) = row.map_err(sqlite_err)?;
                if events.len() >= cap {
                    has_more = true;
                    break;
                }
                let seq = seq_i.max(0) as u64;
                let env: DaemonEventEnvelope = serde_json::from_str(&raw).map_err(|err| {
                    RuntimeError::Storage(format!("invalid event at sequence {seq}: {err}"))
                })?;
                if env.cursor.seq != seq || seq <= last_seq {
                    return Err(RuntimeError::Storage(format!(
                        "invalid replay cursor at sequence {seq}"
                    )));
                }
                last_seq = seq;
                events.push(env);
            }
            let next_after_seq = if has_more {
                last_seq
            } else {
                last_seq.max(head_cursor.seq)
            };
            Ok(EventsPageResult {
                events,
                next_after_seq,
                has_more,
                total_matching: total_matching.max(0) as u64,
                head_cursor,
            })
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
        Ok(self
            .events_after_paginated(after_seq, topics, destination, limit)?
            .events)
    }

    /// Query all durable events strictly after `after_seq` (used for follower replication & complete snapshot export).
    pub fn all_events_after(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        let cap = limit.clamp(1, 50_000);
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
                let env = serde_json::from_str::<DaemonEventEnvelope>(&raw)?;
                out.push(env);
            }
            Ok(out)
        })
    }

    /// Query the most recent `limit` durable events, returned in ascending `seq` order.
    pub fn recent_events(&self, limit: usize) -> Result<Vec<DaemonEventEnvelope>> {
        let cap = limit.clamp(1, 50_000) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT envelope_json FROM daemon_events
                     ORDER BY seq DESC
                     LIMIT ?1",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                let env = serde_json::from_str::<DaemonEventEnvelope>(&raw)?;
                out.push(env);
            }
            out.reverse();
            Ok(out)
        })
    }

    /// Query the most recent `limit` durable events matching any of `kinds`, returned in
    /// ascending `seq` order.
    pub fn recent_events_by_kinds(
        &self,
        kinds: &[&str],
        limit: usize,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let cap = limit.clamp(1, 50_000) as i64;
        self.with_conn(|conn| {
            let placeholders = (1..=kinds.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT envelope_json FROM daemon_events
                 WHERE event_kind IN ({placeholders})
                 ORDER BY seq DESC
                 LIMIT ?{}",
                kinds.len() + 1
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
            let mut values: Vec<DbValue> = kinds
                .iter()
                .map(|k| DbValue::Text((*k).to_string()))
                .collect();
            values.push(DbValue::Int(cap));
            let rows = stmt
                .query_map(params_from_iter(values.iter()), |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                let env = serde_json::from_str::<DaemonEventEnvelope>(&raw)?;
                out.push(env);
            }
            out.reverse();
            Ok(out)
        })
    }

    /// Filtered read-only query of `daemon_events` (works identically on SQLite and PostgreSQL),
    /// returning newest-first lightweight rows so diagnostic tools never have to deserialize
    /// oversized KB blobs just to inspect project timelines or Quota Strategist actions.
    pub fn query_daemon_events_filtered(
        &self,
        project_id: Option<&str>,
        event_kinds: &[String],
        exclude_kinds: &[String],
        search: Option<&str>,
        since_iso: Option<&str>,
        limit: usize,
    ) -> Result<Vec<StoredDaemonEventRow>> {
        let cap = limit.clamp(1, 200) as i64;
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<DbValue> = Vec::new();

        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            let pat = format!("%{}%", pid.to_ascii_lowercase());
            let idx = values.len() + 1;
            clauses.push(format!(
                "(LOWER(destination) LIKE ?{idx} OR LOWER(envelope_json) LIKE ?{idx})"
            ));
            values.push(DbValue::Text(pat));
        }

        if !event_kinds.is_empty() {
            let mut phs = Vec::with_capacity(event_kinds.len());
            for k in event_kinds {
                let idx = values.len() + 1;
                phs.push(format!("?{idx}"));
                values.push(DbValue::Text(k.trim().to_string()));
            }
            clauses.push(format!("event_kind IN ({})", phs.join(", ")));
        }

        if !exclude_kinds.is_empty() {
            let mut phs = Vec::with_capacity(exclude_kinds.len());
            for k in exclude_kinds {
                let idx = values.len() + 1;
                phs.push(format!("?{idx}"));
                values.push(DbValue::Text(k.trim().to_string()));
            }
            clauses.push(format!("event_kind NOT IN ({})", phs.join(", ")));
        }

        if let Some(q) = search.map(str::trim).filter(|s| !s.is_empty()) {
            let pat = format!("%{}%", q.to_ascii_lowercase());
            let idx = values.len() + 1;
            clauses.push(format!(
                "(LOWER(event_kind) LIKE ?{idx} OR LOWER(topic) LIKE ?{idx} OR LOWER(destination) LIKE ?{idx} OR LOWER(envelope_json) LIKE ?{idx})"
            ));
            values.push(DbValue::Text(pat));
        }

        if let Some(since) = since_iso.map(str::trim).filter(|s| !s.is_empty()) {
            let idx = values.len() + 1;
            clauses.push(format!("created_at >= ?{idx}"));
            values.push(DbValue::Text(since.to_string()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let limit_idx = values.len() + 1;
        values.push(DbValue::Int(cap));
        let sql = format!(
            "SELECT seq, term, topic, destination, event_kind, created_at, envelope_json
             FROM daemon_events
             {where_sql}
             ORDER BY seq DESC
             LIMIT ?{limit_idx}"
        );

        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params_from_iter(values.iter()), |r| {
                    Ok(StoredDaemonEventRow {
                        seq: r.get::<_, i64>(0)?.max(0) as u64,
                        term: r.get::<_, i64>(1)?.max(0) as u64,
                        topic: r.get::<_, String>(2)?,
                        destination: r.get::<_, String>(3).unwrap_or_default(),
                        event_kind: r.get::<_, String>(4)?,
                        created_at: r.get::<_, String>(5)?,
                        envelope_json: r.get::<_, String>(6)?,
                    })
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    /// Return row counts across the canonical control-plane tables in `DaemonStore`.
    pub fn query_table_row_counts(&self) -> Result<BTreeMap<String, i64>> {
        const TABLES: &[&str] = &[
            "daemon_events",
            "execution_spans",
            "execution_checkpoints",
            "interventions",
            "placement_decisions",
            "question_prompts",
            "pending_replies",
            "global_goals",
            "goal_dispatches",
            "workspace_sync_conflicts",
            "watcher_cooldowns",
            "inbox_curation_decisions",
            "specialist_report_handoffs",
            "burst_traces",
            "paired_devices",
        ];
        self.with_conn(|conn| {
            let mut counts = BTreeMap::new();
            for &table in TABLES {
                let sql = format!("SELECT COUNT(*) FROM {table}");
                if let Ok(cnt) = conn.query_row(&sql, [], |r| r.get::<_, i64>(0)) {
                    counts.insert(table.to_string(), cnt);
                }
            }
            Ok(counts)
        })
    }

    /// Query durable events in an inclusive sequence range `[from_seq, to_seq]`, ascending.
    pub fn events_in_range(
        &self,
        from_seq_inclusive: u64,
        to_seq_inclusive: Option<u64>,
        limit: usize,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        let cap = limit.clamp(1, 50_000) as i64;
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(to_seq) = to_seq_inclusive {
                let mut stmt = conn
                    .prepare(
                        "SELECT envelope_json FROM daemon_events
                         WHERE seq >= ?1 AND seq <= ?2
                         ORDER BY seq ASC
                         LIMIT ?3",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(
                        params![from_seq_inclusive as i64, to_seq as i64, cap],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(sqlite_err)?;
                for row in rows {
                    let raw = row.map_err(sqlite_err)?;
                    out.push(serde_json::from_str::<DaemonEventEnvelope>(&raw)?);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT envelope_json FROM daemon_events
                         WHERE seq >= ?1
                         ORDER BY seq ASC
                         LIMIT ?2",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![from_seq_inclusive as i64, cap], |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(sqlite_err)?;
                for row in rows {
                    let raw = row.map_err(sqlite_err)?;
                    out.push(serde_json::from_str::<DaemonEventEnvelope>(&raw)?);
                }
            }
            Ok(out)
        })
    }

    /// Locate a specific `UserMessageAccepted` event by `message_id` regardless of event log size.
    pub fn find_user_message_event(&self, message_id: &str) -> Result<Option<DaemonEventEnvelope>> {
        let needle = format!("\"{}\"", message_id.replace('"', ""));
        let like_pat = format!("%{needle}%");
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT envelope_json FROM daemon_events
                     WHERE event_kind = 'user_message_accepted'
                       AND envelope_json LIKE ?1
                     ORDER BY seq DESC
                     LIMIT 32",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![like_pat], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                let env = serde_json::from_str::<DaemonEventEnvelope>(&raw)?;
                if let DaemonEvent::UserMessageAccepted {
                    message_id: ref mid,
                    ..
                } = env.event
                    && mid == message_id
                {
                    return Ok(Some(env));
                }
            }
            Ok(None)
        })
    }

    /// Resolve a batch of `UserMessageAccepted` events by exact `message_id`, ascending by `seq`.
    pub fn find_user_message_events_by_ids(
        &self,
        message_ids: &[String],
    ) -> Result<Vec<DaemonEventEnvelope>> {
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for mid in message_ids {
            if !seen.insert(mid.as_str()) {
                continue;
            }
            if let Some(env) = self.find_user_message_event(mid)? {
                found.push(env);
            }
        }
        found.sort_by_key(|e| e.cursor.seq);
        Ok(found)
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
        self.with_conn(|conn| {
            let head_cursor = Self::head_cursor_on_conn(conn)?;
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
                    && let Some(mut entry) = envelope_to_timeline_entry(&env)
                {
                    for w in &mut entry.widgets {
                        if let ChatWidgetDto::QuestionPrompt(qp) = w
                            && let Ok(Some(latest_json)) = conn
                                .query_row(
                                    "SELECT prompt_json FROM question_prompts WHERE prompt_id = ?1",
                                    params![&qp.prompt_id],
                                    |r| r.get::<_, String>(0),
                                )
                                .optional()
                            && let Ok(latest) = serde_json::from_str::<QuestionPromptDto>(&latest_json)
                        {
                            *qp = latest;
                        }
                    }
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
            let mapper = |r: &DbRow<'_>| -> DbResult<PendingReplyItem> {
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
                    question_prompt: None,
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
            let mut filtered = Vec::with_capacity(out.len());
            for mut item in out {
                if let Ok(Some(prompt_json)) = conn
                    .query_row(
                        "SELECT prompt_json FROM question_prompts WHERE message_id = ?1 LIMIT 1",
                        params![&item.message_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    && let Ok(qp) = serde_json::from_str::<QuestionPromptDto>(&prompt_json)
                {
                    if !qp.status.is_open() {
                        continue;
                    }
                    item.question_prompt = Some(qp);
                }
                filtered.push(item);
            }
            Ok(filtered)
        })
    }

    /// Check after acquiring the database lock, and again before commit in
    /// case the write itself blocked. Read the epoch on the same connection.
    fn inbox_write<T>(
        &self,
        gate: Option<&dyn Fn(u64) -> bool>,
        write: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let check = || -> Result<()> {
                let Some(gate) = gate else {
                    return Ok(());
                };
                let epoch = tx
                    .query_row(
                        "SELECT value FROM cluster_meta WHERE key = 'runtime:state_epoch'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?
                    .map(|v| v.parse::<u64>())
                    .transpose()
                    .map_err(|_| RuntimeError::Storage("invalid runtime epoch".into()))?
                    .unwrap_or(0);
                if !gate(epoch) {
                    return Err(RuntimeError::Conflict("stale Inbox Steward pass".into()));
                }
                Ok(())
            };
            check()?;
            let value = write(&tx)?;
            check()?;
            tx.commit().map_err(sqlite_err)?;
            Ok(value)
        })
    }

    pub fn upsert_question_prompt(
        &self,
        prompt: &QuestionPromptDto,
        message_id: Option<&str>,
    ) -> Result<()> {
        self.inbox_write(None, |tx| {
            upsert_question_prompt_conn(tx, prompt, message_id)
        })
    }

    pub(crate) fn update_steward_prompt(
        &self,
        prompt: &QuestionPromptDto,
        gate: &dyn Fn(u64) -> bool,
    ) -> Result<()> {
        self.inbox_write(Some(gate), |tx| {
            upsert_question_prompt_conn(tx, prompt, None)
        })
    }

    /// Upgrade pre-card proposals once. Never discard an unreadable legacy map, and never
    /// resurrect a closed card from an older copy in cluster_meta.
    pub(crate) fn migrate_spec_cards(&self) -> Result<()> {
        use crate::attached_tools::{
            META_PENDING_SPEC_AMENDMENTS_JSON, PendingProductSpecAmendment,
        };
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sqlite_err)?;
            let raw: Option<String> = tx.query_row(
                "SELECT value FROM cluster_meta WHERE key = ?1",
                params![META_PENDING_SPEC_AMENDMENTS_JSON], |r| r.get(0),
            ).optional().map_err(sqlite_err)?;
            if let Some(raw) = raw {
                let legacy: BTreeMap<String, PendingProductSpecAmendment> = serde_json::from_str(&raw)?;
                for (id, old) in legacy {
                    let json: Option<String> = tx.query_row(
                        "SELECT prompt_json FROM question_prompts WHERE prompt_id = ?1 AND status = 'pending'",
                        params![&id], |r| r.get(0),
                    ).optional().map_err(sqlite_err)?;
                    let Some(json) = json else { continue };
                    let mut prompt: QuestionPromptDto = serde_json::from_str(&json)?;
                    if old.prompt_id != id || prompt.prompt_id != id
                        || prompt.project_id.as_deref() != Some(&old.project_id)
                        || anvil_protocol::ProductSpecApplyMode::parse(&old.mode).is_none()
                    {
                        return Err(RuntimeError::Storage(format!("invalid legacy Product Spec amendment {id}")));
                    }
                    if prompt.product_spec_change.as_ref().is_none_or(|card| card.prompt_id.is_empty()) {
                        prompt.product_spec_change = Some(old.to_card_dto());
                        upsert_question_prompt_conn(&tx, &prompt, None)?;
                    }
                }
                tx.execute("DELETE FROM cluster_meta WHERE key = ?1", params![META_PENDING_SPEC_AMENDMENTS_JSON])
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)
        })
    }

    pub(crate) fn pending_spec_cards(
        &self,
        project_id: &str,
    ) -> Result<Vec<anvil_protocol::ProductSpecChangeCardDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT prompt_id, prompt_json FROM question_prompts
                 WHERE lower(project_id) = lower(?1) AND status = 'pending' ORDER BY created_at, prompt_id"
            ).map_err(sqlite_err)?;
            let rows = stmt.query_map(params![project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            }).map_err(sqlite_err)?;
            let mut cards = Vec::new();
            for row in rows {
                let (id, raw) = row.map_err(sqlite_err)?;
                let prompt: QuestionPromptDto = serde_json::from_str(&raw)?;
                if prompt.product_spec_change.is_none() && prompt.questions.iter().any(|q|
                    q.id == crate::attached_tools::PRODUCT_SPEC_AMENDMENT_QUESTION_ID)
                {
                    return Err(RuntimeError::Storage(format!("missing Product Spec card {id}")));
                }
                if let Some(card) = prompt.product_spec_change {
                    if card.prompt_id != id || prompt.prompt_id != id || !prompt.status.is_open()
                        || !card.project_id.eq_ignore_ascii_case(project_id)
                        || prompt.project_id.as_deref() != Some(&card.project_id)
                    {
                        return Err(RuntimeError::Storage(format!("invalid Product Spec card {id}")));
                    }
                    cards.push(card);
                }
            }
            Ok(cards)
        })
    }

    /// Admission, topic deduplication and all replication events commit together.
    pub(crate) fn stage_spec_prompts(
        &self,
        candidates: Vec<QuestionPromptDto>,
        cooldown: u64,
        term: u64,
        node: &NodeId,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        use crate::inbox_ingress::QuestionAdmissionResult::*;
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut events = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                let prompt =
                    match Self::admit_question_prompt_tx(&tx, candidate, cooldown, Utc::now())? {
                        AdmittedNew(p) | UpdatedExisting(p) => p,
                        AlreadyResolved { .. } => {
                            return Err(RuntimeError::Conflict(
                                "Product Spec card already resolved".into(),
                            ));
                        }
                    };
                events.push(
                    self.append_event_tx(
                        &tx,
                        term,
                        node,
                        DaemonEvent::QuestionPromptUpdated {
                            destination: prompt
                                .destination
                                .clone()
                                .unwrap_or_else(|| "local_chat".into()),
                            prompt,
                        },
                    )?,
                );
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(events)
        })
    }

    /// Compare the complete pending revision, including any previous write intent. Keeping
    /// applying cards pending makes recovery visible to older clients and snapshot readers.
    pub(crate) fn transition_spec_prompt(
        &self,
        expected: &QuestionPromptDto,
        next: &QuestionPromptDto,
        term: u64,
        node: &NodeId,
        mirror: Option<DaemonEvent>,
    ) -> Result<Vec<DaemonEventEnvelope>> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sqlite_err)?;
            let conflict = || RuntimeError::Conflict(format!("Product Spec card '{}' changed or was already resolved", expected.prompt_id));
            let raw: String = tx.query_row(
                "SELECT prompt_json FROM question_prompts WHERE prompt_id = ?1 AND status = 'pending'",
                params![&expected.prompt_id], |r| r.get(0),
            ).optional().map_err(sqlite_err)?.ok_or_else(conflict)?;
            if serde_json::from_str::<QuestionPromptDto>(&raw)? != *expected
                || next.prompt_id != expected.prompt_id
                || tx.execute(
                    "UPDATE question_prompts SET prompt_json = ?1, status = ?2
                     WHERE prompt_id = ?3 AND status = 'pending' AND prompt_json = ?4",
                    params![serde_json::to_string(next)?, next.status.as_str(), &expected.prompt_id, raw]
                ).map_err(sqlite_err)? != 1
            {
                return Err(conflict());
            }
            let mut events = Vec::new();
            if let Some(event) = mirror {
                events.push(self.append_event_tx(&tx, term, node, event)?);
            }
            let decision = self.append_event_tx(&tx, term, node, DaemonEvent::QuestionPromptUpdated {
                destination: next.destination.clone().unwrap_or_else(|| "local_chat".into()),
                prompt: next.clone(),
            })?;
            let resolved_by_seq = decision.cursor.seq;
            events.push(decision);
            if !next.status.is_open() {
                let reply: Option<(String, String)> = tx.query_row(
                    "SELECT p.message_id, p.destination FROM pending_replies p JOIN question_prompts q
                     ON q.message_id = p.message_id WHERE p.resolved = 0 AND q.prompt_id = ?1",
                    params![&expected.prompt_id], |r| Ok((r.get(0)?, r.get(1)?)),
                ).optional().map_err(sqlite_err)?;
                if let Some((message_id, destination)) = reply {
                    events.push(self.append_event_tx(&tx, term, node, DaemonEvent::PendingReplyResolved {
                        message_id, destination, resolved_by_seq,
                    })?);
                }
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(events)
        })
    }

    pub fn get_question_prompt(&self, prompt_id: &str) -> Result<Option<QuestionPromptDto>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT prompt_json FROM question_prompts WHERE prompt_id = ?1",
                    params![prompt_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(raw
                .map(|s| serde_json::from_str::<QuestionPromptDto>(&s))
                .transpose()?)
        })
    }

    pub fn find_message_id_for_prompt(&self, prompt_id: &str) -> Result<Option<String>> {
        self.with_conn(|conn| {
            let raw: Option<Option<String>> = conn
                .query_row(
                    "SELECT message_id FROM question_prompts WHERE prompt_id = ?1",
                    params![prompt_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(raw.flatten().filter(|s| !s.trim().is_empty()))
        })
    }

    pub fn find_question_prompt_by_message_id(
        &self,
        message_id: &str,
    ) -> Result<Option<QuestionPromptDto>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT prompt_json FROM question_prompts WHERE message_id = ?1 LIMIT 1",
                    params![message_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(raw.and_then(|s| serde_json::from_str::<QuestionPromptDto>(&s).ok()))
        })
    }

    /// Reconcile any legacy/orphaned `pending_replies` rows still marked `resolved = 0` whose
    /// paired `question_prompts` row is already closed (`answered`, `dismissed`, `superseded`,
    /// or `expired`), returning `(message_id, destination)` pairs that were healed.
    pub fn reconcile_stale_pending_replies(&self) -> Result<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let stale: Vec<(String, String)> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT pr.message_id, pr.destination
                         FROM pending_replies pr
                         INNER JOIN question_prompts qp ON qp.message_id = pr.message_id
                         WHERE pr.resolved = 0 AND qp.status != 'pending'",
                    )
                    .map_err(sqlite_err)?;
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .map_err(sqlite_err)?
                    .filter_map(|r| r.ok())
                    .collect()
            };
            for (mid, _) in &stale {
                tx.execute(
                    "UPDATE pending_replies SET resolved = 1 WHERE message_id = ?1",
                    params![mid],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(stale)
        })
    }

    pub(crate) fn has_pending_operator_input(&self, project_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT CASE WHEN EXISTS (
                    SELECT 1 FROM question_prompts
                    WHERE lower(project_id) = lower(?1) AND status = 'pending'
                 ) OR EXISTS (
                    SELECT 1 FROM pending_replies p
                    WHERE lower(p.project_id) = lower(?1) AND p.resolved = 0
                    AND NOT EXISTS (
                        SELECT 1 FROM question_prompts q
                        WHERE q.message_id = p.message_id AND q.status <> 'pending'
                    )
                 ) THEN 1 ELSE 0 END",
                params![project_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|pending| pending != 0)
            .map_err(sqlite_err)
        })
    }

    pub fn list_question_prompts(
        &self,
        destination: Option<&str>,
        include_resolved: bool,
    ) -> Result<Vec<QuestionPromptDto>> {
        self.with_conn(|conn| {
            let raw_rows: Vec<String> = match (destination, include_resolved) {
                (Some(dest), true) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT prompt_json FROM question_prompts
                             WHERE destination = ?1
                             ORDER BY created_at DESC LIMIT 80",
                        )
                        .map_err(sqlite_err)?;
                    stmt.query_map(params![dest], |r| r.get::<_, String>(0))
                        .map_err(sqlite_err)?
                        .collect::<DbResult<Vec<_>>>()
                        .map_err(sqlite_err)?
                }
                (Some(dest), false) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT prompt_json FROM question_prompts
                             WHERE destination = ?1 AND status = 'pending'
                             ORDER BY created_at ASC",
                        )
                        .map_err(sqlite_err)?;
                    stmt.query_map(params![dest], |r| r.get::<_, String>(0))
                        .map_err(sqlite_err)?
                        .collect::<DbResult<Vec<_>>>()
                        .map_err(sqlite_err)?
                }
                (None, true) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT prompt_json FROM question_prompts
                             ORDER BY created_at DESC LIMIT 80",
                        )
                        .map_err(sqlite_err)?;
                    stmt.query_map([], |r| r.get::<_, String>(0))
                        .map_err(sqlite_err)?
                        .collect::<DbResult<Vec<_>>>()
                        .map_err(sqlite_err)?
                }
                (None, false) => {
                    let mut stmt = conn
                        .prepare(
                            "SELECT prompt_json FROM question_prompts
                             WHERE status = 'pending'
                             ORDER BY created_at ASC",
                        )
                        .map_err(sqlite_err)?;
                    stmt.query_map([], |r| r.get::<_, String>(0))
                        .map_err(sqlite_err)?
                        .collect::<DbResult<Vec<_>>>()
                        .map_err(sqlite_err)?
                }
            };
            raw_rows
                .into_iter()
                .map(|raw| serde_json::from_str(&raw).map_err(RuntimeError::from))
                .collect()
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
        self.resolve_reply_if(message_id, None)
    }

    pub(crate) fn resolve_reply_if(
        &self,
        message_id: &str,
        gate: Option<&dyn Fn(u64) -> bool>,
    ) -> Result<Option<String>> {
        self.inbox_write(gate, |tx| {
            let dest: Option<String> = tx
                .query_row(
                    "SELECT destination FROM pending_replies WHERE message_id = ?1 AND resolved = 0",
                    params![message_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(destination) = dest else {
                return Ok(None);
            };
            let changed = tx
                .execute(
                    "UPDATE pending_replies SET resolved = 1 WHERE message_id = ?1 AND resolved = 0",
                    params![message_id],
                )
                .map_err(sqlite_err)?;
            Ok(if changed > 0 { Some(destination) } else { None })
        })
    }

    /// Export ALL pending_replies rows (both unresolved and resolved) for lossless snapshots.
    pub fn list_all_pending_replies(&self) -> Result<Vec<PendingReplyItem>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            let mut stmt = conn
                .prepare(
                    "SELECT message_id, seq, destination, project_id, kind, title, content,
                            question, choices_json, created_at, resolved
                     FROM pending_replies
                     ORDER BY seq ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    let choices_json: String = r.get(8)?;
                    let choices: Vec<String> =
                        serde_json::from_str(&choices_json).unwrap_or_default();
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
                        question_prompt: None,
                        created_at: parse_ts(&created_raw),
                        resolved: resolved_int != 0,
                    })
                })
                .map_err(sqlite_err)?;
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    /// Export ALL question_prompts rows (unbounded) for lossless snapshots.
    pub fn list_all_question_prompts(&self) -> Result<Vec<StoredQuestionPromptRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt_json, message_id FROM question_prompts ORDER BY created_at ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (raw, message_id) = row.map_err(sqlite_err)?;
                let prompt: QuestionPromptDto = serde_json::from_str(&raw)?;
                out.push(StoredQuestionPromptRow { prompt, message_id });
            }
            Ok(out)
        })
    }

    /// Export ALL idempotency_keys rows (unbounded) for lossless snapshots.
    pub fn list_all_idempotency_keys(&self) -> Result<Vec<StoredIdempotencyRow>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT key, response_json, created_at FROM idempotency_keys ORDER BY created_at ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(StoredIdempotencyRow {
                        key: r.get(0)?,
                        response_json: r.get(1)?,
                        created_at: r.get(2)?,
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

    /// Batch-restore idempotency_keys rows inside a single SQLite transaction.
    pub fn restore_idempotency_keys(&self, rows: &[StoredIdempotencyRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO idempotency_keys (key, response_json, created_at)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(key) DO UPDATE SET
                            response_json = excluded.response_json,
                            created_at = excluded.created_at",
                    )
                    .map_err(sqlite_err)?;
                for row in rows {
                    stmt.execute(params![&row.key, &row.response_json, &row.created_at])
                        .map_err(sqlite_err)?;
                }
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Encode an idempotent response together with its SHA-256 request-parameter digest (`H3`).
    pub fn encode_idempotency_envelope(
        frame: &DaemonWireFrame,
        request_digest: &str,
    ) -> Result<String> {
        let env = serde_json::json!({
            "__anvil_idem_v": 2,
            "request_digest": request_digest,
            "response": frame,
        });
        Ok(serde_json::to_string(&env)?)
    }

    /// Look up a non-expired (<= 7d TTL) cached idempotent wire response and optional SHA-256
    /// request-parameter digest by `idempotency_key` (`H3`).
    pub fn get_idempotency_entry(
        &self,
        key: &str,
    ) -> Result<Option<(DaemonWireFrame, Option<String>)>> {
        let cutoff = Utc::now() - Duration::days(7);
        self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT response_json, created_at FROM idempotency_keys WHERE key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some((raw, created_at_str)) = row else {
                return Ok(None);
            };
            if parse_ts(&created_at_str) < cutoff {
                return Ok(None);
            }
            let val: serde_json::Value = serde_json::from_str(&raw)?;
            if val
                .get("__anvil_idem_v")
                .and_then(|v| v.as_u64())
                .is_some_and(|v| v == 2)
                && let Some(resp_val) = val.get("response")
            {
                let frame: DaemonWireFrame = serde_json::from_value(resp_val.clone())?;
                let digest = val
                    .get("request_digest")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                return Ok(Some((frame, digest)));
            }
            let frame: DaemonWireFrame = serde_json::from_value(val)?;
            Ok(Some((frame, None)))
        })
    }

    /// Look up a non-expired (<= 7d TTL) cached idempotent wire response by `idempotency_key`.
    pub fn get_idempotency(&self, key: &str) -> Result<Option<DaemonWireFrame>> {
        Ok(self.get_idempotency_entry(key)?.map(|(frame, _)| frame))
    }

    /// Record an idempotent wire response so retries return the exact original outcome.
    pub fn put_idempotency(&self, key: &str, frame: &DaemonWireFrame) -> Result<()> {
        let json = serde_json::to_string(frame)?;
        self.put_idempotency_raw(key, &json)
    }

    /// Record a pre-serialized idempotent wire response JSON (used by Leader commit + Follower replication).
    pub fn put_idempotency_raw(&self, key: &str, response_json: &str) -> Result<()> {
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO idempotency_keys (key, response_json, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET response_json=excluded.response_json, created_at=excluded.created_at
                 WHERE idempotency_keys.created_at < ?4",
                params![key, response_json, now, format_ts(&(Utc::now()-Duration::days(7)))],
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
        self.create_pairing_code_with_scopes(
            label,
            surface,
            ttl_secs,
            AuthScope::default_paired(),
            endpoint_hint,
        )
    }

    pub fn create_pairing_code_with_scopes(
        &self,
        label: String,
        surface: ClientSurface,
        ttl_secs: u64,
        scopes: Vec<AuthScope>,
        endpoint_hint: Option<String>,
    ) -> Result<PairingCodeDto> {
        let normalized_scopes = if scopes.is_empty() {
            AuthScope::default_paired()
        } else {
            AuthScope::normalize_list(scopes)
        };
        let raw_uuid = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
        let code = format!("{}-{}", &raw_uuid[..4], &raw_uuid[4..8]);
        let expires_at = Utc::now() + Duration::seconds(ttl_secs.clamp(30, 86_400) as i64);
        let surface_json = serde_json::to_string(&surface)?;
        let scopes_json = serde_json::to_string(&normalized_scopes)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO pairing_codes (code, label, surface_json, scopes_json, expires_at, claimed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                params![&code, &label, surface_json, scopes_json, format_ts(&expires_at)],
            )
            .map_err(sqlite_err)?;
            Ok(PairingCodeDto {
                code,
                label,
                surface,
                scopes: normalized_scopes,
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
        self.claim_pairing_code_for_caller(code, label_override, surface_override, "default")
    }

    /// Claim a one-time pairing code with per-caller rate limiting (`M2`) scoped by caller IP or
    /// transport bucket (e.g. `"ip:192.168.1.50"`, `"uds"`, `"default"`) so brute-force attempts
    /// from one client never lock out legitimate callers on other IPs/transports.
    pub fn claim_pairing_code_for_caller(
        &self,
        code: &str,
        label_override: Option<String>,
        surface_override: Option<ClientSurface>,
        caller_bucket: &str,
    ) -> Result<ClaimedDeviceTokenDto> {
        const MAX_PAIR_FAILURES: usize = 10;
        const PAIR_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);
        const MAX_TRACKED_BUCKETS: usize = 512;

        let bucket_key = {
            let trimmed = caller_bucket.trim();
            if trimmed.is_empty() {
                "default".to_string()
            } else {
                trimmed.to_string()
            }
        };

        // M1 / M2: Enforce consistent per-caller pairing-claim rate limiting inside the store so
        // `/v1/pair/claim`, `/v1/rpc`, `/v1/ws`, and UDS cannot bypass brute-force protection
        // while keeping each caller IP/transport isolated from global lockouts.
        {
            let mut map = self
                .pair_claim_failures
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if map.len() > MAX_TRACKED_BUCKETS {
                map.retain(|_, q| {
                    while let Some(&front) = q.front() {
                        if now.saturating_duration_since(front) >= PAIR_WINDOW {
                            q.pop_front();
                        } else {
                            break;
                        }
                    }
                    !q.is_empty()
                });
            }
            if let Some(queue) = map.get_mut(&bucket_key) {
                while let Some(&front) = queue.front() {
                    if now.saturating_duration_since(front) >= PAIR_WINDOW {
                        queue.pop_front();
                    } else {
                        break;
                    }
                }
                if queue.len() >= MAX_PAIR_FAILURES {
                    return Err(RuntimeError::RateLimited(
                        "too many failed pairing attempts; try again later".to_string(),
                    ));
                }
            }
        }

        let normalized = code.trim().to_ascii_uppercase();
        let res = self.with_conn(|conn| {
            // H2: Serialize pairing-code claims with `TransactionBehavior::Immediate` and require
            // `claimed_at IS NULL` in the UPDATE so concurrent claims can never mint duplicate tokens.
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let row: Option<(String, String, String, String, Option<String>)> = tx
                .query_row(
                    "SELECT label, surface_json, scopes_json, expires_at, claimed_at
                     FROM pairing_codes WHERE code = ?1",
                    params![&normalized],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .map_err(sqlite_err)?;

            let Some((stored_label, surface_json, scopes_json, expires_raw, claimed_at)) = row
            else {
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
            let changed = tx
                .execute(
                    "UPDATE pairing_codes SET claimed_at = ?2 WHERE code = ?1 AND claimed_at IS NULL",
                    params![&normalized, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(RuntimeError::Unauthorized(
                    "pairing code has already been claimed".to_string(),
                ));
            }

            let surface = surface_override.unwrap_or_else(|| {
                serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile)
            });
            let scopes = serde_json::from_str::<Vec<AuthScope>>(&scopes_json)
                .map(AuthScope::normalize_list)
                .unwrap_or_else(|_| AuthScope::default_paired());
            let final_scopes_json = serde_json::to_string(&scopes)?;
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
                    device_id, label, surface_json, token_hash, scopes_json, created_at, last_used_at, expires_at, revoked_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL)",
                params![
                    &device_id,
                    &label,
                    final_surface_json,
                    token_hash,
                    final_scopes_json,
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
                    scopes,
                    created_at: now,
                    last_used_at: None,
                    expires_at: None,
                    revoked_at: None,
                },
                token: raw_token,
            })
        });

        if let Ok(mut map) = self.pair_claim_failures.lock() {
            if res.is_ok() {
                map.remove(&bucket_key);
            } else {
                let now = Instant::now();
                if map.len() >= MAX_TRACKED_BUCKETS && !map.contains_key(&bucket_key) {
                    map.retain(|_, q| {
                        q.back()
                            .is_some_and(|t| now.saturating_duration_since(*t) < PAIR_WINDOW)
                    });
                }
                map.entry(bucket_key).or_default().push_back(now);
            }
        }
        res
    }

    pub fn verify_device_token(&self, raw_token: &str) -> Result<Option<PairedDeviceDto>> {
        type DeviceRow = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let token_hash = hash_token(raw_token.trim());
        let verified = self.with_conn(|conn| {
            let row: Option<DeviceRow> = conn
                .query_row(
                    "SELECT device_id, label, surface_json, scopes_json, created_at, last_used_at, expires_at, revoked_at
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
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .optional()
                .map_err(sqlite_err)?;

            let Some((
                device_id,
                label,
                surface_json,
                scopes_json,
                created_raw,
                _last_used,
                expires_raw,
                revoked_raw,
            )) = row
            else {
                return Ok(None);
            };
            if revoked_raw.is_some() {
                return Ok(None);
            }
            let expires_at = expires_raw.as_deref().map(parse_ts);
            if expires_at.is_some_and(|exp| Utc::now() > exp) {
                return Ok(None);
            }
            let scopes = serde_json::from_str::<Vec<AuthScope>>(&scopes_json)
                .map(AuthScope::normalize_list)
                .unwrap_or_else(|_| AuthScope::default_paired());
            let now = Utc::now();
            Ok(Some((
                PairedDeviceDto {
                    device_id,
                    label,
                    surface: serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile),
                    scopes,
                    created_at: parse_ts(&created_raw),
                    last_used_at: Some(now),
                    expires_at,
                    revoked_at: None,
                },
                now,
            )))
        })?;

        let Some((dto, now)) = verified else {
            return Ok(None);
        };

        // H16: Debounce `paired_devices.last_used_at` DB writes to at most once per 60s per
        // device and flush asynchronously via `spawn_blocking` when a Tokio runtime is active so
        // read-only authenticated HTTP/WS traffic never acquires a SQLite write lock per request.
        let should_flush = {
            let mut throttle = self
                .device_last_used_throttle
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now_inst = Instant::now();
            if throttle.len() >= 4096 && !throttle.contains_key(&dto.device_id) {
                throttle.retain(|_, t| now_inst.saturating_duration_since(*t) < DEVICE_LAST_USED_DEBOUNCE);
            }
            match throttle.get(&dto.device_id) {
                Some(prev) if now_inst.saturating_duration_since(*prev) < DEVICE_LAST_USED_DEBOUNCE => {
                    false
                }
                _ => {
                    throttle.insert(dto.device_id.clone(), now_inst);
                    true
                }
            }
        };
        if should_flush {
            let device_id_for_update = dto.device_id.clone();
            let ts = format_ts(&now);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let store = self.clone();
                handle.spawn_blocking(move || {
                    let _ = store.with_conn(|conn| {
                        let _ = conn.execute(
                            "UPDATE paired_devices SET last_used_at = ?2 WHERE device_id = ?1",
                            params![&device_id_for_update, &ts],
                        );
                        Ok(())
                    });
                });
            } else {
                let _ = self.with_conn(|conn| {
                    let _ = conn.execute(
                        "UPDATE paired_devices SET last_used_at = ?2 WHERE device_id = ?1",
                        params![&device_id_for_update, &ts],
                    );
                    Ok(())
                });
            }
        }
        Ok(Some(dto))
    }

    pub fn list_devices(&self) -> Result<Vec<PairedDeviceDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT device_id, label, surface_json, scopes_json, created_at, last_used_at, expires_at, revoked_at
                     FROM paired_devices ORDER BY created_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    let surface_json: String = r.get(2)?;
                    let scopes_json: String = r.get(3)?;
                    let created_raw: String = r.get(4)?;
                    let last_raw: Option<String> = r.get(5)?;
                    let expires_raw: Option<String> = r.get(6)?;
                    let revoked_raw: Option<String> = r.get(7)?;
                    Ok(PairedDeviceDto {
                        device_id: r.get(0)?,
                        label: r.get(1)?,
                        surface: serde_json::from_str(&surface_json).unwrap_or(ClientSurface::Mobile),
                        scopes: serde_json::from_str::<Vec<AuthScope>>(&scopes_json)
                            .map(AuthScope::normalize_list)
                            .unwrap_or_else(|_| AuthScope::default_paired()),
                        created_at: parse_ts(&created_raw),
                        last_used_at: last_raw.as_deref().map(parse_ts),
                        expires_at: expires_raw.as_deref().map(parse_ts),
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

    pub fn update_device_scopes(
        &self,
        device_id: &str,
        scopes: Vec<AuthScope>,
    ) -> Result<Option<PairedDeviceDto>> {
        let normalized = AuthScope::normalize_list(scopes);
        let scopes_json = serde_json::to_string(&normalized)?;
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE paired_devices SET scopes_json = ?2 WHERE device_id = ?1 AND revoked_at IS NULL",
                    params![device_id, &scopes_json],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Ok(None);
            }
            let row = conn
                .query_row(
                    "SELECT device_id, label, surface_json, scopes_json, created_at, last_used_at, expires_at, revoked_at
                     FROM paired_devices WHERE device_id = ?1",
                    params![device_id],
                    |r| {
                        let surface_json: String = r.get(2)?;
                        let scopes_json: String = r.get(3)?;
                        let created_raw: String = r.get(4)?;
                        let last_raw: Option<String> = r.get(5)?;
                        let expires_raw: Option<String> = r.get(6)?;
                        let revoked_raw: Option<String> = r.get(7)?;
                        Ok(PairedDeviceDto {
                            device_id: r.get(0)?,
                            label: r.get(1)?,
                            surface: serde_json::from_str(&surface_json)
                                .unwrap_or(ClientSurface::Mobile),
                            scopes: serde_json::from_str::<Vec<AuthScope>>(&scopes_json)
                                .map(AuthScope::normalize_list)
                                .unwrap_or_else(|_| AuthScope::default_paired()),
                            created_at: parse_ts(&created_raw),
                            last_used_at: last_raw.as_deref().map(parse_ts),
                            expires_at: expires_raw.as_deref().map(parse_ts),
                            revoked_at: revoked_raw.as_deref().map(parse_ts),
                        })
                    },
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(row)
        })
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<bool> {
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let changed = tx
                .execute(
                    "UPDATE paired_devices SET revoked_at = ?2 WHERE device_id = ?1 AND revoked_at IS NULL",
                    params![device_id, now],
                )
                .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM device_push_tokens WHERE device_id = ?1",
                params![device_id],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM inbox_push_receipts WHERE device_id = ?1",
                params![device_id],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(changed > 0)
        })
    }

    /// Insert or mirror a paired device record by raw bearer token (stored exclusively as its
    /// SHA-256 hash) so multi-node peers holding the same device credentials can validate
    /// cluster-wide `DeviceRevoked` replication (`M1`).
    pub fn upsert_paired_device_for_replication(
        &self,
        device: &PairedDeviceDto,
        raw_token: &str,
    ) -> Result<()> {
        let token_hash = hash_token(raw_token);
        let surface_json = serde_json::to_string(&device.surface)?;
        let scopes_json = serde_json::to_string(&device.scopes)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO paired_devices (
                    device_id, label, surface_json, scopes_json, token_hash,
                    created_at, last_used_at, expires_at, revoked_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(device_id) DO UPDATE SET
                    label = excluded.label,
                    surface_json = excluded.surface_json,
                    scopes_json = excluded.scopes_json,
                    token_hash = excluded.token_hash,
                    expires_at = excluded.expires_at,
                    revoked_at = excluded.revoked_at",
                params![
                    &device.device_id,
                    &device.label,
                    surface_json,
                    scopes_json,
                    token_hash,
                    format_ts(&device.created_at),
                    device.last_used_at.as_ref().map(format_ts),
                    device.expires_at.as_ref().map(format_ts),
                    device.revoked_at.as_ref().map(format_ts),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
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

    /// List notification hooks with secret webhook `bearer_token` values redacted (`M9`).
    pub fn list_notification_hooks(&self) -> Result<Vec<NotificationHookDto>> {
        Ok(self
            .list_notification_hooks_for_dispatch()?
            .into_iter()
            .map(|h| h.redacted())
            .collect())
    }

    /// Internal-only: list notification hooks with raw webhook credentials for outbound delivery.
    pub(crate) fn list_notification_hooks_for_dispatch(&self) -> Result<Vec<NotificationHookDto>> {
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

    // --- Mobile Push Device Tokens & Deduplication Receipts ---

    pub fn upsert_push_device(
        &self,
        device_id: &str,
        device_label: &str,
        platform: PushPlatform,
        push_token: &str,
        bundle_id: Option<&str>,
        environment: ApnsEnvironment,
        preferences: Option<PushPreferencesDto>,
    ) -> Result<(StoredPushDevice, bool)> {
        let clean_token = normalize_push_token(push_token);
        if clean_token.len() < 16 {
            return Err(RuntimeError::InvalidArgument(
                "push_token must be at least 16 characters".to_string(),
            ));
        }
        let now = Utc::now();
        let now_str = format_ts(&now);
        let bundle = bundle_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_IOS_BUNDLE_ID)
            .to_string();
        let label = if device_label.trim().is_empty() {
            "iPhone".to_string()
        } else {
            device_label.trim().to_string()
        };

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            // Preserve existing preferences if caller did not pass explicit overrides.
            let existing: Option<(String, String, Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT preferences_json, registered_at, last_pushed_at, last_badge_count
                     FROM device_push_tokens WHERE device_id = ?1",
                    params![device_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(sqlite_err)?;

            let is_new = existing.is_none();
            let effective_prefs = match preferences {
                Some(p) => p,
                None => existing
                    .as_ref()
                    .and_then(|(raw, _, _, _)| serde_json::from_str::<PushPreferencesDto>(raw).ok())
                    .unwrap_or_default(),
            };
            let registered_at = existing
                .as_ref()
                .map(|(_, reg, _, _)| parse_ts(reg))
                .unwrap_or(now);
            let registered_at_str = format_ts(&registered_at);
            let last_pushed_at = existing
                .as_ref()
                .and_then(|(_, _, lp, _)| lp.as_deref().map(parse_ts));
            let last_badge_count = existing
                .as_ref()
                .and_then(|(_, _, _, bc)| bc.and_then(|v| u32::try_from(v).ok()));
            let prefs_json = serde_json::to_string(&effective_prefs)?;

            // Deduplicate physical device token if re-paired under a different device_id.
            tx.execute(
                "DELETE FROM device_push_tokens
                 WHERE platform = ?1 AND push_token = ?2 AND device_id != ?3",
                params![platform.as_str(), &clean_token, device_id],
            )
            .map_err(sqlite_err)?;

            tx.execute(
                "INSERT INTO device_push_tokens (
                    device_id, device_label, platform, push_token, bundle_id, environment,
                    preferences_json, registered_at, updated_at, last_pushed_at, last_error,
                    invalidated_at, last_badge_count
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL, ?11)
                 ON CONFLICT(device_id) DO UPDATE SET
                    device_label = excluded.device_label,
                    platform = excluded.platform,
                    push_token = excluded.push_token,
                    bundle_id = excluded.bundle_id,
                    environment = excluded.environment,
                    preferences_json = excluded.preferences_json,
                    updated_at = excluded.updated_at,
                    last_error = NULL,
                    invalidated_at = NULL",
                params![
                    device_id,
                    &label,
                    platform.as_str(),
                    &clean_token,
                    &bundle,
                    environment.as_str(),
                    &prefs_json,
                    &registered_at_str,
                    &now_str,
                    last_pushed_at.as_ref().map(format_ts),
                    last_badge_count.map(i64::from),
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;

            Ok((
                StoredPushDevice {
                    device_id: device_id.to_string(),
                    device_label: label,
                    platform,
                    push_token: clean_token,
                    bundle_id: bundle,
                    environment,
                    preferences: effective_prefs,
                    registered_at,
                    updated_at: now,
                    last_pushed_at,
                    last_error: None,
                    invalidated_at: None,
                    last_badge_count,
                },
                is_new,
            ))
        })
    }

    pub fn update_push_preferences(
        &self,
        device_id: &str,
        preferences: PushPreferencesDto,
    ) -> Result<Option<StoredPushDevice>> {
        let now_str = format_ts(&Utc::now());
        let prefs_json = serde_json::to_string(&preferences)?;
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE device_push_tokens
                     SET preferences_json = ?2, updated_at = ?3
                     WHERE device_id = ?1",
                    params![device_id, &prefs_json, &now_str],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Ok(None);
            }
            Self::query_push_device_on_conn(conn, device_id)
        })
    }

    pub fn get_push_device(&self, device_id: &str) -> Result<Option<StoredPushDevice>> {
        self.with_conn(|conn| Self::query_push_device_on_conn(conn, device_id))
    }

    pub fn list_push_devices(&self, include_invalidated: bool) -> Result<Vec<StoredPushDevice>> {
        self.with_conn(|conn| {
            let sql = if include_invalidated {
                "SELECT device_id, device_label, platform, push_token, bundle_id, environment,
                        preferences_json, registered_at, updated_at, last_pushed_at, last_error,
                        invalidated_at, last_badge_count
                 FROM device_push_tokens
                 ORDER BY updated_at DESC"
            } else {
                "SELECT device_id, device_label, platform, push_token, bundle_id, environment,
                        preferences_json, registered_at, updated_at, last_pushed_at, last_error,
                        invalidated_at, last_badge_count
                 FROM device_push_tokens
                 WHERE invalidated_at IS NULL
                 ORDER BY updated_at DESC"
            };
            let mut stmt = conn.prepare(sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], Self::row_to_push_device)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    pub fn unregister_push_device(
        &self,
        device_id: Option<&str>,
        push_token: Option<&str>,
        require_device_match: bool,
    ) -> Result<bool> {
        let did = device_id.map(str::trim).filter(|s| !s.is_empty());
        let tok = push_token.map(normalize_push_token).filter(|s| !s.is_empty());
        if require_device_match && did.is_none() {
            return Err(RuntimeError::Unauthorized(
                "non-admin push token unregistration requires caller device_id".to_string(),
            ));
        }
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut removed = 0usize;
            if require_device_match {
                let owner_did = did.expect("checked above");
                removed += if let Some(ref token_val) = tok {
                    tx.execute(
                        "DELETE FROM device_push_tokens WHERE device_id = ?1 AND push_token = ?2",
                        params![owner_did, token_val],
                    )
                    .map_err(sqlite_err)?
                } else {
                    tx.execute(
                        "DELETE FROM device_push_tokens WHERE device_id = ?1",
                        params![owner_did],
                    )
                    .map_err(sqlite_err)?
                };
                if removed > 0 {
                    tx.execute(
                        "DELETE FROM inbox_push_receipts WHERE device_id = ?1",
                        params![owner_did],
                    )
                    .map_err(sqlite_err)?;
                }
            } else if let Some(owner_did) = did {
                removed += if let Some(ref token_val) = tok {
                    tx.execute(
                        "DELETE FROM device_push_tokens WHERE device_id = ?1 AND push_token = ?2",
                        params![owner_did, token_val],
                    )
                    .map_err(sqlite_err)?
                } else {
                    tx.execute(
                        "DELETE FROM device_push_tokens WHERE device_id = ?1",
                        params![owner_did],
                    )
                    .map_err(sqlite_err)?
                };
                if removed > 0 {
                    tx.execute(
                        "DELETE FROM inbox_push_receipts WHERE device_id = ?1",
                        params![owner_did],
                    )
                    .map_err(sqlite_err)?;
                }
            } else if let Some(ref token_val) = tok {
                removed += tx
                    .execute(
                        "DELETE FROM device_push_tokens WHERE push_token = ?1",
                        params![token_val],
                    )
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(removed > 0)
        })
    }

    pub fn record_push_delivery_result(
        &self,
        device_id: &str,
        delivered_at: Option<DateTime<Utc>>,
        error: Option<&str>,
        invalidate: bool,
        badge_count: Option<u32>,
    ) -> Result<()> {
        let now_str = format_ts(&Utc::now());
        let delivered_str = delivered_at.as_ref().map(format_ts);
        let invalidated_str = if invalidate { Some(now_str.clone()) } else { None };
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE device_push_tokens
                 SET last_pushed_at = COALESCE(?2, last_pushed_at),
                     last_error = ?3,
                     invalidated_at = COALESCE(?4, invalidated_at),
                     last_badge_count = COALESCE(?5, last_badge_count)
                 WHERE device_id = ?1",
                params![
                    device_id,
                    delivered_str,
                    error,
                    invalidated_str,
                    badge_count.map(i64::from),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn has_push_receipt(
        &self,
        device_id: &str,
        entry_id: &str,
        fingerprint: &str,
    ) -> Result<bool> {
        let key = format!("{device_id}:{entry_id}:{fingerprint}");
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM inbox_push_receipts WHERE receipt_key = ?1",
                    params![&key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(exists.is_some())
        })
    }

    pub fn record_push_receipts(
        &self,
        device_id: &str,
        entries: &[(String, String)],
    ) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let now = Utc::now();
        let now_str = format_ts(&now);
        let cutoff_str = format_ts(&(now - Duration::days(7)));
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO inbox_push_receipts
                         (receipt_key, device_id, entry_id, fingerprint, pushed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(receipt_key) DO UPDATE SET
                            device_id = excluded.device_id,
                            entry_id = excluded.entry_id,
                            fingerprint = excluded.fingerprint,
                            pushed_at = excluded.pushed_at",
                    )
                    .map_err(sqlite_err)?;
                for (entry_id, fingerprint) in entries {
                    let key = format!("{device_id}:{entry_id}:{fingerprint}");
                    stmt.execute(params![&key, device_id, entry_id, fingerprint, &now_str])
                        .map_err(sqlite_err)?;
                }
            }
            // M8: Propagate cleanup error instead of swallowing with `let _ =` (in Postgres,
            // a swallowed error inside a transaction aborts it with SQLSTATE 25P02 on commit).
            tx.execute(
                "DELETE FROM inbox_push_receipts WHERE pushed_at < ?1",
                params![&cutoff_str],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    fn query_push_device_on_conn(
        conn: &Connection<'_>,
        device_id: &str,
    ) -> Result<Option<StoredPushDevice>> {
        conn.query_row(
            "SELECT device_id, device_label, platform, push_token, bundle_id, environment,
                    preferences_json, registered_at, updated_at, last_pushed_at, last_error,
                    invalidated_at, last_badge_count
             FROM device_push_tokens WHERE device_id = ?1",
            params![device_id],
            Self::row_to_push_device,
        )
        .optional()
        .map_err(sqlite_err)
    }

    fn row_to_push_device(r: &DbRow<'_>) -> DbResult<StoredPushDevice> {
        let platform_raw: String = r.get(2)?;
        let env_raw: String = r.get(5)?;
        let prefs_raw: String = r.get(6)?;
        let reg_raw: String = r.get(7)?;
        let upd_raw: String = r.get(8)?;
        let lp_raw: Option<String> = r.get(9)?;
        let inv_raw: Option<String> = r.get(11)?;
        let badge_raw: Option<i64> = r.get(12)?;
        Ok(StoredPushDevice {
            device_id: r.get(0)?,
            device_label: r.get(1)?,
            platform: PushPlatform::parse_loose(&platform_raw).unwrap_or(PushPlatform::Apns),
            push_token: r.get(3)?,
            bundle_id: r.get(4)?,
            environment: ApnsEnvironment::parse_loose(&env_raw)
                .unwrap_or(ApnsEnvironment::Production),
            preferences: serde_json::from_str(&prefs_raw).unwrap_or_default(),
            registered_at: parse_ts(&reg_raw),
            updated_at: parse_ts(&upd_raw),
            last_pushed_at: lp_raw.as_deref().map(parse_ts),
            last_error: r.get(10)?,
            invalidated_at: inv_raw.as_deref().map(parse_ts),
            last_badge_count: badge_raw.and_then(|v| u32::try_from(v).ok()),
        })
    }

    // -------------------------------------------------------------------------
    // Global Goals & Goal Director Dispatches
    // -------------------------------------------------------------------------

    pub fn list_global_goals(&self) -> Result<Vec<GlobalGoalDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT goal_json FROM global_goals ORDER BY updated_at DESC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut goals = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(g) = serde_json::from_str::<GlobalGoalDto>(&raw) {
                    goals.push(g);
                }
            }
            goals.sort_by(|a, b| {
                goal_status_rank(a.status)
                    .cmp(&goal_status_rank(b.status))
                    .then_with(|| b.priority.cmp(&a.priority))
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
            });
            Ok(goals)
        })
    }

    pub fn get_global_goal(&self, goal_id: &str) -> Result<Option<GlobalGoalDto>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT goal_json FROM global_goals WHERE id = ?1",
                    params![goal_id],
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

    pub fn upsert_global_goal(&self, mut goal: GlobalGoalDto) -> Result<GlobalGoalDto> {
        let now = Utc::now();
        if goal.id.trim().is_empty() {
            goal.id = format!("goal-{}", &Uuid::new_v4().simple().to_string()[..8]);
            goal.created_at = now;
        }
        goal.updated_at = now;
        let json = serde_json::to_string(&goal)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO global_goals (id, goal_json, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET goal_json = excluded.goal_json, updated_at = excluded.updated_at",
                params![goal.id, json, format_ts(&goal.updated_at)],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })?;
        Ok(goal)
    }

    pub fn delete_global_goal(&self, goal_id: &str) -> Result<bool> {
        let (removed, _) = self.delete_global_goal_and_cancel_dispatches(
            goal_id,
            "Parent Global Goal was deleted",
            Utc::now(),
        )?;
        Ok(removed)
    }

    /// Atomically delete a Global Goal and veto/cancel all pending dispatches belonging to it
    /// inside a single `BEGIN IMMEDIATE` transaction (`ANV-06`).
    pub fn delete_global_goal_and_cancel_dispatches(
        &self,
        goal_id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<(bool, Vec<GoalDispatchDto>)> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let changed = tx
                .execute("DELETE FROM global_goals WHERE id = ?1", params![goal_id])
                .map_err(sqlite_err)?;
            let cancelled = cancel_pending_dispatches_tx(&tx, goal_id, reason, now)?;
            tx.commit().map_err(sqlite_err)?;
            Ok((changed > 0, cancelled))
        })
    }

    /// Atomically cancel all pending (`pending_veto` / `awaiting_approval`) dispatches for `goal_id`.
    pub fn cancel_pending_dispatches_for_goal(
        &self,
        goal_id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<GoalDispatchDto>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let cancelled = cancel_pending_dispatches_tx(&tx, goal_id, reason, now)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(cancelled)
        })
    }

    pub fn cancel_pending_dispatches_for_drain(
        &self,
        drain_id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<GoalDispatchDto>> {
        let synthetic_goal_id = format!("drain:{drain_id}");
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut stmt = tx
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches
                     WHERE status IN ('pending_veto', 'awaiting_approval')",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut targets = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw)
                    && (d.drain_campaign_id.as_deref() == Some(drain_id)
                        || d.goal_id == synthetic_goal_id)
                {
                    targets.push(d);
                }
            }
            drop(stmt);
            let mut updated = Vec::with_capacity(targets.len());
            for mut d in targets {
                d.status = GoalDispatchStatus::Vetoed;
                d.execute_at = None;
                d.resolved_at = Some(now);
                d.resolution_note = Some(reason.to_string());
                let json = serde_json::to_string(&d)?;
                tx.execute(
                    "UPDATE goal_dispatches
                     SET status = 'vetoed', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1",
                    params![&d.id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
                updated.push(d);
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(updated)
        })
    }

    /// Atomically veto a pending dispatch inside a `BEGIN IMMEDIATE` transaction so concurrent
    /// dispatchers cannot overwrite the veto (`ANV-06`).
    pub fn atomic_veto_goal_dispatch(
        &self,
        dispatch_id: &str,
        note: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<GoalDispatchDto>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT dispatch_json FROM goal_dispatches WHERE id = ?1",
                    params![dispatch_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(raw) = raw else {
                return Ok(None);
            };
            let mut dispatch: GoalDispatchDto = serde_json::from_str(&raw)?;
            if !dispatch.status.is_pending() {
                return Err(RuntimeError::InvalidArgument(format!(
                    "Goal dispatch `{dispatch_id}` is already `{}` and cannot be vetoed",
                    dispatch.status.as_str()
                )));
            }
            dispatch.status = GoalDispatchStatus::Vetoed;
            dispatch.execute_at = None;
            dispatch.resolved_at = Some(now);
            dispatch.resolution_note = Some(note.to_string());
            let json = serde_json::to_string(&dispatch)?;
            let changed = tx
                .execute(
                    "UPDATE goal_dispatches
                     SET status = 'vetoed', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1 AND status IN ('pending_veto', 'awaiting_approval')",
                    params![dispatch_id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(RuntimeError::InvalidArgument(format!(
                    "Goal dispatch `{dispatch_id}` changed state concurrently and cannot be vetoed"
                )));
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(Some(dispatch))
        })
    }

    /// Atomically claim a pending dispatch for execution immediately prior to firing (`ANV-06`):
    /// - Refuses if already vetoed/dispatched/resolved
    /// - Revalidates parent goal still exists AND is `Active` (cancelling the dispatch if not)
    /// - Refuses duplicate concurrent in-flight dispatches for the same `(goal_id, project_id)`
    pub fn claim_goal_dispatch_for_execution(
        &self,
        dispatch_id: &str,
        now: DateTime<Utc>,
        signal_id: &str,
    ) -> Result<GoalDispatchClaimOutcome> {
        self.claim_routed_goal_dispatch(dispatch_id, now, signal_id, None)
    }

    pub(crate) fn claim_routed_goal_dispatch(
        &self,
        dispatch_id: &str,
        now: DateTime<Utc>,
        signal_id: &str,
        qa_target: Option<crate::human_trier::QaTarget>,
    ) -> Result<GoalDispatchClaimOutcome> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT dispatch_json FROM goal_dispatches WHERE id = ?1",
                    params![dispatch_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(raw) = raw else {
                return Ok(GoalDispatchClaimOutcome::NotFound);
            };
            let mut dispatch: GoalDispatchDto = serde_json::from_str(&raw)?;
            if !dispatch.status.is_pending() {
                return Ok(GoalDispatchClaimOutcome::AlreadyResolved(dispatch));
            }

            // Revalidate parent Global Goal (or active Quota Drain campaign for synthetic `drain:<id>` dispatches).
            let parent_active = parent_goal_or_drain_active_tx(&tx, &dispatch, now)?;
            if !parent_active {
                dispatch.status = GoalDispatchStatus::Vetoed;
                dispatch.execute_at = None;
                dispatch.resolved_at = Some(now);
                dispatch.resolution_note = Some(if dispatch.goal_id.starts_with("drain:") {
                    "Parent Quota Drain Campaign is no longer active".to_string()
                } else {
                    "Parent Global Goal was deleted or is no longer active".to_string()
                });
                let json = serde_json::to_string(&dispatch)?;
                tx.execute(
                    "UPDATE goal_dispatches
                     SET status = 'vetoed', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1",
                    params![dispatch_id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
                tx.commit().map_err(sqlite_err)?;
                return Ok(GoalDispatchClaimOutcome::ParentGoalInactive(dispatch));
            }

            // Prevent duplicate concurrent in-flight dispatches for the same execution track:
            // - `pm_review_brief`: at most 1 per `(goal_id, project_id, dispatch_mode)` so a PM is never double-briefed.
            // - `qa_pass` / `specialist_run`: deduplicate per `(goal_id, project_id, dispatch_mode, target_agent_profile_id)`
            //   so `unlimited` projects like `world-economy` can run deep web research AND live globe QA simultaneously!
            // M8: Fail closed on corrupt `dispatch_json` rows in the duplicate-exclusion guard so
            // malformed stored rows can never silently bypass in-flight concurrency protection.
            let mut dup_stmt = tx
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches
                     WHERE goal_id = ?1 AND id != ?2 AND status IN ('dispatched', 'running')",
                )
                .map_err(sqlite_err)?;
            let dup_rows = dup_stmt
                .query_map(params![&dispatch.goal_id, dispatch_id], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            let mut existing_in_flight: Vec<GoalDispatchDto> = Vec::new();
            for row in dup_rows {
                let raw_json = row.map_err(sqlite_err)?;
                let d: GoalDispatchDto = serde_json::from_str(&raw_json).map_err(|e| {
                    RuntimeError::Storage(format!(
                        "corrupt goal_dispatches.dispatch_json while checking in-flight duplicates for goal '{}': {e}",
                        dispatch.goal_id
                    ))
                })?;
                let matches_track = d.project_id == dispatch.project_id
                    && d.dispatch_mode == dispatch.dispatch_mode
                    && (!dispatch.dispatch_mode.is_direct_agent_pass()
                        || d.target_agent_profile_id == dispatch.target_agent_profile_id);
                if matches_track {
                    existing_in_flight.push(d);
                }
            }
            drop(dup_stmt);
            if let Some(existing) = existing_in_flight.into_iter().next() {
                dispatch.status = GoalDispatchStatus::Skipped;
                dispatch.execute_at = None;
                dispatch.resolved_at = Some(now);
                dispatch.resolution_note = Some(format!(
                    "Skipped duplicate dispatch; '{}' is already in flight for this goal/project",
                    existing.id
                ));
                let json = serde_json::to_string(&dispatch)?;
                tx.execute(
                    "UPDATE goal_dispatches
                     SET status = 'skipped', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1",
                    params![dispatch_id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
                tx.commit().map_err(sqlite_err)?;
                return Ok(GoalDispatchClaimOutcome::DuplicateInFlight(dispatch));
            }

            // Close the gap between asynchronous project checks and the durable claim.
            if dispatch.review_commit.is_some() || dispatch.dispatch_mode == anvil_protocol::QuotaDispatchMode::QaPass {
                let history = Self::read_review_history(tx.prepare(REVIEW_HISTORY_SQL).map_err(sqlite_err)?)?;
                let blocked = history.check_qa(&dispatch.project_id, dispatch.dispatch_mode, now).err();
                if blocked.is_some() || dispatch.review_commit.as_ref().is_some_and(|head| history.reviewed(&dispatch.project_id, head)) {
                    dispatch.status = GoalDispatchStatus::Skipped;
                    dispatch.execute_at = None;
                    dispatch.resolved_at = Some(now);
                    dispatch.resolution_note = Some(blocked.map(|e| e.to_string()).unwrap_or_else(|| "Revision already reviewed".into()));
                    tx.execute(
                        "UPDATE goal_dispatches SET status = 'skipped', execute_at = NULL, dispatch_json = ?2, updated_at = ?3 WHERE id = ?1",
                        params![dispatch_id, serde_json::to_string(&dispatch)?, format_ts(&now)]
                    ).map_err(sqlite_err)?;
                    tx.commit().map_err(sqlite_err)?;
                    return Ok(GoalDispatchClaimOutcome::AdmissionDenied(dispatch));
                }
            }

            if let Some(target) = qa_target {
                if dispatch.provider != target.pool {
                    dispatch.provider = target.pool.to_owned();
                    dispatch.window_id = None;
                    dispatch.remaining_percent_at_plan = None;
                    dispatch.reset_after_secs_at_plan = None;
                    dispatch.urgency_score = None;
                }
                dispatch.required_harness = target.harness.to_string();
                dispatch.required_model = Some(target.model.to_owned());
            }
            // Atomic CAS into Dispatched state.
            dispatch.status = GoalDispatchStatus::Dispatched;
            dispatch.dispatched_at = Some(now);
            dispatch.execute_at = None;
            dispatch.signal_id = Some(signal_id.to_string());
            let json = serde_json::to_string(&dispatch)?;
            let changed = tx
                .execute(
                    "UPDATE goal_dispatches
                     SET status = 'dispatched', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1 AND status IN ('pending_veto', 'awaiting_approval')",
                    params![dispatch_id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Ok(GoalDispatchClaimOutcome::AlreadyResolved(dispatch));
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(GoalDispatchClaimOutcome::Claimed(dispatch))
        })
    }

    fn read_review_history(
        mut stmt: crate::sql_backend::DbStmt<'_>,
    ) -> Result<crate::idle_review::ReviewHistory> {
        let mut history = crate::idle_review::ReviewHistory::default();
        for row in stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sqlite_err)?
        {
            history.record(serde_json::from_str(&row.map_err(sqlite_err)?)?);
        }
        Ok(history)
    }

    pub(crate) fn review_history(&self) -> Result<crate::idle_review::ReviewHistory> {
        self.with_conn(|conn| {
            Self::read_review_history(conn.prepare(REVIEW_HISTORY_SQL).map_err(sqlite_err)?)
        })
    }

    /// Export ALL goal dispatches without any arbitrary row cap (`ANV-03`).
    pub fn list_all_goal_dispatches(&self) -> Result<Vec<GoalDispatchDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT dispatch_json FROM goal_dispatches ORDER BY created_at DESC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                let d: GoalDispatchDto = serde_json::from_str(&raw)?;
                out.push(d);
            }
            Ok(out)
        })
    }

    pub fn replace_global_goals(&self, goals: &[GlobalGoalDto]) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute("DELETE FROM global_goals", [])
                .map_err(sqlite_err)?;
            for goal in goals {
                let json = serde_json::to_string(goal)?;
                tx.execute(
                    "INSERT INTO global_goals (id, goal_json, updated_at) VALUES (?1, ?2, ?3)",
                    params![goal.id, json, format_ts(&goal.updated_at)],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn list_goal_dispatches(&self, limit: usize) -> Result<Vec<GoalDispatchDto>> {
        let cap = limit.clamp(1, 500) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches ORDER BY created_at DESC LIMIT ?1",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw) {
                    out.push(d);
                }
            }
            Ok(out)
        })
    }

    /// Fetch retained receipts in one pass, independent of the event page size.
    /// LIKE is only a prefilter. The caller checks the complete attempt identity.
    pub(crate) fn goal_dispatch_events(&self, ids: &[&str]) -> Result<Vec<GoalDispatchDto>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let predicates = (1..=ids.len())
                .map(|n| format!("envelope_json LIKE ?{n}"))
                .collect::<Vec<_>>()
                .join(" OR ");
            let values: Vec<_> = ids
                .iter()
                .map(|id| DbValue::Text(format!(r#"%"{id}"%"#)))
                .collect();
            let sql = format!(
                "SELECT envelope_json FROM daemon_events WHERE event_kind = 'goal_dispatch_updated'
                 AND ({predicates})"
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params_from_iter(values.iter()), |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut receipts = Vec::new();
            for row in rows {
                if let Ok(DaemonEventEnvelope {
                    event: DaemonEvent::GoalDispatchUpdated { dispatch },
                    ..
                }) = serde_json::from_str(&row.map_err(sqlite_err)?)
                {
                    receipts.push(dispatch);
                }
            }
            Ok(receipts)
        })
    }

    pub fn get_goal_dispatch(&self, dispatch_id: &str) -> Result<Option<GoalDispatchDto>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT dispatch_json FROM goal_dispatches WHERE id = ?1",
                    params![dispatch_id],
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

    /// Atomically transition a `Failed` Goal Dispatch back to `PendingVeto` using a SQL CAS
    /// (`WHERE id = ?1 AND status = 'failed'`) inside an `IMMEDIATE` transaction so concurrent
    /// `ExecuteGoalDispatchNow` retries can never double-dispatch (`M4`).
    pub fn atomic_retry_failed_goal_dispatch(
        &self,
        dispatch_id: &str,
        now: DateTime<Utc>,
    ) -> Result<GoalDispatchDto> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT dispatch_json FROM goal_dispatches WHERE id = ?1",
                    params![dispatch_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(raw) = raw else {
                return Err(RuntimeError::NotFound(format!(
                    "Goal dispatch `{dispatch_id}` not found"
                )));
            };
            let mut dispatch: GoalDispatchDto = serde_json::from_str(&raw)?;
            if dispatch.status != GoalDispatchStatus::Failed {
                return Err(RuntimeError::Conflict(format!(
                    "Goal dispatch `{dispatch_id}` is `{}` (cannot retry as failed)",
                    dispatch.status.as_str()
                )));
            }
            let parent_active = parent_goal_or_drain_active_tx(&tx, &dispatch, now)?;
            if !parent_active {
                return Err(RuntimeError::InvalidArgument(format!(
                    "Parent `{}` was deleted or is no longer active",
                    dispatch.goal_id
                )));
            }
            dispatch.status = GoalDispatchStatus::PendingVeto;
            dispatch.work_item_id = None;
            dispatch.pm_outcome = None;
            dispatch.execute_at = None;
            dispatch.resolved_at = None;
            dispatch.resolution_note = None;
            let json = serde_json::to_string(&dispatch)?;
            let changed = tx
                .execute(
                    "UPDATE goal_dispatches
                     SET status = 'pending_veto', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
                     WHERE id = ?1 AND status = 'failed'",
                    params![dispatch_id, json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(RuntimeError::Conflict(format!(
                    "Goal dispatch `{dispatch_id}` changed state concurrently and cannot be retried"
                )));
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(dispatch)
        })
    }

    /// Atomically enforce per-track deduplication and `max_concurrent` cap before inserting a new
    /// staged Goal Dispatch inside a single `BEGIN IMMEDIATE` transaction (`M4`).
    pub fn stage_goal_dispatch_atomic(
        &self,
        dispatch: &GoalDispatchDto,
        max_concurrent: usize,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let json = serde_json::to_string(dispatch)?;
        let exec_at = dispatch.execute_at.as_ref().map(format_ts);
        let created_s = format_ts(&dispatch.created_at);
        let now_s = format_ts(&now);
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let parent_active = parent_goal_or_drain_active_tx(&tx, dispatch, now)?;
            if !parent_active {
                return Err(RuntimeError::InvalidArgument(format!(
                    "Parent `{}` was deleted or is no longer active",
                    dispatch.goal_id
                )));
            }

            let existing_rows: Vec<GoalDispatchDto> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT dispatch_json FROM goal_dispatches
                         WHERE status IN ('pending_veto', 'awaiting_approval', 'dispatched')
                         ORDER BY created_at DESC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                let mut out = Vec::new();
                for r in rows {
                    let raw = r.map_err(sqlite_err)?;
                    if let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw) {
                        out.push(d);
                    }
                }
                out
            };

            if dispatch.review_commit.is_some() && existing_rows.iter().any(|d| {
                d.project_id == dispatch.project_id && d.review_commit.is_some()
            }) {
                return Err(RuntimeError::Conflict(format!("A review is already pending or active on {}", dispatch.project_id)));
            }
            if let Some(existing) = existing_rows.iter().find(|d| {
                d.goal_id == dispatch.goal_id
                    && d.project_id == dispatch.project_id
                    && d.dispatch_mode == dispatch.dispatch_mode
                    && (!dispatch.dispatch_mode.is_direct_agent_pass()
                        || d.target_agent_profile_id == dispatch.target_agent_profile_id)
            }) {
                return Err(RuntimeError::Conflict(format!(
                    "Goal `{}` already has a `{}` `{}` dispatch (`{}`) for project `{}`",
                    dispatch.goal_title,
                    existing.status.as_str(),
                    existing.dispatch_mode.as_str(),
                    existing.id,
                    dispatch.project_id
                )));
            }

            let in_flight_count = existing_rows
                .iter()
                .filter(|d| {
                    matches!(
                        d.status,
                        GoalDispatchStatus::Dispatched | GoalDispatchStatus::PendingVeto
                    )
                })
                .count();
            if in_flight_count >= max_concurrent {
                return Err(RuntimeError::Conflict(format!(
                    "max concurrent quota runs ({max_concurrent}) already active"
                )));
            }

            tx.execute(
                "INSERT INTO goal_dispatches (
                    id, goal_id, status, execute_at, dispatch_json, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    dispatch.id,
                    dispatch.goal_id,
                    dispatch.status.as_str(),
                    exec_at,
                    json,
                    created_s,
                    now_s,
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Resolve a dispatch once even if a sweep races a work event, veto, or agent wake.
    pub(crate) fn update_goal_dispatch_if_current(
        &self,
        dispatch: &GoalDispatchDto,
        expected: GoalDispatchStatus,
    ) -> Result<bool> {
        let json = serde_json::to_string(dispatch)?;
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE goal_dispatches SET status = ?2, execute_at = NULL,
                 dispatch_json = ?3, updated_at = ?4 WHERE id = ?1 AND status = ?5",
                    params![
                        dispatch.id,
                        dispatch.status.as_str(),
                        json,
                        format_ts(&Utc::now()),
                        expected.as_str()
                    ],
                )
                .map_err(sqlite_err)?;
            Ok(changed == 1)
        })
    }

    pub fn upsert_goal_dispatch(&self, dispatch: &GoalDispatchDto) -> Result<()> {
        let json = serde_json::to_string(dispatch)?;
        let exec_at = dispatch.execute_at.as_ref().map(format_ts);
        let now_s = format_ts(&Utc::now());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO goal_dispatches (
                    id, goal_id, status, execute_at, dispatch_json, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    goal_id = excluded.goal_id,
                    status = excluded.status,
                    execute_at = excluded.execute_at,
                    dispatch_json = excluded.dispatch_json,
                    updated_at = excluded.updated_at",
                params![
                    dispatch.id,
                    dispatch.goal_id,
                    dispatch.status.as_str(),
                    exec_at,
                    json,
                    format_ts(&dispatch.created_at),
                    now_s,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn replace_goal_dispatches(&self, dispatches: &[GoalDispatchDto]) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute("DELETE FROM goal_dispatches", [])
                .map_err(sqlite_err)?;
            let now_s = format_ts(&Utc::now());
            for d in dispatches {
                let json = serde_json::to_string(d)?;
                let exec_at = d.execute_at.as_ref().map(format_ts);
                tx.execute(
                    "INSERT INTO goal_dispatches (
                        id, goal_id, status, execute_at, dispatch_json, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        d.id,
                        d.goal_id,
                        d.status.as_str(),
                        exec_at,
                        json,
                        format_ts(&d.created_at),
                        now_s,
                    ],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn due_pending_veto_dispatches(&self, now: DateTime<Utc>) -> Result<Vec<GoalDispatchDto>> {
        let now_s = format_ts(&now);
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches
                     WHERE status = 'pending_veto' AND execute_at IS NOT NULL AND execute_at <= ?1
                     ORDER BY execute_at ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![now_s], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw)
                    && d.status == GoalDispatchStatus::PendingVeto
                    && d.execute_at.is_some_and(|t| t <= now)
                {
                    out.push(d);
                }
            }
            Ok(out)
        })
    }

    pub fn active_or_pending_goal_dispatches(&self) -> Result<Vec<GoalDispatchDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches
                     WHERE status IN ('pending_veto', 'awaiting_approval', 'dispatched', 'running')
                     ORDER BY created_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw)
                    && d.status.is_active_or_pending()
                {
                    out.push(d);
                }
            }
            Ok(out)
        })
    }

    // -------------------------------------------------------------------------
    // Daily Subscription Quota & Per-Model Usage Ledger
    // -------------------------------------------------------------------------

    /// Record a live [`SubscriptionQuotasSnapshot`] into time-series & daily burn rollups,
    /// pruning rows older than `retention_days`.
    pub fn record_quota_snapshot(
        &self,
        snap: &SubscriptionQuotasSnapshot,
        retention_days: u32,
    ) -> Result<()> {
        let now = Utc::now();
        let date_utc = now.format("%Y-%m-%d").to_string();
        let now_iso = format_ts(&now);
        let cutoff_date = (now - Duration::days(retention_days.clamp(7, 90) as i64))
            .format("%Y-%m-%d")
            .to_string();

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            for sub in &snap.subscriptions {
                if sub.status != "ok" {
                    continue;
                }
                for w in &sub.windows {
                    if !w.metered {
                        continue;
                    }
                    tx.execute(
                        "INSERT INTO quota_usage_samples (
                            date_utc, sampled_at, provider, window_id, window_kind,
                            remaining_percent, used_percent, resets_at, reset_after_secs
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            date_utc,
                            now_iso,
                            sub.provider,
                            w.id,
                            w.window,
                            w.remaining_percent,
                            w.used_percent,
                            w.resets_at,
                            w.reset_after_secs.map(|v| v as i64),
                        ],
                    )
                    .map_err(sqlite_err)?;

                    // Seed from the most recent prior-day rollup so overnight drawdown before the
                    // first sample of a new UTC day is still attributed accurately without
                    // double-counting intra-day rolling-window oscillations or API jitter.
                    let prev_day_baseline: Option<(f64, Option<String>)> = tx
                        .query_row(
                            "SELECT last_remaining, latest_resets_at FROM quota_daily_rollup
                             WHERE date_utc < ?1 AND provider = ?2 AND window_id = ?3
                             ORDER BY date_utc DESC LIMIT 1",
                            params![date_utc, sub.provider, w.id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(sqlite_err)?;

                    let mut samples: Vec<(f64, Option<String>)> = Vec::new();
                    {
                        let mut stmt = tx
                            .prepare(
                                "SELECT remaining_percent, resets_at FROM quota_usage_samples
                                 WHERE date_utc = ?1 AND provider = ?2 AND window_id = ?3
                                 ORDER BY id ASC",
                            )
                            .map_err(sqlite_err)?;
                        let rows = stmt
                            .query_map(params![date_utc, sub.provider, w.id], |r| {
                                Ok((r.get::<_, f64>(0)?, r.get::<_, Option<String>>(1)?))
                            })
                            .map_err(sqlite_err)?;
                        for row in rows {
                            samples.push(row.map_err(sqlite_err)?);
                        }
                    }

                    let (samples_count, new_min, new_max, new_used, resets_detected) =
                        compute_segment_daily_burn(&samples, prev_day_baseline);

                    tx.execute(
                        "INSERT INTO quota_daily_rollup (
                            date_utc, provider, window_id, window_kind,
                            samples_count, min_remaining, max_remaining, last_remaining,
                            estimated_used_delta, resets_detected,
                            latest_resets_at, latest_reset_after_secs, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                         ON CONFLICT(date_utc, provider, window_id) DO UPDATE SET
                            window_kind = excluded.window_kind,
                            samples_count = excluded.samples_count,
                            min_remaining = excluded.min_remaining,
                            max_remaining = excluded.max_remaining,
                            last_remaining = excluded.last_remaining,
                            estimated_used_delta = excluded.estimated_used_delta,
                            resets_detected = excluded.resets_detected,
                            latest_resets_at = excluded.latest_resets_at,
                            latest_reset_after_secs = excluded.latest_reset_after_secs,
                            updated_at = excluded.updated_at",
                        params![
                            date_utc,
                            sub.provider,
                            w.id,
                            w.window,
                            samples_count,
                            new_min,
                            new_max,
                            w.remaining_percent,
                            new_used,
                            resets_detected,
                            w.resets_at,
                            w.reset_after_secs.map(|v| v as i64),
                            now_iso,
                        ],
                    )
                    .map_err(sqlite_err)?;
                }
            }

            tx.execute(
                "DELETE FROM quota_usage_samples WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM quota_daily_rollup WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM model_daily_usage WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM project_daily_usage WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM usage_event_sources WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "DELETE FROM recorded_usage_events WHERE date_utc < ?1",
                params![cutoff_date],
            )
            .map_err(sqlite_err)?;

            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn query_daily_provider_usage(&self, days: u32) -> Result<Vec<DailyProviderUsageDto>> {
        let days = days.clamp(1, 90);
        let cutoff = (Utc::now() - Duration::days((days as i64) - 1))
            .format("%Y-%m-%d")
            .to_string();
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT date_utc, provider, window_id, window_kind, samples_count,
                            min_remaining, max_remaining, last_remaining, estimated_used_delta,
                            resets_detected, latest_resets_at, latest_reset_after_secs
                     FROM quota_daily_rollup
                     WHERE date_utc >= ?1
                     ORDER BY date_utc DESC, provider ASC, window_id ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(DailyProviderUsageDto {
                        date: r.get(0)?,
                        provider: r.get(1)?,
                        window_id: r.get(2)?,
                        window_kind: r.get(3)?,
                        samples_count: r.get::<_, i64>(4)?.max(0) as u32,
                        min_remaining_percent: r.get(5)?,
                        max_remaining_percent: r.get(6)?,
                        latest_remaining_percent: r.get(7)?,
                        estimated_used_delta_percent: r.get(8)?,
                        resets_detected: r.get::<_, i64>(9)?.max(0) as u32,
                        latest_resets_at: r.get(10)?,
                        latest_reset_after_secs: r
                            .get::<_, Option<i64>>(11)?
                            .map(|v| v.max(0) as u64),
                    })
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    pub fn query_daily_model_usage(&self, days: u32) -> Result<Vec<DailyModelUsageDto>> {
        let days = days.clamp(1, 90);
        let cutoff = (Utc::now() - Duration::days((days as i64) - 1))
            .format("%Y-%m-%d")
            .to_string();
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT date_utc, provider,
                            CASE WHEN harness = 'ctrl:agent_hall' THEN 'ctrl:specialist' ELSE harness END,
                            model, CAST(SUM(runs_count) AS BIGINT), CAST(SUM(input_tokens) AS BIGINT),
                            CAST(SUM(output_tokens) AS BIGINT), CAST(SUM(cached_input_tokens) AS BIGINT)
                     FROM model_daily_usage
                     WHERE date_utc >= ?1
                     GROUP BY 1, 2, 3, 4
                     ORDER BY date_utc DESC, SUM(input_tokens) + SUM(output_tokens) DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok(DailyModelUsageDto {
                        date: r.get(0)?,
                        provider: r.get(1)?,
                        harness: r.get(2)?,
                        model: r.get(3)?,
                        runs_count: r.get::<_, i64>(4)?.max(0) as u64,
                        input_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                        output_tokens: r.get::<_, i64>(6)?.max(0) as u64,
                        cached_input_tokens: r.get::<_, i64>(7)?.max(0) as u64,
                    })
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    /// Aggregate per-project runs and total tokens `(runs_count, input_tokens + output_tokens)`
    /// over the last `days` UTC days.
    pub fn query_project_usage_summary(&self, days: u32) -> Result<BTreeMap<String, (u64, u64)>> {
        let days = days.clamp(1, 90);
        let cutoff = (Utc::now() - Duration::days((days as i64) - 1))
            .format("%Y-%m-%d")
            .to_string();
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id,
                            CAST(COALESCE(SUM(runs_count), 0) AS BIGINT),
                            CAST(COALESCE(SUM(input_tokens + output_tokens), 0) AS BIGINT)
                     FROM project_daily_usage
                     WHERE date_utc >= ?1
                     GROUP BY project_id",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cutoff], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut out = BTreeMap::new();
            for row in rows {
                let (pid, runs, tokens) = row.map_err(sqlite_err)?;
                let key = pid.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    let entry = out.entry(key).or_insert((0, 0));
                    entry.0 += runs;
                    entry.1 += tokens;
                }
            }
            Ok(out)
        })
    }

    /// Aggregate per-project non-vetoed/non-skipped Goal Director dispatches `(count, latest_ts)`
    /// over the last `days` days for soft quota-allocation tracking.
    pub fn query_project_goal_dispatch_summary(
        &self,
        days: u32,
    ) -> Result<BTreeMap<String, (u64, Option<DateTime<Utc>>)>> {
        let days = days.clamp(1, 90);
        let cutoff = format_ts(&(Utc::now() - Duration::days(days as i64)));
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT dispatch_json FROM goal_dispatches
                     WHERE created_at >= ?1
                     ORDER BY created_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cutoff], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out: BTreeMap<String, (u64, Option<DateTime<Utc>>)> = BTreeMap::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                let Ok(d) = serde_json::from_str::<GoalDispatchDto>(&raw) else {
                    continue;
                };
                if matches!(
                    d.status,
                    GoalDispatchStatus::Vetoed | GoalDispatchStatus::Skipped
                ) {
                    continue;
                }
                let key = d.project_id.trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                let ts = d.dispatched_at.unwrap_or(d.created_at);
                let entry = out.entry(key).or_insert((0, None));
                entry.0 += 1;
                if entry.1.is_none_or(|prev| ts > prev) {
                    entry.1 = Some(ts);
                }
            }
            Ok(out)
        })
    }

    /// Build a complete [`DailyUsageAnalyticsDto`] merging live subscription windows with
    /// durable daily burn history, per-model token consumption, and canonical weekly pacing curves.
    pub fn build_daily_usage_analytics(
        &self,
        live_quotas: &SubscriptionQuotasSnapshot,
        reserve_floor_percent: f64,
        days: u32,
    ) -> Result<DailyUsageAnalyticsDto> {
        let cfg = anvil_protocol::GoalDirectorConfigDto {
            reserve_floor_percent,
            ..anvil_protocol::GoalDirectorConfigDto::default()
        }
        .clamped();
        self.build_daily_usage_analytics_with_config(live_quotas, &cfg, days)
    }

    /// Build a complete [`DailyUsageAnalyticsDto`] using the active [`GoalDirectorConfigDto`]
    /// pacing mode (`reset_ratio_ramp` vs `steady_daily`), cram window, floor taper, and entropy ceiling.
    /// Compute actual recent hourly quota burn % strictly from short-horizon `quota_usage_samples`
    /// over the last `lookback_hours` (typically 3h) so closed-loop pacing reacts within minutes/hours
    /// instead of waiting 7 days. Handles quota resets cleanly without inflating drops.
    pub fn query_recent_window_burn_per_hour(
        &self,
        provider: &str,
        window_id: &str,
        lookback_hours: u64,
        live_remaining_percent: f64,
        live_resets_at: Option<&str>,
    ) -> Result<Option<f64>> {
        let now = Utc::now();
        let cutoff = now - Duration::hours(lookback_hours.clamp(1, 24) as i64);
        let cutoff_str = format_ts(&cutoff);
        let rows: Vec<(String, f64, Option<String>)> = self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT sampled_at, remaining_percent, resets_at
                     FROM quota_usage_samples
                     WHERE provider = ?1 AND window_id = ?2 AND sampled_at >= ?3
                     ORDER BY sampled_at ASC",
                )
                .map_err(sqlite_err)?;
            let iter = stmt
                .query_map(params![provider, window_id, cutoff_str], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in iter {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })?;

        let mut samples: Vec<(DateTime<Utc>, f64, Option<String>)> = rows
            .into_iter()
            .filter_map(|(ts_raw, rem, resets)| {
                DateTime::parse_from_rfc3339(&ts_raw)
                    .ok()
                    .map(|dt| (dt.with_timezone(&Utc), rem, resets))
            })
            .collect();
        samples.push((
            now,
            live_remaining_percent,
            live_resets_at.map(str::to_string),
        ));
        Ok(compute_recent_burn_per_hour(&samples))
    }

    pub fn build_daily_usage_analytics_with_config(
        &self,
        live_quotas: &SubscriptionQuotasSnapshot,
        cfg: &anvil_protocol::GoalDirectorConfigDto,
        days: u32,
    ) -> Result<DailyUsageAnalyticsDto> {
        self.build_daily_usage_analytics_with_drains(live_quotas, cfg, &[], days)
    }

    pub fn build_daily_usage_analytics_with_drains(
        &self,
        live_quotas: &SubscriptionQuotasSnapshot,
        cfg: &anvil_protocol::GoalDirectorConfigDto,
        active_drains: &[QuotaDrainCampaignDto],
        days: u32,
    ) -> Result<DailyUsageAnalyticsDto> {
        let now = Utc::now();
        let reserve_floor_percent = cfg.reserve_floor_percent;
        let days = days.clamp(1, 90);
        let provider_daily = self.query_daily_provider_usage(days)?;
        let model_daily = self.query_daily_model_usage(days)?;
        let today = now.format("%Y-%m-%d").to_string();
        let last_7d_cutoff = (now - Duration::days(6))
            .format("%Y-%m-%d")
            .to_string();

        let mut pace_insights = Vec::new();
        for sub in &live_quotas.subscriptions {
            if sub.status != "ok" {
                continue;
            }
            let active_drain = active_drains
                .iter()
                .filter(|d| d.is_active_at(now) && d.provider.eq_ignore_ascii_case(&sub.provider))
                .min_by_key(|d| d.reset_at);
            let effective_burst_guard_floor = active_drain
                .map(|d| d.burst_floor_percent)
                .unwrap_or(reserve_floor_percent);
            let has_long_window = sub.windows.iter().any(|w| !w.is_short_burst_window());

            // Capture the lowest live remaining % across any companion 5-hour burst guardrail on
            // this subscription so weekly windows immediately know how much 5h headroom exists.
            let companion_burst_remaining: Option<f64> = sub
                .windows
                .iter()
                .filter(|w| w.metered && w.is_short_burst_window())
                .map(|w| w.remaining_percent)
                .min_by(|a, b| a.total_cmp(b));

            for w in &sub.windows {
                // Short-burst (5h) windows are strictly low-headroom switch-away guardrails —
                // NEVER consumption targets (unless an explicit active drain targets a provider
                // that ONLY reports a short-burst window). Omit healthy 5h windows from pace
                // insights and surface a 5h window ONLY when it drops below its active guard floor.
                let drain_targets_sole_burst =
                    active_drain.is_some() && !has_long_window && w.is_short_burst_window();
                if w.metered
                    && w.is_short_burst_window()
                    && !drain_targets_sole_burst
                    && w.remaining_percent >= effective_burst_guard_floor
                {
                    continue;
                }

                let mut landing_target_percent: Option<f64> = None;
                let mut landing_runway_hours: Option<f64> = None;
                let mut required_burn_per_hour_percent: Option<f64> = None;
                let mut recent_burn_per_hour_percent: Option<f64> = None;
                let mut burn_velocity_ratio: Option<f64> = None;
                let mut projected_remaining_at_landing_percent: Option<f64> = None;
                let mut burst_guard_remaining_percent: Option<f64> = None;
                let mut recommended_intensity = String::new();
                let mut effective_resets_at = w.resets_at.clone();
                let mut effective_reset_after_secs = w.reset_after_secs;
                let mut active_drain_id: Option<String> = None;
                let mut active_drain_reset_at: Option<DateTime<Utc>> = None;
                let mut active_drain_title: Option<String> = None;

                let drain_applies_to_window = active_drain.is_some()
                    && (!w.is_short_burst_window() || drain_targets_sole_burst);

                let (
                    today_burn,
                    avg_daily_burn,
                    projected_unspent,
                    above_reserve_floor,
                    effective_reserve_floor_percent,
                    time_remaining_ratio,
                    remaining_to_time_ratio,
                    daily_target_percent,
                    urgency_score,
                    urgency_band,
                    recommended_entropy,
                ) = if !w.metered {
                    if let Some(drain) = active_drain.filter(|_| drain_applies_to_window) {
                        let drain_secs = drain.seconds_remaining_at(now);
                        let runway_hrs = ((drain_secs as f64 / 3600.0) * 10.0).round() / 10.0;
                        effective_reset_after_secs = Some(match w.reset_after_secs {
                            Some(api_s) => api_s.min(drain_secs),
                            None => drain_secs,
                        });
                        effective_resets_at = match (&w.resets_at, w.reset_after_secs) {
                            (Some(api_iso), Some(api_s)) if api_s < drain_secs => {
                                Some(api_iso.clone())
                            }
                            _ => Some(drain.reset_at.to_rfc3339()),
                        };
                        active_drain_id = Some(drain.id.clone());
                        active_drain_reset_at = Some(drain.reset_at);
                        active_drain_title = Some(drain.title.clone());
                        landing_runway_hours = Some(runway_hrs);
                        let burst_blocked = companion_burst_remaining
                            .is_some_and(|b| b < drain.burst_floor_percent);
                        let above = w.remaining_percent > 0.0 && !burst_blocked;
                        recommended_intensity = if !above {
                            "brake".to_string()
                        } else if runway_hrs <= 6.0 {
                            "maximum".to_string()
                        } else {
                            "heavy".to_string()
                        };
                        (
                            0.0,
                            0.0,
                            None,
                            above,
                            0.0,
                            None,
                            None,
                            None,
                            if above { 1.0 } else { 0.0 },
                            if above {
                                "drain_active".to_string()
                            } else {
                                "low_5h_guard".to_string()
                            },
                            if above {
                                QuotaEntropyPosture::Liberal
                            } else {
                                QuotaEntropyPosture::Focused
                            },
                        )
                    } else {
                        recommended_intensity = "light".to_string();
                        (
                            0.0,
                            0.0,
                            None,
                            w.remaining_percent > 0.0,
                            0.0,
                            None,
                            None,
                            None,
                            0.25,
                            "unmetered_pool".to_string(),
                            QuotaEntropyPosture::Balanced.min(cfg.entropy_ceiling),
                        )
                    }
                } else {
                    let matching_7d: Vec<&DailyProviderUsageDto> = provider_daily
                        .iter()
                        .filter(|d| {
                            d.provider == sub.provider
                                && d.window_id == w.id
                                && d.date >= last_7d_cutoff
                        })
                        .collect();
                    let today_burn_raw = matching_7d
                        .iter()
                        .find(|d| d.date == today)
                        .map(|d| d.estimated_used_delta_percent)
                        .unwrap_or(0.0);
                    let avg_daily_burn = if matching_7d.is_empty() {
                        if w.is_weekly_reset_window() {
                            if let Some(secs) = w.reset_after_secs {
                                let elapsed_days =
                                    ((7.0 * 86_400.0 - secs as f64).max(3600.0)) / 86_400.0;
                                ((w.used_percent / elapsed_days) * 10.0).round() / 10.0
                            } else {
                                ((w.used_percent / 7.0) * 10.0).round() / 10.0
                            }
                        } else {
                            (today_burn_raw * 10.0).round() / 10.0
                        }
                    } else {
                        let sum: f64 = matching_7d
                            .iter()
                            .map(|d| d.estimated_used_delta_percent)
                            .sum();
                        ((sum / matching_7d.len() as f64) * 10.0).round() / 10.0
                    };
                    let today_burn = (today_burn_raw * 10.0).round() / 10.0;

                    if let Some(drain) = active_drain.filter(|_| drain_applies_to_window) {
                        // Incoming reset override: use `min(api_reset_at, drain.reset_at)`, drop
                        // floor to `drain.target_floor_percent`, suppress false mid-week `conserve`
                        // panic, and compute direct runway velocity toward the reset deadline.
                        let drain_secs = drain.seconds_remaining_at(now);
                        let eff_secs = match w.reset_after_secs {
                            Some(api_s) => api_s.min(drain_secs),
                            None => drain_secs,
                        };
                        effective_reset_after_secs = Some(eff_secs);
                        effective_resets_at = match (&w.resets_at, w.reset_after_secs) {
                            (Some(api_iso), Some(api_s)) if api_s < drain_secs => {
                                Some(api_iso.clone())
                            }
                            _ => Some(drain.reset_at.to_rfc3339()),
                        };
                        active_drain_id = Some(drain.id.clone());
                        active_drain_reset_at = Some(drain.reset_at);
                        active_drain_title = Some(drain.title.clone());

                        let eff_floor = if drain_targets_sole_burst {
                            drain.burst_floor_percent.min(drain.target_floor_percent)
                        } else {
                            drain.target_floor_percent
                        };
                        let burst_rem = if drain_targets_sole_burst {
                            Some(w.remaining_percent)
                        } else {
                            companion_burst_remaining
                        };
                        burst_guard_remaining_percent = burst_rem;
                        let burst_blocked = !drain_targets_sole_burst
                            && companion_burst_remaining
                                .is_some_and(|b| b < drain.burst_floor_percent);
                        let surplus = (w.remaining_percent - eff_floor).max(0.0);
                        let above = w.remaining_percent > eff_floor && !burst_blocked;
                        let runway_hrs = (eff_secs as f64 / 3600.0).max(0.0);
                        let req_per_hr = if surplus <= 0.05 {
                            0.0
                        } else {
                            surplus / runway_hrs.max(0.25)
                        };
                        let hours_today =
                            (now.hour() as f64 + now.minute() as f64 / 60.0).max(1.0);
                        let fallback_recent_per_hr = if today_burn > 0.0 {
                            today_burn / hours_today
                        } else {
                            avg_daily_burn / 24.0
                        };
                        let recent_per_hr = self
                            .query_recent_window_burn_per_hour(
                                &sub.provider,
                                &w.id,
                                3,
                                w.remaining_percent,
                                w.resets_at.as_deref(),
                            )
                            .ok()
                            .flatten()
                            .unwrap_or(fallback_recent_per_hr)
                            .max(0.0);
                        let vel_ratio = if req_per_hr <= 0.01 {
                            1.5
                        } else {
                            recent_per_hr / req_per_hr
                        };
                        let proj_at_reset =
                            (w.remaining_percent - recent_per_hr * runway_hrs).clamp(0.0, 100.0);
                        let projected_unspent = Some((proj_at_reset * 10.0).round() / 10.0);

                        landing_target_percent = Some((eff_floor * 10.0).round() / 10.0);
                        landing_runway_hours = Some((runway_hrs * 10.0).round() / 10.0);
                        required_burn_per_hour_percent =
                            Some((req_per_hr * 100.0).round() / 100.0);
                        recent_burn_per_hour_percent =
                            Some((recent_per_hr * 100.0).round() / 100.0);
                        burn_velocity_ratio = Some((vel_ratio * 100.0).round() / 100.0);
                        projected_remaining_at_landing_percent = projected_unspent;
                        recommended_intensity = if !above || surplus <= 0.05 {
                            "brake".to_string()
                        } else if runway_hrs <= 6.0 || req_per_hr >= 1.5 || vel_ratio < 0.90 {
                            "maximum".to_string()
                        } else {
                            "heavy".to_string()
                        };
                        let t_ratio = Some(
                            (((eff_secs as f64 / (7.0 * 86_400.0)).clamp(0.0, 1.0)) * 1000.0)
                                .round()
                                / 1000.0,
                        );
                        let rem_to_time = t_ratio.map(|tr| {
                            let denom = (100.0 * tr).max(2.0);
                            ((w.remaining_percent / denom) * 100.0).round() / 100.0
                        });
                        (
                            today_burn,
                            avg_daily_burn,
                            projected_unspent,
                            above,
                            (eff_floor * 10.0).round() / 10.0,
                            t_ratio,
                            rem_to_time,
                            Some((surplus * 10.0).round() / 10.0),
                            if above { 1.0 } else { 0.0 },
                            if above {
                                "drain_active".to_string()
                            } else if burst_blocked {
                                "low_5h_guard".to_string()
                            } else {
                                "at_floor".to_string()
                            },
                            if above {
                                QuotaEntropyPosture::Liberal
                            } else {
                                QuotaEntropyPosture::Focused
                            },
                        )
                    } else if w.is_short_burst_window() {
                        burst_guard_remaining_percent = Some(w.remaining_percent);
                        recommended_intensity = "brake".to_string();
                        (
                            today_burn,
                            avg_daily_burn,
                            None,
                            w.remaining_percent >= effective_burst_guard_floor,
                            effective_burst_guard_floor,
                            None,
                            None,
                            None,
                            0.0,
                            "low_5h_guard".to_string(),
                            QuotaEntropyPosture::Focused,
                        )
                    } else if w.is_weekly_reset_window() {
                        let projected_unspent = w.reset_after_secs.map(|secs| {
                            let days_left = secs as f64 / 86_400.0;
                            let expected_more_burn = avg_daily_burn * days_left;
                            (((w.remaining_percent - expected_more_burn).max(0.0)) * 10.0).round()
                                / 10.0
                        });
                        let assessment = anvil_protocol::evaluate_weekly_window_pacing(
                            w.remaining_percent,
                            w.reset_after_secs,
                            today_burn,
                            cfg,
                        );
                        burst_guard_remaining_percent = companion_burst_remaining;
                        let hours_today =
                            (now.hour() as f64 + now.minute() as f64 / 60.0).max(1.0);
                        let fallback_recent_per_hr = if today_burn > 0.0 {
                            today_burn / hours_today
                        } else {
                            avg_daily_burn / 24.0
                        };
                        let recent_per_hr = self
                            .query_recent_window_burn_per_hour(
                                &sub.provider,
                                &w.id,
                                3,
                                w.remaining_percent,
                                w.resets_at.as_deref(),
                            )
                            .ok()
                            .flatten()
                            .unwrap_or(fallback_recent_per_hr);
                        if let Some(vel) = anvil_protocol::evaluate_weekly_landing_velocity(
                            w.remaining_percent,
                            w.reset_after_secs,
                            recent_per_hr,
                            companion_burst_remaining,
                            &assessment,
                            cfg,
                        ) {
                            landing_target_percent = Some(vel.landing_target_percent);
                            landing_runway_hours = Some(vel.landing_runway_hours);
                            required_burn_per_hour_percent =
                                Some(vel.required_burn_per_hour_percent);
                            recent_burn_per_hour_percent = Some(vel.recent_burn_per_hour_percent);
                            burn_velocity_ratio = Some(vel.burn_velocity_ratio);
                            projected_remaining_at_landing_percent =
                                Some(vel.projected_remaining_at_landing_percent);
                            recommended_intensity = vel.recommended_intensity;
                        }
                        (
                            today_burn,
                            avg_daily_burn,
                            projected_unspent,
                            assessment.above_effective_reserve,
                            assessment.effective_reserve_floor_percent,
                            assessment.time_remaining_ratio,
                            assessment.remaining_to_time_ratio,
                            assessment.daily_target_percent,
                            assessment.urgency_score,
                            assessment.urgency_band,
                            assessment.recommended_entropy,
                        )
                    } else {
                        recommended_intensity = "light".to_string();
                        (
                            today_burn,
                            avg_daily_burn,
                            None,
                            w.remaining_percent >= reserve_floor_percent,
                            reserve_floor_percent,
                            None,
                            None,
                            None,
                            0.0,
                            "other_window".to_string(),
                            QuotaEntropyPosture::Focused,
                        )
                    }
                };

                pace_insights.push(ProviderPaceInsightDto {
                    provider: sub.provider.clone(),
                    display_name: sub.display_name.clone(),
                    harnesses: sub.harnesses.clone(),
                    window_id: w.id.clone(),
                    window_label: w.label.clone(),
                    window_kind: w.window.clone(),
                    remaining_percent: w.remaining_percent,
                    used_percent: w.used_percent,
                    metered: w.metered,
                    resets_at: effective_resets_at,
                    reset_after_secs: effective_reset_after_secs,
                    today_burn_percent: today_burn,
                    avg_daily_burn_percent_7d: avg_daily_burn,
                    projected_unspent_at_reset_percent: projected_unspent,
                    above_reserve_floor,
                    pacing_mode: cfg.pacing_mode,
                    effective_reserve_floor_percent,
                    time_remaining_ratio,
                    remaining_to_time_ratio,
                    daily_target_percent,
                    urgency_score,
                    urgency_band,
                    recommended_entropy,
                    landing_target_percent,
                    landing_runway_hours,
                    required_burn_per_hour_percent,
                    recent_burn_per_hour_percent,
                    burn_velocity_ratio,
                    projected_remaining_at_landing_percent,
                    burst_guard_remaining_percent,
                    recommended_intensity,
                    active_drain_id,
                    active_drain_reset_at,
                    active_drain_title,
                });
            }
        }

        Ok(DailyUsageAnalyticsDto {
            generated_at: Utc::now(),
            days,
            pace_insights,
            provider_daily,
            model_daily,
        })
    }

    // -----------------------------------------------------------------------
    // ANV-14..ANV-24 Workbench Stores (Spans, Checkpoints, Interventions, Placements)
    // -----------------------------------------------------------------------

    pub fn upsert_execution_span(&self, span: &ExecutionSpanDto) -> Result<()> {
        let mut span = span.clone();
        span.normalize_prompt_cache();
        let json = serde_json::to_string(&span)?;
        let started = format_ts(&span.started_at);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO execution_spans (
                    span_id, building_id, project_id, work_item_id, burst_id, status, started_at, span_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(span_id) DO UPDATE SET
                    building_id = excluded.building_id,
                    project_id = excluded.project_id,
                    work_item_id = excluded.work_item_id,
                    burst_id = excluded.burst_id,
                    status = excluded.status,
                    started_at = excluded.started_at,
                    span_json = excluded.span_json",
                params![
                    &span.span_id,
                    &span.building_id,
                    &span.project_id,
                    &span.work_item_id,
                    &span.burst_id,
                    &span.status,
                    &started,
                    &json,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Match Forge Deck's per-building telemetry window even on busy fleets.
    pub(crate) fn directory_execution_spans(&self, limit: usize) -> Result<Vec<DirectorySpan>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT span_json FROM execution_spans WHERE span_id IN (
                    SELECT span_id FROM (
                        SELECT span_id, ROW_NUMBER() OVER (
                            PARTITION BY building_id ORDER BY started_at DESC, span_id DESC
                        ) AS position_in_building FROM execution_spans
                    ) ranked WHERE position_in_building <= ?1
                )",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![limit as i64], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut spans = Vec::new();
            let mut trier = Vec::new();
            for row in rows {
                if let Ok(mut span) =
                    serde_json::from_str::<DirectorySpan>(&row.map_err(sqlite_err)?)
                {
                    span.cached_input_tokens = span.cached_input_tokens.min(span.input_tokens);
                    if matches!(
                        span.building_id.as_str(),
                        "human_trier" | "agent_hall:human-trier"
                    ) {
                        trier.push(span);
                    } else {
                        spans.push(span);
                    }
                }
            }
            for mut span in trier_window(trier, limit, |s| {
                (
                    &s.building_id,
                    &s.span_id,
                    s.project_id.as_deref(),
                    s.started_at,
                )
            }) {
                span.building_id = "human_trier".into();
                spans.push(span);
            }
            Ok(spans)
        })
    }

    pub fn list_execution_spans_for_building(
        &self,
        building_id: &str,
        limit: usize,
    ) -> Result<Vec<ExecutionSpanDto>> {
        let limit = limit.clamp(1, 200);
        if matches!(building_id, "human_trier" | "agent_hall:human-trier") {
            let mut rows = self.building_spans("human_trier", limit as i64)?;
            rows.extend(self.building_spans("agent_hall:human-trier", limit as i64)?);
            return Ok(trier_window(rows, limit, |s| {
                (
                    &s.building_id,
                    &s.span_id,
                    s.project_id.as_deref(),
                    s.started_at,
                )
            }));
        }
        self.building_spans(building_id, limit as i64)
    }

    fn building_spans(&self, building_id: &str, cap: i64) -> Result<Vec<ExecutionSpanDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT span_json FROM execution_spans
                     WHERE building_id = ?1
                        OR (?1 = 'agent_hall' AND substr(building_id, 1, 11) = 'agent_hall:')
                     ORDER BY started_at DESC, span_id DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![building_id, cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(mut parsed) = serde_json::from_str::<ExecutionSpanDto>(&raw) {
                    parsed.normalize_prompt_cache();
                    out.push(parsed);
                }
            }
            Ok(out)
        })
    }

    pub fn list_execution_spans_for_project(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<ExecutionSpanDto>> {
        let cap = limit.clamp(1, 200) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT span_json FROM execution_spans
                     WHERE project_id = ?1
                     ORDER BY started_at DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![project_id, cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(mut parsed) = serde_json::from_str::<ExecutionSpanDto>(&raw) {
                    parsed.normalize_prompt_cache();
                    out.push(parsed);
                }
            }
            Ok(out)
        })
    }

    pub fn list_execution_spans_for_work_item(
        &self,
        project_id: &str,
        work_item_id: &str,
        limit: usize,
    ) -> Result<Vec<ExecutionSpanDto>> {
        let cap = limit.clamp(1, 100);
        let scan_cap = (cap * 6).clamp(100, 600) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT span_json FROM execution_spans
                     WHERE project_id = ?1 AND (work_item_id = ?2 OR work_item_id IS NULL)
                     ORDER BY started_at DESC
                     LIMIT ?3",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![project_id, work_item_id, scan_cap], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if out.len() >= cap {
                    break;
                }
                let raw = row.map_err(sqlite_err)?;
                if let Ok(mut parsed) = serde_json::from_str::<ExecutionSpanDto>(&raw) {
                    if parsed.work_item_id.as_deref() == Some(work_item_id)
                        || contains_exact_token(&parsed.input_text, work_item_id)
                        || contains_exact_token(&parsed.actual_prompt, work_item_id)
                    {
                        parsed.normalize_prompt_cache();
                        out.push(parsed);
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn list_all_execution_spans(&self) -> Result<Vec<ExecutionSpanDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT span_json FROM execution_spans ORDER BY started_at ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(mut parsed) =
                    serde_json::from_str::<ExecutionSpanDto>(&row.map_err(sqlite_err)?)
                {
                    parsed.normalize_prompt_cache();
                    out.push(parsed);
                }
            }
            Ok(out)
        })
    }

    pub fn list_recent_execution_spans(
        &self,
        since_iso: &str,
        limit: usize,
    ) -> Result<Vec<ExecutionSpanDto>> {
        let cap = limit.clamp(1, 5000) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT span_json FROM execution_spans
                     WHERE started_at >= ?1
                     ORDER BY started_at DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![since_iso, cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(mut parsed) =
                    serde_json::from_str::<ExecutionSpanDto>(&row.map_err(sqlite_err)?)
                {
                    parsed.normalize_prompt_cache();
                    out.push(parsed);
                }
            }
            Ok(out)
        })
    }

    pub fn count_execution_spans_for_project(&self, project_id: &str) -> Result<usize> {
        self.with_conn(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM execution_spans WHERE project_id = ?1",
                    params![project_id],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            Ok(count.max(0) as usize)
        })
    }

    pub fn upsert_execution_checkpoint(&self, cp: &ExecutionCheckpointDto) -> Result<()> {
        let json = serde_json::to_string(cp)?;
        let created = format_ts(&cp.created_at);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO execution_checkpoints (
                    checkpoint_id, project_id, status, created_at, checkpoint_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(checkpoint_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    status = excluded.status,
                    checkpoint_json = excluded.checkpoint_json",
                params![&cp.checkpoint_id, &cp.project_id, &cp.status, &created, &json],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn get_execution_checkpoint(
        &self,
        checkpoint_id: &str,
    ) -> Result<Option<ExecutionCheckpointDto>> {
        self.with_conn(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT checkpoint_json FROM execution_checkpoints WHERE checkpoint_id = ?1",
                    params![checkpoint_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(s) => Ok(serde_json::from_str(&s).ok()),
                None => Ok(None),
            }
        })
    }

    pub fn list_execution_checkpoints(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<ExecutionCheckpointDto>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT checkpoint_json FROM execution_checkpoints
                         WHERE project_id = ?1
                         ORDER BY created_at DESC
                         LIMIT 100",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![pid], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(cp) = serde_json::from_str::<ExecutionCheckpointDto>(&row.map_err(sqlite_err)?) {
                        out.push(cp);
                    }
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT checkpoint_json FROM execution_checkpoints
                         ORDER BY created_at DESC
                         LIMIT 100",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(cp) = serde_json::from_str::<ExecutionCheckpointDto>(&row.map_err(sqlite_err)?) {
                        out.push(cp);
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn list_all_execution_checkpoints(&self) -> Result<Vec<ExecutionCheckpointDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT checkpoint_json FROM execution_checkpoints
                     ORDER BY created_at ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(cp) =
                    serde_json::from_str::<ExecutionCheckpointDto>(&row.map_err(sqlite_err)?)
                {
                    out.push(cp);
                }
            }
            Ok(out)
        })
    }

    pub fn upsert_workspace_sync_conflict(
        &self,
        conflict: &anvil_protocol::WorkspaceSyncConflictDto,
    ) -> Result<()> {
        let json = serde_json::to_string(conflict)?;
        let detected = format_ts(&conflict.detected_at);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO workspace_sync_conflicts (
                    conflict_id, project_id, detected_at, conflict_json
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(conflict_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    detected_at = excluded.detected_at,
                    conflict_json = excluded.conflict_json",
                params![
                    &conflict.conflict_id,
                    &conflict.project_id,
                    &detected,
                    &json
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn delete_workspace_sync_conflict(&self, conflict_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "DELETE FROM workspace_sync_conflicts WHERE conflict_id = ?1",
                    params![conflict_id],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
    }

    pub fn list_workspace_sync_conflicts(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<anvil_protocol::WorkspaceSyncConflictDto>> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT conflict_json FROM workspace_sync_conflicts
                         WHERE project_id = ?1
                         ORDER BY detected_at DESC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![pid], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(c) = serde_json::from_str::<anvil_protocol::WorkspaceSyncConflictDto>(
                        &row.map_err(sqlite_err)?,
                    ) {
                        out.push(c);
                    }
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT conflict_json FROM workspace_sync_conflicts
                         ORDER BY detected_at DESC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(c) = serde_json::from_str::<anvil_protocol::WorkspaceSyncConflictDto>(
                        &row.map_err(sqlite_err)?,
                    ) {
                        out.push(c);
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn replace_workspace_sync_conflicts(
        &self,
        conflicts: &[anvil_protocol::WorkspaceSyncConflictDto],
    ) -> Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute("DELETE FROM workspace_sync_conflicts", [])
                .map_err(sqlite_err)?;
            for conflict in conflicts {
                let json = serde_json::to_string(conflict)?;
                let detected = format_ts(&conflict.detected_at);
                tx.execute(
                    "INSERT INTO workspace_sync_conflicts (
                        conflict_id, project_id, detected_at, conflict_json
                     ) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        &conflict.conflict_id,
                        &conflict.project_id,
                        &detected,
                        &json
                    ],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Rebuild the open workspace sync conflict set deterministically from durable
    /// `workspace_sync_conflict_detected` and `workspace_sync_conflict_resolved` events in
    /// `daemon_events` by `conflict_id` (ANV-28).
    pub fn rebuild_open_workspace_sync_conflicts_from_events(
        &self,
    ) -> Result<Vec<anvil_protocol::WorkspaceSyncConflictDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT envelope_json FROM daemon_events
                     WHERE event_kind IN ('workspace_sync_conflict_detected', 'workspace_sync_conflict_resolved')
                     ORDER BY seq ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut open: std::collections::BTreeMap<String, anvil_protocol::WorkspaceSyncConflictDto> =
                std::collections::BTreeMap::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&raw) {
                    match env.event {
                        DaemonEvent::WorkspaceSyncConflictDetected { conflict } => {
                            open.insert(conflict.conflict_id.clone(), conflict);
                        }
                        DaemonEvent::WorkspaceSyncConflictResolved { conflict_id, .. } => {
                            open.remove(&conflict_id);
                        }
                        _ => {}
                    }
                }
            }
            let mut out: Vec<_> = open.into_values().collect();
            out.sort_by(|a, b| b.detected_at.cmp(&a.detected_at));
            Ok(out)
        })
    }

    pub fn list_all_interventions(&self) -> Result<Vec<InterventionRecordDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT intervention_json FROM interventions ORDER BY created_at ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(r) = serde_json::from_str::<InterventionRecordDto>(&row.map_err(sqlite_err)?)
                {
                    out.push(r);
                }
            }
            Ok(out)
        })
    }

    pub fn list_all_placement_decisions(&self) -> Result<Vec<PlacementDecisionRecordDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT decision_json FROM placement_decisions ORDER BY created_at ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(d) =
                    serde_json::from_str::<PlacementDecisionRecordDto>(&row.map_err(sqlite_err)?)
                {
                    out.push(d);
                }
            }
            Ok(out)
        })
    }

    pub fn list_all_completion_notifications(
        &self,
    ) -> Result<Vec<(String, String, Option<String>, DateTime<Utc>)>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, work_item_id, message_id, delivered_at
                     FROM completion_notifications
                     ORDER BY delivered_at ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (pid, wid, mid, ts_str) = row.map_err(sqlite_err)?;
                let ts = chrono::DateTime::parse_from_rfc3339(&ts_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                out.push((pid, wid, mid, ts));
            }
            Ok(out)
        })
    }

    /// Record a delivered completion notification for `(project_id, work_item_id)`.
    /// Returns `Ok(true)` if newly inserted, `Ok(false)` if already delivered (AA-007).
    pub fn record_completion_notification(
        &self,
        project_id: &str,
        work_item_id: &str,
        message_id: Option<&str>,
        delivered_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool> {
        let dedup_key = format!("{project_id}::{work_item_id}");
        let ts = format_ts(&delivered_at);
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "INSERT INTO completion_notifications (
                        dedup_key, project_id, work_item_id, message_id, delivered_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(dedup_key) DO NOTHING",
                    params![&dedup_key, project_id, work_item_id, message_id, &ts],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
    }

    pub fn has_completion_notification(
        &self,
        project_id: &str,
        work_item_id: &str,
    ) -> Result<bool> {
        let dedup_key = format!("{project_id}::{work_item_id}");
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM completion_notifications WHERE dedup_key = ?1",
                    params![&dedup_key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(exists.is_some())
        })
    }

    pub fn get_specialist_handoff(
        &self,
        delivery_id: &str,
    ) -> Result<Option<SpecialistReportHandoffRecord>> {
        self.with_conn(|conn| Self::read_specialist_handoff_row(conn, delivery_id))
    }

    pub fn list_pending_specialist_handoffs(&self) -> Result<Vec<SpecialistReportHandoffRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT delivery_id, project_id, packet_json, quota_dispatch_id,
                            status, created_at, updated_at, delivered_at
                     FROM specialist_report_handoffs
                     WHERE status IN ('pending', 'received')
                     ORDER BY created_at ASC, delivery_id ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], Self::decode_specialist_handoff_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    pub fn is_specialist_handoff_delivered(&self, delivery_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let status: Option<String> = conn
                .query_row(
                    "SELECT status FROM specialist_report_handoffs WHERE delivery_id = ?1",
                    params![delivery_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(status.as_deref() == Some("delivered"))
        })
    }

    fn read_specialist_handoff_row(
        conn: &Connection<'_>,
        delivery_id: &str,
    ) -> Result<Option<SpecialistReportHandoffRecord>> {
        conn.query_row(
            "SELECT delivery_id, project_id, packet_json, quota_dispatch_id,
                    status, created_at, updated_at, delivered_at
             FROM specialist_report_handoffs
             WHERE delivery_id = ?1",
            params![delivery_id],
            Self::decode_specialist_handoff_row,
        )
        .optional()
        .map_err(sqlite_err)
    }

    fn decode_specialist_handoff_row(
        r: &DbRow<'_>,
    ) -> DbResult<SpecialistReportHandoffRecord> {
        let delivery_id: String = r.get(0)?;
        let project_id: String = r.get(1)?;
        let packet_json: String = r.get(2)?;
        let quota_dispatch_id: Option<String> = r.get(3)?;
        let status: String = r.get(4)?;
        let created_at_str: String = r.get(5)?;
        let updated_at_str: String = r.get(6)?;
        let delivered_at_str: Option<String> = r.get(7)?;
        let packet: ProjectSignalPacket = serde_json::from_str(&packet_json)
            .map_err(|e| DbError::Message(format!("decode specialist handoff packet_json: {e}")))?;
        let created_at = DateTime::parse_from_rfc3339(&created_at_str)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let updated_at = DateTime::parse_from_rfc3339(&updated_at_str)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let delivered_at = delivered_at_str.and_then(|s| {
            DateTime::parse_from_rfc3339(&s)
                .ok()
                .map(|d| d.with_timezone(&Utc))
        });
        Ok(SpecialistReportHandoffRecord {
            delivery_id,
            project_id: ProjectId::new(project_id),
            packet,
            quota_dispatch_id,
            status,
            created_at,
            updated_at,
            delivered_at,
        })
    }

    /// Persist an operator dismissal or snooze for an Execution Inbox entry (`ANV-16`).
    pub fn dismiss_inbox_entry(
        &self,
        entry_id: &str,
        fingerprint: Option<&str>,
        snooze_secs: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let eid = entry_id.trim();
        if eid.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "entry_id cannot be empty".to_string(),
            ));
        }
        let fp = fingerprint.map(str::trim).unwrap_or("");
        let expires_at = snooze_secs
            .filter(|s| *s > 0)
            .map(|s| format_ts(&(now + Duration::seconds(s.min(86_400 * 30) as i64))));
        let now_s = format_ts(&now);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO inbox_dismissals (entry_id, fingerprint, expires_at, dismissed_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(entry_id) DO UPDATE SET
                    fingerprint = excluded.fingerprint,
                    expires_at = excluded.expires_at,
                    dismissed_at = excluded.dismissed_at",
                params![eid, fp, expires_at, now_s],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Load all active (non-expired) inbox entry dismissals keyed by `entry_id -> fingerprint`.
    pub fn list_active_inbox_dismissals(
        &self,
        now: DateTime<Utc>,
    ) -> Result<std::collections::HashMap<String, String>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT entry_id, fingerprint, expires_at FROM inbox_dismissals")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut out = std::collections::HashMap::new();
            for row in rows {
                let (eid, fp, exp) = row.map_err(sqlite_err)?;
                if let Some(exp_s) = exp
                    && parse_ts(&exp_s) <= now
                {
                    continue;
                }
                out.insert(eid, fp);
            }
            Ok(out)
        })
    }

    /// Atomically transition any open `question_prompts` linked to `message_id` when the
    /// corresponding chat `pending_reply` is resolved so `/v1/chat/pending` and `question_prompts`
    /// never drift out of sync.
    pub fn resolve_question_prompts_for_message(
        &self,
        message_id: &str,
        new_status: QuestionPromptStatus,
        resolved_by: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<QuestionPromptDto>> {
        let mid = message_id.trim();
        if mid.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raws: Vec<String> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT prompt_json FROM question_prompts
                         WHERE message_id = ?1 AND status = 'pending'",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![mid], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(sqlite_err)?);
                }
                out
            };

            let mut updated = Vec::new();
            for raw in raws {
                let Ok(mut qp) = serde_json::from_str::<QuestionPromptDto>(&raw) else {
                    continue;
                };
                if qp.product_spec_change.is_some() || !qp.status.is_open() {
                    continue;
                }
                qp.status = new_status;
                if qp.resolved_by.is_none() {
                    qp.resolved_by = Some(resolved_by.to_string());
                }
                qp.resolved_at = Some(now);
                upsert_question_prompt_conn(&tx, &qp, Some(mid))?;
                updated.push(qp);
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(updated)
        })
    }

    /// Atomically admit a candidate [`QuestionPromptDto`] inside a single `BEGIN IMMEDIATE`
    /// transaction so concurrent producers can never mint duplicate open cards for the same
    /// `(project_id, topic_key)` or `(project_id, fingerprint)` (`M4`).
    pub fn admit_question_prompt_atomic(
        &self,
        candidate: QuestionPromptDto,
        cooldown_hours: u64,
        now: DateTime<Utc>,
    ) -> Result<crate::inbox_ingress::QuestionAdmissionResult> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;

            use crate::inbox_ingress::QuestionAdmissionResult::*;
            let result = Self::admit_question_prompt_tx(&tx, candidate, cooldown_hours, now)?;
            if let AdmittedNew(prompt) | UpdatedExisting(prompt) = &result {
                upsert_question_prompt_conn(&tx, prompt, None)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(result)
        })
    }

    fn admit_question_prompt_tx(
        tx: &Transaction<'_>,
        mut candidate: QuestionPromptDto,
        cooldown_hours: u64,
        now: DateTime<Utc>,
    ) -> Result<crate::inbox_ingress::QuestionAdmissionResult> {
        let first_q = candidate.questions.first().map(|q| q.question.as_str());
        let topic_key = crate::inbox_ingress::derive_question_topic_key(
            candidate.topic_key.as_deref(),
            candidate.project_id.as_deref(),
            &candidate.title,
            first_q,
        );
        let fingerprint = candidate
            .fingerprint
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::inbox_ingress::compute_prompt_fingerprint(&candidate));
        candidate.topic_key = Some(topic_key.clone());
        candidate.fingerprint = Some(fingerprint.clone());
        let norm_pid = candidate
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let update_existing = |mut existing: QuestionPromptDto| {
            if existing.product_spec_change.is_some() != candidate.product_spec_change.is_some()
                || existing
                    .product_spec_change
                    .as_ref()
                    .is_some_and(|c| c.pending_write.is_some())
            {
                return Err(RuntimeError::Conflict(
                    "question topic is already claimed".into(),
                ));
            }
            existing.title = candidate.title.clone();
            if candidate.summary.is_some() {
                existing.summary = candidate.summary.clone();
            }
            if !candidate.questions.is_empty() {
                existing.questions = candidate.questions.clone();
            }
            if let Some(mut spec_card) = candidate.product_spec_change.clone() {
                spec_card.prompt_id = existing.prompt_id.clone();
                existing.product_spec_change = Some(spec_card);
            }
            existing.topic_key = Some(topic_key.clone());
            existing.fingerprint = Some(fingerprint.clone());
            Ok(crate::inbox_ingress::QuestionAdmissionResult::UpdatedExisting(existing))
        };

        // 1a. Fast indexed lookup for an open prompt matching `(project_id, topic_key)`.
        let open_by_topic: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE status = 'pending' AND topic_key = ?1
                     ORDER BY updated_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&topic_key], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            rows.collect::<DbResult<Vec<_>>>().map_err(sqlite_err)?
        };
        for raw in open_by_topic {
            let existing: QuestionPromptDto = serde_json::from_str(&raw)?;
            let same_proj = match (norm_pid.as_deref(), existing.project_id.as_deref()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b.trim()),
                (None, None) => true,
                _ => false,
            };
            if same_proj && existing.status.is_open() {
                return update_existing(existing);
            }
        }

        // 1b. Guard against open exact-fingerprint duplicates (e.g. legacy rows pre-topic_key).
        let all_open: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE status = 'pending'
                     ORDER BY updated_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            rows.collect::<DbResult<Vec<_>>>().map_err(sqlite_err)?
        };
        for raw in all_open {
            let existing: QuestionPromptDto = serde_json::from_str(&raw)?;
            if !existing.status.is_open() {
                continue;
            }
            let same_proj = match (
                norm_pid.as_deref(),
                existing
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (None, None) => true,
                _ => false,
            };
            if !same_proj {
                continue;
            }
            let existing_tk = crate::inbox_ingress::derive_question_topic_key(
                existing.topic_key.as_deref(),
                existing.project_id.as_deref(),
                &existing.title,
                existing.questions.first().map(|q| q.question.as_str()),
            );
            let existing_fp = existing
                .fingerprint
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| crate::inbox_ingress::compute_prompt_fingerprint(&existing));
            // wi-58: Never fold two distinct open Product Spec cards that already carry
            // different `topic_key`s via fallback fingerprint matching (Step 1a handles
            // exact `topic_key` idempotency cleanly without clobbering sibling proposals).
            let distinct_spec_cards = existing.product_spec_change.is_some()
                && candidate.product_spec_change.is_some()
                && existing_tk != topic_key;
            if existing_tk == topic_key || (!distinct_spec_cards && existing_fp == fingerprint) {
                return update_existing(existing);
            }
        }

        // 2. Suppress recently answered/dismissed identical `(project_id, topic_key, fingerprint)`.
        if cooldown_hours > 0 {
            let since_s = format_ts(&(now - Duration::hours(cooldown_hours.min(24 * 7) as i64)));
            let resolved_raws: Vec<String> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT prompt_json FROM question_prompts
                         WHERE status IN ('answered', 'answered_by_pm', 'dismissed')
                           AND topic_key = ?1
                           AND updated_at >= ?2
                         ORDER BY updated_at DESC
                         LIMIT 20",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![&topic_key, &since_s], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                rows.collect::<DbResult<Vec<_>>>().map_err(sqlite_err)?
            };
            for raw in resolved_raws {
                let prev: QuestionPromptDto = serde_json::from_str(&raw)?;
                let same_proj = match (norm_pid.as_deref(), prev.project_id.as_deref()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b.trim()),
                    (None, None) => true,
                    _ => false,
                };
                let same_fp = fingerprint.is_empty()
                    || prev
                        .fingerprint
                        .as_deref()
                        .is_some_and(|saved| saved == fingerprint);
                if same_proj && same_fp {
                    let answer_summary = crate::inbox_ingress::format_prompt_answer_summary(&prev);
                    return Ok(
                        crate::inbox_ingress::QuestionAdmissionResult::AlreadyResolved {
                            prompt: prev,
                            answer_summary,
                        },
                    );
                }
            }
        }

        // The caller persists this result in the same transaction, either directly or
        // through the event projection.
        Ok(crate::inbox_ingress::QuestionAdmissionResult::AdmittedNew(
            candidate,
        ))
    }

    /// Find an already-open (`status = 'pending'`) question prompt matching `(project_id, topic_key)`.
    pub fn find_open_question_by_topic(
        &self,
        project_id: Option<&str>,
        topic_key: &str,
    ) -> Result<Option<QuestionPromptDto>> {
        let tk = topic_key.trim();
        if tk.is_empty() {
            return Ok(None);
        }
        let norm_pid = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE status = 'pending' AND topic_key = ?1
                     ORDER BY updated_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![tk], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for raw in rows.flatten() {
                if let Ok(qp) = serde_json::from_str::<QuestionPromptDto>(&raw) {
                    let same_proj = match (norm_pid, qp.project_id.as_deref()) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b.trim()),
                        (None, None) => true,
                        _ => false,
                    };
                    if same_proj && qp.status.is_open() {
                        return Ok(Some(qp));
                    }
                }
            }
            Ok(None)
        })
    }

    /// Find a recently answered/dismissed question prompt matching `(project_id, topic_key, fingerprint)`
    /// since `since` so duplicate producers do not re-ask the operator after a decision was already made.
    pub fn find_recent_resolved_question_by_topic(
        &self,
        project_id: Option<&str>,
        topic_key: &str,
        fingerprint: &str,
        since: DateTime<Utc>,
    ) -> Result<Option<QuestionPromptDto>> {
        let tk = topic_key.trim();
        let fp = fingerprint.trim();
        if tk.is_empty() {
            return Ok(None);
        }
        let norm_pid = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let since_s = format_ts(&since);
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE status IN ('answered', 'answered_by_pm', 'dismissed')
                       AND topic_key = ?1
                       AND updated_at >= ?2
                     ORDER BY updated_at DESC
                     LIMIT 20",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![tk, since_s], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for raw in rows.flatten() {
                if let Ok(qp) = serde_json::from_str::<QuestionPromptDto>(&raw) {
                    let same_proj = match (norm_pid, qp.project_id.as_deref()) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b.trim()),
                        (None, None) => true,
                        _ => false,
                    };
                    let same_fp = fp.is_empty()
                        || qp
                            .fingerprint
                            .as_deref()
                            .is_some_and(|saved| saved == fp);
                    if same_proj && same_fp {
                        return Ok(Some(qp));
                    }
                }
            }
            Ok(None)
        })
    }

    /// List open + recently resolved question prompts for one project (used to ground PM context
    /// so PMs do not re-ask already-open or recently-answered questions).
    pub fn list_recent_question_prompts_for_project(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<QuestionPromptDto>> {
        let pid = project_id.trim();
        if pid.is_empty() {
            return Ok(Vec::new());
        }
        let lim = limit.clamp(1, 50) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE lower(project_id) = lower(?1)
                     ORDER BY CASE WHEN status = 'pending' THEN 0 ELSE 1 END, updated_at DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![pid, lim], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for raw in rows.flatten() {
                if let Ok(qp) = serde_json::from_str::<QuestionPromptDto>(&raw) {
                    out.push(qp);
                }
            }
            Ok(out)
        })
    }

    /// List recently resolved (answered/dismissed) question prompts across all projects since `since`
    /// so the Inbox Steward can detect and auto-resolve redundant sibling questions.
    pub fn list_recent_resolved_question_prompts(
        &self,
        since: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<QuestionPromptDto>> {
        let since_s = format_ts(&since);
        let lim = limit.clamp(1, 50) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT prompt_json FROM question_prompts
                     WHERE status IN ('answered', 'answered_by_pm', 'dismissed')
                       AND updated_at >= ?1
                     ORDER BY updated_at DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![since_s, lim], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for raw in rows.flatten() {
                if let Ok(qp) = serde_json::from_str::<QuestionPromptDto>(&raw) {
                    out.push(qp);
                }
            }
            Ok(out)
        })
    }

    /// Durable restart-safe cooldown check for background watchers (`worktree_hygiene`, etc.).
    pub fn is_watcher_on_cooldown(
        &self,
        watcher_id: &str,
        scope_key: &str,
        fingerprint: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT fingerprint, cooldown_until FROM watcher_cooldowns
                     WHERE watcher_id = ?1 AND scope_key = ?2",
                    params![watcher_id.trim(), scope_key.trim()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(row.is_some_and(|(saved_fp, until_s)| {
                saved_fp == fingerprint.trim() && parse_ts(&until_s) > now
            }))
        })
    }

    /// Persist a watcher cooldown watermark in SQLite so daemon restarts never re-fire identical signals.
    pub fn record_watcher_cooldown(
        &self,
        watcher_id: &str,
        scope_key: &str,
        fingerprint: &str,
        cooldown_secs: u64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let until = now + Duration::seconds(cooldown_secs.clamp(60, 86_400 * 30) as i64);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO watcher_cooldowns (
                    watcher_id, scope_key, fingerprint, notified_at, cooldown_until
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(watcher_id, scope_key) DO UPDATE SET
                    fingerprint = excluded.fingerprint,
                    notified_at = excluded.notified_at,
                    cooldown_until = excluded.cooldown_until",
                params![
                    watcher_id.trim(),
                    scope_key.trim(),
                    fingerprint.trim(),
                    format_ts(&now),
                    format_ts(&until),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// Persist an Inbox Steward curation decision (`supersede`, `auto_resolve`, `bundle`, `reprioritize`, `snooze`).
    pub fn upsert_inbox_curation(&self, record: &InboxCurationRecordDto) -> Result<()> {
        self.upsert_curation_if(record, None)
    }

    pub(crate) fn upsert_curation_if(
        &self,
        record: &InboxCurationRecordDto,
        gate: Option<&dyn Fn(u64) -> bool>,
    ) -> Result<()> {
        let eid = record.entry_id.trim();
        if eid.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "entry_id cannot be empty".to_string(),
            ));
        }
        let sev_s = record
            .override_severity
            .and_then(|s| serde_json::to_value(s).ok())
            .and_then(|v| v.as_str().map(str::to_string));
        let cat_s = record
            .original_category
            .and_then(|c| serde_json::to_value(c).ok())
            .and_then(|v| v.as_str().map(str::to_string));
        let exp_s = record.expires_at.map(|ts| format_ts(&ts));
        let brief_json = record
            .operator_brief
            .as_ref()
            .and_then(|b| serde_json::to_string(b).ok());
        self.inbox_write(gate, |conn| {
            conn.execute(
                "INSERT INTO inbox_curation_decisions (
                    entry_id, fingerprint, decision_kind, canonical_entry_id, group_key,
                    override_title, override_summary, override_severity, operator_brief_json,
                    original_title, original_category, project_id,
                    reason, law_id, curated_by, expires_at, user_restored, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(entry_id) DO UPDATE SET
                    fingerprint = excluded.fingerprint,
                    decision_kind = excluded.decision_kind,
                    canonical_entry_id = excluded.canonical_entry_id,
                    group_key = excluded.group_key,
                    override_title = excluded.override_title,
                    override_summary = excluded.override_summary,
                    override_severity = excluded.override_severity,
                    operator_brief_json = COALESCE(excluded.operator_brief_json, inbox_curation_decisions.operator_brief_json),
                    original_title = COALESCE(excluded.original_title, inbox_curation_decisions.original_title),
                    original_category = COALESCE(excluded.original_category, inbox_curation_decisions.original_category),
                    project_id = COALESCE(excluded.project_id, inbox_curation_decisions.project_id),
                    reason = excluded.reason,
                    law_id = excluded.law_id,
                    curated_by = excluded.curated_by,
                    expires_at = excluded.expires_at,
                    user_restored = excluded.user_restored,
                    updated_at = excluded.updated_at",
                params![
                    eid,
                    record.fingerprint.trim(),
                    record.decision_kind.as_str(),
                    record.canonical_entry_id.as_deref(),
                    record.group_key.as_deref(),
                    record.override_title.as_deref(),
                    record.override_summary.as_deref(),
                    sev_s.as_deref(),
                    brief_json.as_deref(),
                    record.original_title.as_deref(),
                    cat_s.as_deref(),
                    record.project_id.as_deref(),
                    record.reason.trim(),
                    record.law_id.as_deref(),
                    record.curated_by.trim(),
                    exp_s.as_deref(),
                    if record.user_restored { 1i64 } else { 0i64 },
                    format_ts(&record.created_at),
                    format_ts(&record.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    /// List all active (non-expired, non-restored) curation decisions.
    pub fn list_active_inbox_curations(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<InboxCurationRecordDto>> {
        let all = self.list_all_inbox_curations()?;
        Ok(all
            .into_iter()
            .filter(|rec| {
                !rec.user_restored && rec.expires_at.is_none_or(|exp| exp > now)
            })
            .collect())
    }

    /// List all curation records (including user-restored pins).
    pub fn list_all_inbox_curations(&self) -> Result<Vec<InboxCurationRecordDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT entry_id, fingerprint, decision_kind, canonical_entry_id, group_key,
                            override_title, override_summary, override_severity, operator_brief_json,
                            original_title, original_category, project_id,
                            reason, law_id, curated_by, expires_at, user_restored,
                            created_at, updated_at
                     FROM inbox_curation_decisions
                     ORDER BY updated_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    let kind_raw: String = r.get(2)?;
                    let sev_raw: Option<String> = r.get(7)?;
                    let brief_raw: Option<String> = r.get(8)?;
                    let cat_raw: Option<String> = r.get(10)?;
                    let exp_raw: Option<String> = r.get(15)?;
                    let restored_i: i64 = r.get(16)?;
                    let created_raw: String = r.get(17)?;
                    let updated_raw: String = r.get(18)?;
                    Ok(InboxCurationRecordDto {
                        entry_id: r.get(0)?,
                        fingerprint: r.get(1)?,
                        decision_kind: InboxCurationDecisionKind::parse(&kind_raw)
                            .unwrap_or(InboxCurationDecisionKind::Snooze),
                        canonical_entry_id: r.get(3)?,
                        group_key: r.get(4)?,
                        override_title: r.get(5)?,
                        override_summary: r.get(6)?,
                        override_severity: sev_raw.and_then(|s| {
                            serde_json::from_value::<InboxSeverity>(serde_json::Value::String(s)).ok()
                        }),
                        operator_brief: brief_raw.and_then(|raw| {
                            serde_json::from_str::<anvil_protocol::InboxOperatorBriefDto>(&raw).ok()
                        }),
                        original_title: r.get(9)?,
                        original_category: cat_raw.and_then(|s| {
                            serde_json::from_value::<InboxCategory>(serde_json::Value::String(s)).ok()
                        }),
                        project_id: r.get(11)?,
                        reason: r.get(12)?,
                        law_id: r.get(13)?,
                        curated_by: r.get(14)?,
                        expires_at: exp_raw.map(|s| parse_ts(&s)),
                        user_restored: restored_i != 0,
                        created_at: parse_ts(&created_raw),
                        updated_at: parse_ts(&updated_raw),
                    })
                })
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
            Ok(out)
        })
    }

    /// Mark an entry as explicitly restored by the operator (`user_restored = 1`) so it immediately
    /// re-appears in the inbox and the Steward will not re-suppress or re-supersede it.
    pub fn restore_inbox_curation(
        &self,
        entry_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<InboxCurationRecordDto>> {
        let eid = entry_id.trim();
        if eid.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "entry_id cannot be empty".to_string(),
            ));
        }
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            tx.execute(
                "UPDATE inbox_curation_decisions
                 SET user_restored = 1, updated_at = ?2
                 WHERE entry_id = ?1",
                params![eid, format_ts(&now)],
            )
            .map_err(sqlite_err)?;
            // If this was a superseded question prompt, re-open it cleanly when restored by user.
            if let Some(pid) = eid.strip_prefix("question:")
                && let Some(raw) = tx
                    .query_row(
                        "SELECT prompt_json FROM question_prompts WHERE prompt_id = ?1",
                        params![pid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?
                && let Ok(mut qp) = serde_json::from_str::<QuestionPromptDto>(&raw)
                && matches!(
                    qp.status,
                    QuestionPromptStatus::Superseded | QuestionPromptStatus::Dismissed
                )
            {
                qp.status = QuestionPromptStatus::Pending;
                qp.superseded_by = None;
                qp.resolved_by = None;
                qp.resolved_at = None;
                let prompt_json = serde_json::to_string(&qp)?;
                tx.execute(
                    "UPDATE question_prompts
                     SET status = 'pending', prompt_json = ?2, updated_at = ?3
                     WHERE prompt_id = ?1",
                    params![pid, prompt_json, format_ts(&now)],
                )
                .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })?;
        let all = self.list_all_inbox_curations()?;
        Ok(all.into_iter().find(|r| r.entry_id == eid))
    }

    /// Returns `true` if the operator previously restored `entry_id` (pinning it against re-curation).
    pub fn is_entry_user_restored(&self, entry_id: &str) -> Result<bool> {
        self.with_conn(|conn| {
            let flag: Option<i64> = conn
                .query_row(
                    "SELECT user_restored FROM inbox_curation_decisions WHERE entry_id = ?1",
                    params![entry_id.trim()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(flag.is_some_and(|v| v != 0))
        })
    }

    /// Remove a curation decision completely (e.g. when a bundle dissolves or underlying item resolves).
    pub fn delete_inbox_curation(&self, entry_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM inbox_curation_decisions WHERE entry_id = ?1",
                params![entry_id.trim()],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }
    /// been followed by a newer `MessageProcessingRetrying` for the same `message_id`).
    pub fn list_unresolved_failed_messages(
        &self,
        max_age_hours: i64,
        limit: usize,
    ) -> Result<Vec<UnresolvedFailedMessage>> {
        let cutoff = Utc::now() - Duration::hours(max_age_hours.max(1));
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, envelope_json, created_at
                     FROM daemon_events
                     WHERE event_kind IN ('message_processing_failed', 'message_processing_retrying')
                     ORDER BY seq DESC
                     LIMIT 300",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?;

            let mut retried_seq: std::collections::HashMap<String, u64> =
                std::collections::HashMap::new();
            let mut latest_fail: std::collections::HashMap<String, UnresolvedFailedMessage> =
                std::collections::HashMap::new();

            for row in rows {
                let (seq, json, created_at_s) = row.map_err(sqlite_err)?;
                let created_at = parse_ts(&created_at_s);
                let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&json) else {
                    continue;
                };
                match env.event {
                    DaemonEvent::MessageProcessingRetrying { message_id, .. } => {
                        retried_seq
                            .entry(message_id)
                            .and_modify(|prev| *prev = (*prev).max(seq))
                            .or_insert(seq);
                    }
                    DaemonEvent::MessageProcessingFailed {
                        message_ids,
                        destination,
                        stage,
                        error,
                        actionable_hint,
                        retryable,
                        ..
                    } => {
                        if created_at < cutoff {
                            continue;
                        }
                        for mid in message_ids {
                            if mid.trim().is_empty() {
                                continue;
                            }
                            if latest_fail
                                .get(&mid)
                                .is_some_and(|existing| existing.failed_seq >= seq)
                            {
                                continue;
                            }
                            latest_fail.insert(
                                mid.clone(),
                                UnresolvedFailedMessage {
                                    message_id: mid,
                                    destination: destination.clone(),
                                    stage: stage.as_str().to_string(),
                                    error: error.clone(),
                                    actionable_hint: actionable_hint.clone(),
                                    retryable,
                                    failed_seq: seq,
                                    failed_at: created_at,
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }

            let mut out: Vec<UnresolvedFailedMessage> = latest_fail
                .into_values()
                .filter(|f| {
                    retried_seq
                        .get(&f.message_id)
                        .is_none_or(|&r_seq| f.failed_seq > r_seq)
                })
                .collect();
            out.sort_by(|a, b| b.failed_seq.cmp(&a.failed_seq));
            out.truncate(limit.clamp(1, 50));
            Ok(out)
        })
    }

    pub fn upsert_intervention(&self, rec: &InterventionRecordDto) -> Result<()> {
        let json = serde_json::to_string(rec)?;
        let created = format_ts(&rec.created_at);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO interventions (
                    intervention_id, project_id, created_at, intervention_json
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(intervention_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    intervention_json = excluded.intervention_json",
                params![&rec.intervention_id, &rec.project_id, &created, &json],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn list_interventions(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<InterventionRecordDto>> {
        let cap = limit.clamp(1, 200) as i64;
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT intervention_json FROM interventions
                         WHERE project_id = ?1
                         ORDER BY created_at DESC
                         LIMIT ?2",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![pid, cap], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(rec) = serde_json::from_str::<InterventionRecordDto>(&row.map_err(sqlite_err)?) {
                        out.push(rec);
                    }
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT intervention_json FROM interventions
                         ORDER BY created_at DESC
                         LIMIT ?1",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![cap], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    if let Ok(rec) = serde_json::from_str::<InterventionRecordDto>(&row.map_err(sqlite_err)?) {
                        out.push(rec);
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn insert_placement_decision(&self, decision: &PlacementDecisionRecordDto) -> Result<()> {
        let json = serde_json::to_string(decision)?;
        let created = format_ts(&decision.timestamp);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO placement_decisions (
                    decision_id, project_id, chosen_node_id, created_at, decision_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(decision_id) DO UPDATE SET
                    decision_json = excluded.decision_json",
                params![
                    &decision.decision_id,
                    &decision.project_id,
                    &decision.chosen_node_id,
                    &created,
                    &json,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn list_recent_placement_decisions(
        &self,
        limit: usize,
    ) -> Result<Vec<PlacementDecisionRecordDto>> {
        let cap = limit.clamp(1, 200) as i64;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT decision_json FROM placement_decisions
                     ORDER BY created_at DESC
                     LIMIT ?1",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![cap], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                if let Ok(d) = serde_json::from_str::<PlacementDecisionRecordDto>(&row.map_err(sqlite_err)?) {
                    out.push(d);
                }
            }
            Ok(out)
        })
    }

    pub fn upsert_burst_clauses(
        &self,
        burst_id: &str,
        clauses: &[serde_json::Value],
    ) -> Result<()> {
        let json = serde_json::to_string(clauses)?;
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO burst_traces (burst_id, clauses_json, routes_json, updated_at)
                 VALUES (?1, ?2, '[]', ?3)
                 ON CONFLICT(burst_id) DO UPDATE SET
                    clauses_json = excluded.clauses_json,
                    updated_at = excluded.updated_at",
                params![burst_id, json, now],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn append_burst_route(
        &self,
        burst_id: &str,
        route: &serde_json::Value,
    ) -> Result<()> {
        let now = format_ts(&Utc::now());
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT routes_json FROM burst_traces WHERE burst_id = ?1",
                    params![burst_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let mut routes: Vec<serde_json::Value> = existing
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            if let Some(route_id) = route.get("route_id").and_then(|v| v.as_str()) {
                routes.retain(|r| r.get("route_id").and_then(|v| v.as_str()) != Some(route_id));
            }
            routes.push(route.clone());
            let json = serde_json::to_string(&routes)?;
            tx.execute(
                "INSERT INTO burst_traces (burst_id, clauses_json, routes_json, updated_at)
                 VALUES (?1, '[]', ?2, ?3)
                 ON CONFLICT(burst_id) DO UPDATE SET
                    routes_json = excluded.routes_json,
                    updated_at = excluded.updated_at",
                params![burst_id, json, now],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
    }

    pub fn get_burst_trace(
        &self,
        burst_id: &str,
    ) -> Result<Option<(Vec<serde_json::Value>, Vec<serde_json::Value>)>> {
        self.with_conn(|conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT clauses_json, routes_json FROM burst_traces WHERE burst_id = ?1",
                    params![burst_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sqlite_err)?;
            Ok(row.map(|(c_raw, r_raw)| {
                let clauses = serde_json::from_str(&c_raw).unwrap_or_default();
                let routes = serde_json::from_str(&r_raw).unwrap_or_default();
                (clauses, routes)
            }))
        })
    }
}

fn goal_status_rank(status: anvil_protocol::GlobalGoalStatus) -> u8 {
    match status {
        anvil_protocol::GlobalGoalStatus::Active => 0,
        anvil_protocol::GlobalGoalStatus::Paused => 1,
        anvil_protocol::GlobalGoalStatus::Achieved => 2,
        anvil_protocol::GlobalGoalStatus::Archived => 3,
    }
}

pub fn infer_provider_from_harness_or_model(harness: &str, model: &str) -> &'static str {
    let model_opt = (!model.trim().is_empty()).then_some(model);
    anvil_protocol::quota_pool_for_harness_and_model(harness, model_opt).unwrap_or("other")
}

fn event_kind_name(event: &DaemonEvent) -> &'static str {
    match event {
        DaemonEvent::UserMessageAccepted { .. } => "user_message_accepted",
        DaemonEvent::BurstFlushed { .. } => "burst_flushed",
        DaemonEvent::OutboundDelivered { .. } => "outbound_delivered",
        DaemonEvent::ChatActivityChanged { .. } => "chat_activity_changed",
        DaemonEvent::PendingReplyResolved { .. } => "pending_reply_resolved",
        DaemonEvent::QuestionPromptUpdated { .. } => "question_prompt_updated",
        DaemonEvent::ProjectUpserted { .. } => "project_upserted",
        DaemonEvent::WorkItemChanged { .. } => "work_item_changed",
        DaemonEvent::WorkEvidenceRecorded { .. } => "work_evidence_recorded",
        DaemonEvent::WorkReviewChanged { .. } => "work_review_changed",
        DaemonEvent::WorkAssignmentChanged { .. } => "work_assignment_changed",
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
        DaemonEvent::WorkspaceSyncConflictDetected { .. } => "workspace_sync_conflict_detected",
        DaemonEvent::WorkspaceSyncConflictResolved { .. } => "workspace_sync_conflict_resolved",
        DaemonEvent::KbDocWritten { .. } => "kb_doc_written",
        DaemonEvent::BuilderThreadChanged { .. } => "builder_thread_changed",
        DaemonEvent::BuilderToolActivity { .. } => "builder_tool_activity",
        DaemonEvent::BuilderPlanUpdated { .. } => "builder_plan_updated",
        DaemonEvent::BuilderTokenUsage { .. } => "builder_token_usage",
        DaemonEvent::BuilderReasoningUpdated { .. } => "builder_reasoning_updated",
        DaemonEvent::ExecutionSpanRecorded { .. } => "execution_span_recorded",
        DaemonEvent::SpecialistReportHandoffUpdated { .. } => "specialist_report_handoff_updated",
        DaemonEvent::ExecutionCheckpointUpdated { .. } => "execution_checkpoint_updated",
        DaemonEvent::InterventionUpdated { .. } => "intervention_updated",
        DaemonEvent::PlacementDecisionRecorded { .. } => "placement_decision_recorded",
        DaemonEvent::LlmUsageRecorded { .. } => "llm_usage_recorded",
        DaemonEvent::LeadershipChanged { .. } => "leadership_changed",
        DaemonEvent::PeerStatusChanged { .. } => "peer_status_changed",
        DaemonEvent::ClusterQuorumChanged { .. } => "cluster_quorum_changed",
        DaemonEvent::MessageProcessingFailed { .. } => "message_processing_failed",
        DaemonEvent::MessageProcessingRetrying { .. } => "message_processing_retrying",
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
        DaemonEvent::ModelExpertiseKbUpdated { .. } => "model_expertise_kb_updated",
        DaemonEvent::GlobalGoalUpdated { .. } => "global_goal_updated",
        DaemonEvent::GlobalGoalDeleted { .. } => "global_goal_deleted",
        DaemonEvent::GoalDirectorConfigUpdated { .. } => "goal_director_config_updated",
        DaemonEvent::GoalDispatchUpdated { .. } => "goal_dispatch_updated",
        DaemonEvent::QuotaDrainUpdated { .. } => "quota_drain_updated",
        DaemonEvent::QuotaDrainDeleted { .. } => "quota_drain_deleted",
        DaemonEvent::GoalDirectorRunStatus { .. } => "goal_director_run_status",
        DaemonEvent::InboxEntryDismissed { .. } => "inbox_entry_dismissed",
        DaemonEvent::InboxCurationUpdated { .. } => "inbox_curation_updated",
        DaemonEvent::InboxStewardConfigUpdated { .. } => "inbox_steward_config_updated",
        DaemonEvent::IdempotencyRecorded { .. } => "idempotency_recorded",
        DaemonEvent::DeviceRevoked { .. } => "device_revoked",
        DaemonEvent::DeviceScopesUpdated { .. } => "device_scopes_updated",
        DaemonEvent::GlobalPauseChanged { .. } => "global_pause_changed",
    }
}

fn parent_goal_or_drain_active_tx(
    tx: &Transaction<'_>,
    dispatch: &GoalDispatchDto,
    now: DateTime<Utc>,
) -> Result<bool> {
    if let Some(drain_id) = dispatch
        .goal_id
        .strip_prefix("drain:")
        .or(dispatch.drain_campaign_id.as_deref().filter(|_| dispatch.goal_id.is_empty()))
    {
        let raw: Option<String> = tx
            .query_row(
                "SELECT value FROM cluster_meta WHERE key = ?1",
                params![META_QUOTA_DRAINS],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_err)?;
        let active = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<QuotaDrainCampaignDto>>(s).ok())
            .is_some_and(|list| list.iter().any(|d| d.id == drain_id && d.is_active_at(now)));
        return Ok(active);
    }
    let parent_raw: Option<String> = tx
        .query_row(
            "SELECT goal_json FROM global_goals WHERE id = ?1",
            params![&dispatch.goal_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;
    Ok(parent_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<GlobalGoalDto>(s).ok())
        .is_some_and(|g| g.status == GlobalGoalStatus::Active))
}

fn cancel_pending_dispatches_tx(
    tx: &Transaction<'_>,
    goal_id: &str,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<Vec<GoalDispatchDto>> {
    let mut stmt = tx
        .prepare(
            "SELECT dispatch_json FROM goal_dispatches
             WHERE goal_id = ?1 AND status IN ('pending_veto', 'awaiting_approval')",
        )
        .map_err(sqlite_err)?;
    let raws: Vec<String> = stmt
        .query_map(params![goal_id], |r| r.get::<_, String>(0))
        .map_err(sqlite_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_err)?;
    drop(stmt);

    let mut cancelled = Vec::with_capacity(raws.len());
    let now_s = format_ts(&now);
    for raw in raws {
        let Ok(mut dispatch) = serde_json::from_str::<GoalDispatchDto>(&raw) else {
            continue;
        };
        if !dispatch.status.is_pending() {
            continue;
        }
        dispatch.status = GoalDispatchStatus::Vetoed;
        dispatch.execute_at = None;
        dispatch.resolved_at = Some(now);
        dispatch.resolution_note = Some(reason.to_string());
        let json = serde_json::to_string(&dispatch)?;
        tx.execute(
            "UPDATE goal_dispatches
             SET status = 'vetoed', execute_at = NULL, dispatch_json = ?2, updated_at = ?3
             WHERE id = ?1",
            params![&dispatch.id, json, &now_s],
        )
        .map_err(sqlite_err)?;
        cancelled.push(dispatch);
    }
    Ok(cancelled)
}

fn clear_runtime_tables_on_tx(tx: &Transaction<'_>) -> Result<()> {
    for table in [
        "daemon_events",
        // Usage belongs to this runtime generation and is replayed with its
        // events on restore. Provider quota samples are independent observations.
        "usage_event_sources",
        "recorded_usage_events",
        "model_daily_usage",
        "project_daily_usage",
        "idempotency_keys",
        "pending_replies",
        "question_prompts",
        "global_goals",
        "goal_dispatches",
        "execution_spans",
        "execution_checkpoints",
        "interventions",
        "placement_decisions",
        "burst_traces",
        "workspace_sync_conflicts",
        "completion_notifications",
        "inbox_dismissals",
        "watcher_cooldowns",
        "inbox_curation_decisions",
        "specialist_report_handoffs",
    ] {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .map_err(sqlite_err)?;
    }
    Ok(())
}

fn insert_envelope_tx(
    tx: &Transaction<'_>,
    envelope: &DaemonEventEnvelope,
    fail_global_pause_meta: bool,
) -> Result<()> {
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
            widgets,
            items,
            requires_reply,
            ..
        } => {
            for w in widgets {
                if let ChatWidgetDto::QuestionPrompt(qp) = w {
                    let mut stamped = qp.clone();
                    if stamped.destination.is_none() {
                        stamped.destination = Some(destination.clone());
                    }
                    upsert_question_prompt_conn(tx, &stamped, Some(message_id.as_str()))?;
                }
            }
            if *requires_reply {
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
        }
        DaemonEvent::QuestionPromptUpdated { destination, prompt } => {
            let mut stamped = prompt.clone();
            if stamped.destination.is_none() {
                stamped.destination = Some(destination.clone());
            }
            upsert_question_prompt_conn(tx, &stamped, None)?;
        }
        DaemonEvent::PendingReplyResolved { message_id, .. } => {
            tx.execute(
                "UPDATE pending_replies SET resolved = 1 WHERE message_id = ?1",
                params![message_id],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::BuilderTokenUsage { .. } | DaemonEvent::LlmUsageRecorded { .. } => {
            if let Some(usage) = UsageContribution::from_event(envelope) {
                usage.insert(tx, envelope.cursor)?;
                reconcile_hall_pair(tx, envelope)?;
            }
        }
        DaemonEvent::ExecutionSpanRecorded { span } => {
            let span_json = serde_json::to_string(span)?;
            let started = format_ts(&span.started_at);
            tx.execute(
                "INSERT INTO execution_spans (
                    span_id, building_id, project_id, work_item_id, burst_id, status, started_at, span_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(span_id) DO UPDATE SET
                    building_id = excluded.building_id,
                    project_id = excluded.project_id,
                    work_item_id = excluded.work_item_id,
                    burst_id = excluded.burst_id,
                    status = excluded.status,
                    started_at = excluded.started_at,
                    span_json = excluded.span_json",
                params![
                    &span.span_id,
                    &span.building_id,
                    &span.project_id,
                    &span.work_item_id,
                    &span.burst_id,
                    &span.status,
                    &started,
                    &span_json,
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::SpecialistReportHandoffUpdated {
            delivery_id,
            project_id,
            packet_json,
            quota_dispatch_id,
            received,
            delivered,
        } => {
            let now = format_ts(&envelope.timestamp);
            let status = match (received, delivered) {
                (_, true) => "delivered",
                (true, false) => "received",
                _ => "pending",
            };
            tx.execute(
                "INSERT INTO specialist_report_handoffs (
                    delivery_id, project_id, packet_json, quota_dispatch_id,
                    status, created_at, updated_at, delivered_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
                 ON CONFLICT(delivery_id) DO UPDATE SET
                    status = excluded.status,
                    updated_at = excluded.updated_at,
                    delivered_at = excluded.delivered_at
                 WHERE specialist_report_handoffs.status = 'pending'
                    AND excluded.status != 'pending'
                    OR specialist_report_handoffs.status = 'received'
                    AND excluded.status = 'delivered'",
                params![
                    delivery_id,
                    project_id,
                    packet_json,
                    quota_dispatch_id,
                    status,
                    &now,
                    delivered.then_some(&now),
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::ExecutionCheckpointUpdated { checkpoint } => {
            let cp_json = serde_json::to_string(checkpoint)?;
            let created = format_ts(&checkpoint.created_at);
            tx.execute(
                "INSERT INTO execution_checkpoints (
                    checkpoint_id, project_id, status, created_at, checkpoint_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(checkpoint_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    status = excluded.status,
                    checkpoint_json = excluded.checkpoint_json",
                params![
                    &checkpoint.checkpoint_id,
                    &checkpoint.project_id,
                    &checkpoint.status,
                    &created,
                    &cp_json,
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::InterventionUpdated { intervention } => {
            let int_json = serde_json::to_string(intervention)?;
            let created = format_ts(&intervention.created_at);
            tx.execute(
                "INSERT INTO interventions (
                    intervention_id, project_id, created_at, intervention_json
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(intervention_id) DO UPDATE SET
                    project_id = excluded.project_id,
                    intervention_json = excluded.intervention_json",
                params![
                    &intervention.intervention_id,
                    &intervention.project_id,
                    &created,
                    &int_json,
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::PlacementDecisionRecorded { decision } => {
            let dec_json = serde_json::to_string(decision)?;
            let created = format_ts(&decision.timestamp);
            tx.execute(
                "INSERT INTO placement_decisions (
                    decision_id, project_id, chosen_node_id, created_at, decision_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(decision_id) DO UPDATE SET
                    decision_json = excluded.decision_json",
                params![
                    &decision.decision_id,
                    &decision.project_id,
                    &decision.chosen_node_id,
                    &created,
                    &dec_json,
                ],
            )
            .map_err(sqlite_err)?;
        }
        DaemonEvent::GlobalPauseChanged { state } => {
            if fail_global_pause_meta {
                return Err(RuntimeError::Storage(
                    "injected global pause metadata persistence failure".to_string(),
                ));
            }
            let raw = serde_json::to_string(state)?;
            tx.execute(
                "INSERT INTO cluster_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![META_GLOBAL_PAUSE_STATE, raw],
            )
            .map_err(sqlite_err)?;
        }
        _ => {}
    }

    Ok(())
}

/// A sequence can be replaced, and a logical LLM call can appear at multiple
/// sequences. Retain the exact contribution and which occurrence was counted
/// independently of event-log pruning, for the same lifetime as the daily rows.
#[derive(serde::Serialize, serde::Deserialize)]
struct UsageContribution {
    key: String,
    date: String,
    timestamp: String,
    provider: String,
    harness: String,
    model: String,
    project: Option<String>,
    input: u64,
    output: u64,
    cached: u64,
}

impl UsageContribution {
    fn from_event(env: &DaemonEventEnvelope) -> Option<Self> {
        let seq = env.cursor.seq;
        let (key, lane, harness, model, project, input, output, cached) = match &env.event {
            DaemonEvent::BuilderTokenUsage {
                project_id,
                harness,
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => (
                format!("builder:seq:{seq}"),
                harness,
                harness.clone(),
                if model.trim().is_empty() {
                    format!("{harness}:default")
                } else {
                    model.trim().to_string()
                },
                Some(project_id.as_str()),
                *input_tokens,
                *output_tokens,
                *cached_input_tokens,
            ),
            DaemonEvent::LlmUsageRecorded {
                call_id,
                lane,
                project_id,
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                ..
            } => (
                if call_id.trim().is_empty() {
                    format!("llm:seq:{seq}")
                } else {
                    format!("llm:call:{}:{}", lane.trim(), call_id.trim())
                },
                lane,
                format!("ctrl:{lane}"),
                model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("control_plane:default")
                    .to_owned(),
                project_id.as_deref(),
                *input_tokens,
                *output_tokens,
                *cached_input_tokens,
            ),
            _ => return None,
        };
        if input == 0 && output == 0 {
            return None;
        }
        Some(Self {
            key,
            date: env.timestamp.format("%Y-%m-%d").to_string(),
            timestamp: format_ts(&env.timestamp),
            provider: infer_provider_from_harness_or_model(lane, &model).into(),
            harness,
            model,
            project: project
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_ascii_lowercase),
            input,
            output,
            cached,
        })
    }

    fn insert(&self, tx: &Transaction<'_>, cursor: EventCursor) -> Result<()> {
        // A legacy Hall copy can arrive before the primary. Transfer its
        // debit to the primary (which also carries cached usage) and keep
        // the copy eligible for promotion on a later term change.
        if matches!(
            self.harness.as_str(),
            "ctrl:human_trier" | "ctrl:artifact_producer" | "ctrl:specialist"
        ) && let Some(call_id) = self.key.splitn(4, ':').nth(3)
        {
            let legacy = format!("llm:call:agent_hall:{call_id}");
            // Move *every* copy to the logical key, including uncounted
            // replays. Otherwise removing the first copy strands the rest.
            let copies = {
                let mut stmt = tx
                    .prepare(
                        "SELECT seq, counted, contribution_json FROM usage_event_sources
                     WHERE usage_key = ?1 OR (usage_key = ?2 AND counted = 1)",
                    )
                    .map_err(sqlite_err)?;
                stmt.query_map(params![&legacy, &self.key], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?
                .collect::<DbResult<Vec<_>>>()
                .map_err(sqlite_err)?
            };
            for (seq, counted, raw) in copies {
                let mut prior: Self = serde_json::from_str(&raw)?;
                if prior.harness != "ctrl:agent_hall" {
                    continue;
                }
                if counted != 0 {
                    prior.unapply(tx)?;
                }
                prior.key.clone_from(&self.key);
                tx.execute(
                    "UPDATE usage_event_sources SET counted = 0, usage_key = ?1, contribution_json = ?2 WHERE seq = ?3",
                    params![&self.key, serde_json::to_string(&prior)?, seq],
                ).map_err(sqlite_err)?;
            }
        }
        let counted = claim_usage_event_key_tx(tx, &self.key, &self.date)?;
        tx.execute(
            "INSERT INTO usage_event_sources (seq, term, usage_key, date_utc, counted, contribution_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![cursor.seq as i64, cursor.term as i64, &self.key, &self.date, counted as i64, serde_json::to_string(self)?],
        ).map_err(sqlite_err)?;
        if counted {
            self.apply(tx)?;
        }
        Ok(())
    }

    fn apply(&self, tx: &Transaction<'_>) -> Result<()> {
        record_model_usage_tx(
            tx,
            &self.date,
            &self.provider,
            &self.harness,
            &self.model,
            self.input,
            self.output,
            self.cached,
            &self.timestamp,
        )?;
        if let Some(project) = &self.project {
            record_project_usage_tx(
                tx,
                &self.date,
                project,
                self.input,
                self.output,
                self.cached,
                &self.timestamp,
            )?;
        }
        Ok(())
    }

    fn unapply(&self, tx: &Transaction<'_>) -> Result<bool> {
        let removed = tx
            .execute(
                "DELETE FROM recorded_usage_events WHERE usage_key = ?1 AND date_utc = ?2",
                params![&self.key, &self.date],
            )
            .map_err(sqlite_err)?;
        if removed == 0 {
            // Retention already expired this receipt and its aggregates.
            return Ok(false);
        }
        let model = tx.execute(
            "UPDATE model_daily_usage SET runs_count = runs_count - 1, input_tokens = input_tokens - ?1,
             output_tokens = output_tokens - ?2, cached_input_tokens = cached_input_tokens - ?3
             WHERE date_utc = ?4 AND provider = ?5 AND harness = ?6 AND model = ?7
             AND runs_count > 0 AND input_tokens >= ?1 AND output_tokens >= ?2 AND cached_input_tokens >= ?3",
            params![self.input as i64, self.output as i64, self.cached as i64, &self.date, &self.provider, &self.harness, &self.model],
        ).map_err(sqlite_err)?;
        if model != 1 {
            return Err(RuntimeError::Storage(
                "inconsistent model usage projection".into(),
            ));
        }
        tx.execute(
            "DELETE FROM model_daily_usage WHERE date_utc = ?1 AND runs_count = 0",
            params![&self.date],
        )
        .map_err(sqlite_err)?;
        if let Some(pid) = &self.project {
            let project = tx.execute(
                "UPDATE project_daily_usage SET runs_count = runs_count - 1, input_tokens = input_tokens - ?1,
                 output_tokens = output_tokens - ?2, cached_input_tokens = cached_input_tokens - ?3
                 WHERE date_utc = ?4 AND project_id = ?5 AND runs_count > 0
                 AND input_tokens >= ?1 AND output_tokens >= ?2 AND cached_input_tokens >= ?3",
                params![self.input as i64, self.output as i64, self.cached as i64, &self.date, pid],
            ).map_err(sqlite_err)?;
            if project != 1 {
                return Err(RuntimeError::Storage(
                    "inconsistent project usage projection".into(),
                ));
            }
            tx.execute(
                "DELETE FROM project_daily_usage WHERE date_utc = ?1 AND runs_count = 0",
                params![&self.date],
            )
            .map_err(sqlite_err)?;
        }
        Ok(true)
    }

    fn reverse(&self, tx: &Transaction<'_>, replacement: &DaemonEventEnvelope) -> Result<()> {
        if !self.unapply(tx)? {
            return Ok(());
        }
        // A corrected occurrence of the same call has precedence over its
        // duplicates. The caller inserts it in this transaction.
        if Self::from_event(replacement).is_some_and(|next| next.key == self.key) {
            return Ok(());
        }
        // If the counted occurrence was superseded, promote a surviving copy
        // of the same logical call. Never charge both copies.
        // Preserve the earliest surviving primary, including its cached
        // tokens, before falling back to the earliest synthetic Hall copy.
        let mut candidate = None;
        {
            let mut stmt = tx.prepare(
                "SELECT seq, contribution_json FROM usage_event_sources WHERE usage_key = ?1 ORDER BY seq"
            ).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&self.key], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let (seq, raw) = row.map_err(sqlite_err)?;
                let copy: Self = serde_json::from_str(&raw)?;
                if copy.harness != "ctrl:agent_hall" {
                    candidate = Some((seq, copy));
                    break;
                }
                candidate.get_or_insert((seq, copy));
            }
        }
        if let Some((seq, survivor)) = candidate
            && claim_usage_event_key_tx(tx, &survivor.key, &survivor.date)?
        {
            survivor.apply(tx)?;
            tx.execute(
                "UPDATE usage_event_sources SET counted = 1 WHERE seq = ?1",
                params![seq],
            )
            .map_err(sqlite_err)?;
        }
        Ok(())
    }
}

/// Older Hall IDs were random, but the preceding terminal update and span
/// retain the responder ID. Require a matching profile, project, usage and
/// explicit responder trigger. Never infer identity from equal daily totals.
fn legacy_responder_key(tx: &Transaction<'_>, env: &DaemonEventEnvelope) -> Result<Option<String>> {
    let DaemonEvent::LlmUsageRecorded {
        call_id,
        project_id: Some(project),
        model,
        input_tokens,
        output_tokens,
        ..
    } = &env.event
    else {
        return Ok(None);
    };
    let Some((profile, _)) = call_id
        .strip_prefix("spec:")
        .and_then(|id| id.rsplit_once(':'))
    else {
        return Ok(None);
    };
    let seq = env.cursor.seq as i64;
    let mut stmt = tx
        .prepare(
            "SELECT envelope_json FROM daemon_events WHERE seq < ?1 AND seq >= ?2
         AND event_kind IN ('specialist_agent_updated','execution_span_recorded')
         ORDER BY seq DESC",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![seq, seq.saturating_sub(32)], |r| {
            r.get::<_, String>(0)
        })
        .map_err(sqlite_err)?;
    let mut responder = None;
    for raw in rows {
        let Ok(previous) = serde_json::from_str::<DaemonEventEnvelope>(&raw.map_err(sqlite_err)?)
        else {
            continue;
        };
        if previous.cursor.term != env.cursor.term || previous.origin_node != env.origin_node {
            continue;
        }
        match previous.event {
            DaemonEvent::SpecialistAgentUpdated {
                project_id,
                profile_id,
                trigger,
                status,
                model: m,
                input_tokens: i,
                output_tokens: o,
                ..
            } if project_id == *project && profile_id == profile => {
                if responder.is_some() || i != *input_tokens || o != *output_tokens || &m != model {
                    break;
                }
                responder = anvil_tools::specialist_responder_lane(&trigger, &status);
                if responder.is_none() {
                    break;
                }
            }
            DaemonEvent::ExecutionSpanRecorded { span }
                if responder.is_some()
                    && span.kind == "specialist"
                    && span.input_tokens == *input_tokens
                    && span.output_tokens == *output_tokens =>
            {
                let prefix = format!("specialist-{project}-{profile}-");
                if let Some((id, suffix)) = span
                    .span_id
                    .strip_prefix(&prefix)
                    .and_then(|s| s.rsplit_once('-'))
                    && !id.is_empty()
                    && suffix.len() == 6
                    && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                    && let Some(lane) = responder
                {
                    return Ok(Some(format!("llm:call:{lane}:resp:{id}")));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Link a verified legacy mirror to the primary receipt as an uncounted
/// occurrence. wi-70 can then promote it if a higher term removes the primary.
fn reconcile_hall_pair(tx: &Transaction<'_>, env: &DaemonEventEnvelope) -> Result<()> {
    let DaemonEvent::LlmUsageRecorded { lane, call_id, .. } = &env.event else {
        return Ok(());
    };
    if lane != "agent_hall" || call_id.trim().is_empty() {
        return Ok(());
    }
    let Some(mut alias) = UsageContribution::from_event(env) else {
        return Ok(());
    };
    let primary = if let Some(key) = legacy_responder_key(tx, env)? {
        key
    } else {
        // Older clients that supplied real IDs shared them across both lanes.
        let id = call_id.trim();
        let Some(key) = tx
            .query_row(
                "SELECT usage_key FROM recorded_usage_events
             WHERE usage_key IN (?1, ?2, ?3) ORDER BY usage_key LIMIT 1",
                params![
                    format!("llm:call:human_trier:{id}"),
                    format!("llm:call:artifact_producer:{id}"),
                    format!("llm:call:specialist:{id}")
                ],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(sqlite_err)?
        else {
            return Ok(());
        };
        key
    };
    let existing = tx
        .query_row(
            "SELECT usage_key, counted FROM usage_event_sources WHERE seq = ?1",
            params![env.cursor.seq as i64],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(sqlite_err)?;
    if existing.as_ref().is_some_and(|(key, _)| key == &primary) {
        return Ok(());
    }
    if !existing.is_some_and(|(_, counted)| counted == 0) && !alias.unapply(tx)? {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM usage_event_sources WHERE seq = ?1",
        params![env.cursor.seq as i64],
    )
    .map_err(sqlite_err)?;
    alias.key = primary;
    alias.insert(tx, env.cursor)
}

/// All callers hold the same write transaction for reversal, replacement and
/// insertion. Legacy stores can reconstruct the prior debit from the old event.
fn prepare_replica_slot(tx: &Transaction<'_>, env: &DaemonEventEnvelope) -> Result<bool> {
    let seq = env.cursor.seq as i64;
    let previous: Option<i64> = tx
        .query_row(
            "SELECT term FROM daemon_events WHERE seq = ?1",
            params![seq],
            |r| r.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;
    if previous.is_some_and(|term| term >= env.cursor.term as i64) {
        return Ok(false);
    }
    let source = tx
        .query_row(
            "SELECT term, counted, contribution_json FROM usage_event_sources WHERE seq = ?1",
            params![seq],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sqlite_err)?;
    if let Some((term, counted, raw)) = source {
        if term >= env.cursor.term as i64 {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM usage_event_sources WHERE seq = ?1",
            params![seq],
        )
        .map_err(sqlite_err)?;
        if counted != 0 {
            serde_json::from_str::<UsageContribution>(&raw)?.reverse(tx, env)?;
        }
    } else if previous.is_some() {
        let raw: String = tx
            .query_row(
                "SELECT envelope_json FROM daemon_events WHERE seq = ?1",
                params![seq],
                |r| r.get(0),
            )
            .map_err(sqlite_err)?;
        if let Some(old) = UsageContribution::from_event(&serde_json::from_str(&raw)?) {
            if old.key.starts_with("llm:call:") {
                // Before source rows existed, duplicate calls had just one
                // logical receipt. Reconstruct its retained occurrences once,
                // in event order, without charging any of them again.
                let mut first = None;
                let mut stmt = tx.prepare(
                    "SELECT seq, envelope_json FROM daemon_events WHERE event_kind = 'llm_usage_recorded' ORDER BY seq"
                ).map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                    .map_err(sqlite_err)?;
                for row in rows {
                    let (id, raw) = row.map_err(sqlite_err)?;
                    let event: DaemonEventEnvelope = serde_json::from_str(&raw)?;
                    if let Some(copy) = UsageContribution::from_event(&event)
                        && copy.key == old.key
                    {
                        let owner = *first.get_or_insert(id);
                        if id != seq {
                            tx.execute(
                                "INSERT INTO usage_event_sources (seq, term, usage_key, date_utc, counted, contribution_json)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(seq) DO NOTHING",
                                params![id, event.cursor.term as i64, &copy.key, &copy.date, (id == owner) as i64, serde_json::to_string(&copy)?],
                            ).map_err(sqlite_err)?;
                        }
                    }
                }
                if first == Some(seq) {
                    old.reverse(tx, env)?;
                }
            } else {
                old.reverse(tx, env)?;
            }
        }
    }
    if previous.is_some() {
        tx.execute("DELETE FROM daemon_events WHERE seq = ?1", params![seq])
            .map_err(sqlite_err)?;
    }
    Ok(true)
}

fn claim_usage_event_key_tx(tx: &Transaction<'_>, usage_key: &str, date_utc: &str) -> Result<bool> {
    let inserted = tx
        .execute(
            "INSERT INTO recorded_usage_events (usage_key, date_utc) VALUES (?1, ?2)
             ON CONFLICT(usage_key) DO NOTHING",
            params![usage_key, date_utc],
        )
        .map_err(sqlite_err)?;
    Ok(inserted > 0)
}

#[allow(clippy::too_many_arguments)]
fn record_model_usage_tx(
    tx: &Transaction<'_>,
    date_utc: &str,
    provider: &str,
    harness: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    updated_at: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO model_daily_usage (
            date_utc, provider, harness, model, runs_count,
            input_tokens, output_tokens, cached_input_tokens, updated_at
         ) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8)
         ON CONFLICT(date_utc, provider, harness, model) DO UPDATE SET
            runs_count = model_daily_usage.runs_count + 1,
            input_tokens = model_daily_usage.input_tokens + excluded.input_tokens,
            output_tokens = model_daily_usage.output_tokens + excluded.output_tokens,
            cached_input_tokens = model_daily_usage.cached_input_tokens + excluded.cached_input_tokens,
            updated_at = excluded.updated_at",
        params![
            date_utc,
            provider,
            harness,
            model,
            input_tokens as i64,
            output_tokens as i64,
            cached_input_tokens as i64,
            updated_at,
        ],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

fn record_project_usage_tx(
    tx: &Transaction<'_>,
    date_utc: &str,
    project_id: &str,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    updated_at: &str,
) -> Result<()> {
    let pid = project_id.trim().to_ascii_lowercase();
    if pid.is_empty() {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO project_daily_usage (
            date_utc, project_id, runs_count,
            input_tokens, output_tokens, cached_input_tokens, updated_at
         ) VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6)
         ON CONFLICT(date_utc, project_id) DO UPDATE SET
            runs_count = project_daily_usage.runs_count + 1,
            input_tokens = project_daily_usage.input_tokens + excluded.input_tokens,
            output_tokens = project_daily_usage.output_tokens + excluded.output_tokens,
            cached_input_tokens = project_daily_usage.cached_input_tokens + excluded.cached_input_tokens,
            updated_at = excluded.updated_at",
        params![
            date_utc,
            pid,
            input_tokens as i64,
            output_tokens as i64,
            cached_input_tokens as i64,
            updated_at,
        ],
    )
    .map_err(sqlite_err)?;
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
            reply_context,
            ..
        } => Some(ChatTimelineEntry {
            seq: env.cursor.seq,
            term: env.cursor.term,
            message_id: message_id.clone(),
            sender: sender.clone(),
            destination: destination.clone(),
            content: content.clone(),
            project_id: reply_context.as_ref().and_then(|rc| rc.project_id.clone()),
            lane: None,
            widgets: Vec::new(),
            requires_reply: false,
            kind: Some("user_message".to_string()),
            source_surface: source_surface.clone(),
            reply_context: reply_context.clone(),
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
            reply_context: None,
            origin_node: env.origin_node.clone(),
            created_at: env.timestamp,
        }),
        _ => None,
    }
}

fn upsert_question_prompt_conn<C: DbExec>(
    conn: &C,
    prompt: &QuestionPromptDto,
    message_id: Option<&str>,
) -> Result<()> {
    // Guard against stale replay reviving an already-resolved prompt back to `pending`.
    let existing_status: Option<String> = conn
        .query_row_db(
            "SELECT status FROM question_prompts WHERE prompt_id = ?1",
            params![&prompt.prompt_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sqlite_err)?;
    if prompt.status.is_open()
        && existing_status
            .as_deref()
            .is_some_and(|st| st != "pending")
    {
        if let Some(mid) = message_id {
            conn.execute_db(
                "UPDATE question_prompts SET message_id = COALESCE(message_id, ?2) WHERE prompt_id = ?1",
                params![&prompt.prompt_id, mid],
            )
            .map_err(sqlite_err)?;
        }
        return Ok(());
    }

    let prompt_json = serde_json::to_string(prompt)?;
    let dest = prompt
        .destination
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local_chat");
    let now = Utc::now();
    conn.execute_db(
        "INSERT INTO question_prompts (
            prompt_id, message_id, destination, project_id, status, prompt_json,
            topic_key, fingerprint, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(prompt_id) DO UPDATE SET
            message_id = COALESCE(excluded.message_id, question_prompts.message_id),
            destination = excluded.destination,
            project_id = COALESCE(excluded.project_id, question_prompts.project_id),
            status = excluded.status,
            prompt_json = excluded.prompt_json,
            topic_key = COALESCE(excluded.topic_key, question_prompts.topic_key),
            fingerprint = COALESCE(excluded.fingerprint, question_prompts.fingerprint),
            updated_at = excluded.updated_at",
        params![
            &prompt.prompt_id,
            message_id,
            dest,
            &prompt.project_id,
            prompt.status.as_str(),
            prompt_json,
            &prompt.topic_key,
            &prompt.fingerprint,
            format_ts(&prompt.created_at),
            format_ts(&now),
        ],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

/// Compute noise-immune daily quota burn across ordered `(remaining_percent, resets_at)` samples
/// for one UTC day, optionally seeded by the previous day's closing `(last_remaining, resets_at)`.
///
/// Within each continuous window segment (between real quota resets), burn is the segment's net
/// peak-to-trough drawdown `(seg_max - seg_min)` rather than a raw sum of every small negative
/// tick, so sliding/rolling quota windows and minor API jitter never inflate daily burn.
fn compute_segment_daily_burn(
    samples: &[(f64, Option<String>)],
    prev_day_baseline: Option<(f64, Option<String>)>,
) -> (i64, f64, f64, f64, i64) {
    if samples.is_empty() {
        return (0, 100.0, 100.0, 0.0, 0);
    }

    let is_real_reset = |prev_rem: f64,
                         prev_resets_at: Option<&str>,
                         curr_rem: f64,
                         curr_resets_at: Option<&str>|
     -> bool {
        if curr_rem > prev_rem + 15.0 {
            return true;
        }
        if curr_rem > prev_rem + 2.0
            && let (Some(p_str), Some(c_str)) = (prev_resets_at, curr_resets_at)
            && let (Ok(p_dt), Ok(c_dt)) = (
                DateTime::parse_from_rfc3339(p_str),
                DateTime::parse_from_rfc3339(c_str),
            )
            && c_dt.signed_duration_since(p_dt).num_seconds() >= 1800
        {
            return true;
        }
        false
    };

    let (first_rem, ref first_resets_at) = samples[0];
    let mut day_min = first_rem;
    let mut day_max = first_rem;
    let mut resets: i64 = 0;

    let (mut seg_max, mut seg_min) = match prev_day_baseline {
        Some((prev_rem, ref prev_resets_at)) => {
            if is_real_reset(
                prev_rem,
                prev_resets_at.as_deref(),
                first_rem,
                first_resets_at.as_deref(),
            ) {
                resets += 1;
                (first_rem, first_rem)
            } else {
                // Only inherit prior-day baseline upward if remaining actually dropped overnight.
                (prev_rem.max(first_rem), first_rem)
            }
        }
        None => (first_rem, first_rem),
    };

    let mut total_burn = 0.0_f64;
    let mut prev_rem = first_rem;
    let mut prev_resets_at = first_resets_at.as_deref();

    for (curr_rem, curr_resets_at) in samples.iter().skip(1) {
        let curr_rem = *curr_rem;
        day_min = day_min.min(curr_rem);
        day_max = day_max.max(curr_rem);
        if is_real_reset(prev_rem, prev_resets_at, curr_rem, curr_resets_at.as_deref()) {
            total_burn += (seg_max - seg_min).max(0.0);
            resets += 1;
            seg_max = curr_rem;
            seg_min = curr_rem;
        } else {
            seg_max = seg_max.max(curr_rem);
            seg_min = seg_min.min(curr_rem);
        }
        prev_rem = curr_rem;
        prev_resets_at = curr_resets_at.as_deref();
    }
    total_burn += (seg_max - seg_min).max(0.0);

    let rounded_burn = (total_burn * 100.0).round() / 100.0;
    (samples.len() as i64, day_min, day_max, rounded_burn, resets)
}

/// Compute noise-immune short-horizon hourly burn rate (`%/hour`) over ordered
/// `(timestamp, remaining_percent, resets_at)` samples.
///
/// Uses the same real-reset boundary detector as [`compute_segment_daily_burn`] and computes net
/// drawdown across the active post-reset segment via median-filtered start/end anchors (up to 3
/// samples each) rather than summing raw negative ticks, so +/-0.3% polling/multi-node jitter
/// never inflates recent hourly burn velocity.
fn compute_recent_burn_per_hour(samples: &[(DateTime<Utc>, f64, Option<String>)]) -> Option<f64> {
    if samples.len() < 2 {
        return None;
    }

    let is_real_reset = |prev_rem: f64,
                         prev_resets_at: Option<&str>,
                         curr_rem: f64,
                         curr_resets_at: Option<&str>|
     -> bool {
        if curr_rem > prev_rem + 15.0 {
            return true;
        }
        if curr_rem > prev_rem + 2.0
            && let (Some(p_str), Some(c_str)) = (prev_resets_at, curr_resets_at)
            && let (Ok(p_dt), Ok(c_dt)) = (
                DateTime::parse_from_rfc3339(p_str),
                DateTime::parse_from_rfc3339(c_str),
            )
            && c_dt.signed_duration_since(p_dt).num_seconds() >= 1800
        {
            return true;
        }
        false
    };

    // Locate the start of the most recent continuous (post-reset) segment.
    let mut seg_start_idx = 0usize;
    for i in 1..samples.len() {
        if is_real_reset(
            samples[i - 1].1,
            samples[i - 1].2.as_deref(),
            samples[i].1,
            samples[i].2.as_deref(),
        ) {
            seg_start_idx = i;
        }
    }

    let seg = &samples[seg_start_idx..];
    if seg.len() < 2 {
        return None;
    }

    let seg_start_ts = seg[0].0;
    let seg_end_ts = seg[seg.len() - 1].0;
    let elapsed_secs = seg_end_ts.signed_duration_since(seg_start_ts).num_seconds();
    if elapsed_secs < 120 {
        return None;
    }

    let median_rem = |slice: &[(DateTime<Utc>, f64, Option<String>)]| -> f64 {
        let mut vals: Vec<f64> = slice.iter().map(|s| s.1).collect();
        vals.sort_by(|a, b| a.total_cmp(b));
        let mid = vals.len() / 2;
        if vals.len() % 2 == 1 {
            vals[mid]
        } else {
            (vals[mid - 1] + vals[mid]) * 0.5
        }
    };

    // Use up to 3-sample median anchors at the start and end of the segment when enough samples
    // exist so single-sample polling jitter cancels out cleanly.
    let anchor_len = if seg.len() >= 6 { 3 } else { 1 };
    let start_rem = median_rem(&seg[..anchor_len]);
    let end_rem = median_rem(&seg[seg.len() - anchor_len..]);
    let net_burned = (start_rem - end_rem).max(0.0);
    let elapsed_hours = (elapsed_secs as f64 / 3600.0).max(0.25);
    Some(((net_burned / elapsed_hours) * 100.0).round() / 100.0)
}

#[cfg(test)]
mod usage_replacement_tests {
    use super::*;

    fn builder(model: &str, project: &str, tokens: u64) -> DaemonEvent {
        DaemonEvent::BuilderTokenUsage {
            project_id: project.into(),
            thread_id: "thread".into(),
            worker_id: "worker".into(),
            harness: "codex".into(),
            model: model.into(),
            input_tokens: tokens,
            output_tokens: tokens + 1,
            cached_input_tokens: tokens - 1,
        }
    }

    fn verify_replacement(open: impl Fn() -> DaemonStore) {
        let node = NodeId::new("usage");
        let store = open();
        let old = store
            .append_event(1, &node, builder("old", "Alpha", 10))
            .unwrap();
        let sibling = store
            .append_event(1, &node, builder("old", "Alpha", 20))
            .unwrap();
        // Simulate a pre-upgrade database with only the legacy seq receipt.
        store
            .with_conn(|c| {
                c.execute("DELETE FROM usage_event_sources WHERE seq = 1", [])
                    .map_err(sqlite_err)?;
                Ok(())
            })
            .unwrap();
        drop(store);
        let store = open();
        let mut winner = old.clone();
        winner.cursor.term = 2;
        winner.event = builder("new", "Beta", 30);
        assert!(store.insert_replicated_event(&winner).unwrap());
        assert!(!store.insert_replicated_event(&old).unwrap());
        assert!(
            store
                .insert_replicated_events_batch(&[winner.clone(), sibling])
                .unwrap()
                .is_empty()
        );
        drop(store);
        let store = open();
        let rows = store.query_daily_model_usage(2).unwrap();
        assert_eq!(rows.len(), 2);
        for (model, input) in [("old", 20), ("new", 30)] {
            let row = rows.iter().find(|r| r.model == model).unwrap();
            assert_eq!(
                (
                    row.runs_count,
                    row.input_tokens,
                    row.output_tokens,
                    row.cached_input_tokens
                ),
                (1, input, input + 1, input - 1)
            );
        }
        let projects = store.query_project_usage_summary(2).unwrap();
        assert_eq!(projects["alpha"], (1, 41));
        assert_eq!(projects["beta"], (1, 61));
        winner.cursor.term = 3;
        winner.event = DaemonEvent::RuntimeReset;
        winner.topic = winner.event.topic();
        assert_eq!(
            store
                .insert_replicated_events_batch(&[winner.clone(), winner])
                .unwrap()
                .len(),
            1
        );
        assert_eq!(store.query_daily_model_usage(2).unwrap().len(), 1);
        assert!(
            !store
                .query_project_usage_summary(2)
                .unwrap()
                .contains_key("beta")
        );

        let llm = DaemonEvent::LlmUsageRecorded {
            call_id: "one-call".into(),
            lane: "test".into(),
            project_id: Some("gamma".into()),
            source_label: "test".into(),
            model: None,
            input_tokens: 11,
            output_tokens: 3,
            cached_input_tokens: 2,
        };
        let mut first = store.append_event(3, &node, llm.clone()).unwrap();
        let mut second = store.append_event(3, &node, llm).unwrap();
        first.cursor.term = 4;
        if let DaemonEvent::LlmUsageRecorded { input_tokens, .. } = &mut first.event {
            *input_tokens = 101;
        }
        assert!(store.insert_replicated_event(&first).unwrap());
        for (row, tokens) in [(&mut first, 104), (&mut second, 14)] {
            assert_eq!(
                store.query_project_usage_summary(2).unwrap()["gamma"],
                (1, tokens)
            );
            row.cursor.term = 5;
            row.event = DaemonEvent::RuntimeReset;
            row.topic = row.event.topic();
            assert!(store.insert_replicated_event(row).unwrap());
        }
        assert!(
            !store
                .query_project_usage_summary(2)
                .unwrap()
                .contains_key("gamma")
        );
        store.clear_runtime_tables().unwrap();
        assert!(store.query_daily_model_usage(2).unwrap().is_empty());
        assert!(store.query_project_usage_summary(2).unwrap().is_empty());
        let fresh = store
            .append_event(1, &node, builder("fresh", "beta", 7))
            .unwrap();
        assert_eq!(fresh.cursor.seq, old.cursor.seq);
        assert_eq!(
            store.query_project_usage_summary(2).unwrap()["beta"],
            (1, 15)
        );
    }

    fn verify_lane_pairs(open: impl Fn() -> DaemonStore) {
        let store = open();
        let mut events = vec![];
        let sample_date = chrono::DateTime::parse_from_rfc3339("2026-12-25T12:00:00Z")
            .unwrap()
            .to_utc();
        // Keep the original fixture within the rolling analytics window on future test runs.
        let date = sample_date.max(Utc::now() - Duration::days(30));
        for (model, runs, input, output) in [
            ("agy:gemini-4-neon-high", 6, 3_400_000, 24_500),
            ("codex:gpt-6.3-astra", 4, 1_100_000, 5_625),
        ] {
            for i in 0..runs {
                for lane in ["agent_hall", "human_trier"] {
                    let event = DaemonEvent::LlmUsageRecorded {
                        call_id: format!("resp:{model}-{i}"),
                        lane: lane.into(),
                        project_id: Some("sample".into()),
                        source_label: "QA".into(),
                        model: Some(model.into()),
                        input_tokens: input,
                        output_tokens: output,
                        cached_input_tokens: if lane == "human_trier" { 100 } else { 0 },
                    };
                    events.push(DaemonEventEnvelope {
                        cursor: EventCursor::new(1, events.len() as u64 + 1),
                        origin_node: NodeId::new("sample"),
                        timestamp: date,
                        topic: event.topic(),
                        destination: None,
                        event,
                    });
                }
            }
        }
        // Reproduce the old projection with two debits per call and no source rows.
        store.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sqlite_err)?;
            for env in &events {
                let contribution = UsageContribution::from_event(env).unwrap();
                assert!(claim_usage_event_key_tx(&tx, &contribution.key, &contribution.date)?);
                contribution.apply(&tx)?;
                tx.execute(
                    "INSERT INTO daemon_events (seq,term,origin_node,topic,event_kind,envelope_json,created_at)
                     VALUES (?1, 1, 'sample', 'projects', 'llm_usage_recorded', ?2, ?3)",
                    params![env.cursor.seq as i64, serde_json::to_string(env)?, &contribution.timestamp],
                ).map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)
        }).unwrap();
        assert_eq!(
            store.query_project_usage_summary(90).unwrap()["sample"],
            (20, 49_939_000)
        );
        drop(store);
        let verify = |store: &DaemonStore| {
            let rows = store.query_daily_model_usage(90).unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|r| r.harness == "ctrl:human_trier"));
            assert_eq!(rows.iter().map(|r| r.runs_count).sum::<u64>(), 10);
            assert_eq!(rows.iter().map(|r| r.input_tokens).sum::<u64>(), 24_800_000);
            assert_eq!(rows.iter().map(|r| r.output_tokens).sum::<u64>(), 169_500);
            assert_eq!(
                rows.iter().map(|r| r.cached_input_tokens).sum::<u64>(),
                1000
            );
            assert_eq!(
                store.query_project_usage_summary(90).unwrap()["sample"],
                (10, 24_969_500)
            );
        };
        verify(&open());
        let store = open();
        verify(&store);
        assert!(
            store
                .insert_replicated_events_batch(&events)
                .unwrap()
                .is_empty()
        );
        store.clear_runtime_tables().unwrap();
        store.insert_replicated_events_batch(&events).unwrap();
        verify(&store);
        // Removing the primary reinstates the surviving receipt once. Replacing
        // that receipt as well removes only that call.
        for idx in [1, 0] {
            let mut replaced = events[idx].clone();
            replaced.cursor.term = 2;
            replaced.event = DaemonEvent::RuntimeReset;
            replaced.topic = replaced.event.topic();
            assert!(store.insert_replicated_event(&replaced).unwrap());
            assert!(!store.insert_replicated_event(&replaced).unwrap());
            let expected = if idx == 1 {
                (10, 24_969_500)
            } else {
                (9, 21_545_000)
            };
            assert_eq!(
                store.query_project_usage_summary(90).unwrap()["sample"],
                expected
            );
        }
        // A different call with identical model and token values is legitimate.
        let mut independent = events[0].clone();
        independent.cursor = EventCursor::new(2, 21);
        if let DaemonEvent::LlmUsageRecorded { call_id, .. } = &mut independent.event {
            *call_id = "independent-review".into();
        }
        assert!(store.insert_replicated_event(&independent).unwrap());
        assert_eq!(
            store.query_project_usage_summary(90).unwrap()["sample"],
            (10, 24_969_500)
        );
        assert!(
            store
                .query_daily_model_usage(90)
                .unwrap()
                .iter()
                .any(|r| r.harness == "ctrl:specialist")
        );

        // Distinct sequence numbers can replay either side of the pair.
        store.clear_runtime_tables().unwrap();
        let copies = [0, 0, 1, 1]
            .into_iter()
            .enumerate()
            .map(|(i, src)| {
                let mut copy = events[src].clone();
                copy.cursor.seq = i as u64 + 1;
                copy
            })
            .collect::<Vec<_>>();
        store.insert_replicated_events_batch(&copies).unwrap();
        for idx in [2, 3, 0, 1] {
            let mut replaced = copies[idx].clone();
            replaced.cursor.term = 2;
            replaced.event = DaemonEvent::RuntimeReset;
            replaced.topic = replaced.event.topic();
            assert!(store.insert_replicated_event(&replaced).unwrap());
            let rows = store.query_daily_model_usage(90).unwrap();
            if idx == 1 {
                assert!(rows.is_empty());
            } else {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].runs_count, 1);
                assert_eq!(rows[0].cached_input_tokens, if idx == 2 { 100 } else { 0 });
            }
        }
    }

    #[test]
    fn wi63_sqlite_hall_trier_legacy_restart_replay_and_replacement() {
        let path = std::env::temp_dir().join(format!("lanes-{}.db", Uuid::new_v4()));
        verify_lane_pairs(|| DaemonStore::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wi70_t15_sqlite_usage_winner_restart_and_reset() {
        let path = std::env::temp_dir().join(format!("usage-{}.db", Uuid::new_v4()));
        verify_replacement(|| DaemonStore::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wi70_t21_postgres_usage_winner_restart_and_reset() {
        with_usage_schema(|dsn| verify_replacement(|| DaemonStore::open_postgres(dsn).unwrap()))
            .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wi63_postgres_hall_trier_legacy_restart_replay_and_replacement() {
        with_usage_schema(|dsn| verify_lane_pairs(|| DaemonStore::open_postgres(dsn).unwrap()))
            .await;
    }

    async fn with_usage_schema(verify: impl FnOnce(&str) + Send + 'static) {
        let Ok(url) = std::env::var("ANVIL_TEST_WI70_POSTGRES_URL") else {
            return;
        };
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let schema = format!("usage_{}", Uuid::new_v4().simple());
        client
            .batch_execute(&format!("CREATE SCHEMA {schema}"))
            .await
            .unwrap();
        let sep = if url.contains('?') { '&' } else { '?' };
        let dsn = format!("{url}{sep}options=-csearch_path%3D{schema}");
        tokio::task::spawn_blocking(move || verify(&dsn))
            .await
            .unwrap();
        client
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod quota_burn_tests {
    use super::{compute_recent_burn_per_hour, compute_segment_daily_burn};
    use chrono::{Duration, Utc};

    #[test]
    fn oscillating_rolling_window_does_not_inflate_daily_burn() {
        let mut samples = Vec::new();
        let reset = Some("2026-12-16T22:21:18Z".to_string());
        // Simulate 200 cycles of API/rolling-window oscillation between 90.4% and 85.3%.
        for i in 0..400 {
            let rem = if i % 2 == 0 {
                90.4 - (i as f64 / 400.0) * 4.0
            } else {
                89.5 - (i as f64 / 400.0) * 4.2
            };
            samples.push((rem, reset.clone()));
        }
        samples.push((85.3, reset.clone()));
        samples.push((85.8, reset));

        let (cnt, min_r, max_r, burn, resets) = compute_segment_daily_burn(&samples, None);
        assert_eq!(cnt, 402);
        assert_eq!(resets, 0);
        assert!((max_r - 90.4).abs() < 0.01);
        assert!((min_r - 85.3).abs() < 0.01);
        assert!(
            (burn - 5.1).abs() < 0.05,
            "expected ~5.1% net drawdown, got {burn}%"
        );
    }

    #[test]
    fn multi_reset_five_hour_window_sums_distinct_segments() {
        let r1 = Some("2026-12-11T15:00:00Z".to_string());
        let r2 = Some("2026-12-11T20:00:00Z".to_string());
        let samples = vec![
            (100.0, r1.clone()),
            (92.0, r1.clone()),
            (93.0, r1.clone()), // small rolling recovery
            (78.4, r1),
            (100.0, r2.clone()), // real 5h reset (+21.6%)
            (99.0, r2.clone()),
            (100.0, r2.clone()),
            (99.0, r2),
        ];
        let (_, _, _, burn, resets) = compute_segment_daily_burn(&samples, None);
        assert_eq!(resets, 1);
        assert!(
            (burn - 22.6).abs() < 0.05,
            "expected 21.6 + 1.0 = 22.6% across 2 segments, got {burn}%"
        );
    }

    #[test]
    fn recent_burn_per_hour_ignores_polling_jitter_and_tracks_true_net_velocity() {
        let now = Utc::now();
        let reset = Some("2026-12-16T22:21:18Z".to_string());

        // Real-world Gemini 3h span: 61.0% -> 59.1% across 360 samples with +/-0.25% polling jitter.
        // Raw negative-tick summation would inflate this to >8%/h; true net velocity is ~0.63%/h.
        let mut samples = Vec::new();
        for i in 0..=360 {
            let ts = now - Duration::minutes(180) + Duration::seconds(i * 30);
            let trend = 61.0 - (i as f64 / 360.0) * 1.9;
            let jitter = if i % 2 == 0 { 0.2 } else { -0.2 };
            samples.push((ts, trend + jitter, reset.clone()));
        }
        let rate = compute_recent_burn_per_hour(&samples).expect("rate");
        assert!(
            (rate - 0.63).abs() < 0.10,
            "expected true ~0.63%/h net burn (not jitter-inflated), got {rate}%/h"
        );

        // Flat oscillating quota (59.5 <-> 59.2 over 3h) must report ~0.0%/h.
        let mut flat = Vec::new();
        for i in 0..=180 {
            let ts = now - Duration::minutes(180) + Duration::minutes(i);
            let rem = if i % 2 == 0 { 59.5 } else { 59.2 };
            flat.push((ts, rem, reset.clone()));
        }
        let flat_rate = compute_recent_burn_per_hour(&flat).expect("flat rate");
        assert!(
            flat_rate <= 0.15,
            "expected ~0.0%/h on flat jittering samples, got {flat_rate}%/h"
        );

        // Real reset halfway through lookback: only post-reset segment (100% -> 94% in 1h = 6%/h) counts.
        let r_old = Some("2026-12-15T22:00:00Z".to_string());
        let r_new = Some("2026-12-22T22:00:00Z".to_string());
        let reset_samples = vec![
            (now - Duration::minutes(120), 12.0, r_old.clone()),
            (now - Duration::minutes(90), 8.0, r_old),
            (now - Duration::minutes(60), 100.0, r_new.clone()),
            (now - Duration::minutes(40), 98.0, r_new.clone()),
            (now - Duration::minutes(20), 96.0, r_new.clone()),
            (now, 94.0, r_new),
        ];
        let post_reset = compute_recent_burn_per_hour(&reset_samples).expect("post reset");
        assert!(
            (post_reset - 6.0).abs() < 0.1,
            "expected 6.0%/h post-reset burn, got {post_reset}%/h"
        );
    }

    #[test]
    fn rebuild_open_workspace_sync_conflicts_from_events_replays_envelope_json_accurately() {
        use super::{DaemonEvent, DaemonStore, DateTime, NodeId};
        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let node = NodeId::new("node-a");
        let t0 = Utc::now() - Duration::seconds(10);
        let t1 = Utc::now();
        let make_conflict = |id: &str, detected_at: DateTime<Utc>| anvil_protocol::WorkspaceSyncConflictDto {
            conflict_id: id.to_string(),
            project_id: "proj-sync".to_string(),
            source_worker: "node-a".to_string(),
            source_label: "Node A".to_string(),
            source_path: "/repo/proj".to_string(),
            target_worker: "node-b".to_string(),
            target_label: "Node B".to_string(),
            target_path: "/repo/proj".to_string(),
            source_branch: Some("master".to_string()),
            target_branch: Some("master".to_string()),
            source_head: Some("aaa111".to_string()),
            target_head: Some("bbb222".to_string()),
            baseline_head: Some("000000".to_string()),
            baseline_tree_oid: None,
            source_tree_oid: None,
            target_tree_oid: None,
            reason: "diverged dirty working trees".to_string(),
            destination_commits_ahead: 1,
            files: Vec::new(),
            detected_at,
        };

        store
            .append_event(
                1,
                &node,
                DaemonEvent::WorkspaceSyncConflictDetected {
                    conflict: make_conflict("conf-1", t0),
                },
            )
            .unwrap();
        store
            .append_event(
                1,
                &node,
                DaemonEvent::WorkspaceSyncConflictDetected {
                    conflict: make_conflict("conf-2", t1),
                },
            )
            .unwrap();
        store
            .append_event(
                1,
                &node,
                DaemonEvent::WorkspaceSyncConflictResolved {
                    conflict_id: "conf-1".to_string(),
                    project_id: "proj-sync".to_string(),
                    resolution: anvil_protocol::WorkspaceSyncResolution::KeepDestination,
                },
            )
            .unwrap();

        let open = store
            .rebuild_open_workspace_sync_conflicts_from_events()
            .expect("rebuild must read envelope_json cleanly");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].conflict_id, "conf-2");
    }

    #[test]
    fn prune_old_events_respects_protected_follower_seq_and_preserves_head() {
        use super::{DaemonEvent, DaemonStore, NodeId};
        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let node = NodeId::new("node-a");
        for _ in 1..=30 {
            store
                .append_event(1, &node, DaemonEvent::ProfilesCatalogChanged)
                .unwrap();
        }
        assert_eq!(store.min_event_seq().unwrap(), Some(1));
        assert_eq!(store.head_cursor().unwrap().seq, 30);

        // Protect a lagging online follower at seq 15 even though max_keep=10 would prune up to 21.
        let deleted = store.prune_old_events(10, Some(15)).unwrap();
        assert_eq!(deleted, 14);
        assert_eq!(store.min_event_seq().unwrap(), Some(15));
        assert_eq!(store.head_cursor().unwrap().seq, 30);

        // Once follower catches up to 30, pruning max_keep=10 trims cleanly to 21..=30.
        let deleted2 = store.prune_old_events(10, Some(30)).unwrap();
        assert_eq!(deleted2, 6);
        assert_eq!(store.min_event_seq().unwrap(), Some(21));
        assert_eq!(store.count_events().unwrap(), 10);
        assert_eq!(store.head_cursor().unwrap().seq, 30);
        store.checkpoint_wal(true).unwrap();
    }

    #[test]
    fn min_seq_for_term_and_unbounded_durable_mutation_scan_beyond_64_events() {
        use super::{DaemonEvent, DaemonStore, NodeId};
        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let node = NodeId::new("node-a");
        let ephemeral = || DaemonEvent::LeadershipChanged {
            term: 1,
            role: anvil_protocol::NodeRole::Leader {
                term: 1,
                elected_at: Utc::now(),
            },
            leader_id: Some(node.clone()),
            leader_addr: Some("http://127.0.0.1:4180".into()),
        };

        // Term 1: seq 1..=3 (durable at seq 1, ephemeral at seq 2..=3)
        store
            .append_event(1, &node, DaemonEvent::ProfilesCatalogChanged)
            .unwrap();
        store.append_event(1, &node, ephemeral()).unwrap();
        store.append_event(1, &node, ephemeral()).unwrap();

        // Term 2: 80 ephemeral events (seq 4..=83), then 1 durable mutation at seq 84,
        // then 1 trailing ephemeral event at seq 85.
        for _ in 0..80 {
            store.append_event(2, &node, ephemeral()).unwrap();
        }
        store
            .append_event(
                2,
                &node,
                DaemonEvent::PendingReplyResolved {
                    message_id: "msg-durable-84".into(),
                    destination: "main".into(),
                    resolved_by_seq: 84,
                },
            )
            .unwrap();
        store.append_event(2, &node, ephemeral()).unwrap();

        assert_eq!(store.min_seq_for_term(1).unwrap(), Some(1));
        assert_eq!(store.min_seq_for_term(2).unwrap(), Some(4));
        assert_eq!(store.min_seq_for_term(99).unwrap(), None);

        // Must detect the durable mutation at seq 84 even though it lies >64 rows past seq 4
        // and precedes the trailing ephemeral head event at seq 85.
        assert!(store.has_durable_state_mutation_from_seq(4).unwrap());
        assert!(store.has_durable_state_mutation_from_seq(84).unwrap());
        // Only the final ephemeral event at seq 85 has no durable mutation.
        assert!(!store.has_durable_state_mutation_from_seq(85).unwrap());
    }

    #[test]
    fn pending_reconciliation_roundtrips_through_cluster_meta() {
        use super::DaemonStore;
        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        assert_eq!(store.load_pending_reconciliation().unwrap(), None);

        let summary = anvil_protocol::ReconciliationSummaryDto {
            detected_at: Utc::now(),
            local_term: 4,
            local_seq: 120,
            leader_id: anvil_protocol::NodeId::new("node-leader"),
            leader_term: 5,
            leader_seq: 115,
            reason: "diverged durable history".into(),
            recovery_snapshot_id: Some("snap-1".into()),
        };
        store.save_pending_reconciliation(Some(&summary)).unwrap();
        let loaded = store
            .load_pending_reconciliation()
            .unwrap()
            .expect("persisted reconciliation");
        assert_eq!(loaded.local_term, 4);
        assert_eq!(loaded.local_seq, 120);
        assert_eq!(loaded.leader_id.as_str(), "node-leader");
        assert_eq!(loaded.recovery_snapshot_id.as_deref(), Some("snap-1"));

        store.save_pending_reconciliation(None).unwrap();
        assert_eq!(store.load_pending_reconciliation().unwrap(), None);
    }

    #[test]
    fn phase3_h2_concurrent_claim_pairing_code_allows_exactly_one_winner() {
        use super::{ClientSurface, DaemonStore};
        use std::sync::{Arc, Barrier};

        let store = Arc::new(DaemonStore::open_in_memory().expect("in-memory daemon store"));
        let code = store
            .create_pairing_code("iPhone".into(), ClientSurface::Mobile, 300, None)
            .expect("create pairing code");

        let threads = 12usize;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for i in 0..threads {
            let st = Arc::clone(&store);
            let b = Arc::clone(&barrier);
            let c = code.code.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                st.claim_pairing_code(&c, Some(format!("racer-{i}")), None)
            }));
        }
        let mut ok_count = 0usize;
        let mut unauth_count = 0usize;
        for h in handles {
            match h.join().unwrap() {
                Ok(_) => ok_count += 1,
                Err(crate::error::RuntimeError::Unauthorized(_))
                | Err(crate::error::RuntimeError::RateLimited(_)) => unauth_count += 1,
                Err(other) => panic!("unexpected error in pairing race: {other:?}"),
            }
        }
        assert_eq!(ok_count, 1, "H2: exactly ONE concurrent claim may succeed");
        assert_eq!(unauth_count, threads - 1);
    }

    #[test]
    fn phase3_h4_resolve_pending_reply_atomic_and_revoke_device_cleans_push_tables() {
        use super::{
            ApnsEnvironment, ClientSurface, DaemonStore, PendingReplyItem, PushPlatform,
        };

        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let item = PendingReplyItem {
            message_id: "msg-h4-1".into(),
            seq: 1,
            destination: "local_chat".into(),
            project_id: Some("proj-a".into()),
            kind: "question".into(),
            title: Some("Confirm".into()),
            content: "Proceed?".into(),
            question: Some("Proceed?".into()),
            choices: vec!["Yes".into(), "No".into()],
            question_prompt: None,
            created_at: Utc::now(),
            resolved: false,
        };
        store.upsert_pending_reply(&item).unwrap();
        assert_eq!(
            store.resolve_pending_reply("msg-h4-1").unwrap().as_deref(),
            Some("local_chat")
        );
        assert_eq!(
            store.resolve_pending_reply("msg-h4-1").unwrap(),
            None,
            "H4: second resolve_pending_reply must return None atomically"
        );

        let code = store
            .create_pairing_code("Phone".into(), ClientSurface::Mobile, 300, None)
            .unwrap();
        let claimed = store.claim_pairing_code(&code.code, None, None).unwrap();
        store
            .upsert_push_device(
                &claimed.device.device_id,
                "Phone",
                PushPlatform::Apns,
                "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff",
                None,
                ApnsEnvironment::Production,
                None,
            )
            .unwrap();
        assert!(!store.list_push_devices(false).unwrap().is_empty());
        assert!(store.revoke_device(&claimed.device.device_id).unwrap());
        assert!(
            store.list_push_devices(false).unwrap().is_empty(),
            "H4: revoke_device must atomically remove push tokens"
        );
    }

    #[test]
    fn phase3_m4_legacy_sqlite_schema_backfill_and_postgres_ddl_parity() {
        use super::{DaemonStore, POSTGRES_SCHEMA_SQL};

        let dir = std::env::temp_dir().join(format!(
            "anvil-legacy-daemon-db-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("daemon.db");

        // Create a legacy daemon.db missing backfilled columns & idx_daemon_events_term_seq.
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE daemon_events (
                    seq INTEGER PRIMARY KEY,
                    term INTEGER NOT NULL,
                    origin_node TEXT NOT NULL,
                    topic TEXT NOT NULL,
                    destination TEXT,
                    event_kind TEXT NOT NULL,
                    envelope_json TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE paired_devices (
                    device_id TEXT PRIMARY KEY,
                    label TEXT NOT NULL,
                    surface_json TEXT NOT NULL,
                    token_hash TEXT NOT NULL UNIQUE,
                    created_at TEXT NOT NULL,
                    last_used_at TEXT,
                    revoked_at TEXT
                );
                CREATE TABLE pairing_codes (
                    code TEXT PRIMARY KEY,
                    label TEXT NOT NULL,
                    surface_json TEXT NOT NULL,
                    expires_at TEXT NOT NULL,
                    claimed_at TEXT
                );
                CREATE TABLE question_prompts (
                    prompt_id TEXT PRIMARY KEY,
                    message_id TEXT,
                    destination TEXT NOT NULL,
                    project_id TEXT,
                    status TEXT NOT NULL,
                    prompt_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE inbox_curation_decisions (
                    entry_id TEXT PRIMARY KEY,
                    fingerprint TEXT NOT NULL DEFAULT '',
                    decision_kind TEXT NOT NULL,
                    canonical_entry_id TEXT,
                    group_key TEXT,
                    override_title TEXT,
                    override_summary TEXT,
                    override_severity TEXT,
                    original_title TEXT,
                    original_category TEXT,
                    project_id TEXT,
                    reason TEXT NOT NULL,
                    law_id TEXT,
                    curated_by TEXT NOT NULL,
                    expires_at TEXT,
                    user_restored INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );",
            )
            .unwrap();
        }

        // Opening via DaemonStore must backfill all missing columns & indexes without losing data.
        let store = DaemonStore::open(&db_path).expect("open legacy daemon.db");
        let idx_exists: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_daemon_events_term_seq'",
                    [],
                    |r| r.get(0),
                )
                .map_err(super::sqlite_err)
            })
            .unwrap();
        assert_eq!(idx_exists, 1, "M4: idx_daemon_events_term_seq must exist on SQLite");

        // Verify all 29 tables in SQLite are declared in POSTGRES_SCHEMA_SQL too.
        let sqlite_tables: Vec<String> = store
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
                    .map_err(super::sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(super::sqlite_err)?;
                Ok(rows.filter_map(|r| r.ok()).collect())
            })
            .unwrap();
        assert_eq!(sqlite_tables.len(), 29);
        for tbl in &sqlite_tables {
            assert!(
                POSTGRES_SCHEMA_SQL.contains(&format!("CREATE TABLE IF NOT EXISTS {tbl} ")),
                "M4: POSTGRES_SCHEMA_SQL missing table '{tbl}'"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase3_m7_prune_operational_tables_reclaims_expired_and_preserves_active() {
        use super::{DaemonStore, format_ts};

        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let now = Utc::now();
        let old_40d = format_ts(&(now - Duration::days(40)));
        let old_20d = format_ts(&(now - Duration::days(20)));
        let old_10d = format_ts(&(now - Duration::days(10)));
        let old_2d = format_ts(&(now - Duration::days(2)));
        let fresh = format_ts(&now);
        let future = format_ts(&(now + Duration::days(2)));

        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO execution_spans (span_id, building_id, status, started_at, span_json)
                     VALUES ('sp-old', 'b1', 'completed', ?1, '{}'), ('sp-fresh', 'b1', 'running', ?2, '{}')",
                    super::params![&old_20d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO idempotency_keys (key, response_json, created_at)
                     VALUES ('ik-old', '{}', ?1), ('ik-fresh', '{}', ?2)",
                    super::params![&old_10d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO pairing_codes (code, label, surface_json, scopes_json, expires_at, claimed_at)
                     VALUES ('OLD-1', 'old', '\"mobile\"', '[]', ?1, NULL), ('NEW-1', 'new', '\"mobile\"', '[]', ?2, NULL)",
                    super::params![&old_2d, &future],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO pending_replies (message_id, seq, destination, kind, content, choices_json, created_at, resolved)
                     VALUES ('pr-old', 1, 'local_chat', 'q', 'c', '[]', ?1, 1), ('pr-open', 2, 'local_chat', 'q', 'c', '[]', ?1, 0)",
                    super::params![&old_20d],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO question_prompts (prompt_id, destination, status, prompt_json, created_at, updated_at)
                     VALUES ('qp-old', 'local_chat', 'answered', '{}', ?1, ?1), ('qp-open', 'local_chat', 'pending', '{}', ?1, ?1)",
                    super::params![&old_40d],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO goal_dispatches (id, goal_id, status, dispatch_json, created_at, updated_at)
                     VALUES ('gd-old', 'g1', 'completed', '{}', ?1, ?1), ('gd-open', 'g1', 'dispatched', '{}', ?1, ?1)",
                    super::params![&old_40d],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO specialist_report_handoffs (delivery_id, project_id, packet_json, status, created_at, updated_at)
                     VALUES ('sh-old', 'p1', '{}', 'delivered', ?1, ?1), ('sh-pend', 'p1', '{}', 'pending', ?1, ?1)",
                    super::params![&old_20d],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO inbox_dismissals (entry_id, fingerprint, expires_at, dismissed_at)
                     VALUES ('id-exp', 'f1', ?1, ?1), ('id-fresh', 'f2', ?2, ?3)",
                    super::params![&old_2d, &future, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO watcher_cooldowns (watcher_id, scope_key, fingerprint, notified_at, cooldown_until)
                     VALUES ('w1', 'old', 'f', ?1, ?1), ('w1', 'fresh', 'f', ?2, ?3)",
                    super::params![&old_10d, &fresh, &future],
                )
                .unwrap();
                Ok(())
            })
            .unwrap();

        let summary = store.prune_operational_tables(now).unwrap();
        assert_eq!(summary.execution_spans, 1);
        assert_eq!(summary.idempotency_keys, 1);
        assert_eq!(summary.pairing_codes, 1);
        assert_eq!(summary.pending_replies, 1);
        assert_eq!(summary.question_prompts, 1);
        assert_eq!(summary.goal_dispatches, 1);
        assert_eq!(summary.specialist_report_handoffs, 1);
        assert_eq!(summary.inbox_dismissals, 1);
        assert_eq!(summary.watcher_cooldowns, 1);
        assert_eq!(summary.total(), 9);

        // Second pass must be a no-op (active/recent rows preserved!).
        let second = store.prune_operational_tables(now).unwrap();
        assert_eq!(second.total(), 0);
    }

    #[test]
    fn m2_claim_pairing_code_rate_limit_is_isolated_per_caller_bucket() {
        let store = super::DaemonStore::open_in_memory().expect("in-memory store");
        let code = store
            .create_pairing_code("Legit Phone".into(), super::ClientSurface::Mobile, 300, None)
            .expect("create pairing code");

        // Attacker exhausts 10 failed attempts from one IP bucket.
        for i in 0..10 {
            let err = store
                .claim_pairing_code_for_caller(
                    &format!("BAD-{i:04}"),
                    None,
                    None,
                    "ip:203.0.113.55",
                )
                .expect_err("bogus code must fail");
            assert!(matches!(err, crate::error::RuntimeError::Unauthorized(_)));
        }

        // 11th attempt from attacker IP is rate-limited with `RateLimited`.
        let limited = store
            .claim_pairing_code_for_caller(&code.code, None, None, "ip:203.0.113.55")
            .expect_err("attacker IP must be rate-limited");
        assert!(matches!(
            limited,
            crate::error::RuntimeError::RateLimited(_)
        ));

        // Legitimate caller on another IP/transport is NOT locked out and claims successfully.
        let claimed = store
            .claim_pairing_code_for_caller(&code.code, None, None, "ip:127.0.0.1")
            .expect("unrelated caller bucket must not be blocked by attacker IP");
        assert_eq!(claimed.device.label, "Legit Phone");
    }

    #[test]
    fn phase_d_c6_postgres_schema_alters_columns_before_dependent_indexes() {
        let sql = super::POSTGRES_SCHEMA_SQL;
        let alter_topic = sql
            .find("ALTER TABLE question_prompts ADD COLUMN IF NOT EXISTS topic_key")
            .expect("C6: POSTGRES_SCHEMA_SQL must alter question_prompts.topic_key");
        let idx_topic = sql
            .find("CREATE INDEX IF NOT EXISTS idx_question_prompts_topic")
            .expect("C6: POSTGRES_SCHEMA_SQL must create idx_question_prompts_topic");
        assert!(
            alter_topic < idx_topic,
            "C6: ALTER TABLE question_prompts ADD COLUMN IF NOT EXISTS topic_key ({alter_topic}) MUST precede idx_question_prompts_topic ({idx_topic})"
        );

        let alter_fingerprint = sql
            .find("ALTER TABLE question_prompts ADD COLUMN IF NOT EXISTS fingerprint")
            .expect("C6: must alter question_prompts.fingerprint");
        assert!(alter_fingerprint < idx_topic);
    }

    #[test]
    fn phase_d_h4_prune_operational_tables_vetoed_terminal_spans_and_bounded_tables() {
        use super::{DaemonStore, format_ts};

        let store = DaemonStore::open_in_memory().expect("in-memory daemon store");
        let now = Utc::now();
        let old_40d = format_ts(&(now - Duration::days(40)));
        let old_100d = format_ts(&(now - Duration::days(100)));
        let fresh = format_ts(&now);
        let future = format_ts(&(now + Duration::days(2)));

        store
            .with_conn(|conn| {
                // H4: 'vetoed' goal_dispatches (NOT legacy 'cancelled') must be pruned when aged.
                conn.execute(
                    "INSERT INTO goal_dispatches (id, goal_id, status, dispatch_json, created_at, updated_at)
                     VALUES ('gd-vetoed', 'g1', 'vetoed', '{}', ?1, ?1), ('gd-pending', 'g1', 'pending_veto', '{}', ?1, ?1)",
                    super::params![&old_40d],
                )
                .unwrap();

                // H4: 2005 fresh terminal execution_spans + 3 active 'running' spans -> cap of 2000
                // must prune ONLY excess terminal spans and NEVER delete active 'running' spans!
                for i in 0..2005 {
                    let ts = format_ts(&(now - Duration::seconds(i)));
                    conn.execute(
                        "INSERT INTO execution_spans (span_id, building_id, status, started_at, span_json)
                         VALUES (?1, 'b1', 'completed', ?2, '{}')",
                        super::params![format!("sp-term-{i:04}"), ts],
                    )
                    .unwrap();
                }
                for i in 0..3 {
                    let ts = format_ts(&(now - Duration::days(5)));
                    conn.execute(
                        "INSERT INTO execution_spans (span_id, building_id, status, started_at, span_json)
                         VALUES (?1, 'b1', 'running', ?2, '{}')",
                        super::params![format!("sp-active-{i}"), ts],
                    )
                    .unwrap();
                }

                // H4: Newly bounded tables.
                conn.execute(
                    "INSERT INTO burst_traces (burst_id, clauses_json, routes_json, updated_at)
                     VALUES ('bt-old', '[]', '[]', ?1), ('bt-fresh', '[]', '[]', ?2)",
                    super::params![&old_40d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO placement_decisions (decision_id, project_id, chosen_node_id, created_at, decision_json)
                     VALUES ('pd-old', 'p1', 'n1', ?1, '{}'), ('pd-fresh', 'p1', 'n1', ?2, '{}')",
                    super::params![&old_40d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO execution_checkpoints (checkpoint_id, project_id, status, created_at, checkpoint_json)
                     VALUES ('ec-old', 'p1', 'completed', ?1, '{}'), ('ec-active', 'p1', 'active', ?1, '{}')",
                    super::params![&old_40d],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO interventions (intervention_id, project_id, created_at, intervention_json)
                     VALUES ('iv-old', 'p1', ?1, '{}'), ('iv-fresh', 'p1', ?2, '{}')",
                    super::params![&old_100d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO completion_notifications (dedup_key, project_id, work_item_id, message_id, delivered_at)
                     VALUES ('cn-old', 'p1', 'wi-1', NULL, ?1), ('cn-fresh', 'p1', 'wi-2', NULL, ?2)",
                    super::params![&old_40d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO inbox_curation_decisions (entry_id, fingerprint, decision_kind, reason, curated_by, expires_at, user_restored, created_at, updated_at)
                     VALUES ('ic-exp', 'f1', 'suppress', 'old', 'steward', ?1, 0, ?1, ?1),
                            ('ic-live', 'f2', 'suppress', 'live', 'steward', ?2, 0, ?3, ?3)",
                    super::params![&old_40d, &future, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO device_push_tokens (device_id, device_label, platform, push_token, bundle_id, environment, preferences_json, registered_at, updated_at, invalidated_at)
                     VALUES ('dev-inv', 'Old iPhone', 'apns', 'tok-old', 'com.anvil', 'production', '{}', ?1, ?1, ?1),
                            ('dev-ok', 'Live iPhone', 'apns', 'tok-live', 'com.anvil', 'production', '{}', ?1, ?2, NULL)",
                    super::params![&old_40d, &fresh],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO quota_usage_samples (date_utc, sampled_at, provider, window_id, window_kind, remaining_percent, used_percent)
                     VALUES ('2025-01-01', ?1, 'codex', 'w1', 'weekly', 50.0, 50.0),
                            ('2026-12-22', ?2, 'codex', 'w1', 'weekly', 90.0, 10.0)",
                    super::params![&old_40d, &fresh],
                )
                .unwrap();
                Ok(())
            })
            .unwrap();

        let summary = store.prune_operational_tables(now).unwrap();
        assert_eq!(summary.goal_dispatches, 1, "H4: aged vetoed goal_dispatch must be pruned");
        assert_eq!(summary.execution_spans, 5, "H4: only 5 excess terminal spans over 2000 cap must be pruned");
        assert_eq!(summary.burst_traces, 1);
        assert_eq!(summary.placement_decisions, 1);
        assert_eq!(summary.execution_checkpoints, 1);
        assert_eq!(summary.interventions, 1);
        assert_eq!(summary.completion_notifications, 1);
        assert_eq!(summary.inbox_curation_decisions, 1);
        assert_eq!(summary.device_push_tokens, 1);
        assert_eq!(summary.quota_usage_samples, 1);

        // Verify all 3 active 'running' execution_spans survived the 2000-row cap!
        let active_spans: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM execution_spans WHERE status = 'running'",
                    [],
                    |r| r.get(0),
                )
                .map_err(super::sqlite_err)
            })
            .unwrap();
        assert_eq!(active_spans, 3, "H4: active running spans must never be pruned by 2000 cap");
    }

    #[test]
    fn phase_d_h5_update_meta_json_pair_tx_rolls_back_both_keys_on_error() {
        let store = super::DaemonStore::open_in_memory().expect("in-memory store");
        store
            .update_meta_json_pair_tx::<Vec<String>, Vec<String>, _, _>(
                "pair_a",
                "pair_b",
                |a, b| {
                    a.push("v1".into());
                    b.push("t1".into());
                    Ok((true, true, ()))
                },
            )
            .unwrap();

        // Failing closure must roll back BOTH keys atomically.
        let err = store
            .update_meta_json_pair_tx::<Vec<String>, Vec<String>, _, _>(
                "pair_a",
                "pair_b",
                |a, b| {
                    a.push("v2-aborted".into());
                    b.push("t2-aborted".into());
                    Err::<(bool, bool, ()), _>(crate::error::RuntimeError::InvalidArgument(
                        "abort".into(),
                    ))
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("abort"));
        let a_raw = store.get_meta("pair_a").unwrap().unwrap();
        let b_raw = store.get_meta("pair_b").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&a_raw).unwrap(), vec!["v1"]);
        assert_eq!(serde_json::from_str::<Vec<String>>(&b_raw).unwrap(), vec!["t1"]);

        // Corrupt JSON in second key must fail closed without clobbering first key.
        store.set_meta("pair_b", "{not-json").unwrap();
        let corrupt_err = store
            .update_meta_json_pair_tx::<Vec<String>, Vec<String>, _, _>(
                "pair_a",
                "pair_b",
                |a, _| {
                    a.push("should-not-commit".into());
                    Ok((true, true, ()))
                },
            )
            .unwrap_err();
        assert!(matches!(corrupt_err, crate::error::RuntimeError::Storage(_)));
        let a_after = store.get_meta("pair_a").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&a_after).unwrap(), vec!["v1"]);
    }

    #[test]
    fn phase_d_h16_verify_device_token_debounces_last_used_at() {
        let store = super::DaemonStore::open_in_memory().expect("in-memory store");
        let code = store
            .create_pairing_code("Phone".into(), super::ClientSurface::Mobile, 300, None)
            .unwrap();
        let claimed = store
            .claim_pairing_code_for_caller(&code.code, None, None, "ip:127.0.0.1")
            .unwrap();

        // First verification writes last_used_at to DB.
        assert!(store.verify_device_token(&claimed.token).unwrap().is_some());
        let first_db_ts: Option<String> = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT last_used_at FROM paired_devices WHERE device_id = ?1",
                    super::params![&claimed.device.device_id],
                    |r| r.get(0),
                )
                .map_err(super::sqlite_err)
            })
            .unwrap();
        assert!(first_db_ts.is_some());

        // Overwrite DB last_used_at to a sentinel timestamp; an immediate second verify within
        // the 60s debounce window MUST NOT execute an UPDATE on SQLite!
        let sentinel = "2020-01-01T00:00:00Z";
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE paired_devices SET last_used_at = ?2 WHERE device_id = ?1",
                    super::params![&claimed.device.device_id, sentinel],
                )
                .map_err(super::sqlite_err)?;
                Ok(())
            })
            .unwrap();
        assert!(store.verify_device_token(&claimed.token).unwrap().is_some());
        let second_db_ts: Option<String> = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT last_used_at FROM paired_devices WHERE device_id = ?1",
                    super::params![&claimed.device.device_id],
                    |r| r.get(0),
                )
                .map_err(super::sqlite_err)
            })
            .unwrap();
        assert_eq!(
            second_db_ts.as_deref(),
            Some(sentinel),
            "H16: second verify within 60s window must be debounced (no SQLite UPDATE)"
        );
    }

    #[test]
    fn phase_d_m8_claim_goal_dispatch_fails_closed_on_corrupt_json() {
        let store = super::DaemonStore::open_in_memory().expect("in-memory store");
        let now = super::format_ts(&Utc::now());
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO goal_dispatches (id, goal_id, status, execute_at, dispatch_json, created_at, updated_at)
                     VALUES ('gd-corrupt', 'g1', 'pending_veto', ?1, '{not-valid-json', ?1, ?1)",
                    super::params![&now],
                )
                .map_err(super::sqlite_err)?;
                Ok(())
            })
            .unwrap();
        let err = store
            .claim_goal_dispatch_for_execution("gd-corrupt", Utc::now(), "sig-test")
            .unwrap_err();
        assert!(
            matches!(
                err,
                crate::error::RuntimeError::Serde(_) | crate::error::RuntimeError::Storage(_)
            ),
            "M8: corrupt dispatch_json must fail closed with Serde/Storage error, got: {err:?}"
        );
    }

    fn run_t21_parity_assertions(store: &super::DaemonStore, reopen: Option<&std::path::Path>) {
        use anvil_protocol::{
            DaemonEvent, DaemonEventEnvelope, EventCursor, ExecutionCheckpointDto,
            GlobalPauseStateDto, NodeId, SubscriptionTopic,
        };
        use std::collections::BTreeMap;

        // 1. Atomic GlobalPauseChanged event + cluster_meta projection rollback on fault.
        let gp_transition = GlobalPauseStateDto {
            global_paused: true,
            paused_at: Some(Utc::now()),
            reason: Some("t21 parity".to_string()),
            paused_by: Some("operator".to_string()),
            prior_project_paused: BTreeMap::from([
                ("p-a".to_string(), false),
                ("p-b".to_string(), true),
            ]),
            resuming: true,
            resume_restored_projects: vec!["p-a".to_string()],
        };
        let env = DaemonEventEnvelope {
            cursor: EventCursor::new(3, 1),
            origin_node: NodeId::new("node-t21-leader"),
            timestamp: Utc::now(),
            topic: SubscriptionTopic::Cluster,
            destination: None,
            event: DaemonEvent::GlobalPauseChanged {
                state: gp_transition.clone(),
            },
        };
        store.set_test_fail_global_pause_meta_write(true);
        assert!(store.insert_replicated_event(&env).is_err());
        assert_eq!(store.head_cursor().unwrap().seq, 0);
        assert!(store.get_meta(super::META_GLOBAL_PAUSE_STATE).unwrap().is_none());

        store.set_test_fail_global_pause_meta_write(false);
        assert!(store.insert_replicated_event(&env).unwrap());
        assert_eq!(store.head_cursor().unwrap().seq, 1);

        // 2. ExecutionCheckpointDto with C1 lease scope & M6 recovery fields round-trips durably.
        let cp = ExecutionCheckpointDto {
            checkpoint_id: "cp-t21-1".to_string(),
            project_id: "p-a".to_string(),
            work_item_ids: vec!["wi-1".to_string()],
            worker_id: "node-t21-leader".to_string(),
            harness_kind: "codex".to_string(),
            model: "gpt-5.4".to_string(),
            thread_id: Some("thr-orig".to_string()),
            session_ref: Some("sess-orig".to_string()),
            objective: "Audit".to_string(),
            progress_summary: "Halfway".to_string(),
            completed_actions: vec!["read".to_string()],
            outstanding_actions: vec!["verify".to_string()],
            workspace_path: Some("/tmp/repo".to_string()),
            git_head: Some("abcdef1".to_string()),
            git_checkpoint_ref: None,
            dirty_files: Vec::new(),
            workspace_fingerprint: "fp".to_string(),
            workspace_available: true,
            workspace_unavailable_reason: None,
            trigger_reason: "manual".to_string(),
            status: "recovery_failed".to_string(),
            resumed_by_harness: None,
            resumed_by_worker_id: None,
            lease_id: Some("lease-orig".to_string()),
            lease_access: Some("read_only".to_string()),
            lease_owned_paths: vec!["crates/anvil-runtime/**".to_string()],
            lease_role: Some("reviewer".to_string()),
            lease_context_policy: Some("project_only".to_string()),
            lease_skills: vec!["audit".to_string()],
            lease_worktree_path: Some("/tmp/wt-1".to_string()),
            resumed_lease_id: Some("lease-resumed".to_string()),
            resumed_thread_id: Some("thr-resumed".to_string()),
            last_recovery_error: Some("floor receiver closed".to_string()),
            leader_term: Some(2),
            stack_revision: Some(5),
            created_at: Utc::now(),
        };
        store.upsert_execution_checkpoint(&cp).unwrap();

        // 3. Verify persistence (and restart from existing DB when `reopen` is provided).
        let check_store = if let Some(path) = reopen {
            super::DaemonStore::open(path).unwrap()
        } else {
            store.clone()
        };
        let raw_gp = check_store
            .get_meta(super::META_GLOBAL_PAUSE_STATE)
            .unwrap()
            .expect("global pause persisted across reopen");
        let parsed_gp: GlobalPauseStateDto = serde_json::from_str(&raw_gp).unwrap();
        assert_eq!(parsed_gp.global_paused, true);
        assert_eq!(parsed_gp.resuming, true);
        assert_eq!(parsed_gp.resume_restored_projects, vec!["p-a".to_string()]);
        assert_eq!(parsed_gp.prior_project_paused.get("p-b"), Some(&true));

        let loaded_cp = check_store
            .get_execution_checkpoint("cp-t21-1")
            .unwrap()
            .expect("checkpoint persisted across reopen");
        assert_eq!(loaded_cp.lease_id.as_deref(), Some("lease-orig"));
        assert_eq!(loaded_cp.lease_access.as_deref(), Some("read_only"));
        assert_eq!(loaded_cp.lease_owned_paths, vec!["crates/anvil-runtime/**".to_string()]);
        assert_eq!(loaded_cp.lease_role.as_deref(), Some("reviewer"));
        assert_eq!(loaded_cp.lease_context_policy.as_deref(), Some("project_only"));
        assert_eq!(loaded_cp.lease_skills, vec!["audit".to_string()]);
        assert_eq!(loaded_cp.lease_worktree_path.as_deref(), Some("/tmp/wt-1"));
        assert_eq!(loaded_cp.resumed_lease_id.as_deref(), Some("lease-resumed"));
        assert_eq!(loaded_cp.resumed_thread_id.as_deref(), Some("thr-resumed"));
        assert_eq!(loaded_cp.last_recovery_error.as_deref(), Some("floor receiver closed"));
    }

    #[test]
    fn wi67_t21_global_pause_and_checkpoint_scope_persistence_sqlite_and_postgres_parity() {
        // SQLite on-disk + restart parity (always runs).
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi67-t21-sqlite-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("daemon.db");
        let sqlite_store = super::DaemonStore::open(&db_path).unwrap();
        run_t21_parity_assertions(&sqlite_store, Some(&db_path));
        drop(sqlite_store);
        let _ = std::fs::remove_dir_all(&dir);

        // Verify Postgres DDL contains cluster_meta, daemon_events, and execution_checkpoints tables.
        assert!(super::POSTGRES_SCHEMA_SQL.contains("CREATE TABLE IF NOT EXISTS cluster_meta"));
        assert!(super::POSTGRES_SCHEMA_SQL.contains("CREATE TABLE IF NOT EXISTS daemon_events"));
        assert!(super::POSTGRES_SCHEMA_SQL.contains("CREATE TABLE IF NOT EXISTS execution_checkpoints"));

        // Live PostgreSQL parity when ANVIL_TEST_POSTGRES_URL is provided.
        if let Ok(pg_url) = std::env::var("ANVIL_TEST_POSTGRES_URL")
            && !pg_url.trim().is_empty()
        {
            let pg_store = super::DaemonStore::open_postgres(pg_url.trim()).unwrap();
            run_t21_parity_assertions(&pg_store, None);
        }
    }
}
