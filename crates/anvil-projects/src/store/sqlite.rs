use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anvil_tools::ComposableContext;
use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::error::{ProjectError, Result};
use crate::ports::ProjectStore;
use crate::store::memory::build_stack;
use crate::types::{
    AgentProfile, BUILTIN_HUMAN_TRIER_PROFILE_ID, ContextPolicy, GLOBAL_AGENT_SCOPE,
    GlobalProjectContext, HarnessEventRecord, HarnessKind, LeaseAccess, LeaseState,
    NewHarnessEvent, NewWorkItem, Project, ProjectArtifact, ProjectId, ProjectProperties,
    ProjectSnapshot, ProjectStack, PropertyState, ScheduledTask, StackLease, ThreadOwnership,
    ThreadStatus, TrackedThread, WorkDeliveryKind, WorkItem, WorkItemId, WorkItemStatus,
    WorkLifecycleEntry, WorkReviewStatus, WorkVerificationEvidence, WorkerId, WorkspaceBinding,
    infer_work_delivery_kind,
};

/// Deserialize a persisted [`ScheduledTask`] JSON blob, transparently migrating any legacy
/// `target.kind == "run_human_trier"` rows stored in existing SQLite DBs into the unified
/// `target.kind == "run_agent"` representation (`profile_id = "human-trier"` by default).
pub(crate) fn deserialize_scheduled_task_json(raw: &str) -> Result<ScheduledTask> {
    if let Ok(task) = serde_json::from_str::<ScheduledTask>(raw) {
        return Ok(task);
    }
    let mut val: serde_json::Value = serde_json::from_str(raw)?;
    if let Some(target_obj) = val.get_mut("target").and_then(|t| t.as_object_mut())
        && target_obj.get("kind").and_then(|k| k.as_str()) == Some("run_human_trier")
    {
        target_obj.insert("kind".into(), serde_json::Value::String("run_agent".into()));
        let pid = target_obj
            .get("profile_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(BUILTIN_HUMAN_TRIER_PROFILE_ID)
            .to_string();
        target_obj.insert("profile_id".into(), serde_json::Value::String(pid));
        let legacy_harness = target_obj.remove("harness_override");
        let legacy_model = target_obj.remove("model_override");
        if let Some(root_obj) = val.as_object_mut() {
            if root_obj
                .get("required_harness")
                .is_none_or(|v| v.is_null())
                && let Some(h) = legacy_harness
                && !h.is_null()
            {
                root_obj.insert("required_harness".into(), h);
            }
            if root_obj.get("required_model").is_none_or(|v| v.is_null())
                && let Some(m) = legacy_model
                && !m.is_null()
            {
                root_obj.insert("required_model".into(), m);
            }
        }
    }
    Ok(serde_json::from_value(val)?)
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkItemMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) original_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) creation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) depends_on: Vec<WorkItemId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) assigned_machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) assigned_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) files_modified: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) verification_evidence: Vec<WorkVerificationEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) lifecycle_history: Vec<WorkLifecycleEntry>,
    #[serde(default)]
    pub(crate) review_status: WorkReviewStatus,
    #[serde(default)]
    pub(crate) reopen_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_reopen_reason: Option<String>,
    #[serde(default)]
    pub(crate) delivery_kind: WorkDeliveryKind,
}

impl WorkItemMetadata {
    pub(crate) fn from_item(item: &WorkItem) -> Self {
        Self {
            original_request: item.original_request.clone(),
            creation_reason: item.creation_reason.clone(),
            depends_on: item.depends_on.clone(),
            assigned_machine: item.assigned_machine.clone(),
            assigned_thread_id: item.assigned_thread_id.clone(),
            files_modified: item.files_modified.clone(),
            verification_evidence: item.verification_evidence.clone(),
            lifecycle_history: item.lifecycle_history.clone(),
            review_status: item.review_status,
            reopen_count: item.reopen_count,
            last_reopen_reason: item.last_reopen_reason.clone(),
            delivery_kind: item.delivery_kind,
        }
    }
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    aliases_json TEXT NOT NULL,
    summary TEXT NOT NULL,
    repo_path TEXT,
    properties_json TEXT NOT NULL DEFAULT '{}',
    stack_revision INTEGER NOT NULL DEFAULT 0,
    default_agent TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_active_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_leases (
    project_id TEXT NOT NULL,
    lease_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness_kind TEXT NOT NULL,
    stack_revision INTEGER NOT NULL,
    claimed_work_ids_json TEXT NOT NULL DEFAULT '[]',
    state TEXT NOT NULL,
    negotiation_round INTEGER NOT NULL DEFAULT 0,
    baseline_git_head TEXT,
    note TEXT,
    role TEXT,
    owned_paths_json TEXT NOT NULL DEFAULT '[]',
    worktree_path TEXT,
    access TEXT NOT NULL DEFAULT 'read_write',
    skills_json TEXT NOT NULL DEFAULT '[]',
    context_policy TEXT NOT NULL DEFAULT 'project_only',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, lease_id)
);

CREATE TABLE IF NOT EXISTS project_agent_profiles (
    project_id TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    profile_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, profile_id)
);

CREATE TABLE IF NOT EXISTS harness_events (
    project_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    thread_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness_kind TEXT NOT NULL,
    lease_id TEXT,
    stack_revision INTEGER NOT NULL DEFAULT 0,
    event_type TEXT NOT NULL,
    summary TEXT NOT NULL,
    raw_json TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    PRIMARY KEY (project_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_harness_events_project_seq
    ON harness_events (project_id, seq ASC);

CREATE TABLE IF NOT EXISTS project_threads (
    project_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness_kind TEXT NOT NULL,
    session_ref TEXT NOT NULL,
    model TEXT NOT NULL,
    requested_model TEXT,
    effective_permissions_json TEXT,
    ownership TEXT NOT NULL,
    status TEXT NOT NULL,
    active_tool TEXT,
    active_turn_id TEXT,
    provider_backoff_json TEXT,
    paired_state_json TEXT,
    cursor INTEGER NOT NULL DEFAULT 0,
    rolling_summary TEXT NOT NULL DEFAULT '',
    active_work_ids_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, thread_id)
);

CREATE TABLE IF NOT EXISTS work_item_counters (
    project_id TEXT PRIMARY KEY,
    next_seq INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS work_items (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    title TEXT NOT NULL,
    prompt TEXT NOT NULL,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL,
    agent_name TEXT NOT NULL,
    origin TEXT NOT NULL DEFAULT 'user',
    required_harness TEXT,
    required_model TEXT,
    source_message_ids_json TEXT NOT NULL DEFAULT '[]',
    steering_notes_json TEXT NOT NULL DEFAULT '[]',
    progress_note TEXT,
    result_summary TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE IF NOT EXISTS scheduled_tasks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS composable_contexts (
    id TEXT PRIMARY KEY,
    context_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_watermarks (
    project_id TEXT PRIMARY KEY,
    last_drained_work_id TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_artifacts (
    project_id TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    artifact_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    purged_at TEXT,
    viewed_at TEXT,
    PRIMARY KEY (project_id, artifact_id)
);

CREATE INDEX IF NOT EXISTS idx_project_artifacts_created
    ON project_artifacts (project_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_work_items_stack
    ON work_items (project_id, status, priority DESC, seq ASC);
"#;

/// Local-first SQLite adapter implementing [`ProjectStore`].
#[derive(Clone)]
pub struct SqliteProjectStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteProjectStore {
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

    /// Create an ephemeral in-memory SQLite project store.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;",
        )
        .map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA_SQL).map_err(sqlite_err)?;
        // M8: Check PRAGMA table_info before ALTER TABLE so genuine SQLite I/O/corruption errors
        // propagate instead of being swallowed by blanket `let _ =`.
        for (table, column, sql) in [
            (
                "projects",
                "properties_json",
                "ALTER TABLE projects ADD COLUMN properties_json TEXT NOT NULL DEFAULT '{}'",
            ),
            (
                "projects",
                "stack_revision",
                "ALTER TABLE projects ADD COLUMN stack_revision INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "project_leases",
                "role",
                "ALTER TABLE project_leases ADD COLUMN role TEXT",
            ),
            (
                "project_leases",
                "owned_paths_json",
                "ALTER TABLE project_leases ADD COLUMN owned_paths_json TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "project_leases",
                "worktree_path",
                "ALTER TABLE project_leases ADD COLUMN worktree_path TEXT",
            ),
            (
                "project_leases",
                "access",
                "ALTER TABLE project_leases ADD COLUMN access TEXT NOT NULL DEFAULT 'read_write'",
            ),
            (
                "project_leases",
                "skills_json",
                "ALTER TABLE project_leases ADD COLUMN skills_json TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "project_leases",
                "context_policy",
                "ALTER TABLE project_leases ADD COLUMN context_policy TEXT NOT NULL DEFAULT 'project_only'",
            ),
            (
                "work_items",
                "origin",
                "ALTER TABLE work_items ADD COLUMN origin TEXT NOT NULL DEFAULT 'user'",
            ),
            (
                "work_items",
                "required_harness",
                "ALTER TABLE work_items ADD COLUMN required_harness TEXT",
            ),
            (
                "work_items",
                "required_model",
                "ALTER TABLE work_items ADD COLUMN required_model TEXT",
            ),
            (
                "work_items",
                "metadata_json",
                "ALTER TABLE work_items ADD COLUMN metadata_json TEXT NOT NULL DEFAULT '{}'",
            ),
            (
                "project_threads",
                "requested_model",
                "ALTER TABLE project_threads ADD COLUMN requested_model TEXT",
            ),
            (
                "project_threads",
                "effective_permissions_json",
                "ALTER TABLE project_threads ADD COLUMN effective_permissions_json TEXT",
            ),
            (
                "project_threads",
                "active_turn_id",
                "ALTER TABLE project_threads ADD COLUMN active_turn_id TEXT",
            ),
            (
                "project_threads",
                "provider_backoff_json",
                "ALTER TABLE project_threads ADD COLUMN provider_backoff_json TEXT",
            ),
            (
                "project_threads",
                "paired_state_json",
                "ALTER TABLE project_threads ADD COLUMN paired_state_json TEXT",
            ),
            (
                "project_artifacts",
                "purged_at",
                "ALTER TABLE project_artifacts ADD COLUMN purged_at TEXT",
            ),
            (
                "project_artifacts",
                "viewed_at",
                "ALTER TABLE project_artifacts ADD COLUMN viewed_at TEXT",
            ),
        ] {
            sqlite_ensure_column(&conn, table, column, sql)?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_project_artifacts_purged
                 ON project_artifacts (project_id, purged_at, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_project_artifacts_viewed
                 ON project_artifacts (project_id, viewed_at, created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_project_leases_closed_updated
                 ON project_leases (project_id, state, updated_at DESC);",
        )
        .map_err(sqlite_err)?;
        // Backfill `purged_at` for legacy purged artifact tombstones created before the column existed.
        {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, artifact_id, artifact_json FROM project_artifacts
                     WHERE purged_at IS NULL AND artifact_json LIKE '%\"purged_at\"%'",
                )
                .map_err(sqlite_err)?;
            let to_backfill: Vec<(String, String, String)> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?
                .filter_map(|r| r.ok())
                .filter_map(|(pid, aid, raw)| {
                    serde_json::from_str::<ProjectArtifact>(&raw)
                        .ok()
                        .and_then(|a| a.purged_at.map(|ts| (pid, aid, format_ts(&ts))))
                })
                .collect();
            drop(stmt);
            for (pid, aid, ts) in to_backfill {
                conn.execute(
                    "UPDATE project_artifacts SET purged_at = ?3 WHERE project_id = ?1 AND artifact_id = ?2",
                    params![pid, aid, ts],
                )
                .map_err(sqlite_err)?;
            }
        }
        // Backfill `viewed_at` for artifacts viewed before the indexed column existed.
        {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, artifact_id, artifact_json FROM project_artifacts
                     WHERE viewed_at IS NULL AND artifact_json LIKE '%\"viewed_at\"%'",
                )
                .map_err(sqlite_err)?;
            let to_backfill: Vec<(String, String, String)> = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?
                .filter_map(|r| r.ok())
                .filter_map(|(pid, aid, raw)| {
                    serde_json::from_str::<ProjectArtifact>(&raw)
                        .ok()
                        .and_then(|a| a.viewed_at.map(|ts| (pid, aid, format_ts(&ts))))
                })
                .collect();
            drop(stmt);
            for (pid, aid, ts) in to_backfill {
                conn.execute(
                    "UPDATE project_artifacts SET viewed_at = ?3 WHERE project_id = ?1 AND artifact_id = ?2",
                    params![pid, aid, ts],
                )
                .map_err(sqlite_err)?;
            }
        }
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
                .map_err(|_| ProjectError::Store("sqlite connection mutex poisoned".to_string()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| ProjectError::Store(format!("sqlite worker join error: {e}")))?
    }
}

#[async_trait]
impl ProjectStore for SqliteProjectStore {
    async fn upsert_project(&self, project: &Project) -> Result<()> {
        let project = project.clone();
        self.with_conn(move |conn| {
            let aliases_json = serde_json::to_string(&project.aliases)?;
            let properties_json = serde_json::to_string(&project.properties)?;
            let repo_path = project
                .local_repo_path()
                .map(|p| p.to_string_lossy().into_owned());
            conn.execute(
                "INSERT INTO projects (id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                   name = excluded.name,
                   aliases_json = excluded.aliases_json,
                   summary = excluded.summary,
                   repo_path = excluded.repo_path,
                   properties_json = excluded.properties_json,
                   stack_revision = MAX(projects.stack_revision, excluded.stack_revision),
                   default_agent = excluded.default_agent,
                   updated_at = excluded.updated_at,
                   last_active_at = excluded.last_active_at",
                params![
                    project.id.as_str(),
                    project.name,
                    aliases_json,
                    project.summary,
                    repo_path,
                    properties_json,
                    project.stack_revision as i64,
                    project.default_agent,
                    format_ts(&project.created_at),
                    format_ts(&project.updated_at),
                    format_ts(&project.last_active_at),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| get_project_sync(conn, &pid))
            .await
    }

    async fn list_projects(&self) -> Result<Vec<Project>> {
        self.with_conn(move |conn| list_projects_sync(conn)).await
    }

    async fn touch_project(&self, project_id: &ProjectId) -> Result<()> {
        let pid = project_id.as_str().to_string();
        let now = format_ts(&Utc::now());
        self.with_conn(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE projects SET last_active_at = ?2, updated_at = ?2 WHERE id = ?1",
                    params![&pid, &now],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(ProjectError::ProjectNotFound(pid));
            }
            Ok(())
        })
        .await
    }

    async fn update_project_summary(&self, project_id: &ProjectId, summary: &str) -> Result<()> {
        let pid = project_id.as_str().to_string();
        let summary = summary.to_string();
        let now = format_ts(&Utc::now());
        self.with_conn(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE projects SET summary = ?2, updated_at = ?3, last_active_at = ?3 WHERE id = ?1",
                    params![&pid, &summary, &now],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(ProjectError::ProjectNotFound(pid));
            }
            Ok(())
        })
        .await
    }

    async fn update_project_properties(
        &self,
        project_id: &ProjectId,
        properties: &ProjectProperties,
    ) -> Result<Project> {
        let pid = project_id.as_str().to_string();
        let properties = properties.clone();
        let now = format_ts(&Utc::now());
        self.with_conn(move |conn| {
            let properties_json = serde_json::to_string(&properties)?;
            let repo_path: Option<String> = properties
                .git_repo
                .as_acquired()
                .filter(|b| b.worker_id.is_local())
                .map(|b| b.path.clone());
            let default_agent = properties.preferred_harness.as_str().to_string();
            let changed = conn
                .execute(
                    "UPDATE projects
                     SET properties_json = ?2, repo_path = ?3, default_agent = ?4, updated_at = ?5, last_active_at = ?5
                     WHERE id = ?1",
                    params![&pid, &properties_json, &repo_path, &default_agent, &now],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Err(ProjectError::ProjectNotFound(pid));
            }
            get_project_sync(conn, &pid)?.ok_or(ProjectError::ProjectNotFound(pid))
        })
        .await
    }

    async fn upsert_thread(&self, thread: &TrackedThread) -> Result<()> {
        let thread = thread.clone();
        self.with_conn(move |conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM projects WHERE id = ?1",
                    params![thread.project_id.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(thread.project_id.to_string()));
            }
            let active_ids_json = serde_json::to_string(&thread.active_work_ids)?;
            let effective_permissions_json = thread
                .effective_permissions
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let provider_backoff_json = thread
                .provider_backoff
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let paired_state_json = thread
                .paired_state
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            conn.execute(
                "INSERT INTO project_threads (
                    project_id, thread_id, worker_id, harness_kind, session_ref, model,
                    requested_model, effective_permissions_json,
                    ownership, status, active_tool, active_turn_id, provider_backoff_json,
                    paired_state_json, cursor, rolling_summary, active_work_ids_json, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(project_id, thread_id) DO UPDATE SET
                   worker_id = excluded.worker_id,
                   harness_kind = excluded.harness_kind,
                   session_ref = excluded.session_ref,
                   model = excluded.model,
                   requested_model = excluded.requested_model,
                   effective_permissions_json = excluded.effective_permissions_json,
                   ownership = excluded.ownership,
                   status = excluded.status,
                   active_tool = excluded.active_tool,
                   active_turn_id = excluded.active_turn_id,
                   provider_backoff_json = excluded.provider_backoff_json,
                   paired_state_json = excluded.paired_state_json,
                   cursor = excluded.cursor,
                   rolling_summary = excluded.rolling_summary,
                   active_work_ids_json = excluded.active_work_ids_json,
                   updated_at = excluded.updated_at",
                params![
                    thread.project_id.as_str(),
                    thread.thread_id,
                    thread.worker_id.as_str(),
                    thread.harness_kind.as_str(),
                    thread.session_ref,
                    thread.model,
                    thread.requested_model,
                    effective_permissions_json,
                    thread.ownership.as_str(),
                    thread.status.as_str(),
                    thread.active_tool,
                    thread.active_turn_id,
                    provider_backoff_json,
                    paired_state_json,
                    thread.cursor as i64,
                    thread.rolling_summary,
                    active_ids_json,
                    format_ts(&thread.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, thread_id, worker_id, harness_kind, session_ref, model,
                            requested_model, effective_permissions_json,
                            ownership, status, active_tool, active_turn_id, provider_backoff_json,
                            paired_state_json, cursor, rolling_summary, active_work_ids_json, updated_at
                     FROM project_threads
                     WHERE project_id = ?1
                     ORDER BY CASE ownership WHEN 'managed' THEN 0 ELSE 1 END, updated_at DESC, thread_id ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&pid], map_thread_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn upsert_lease(&self, lease: &StackLease) -> Result<()> {
        let _ = self.upsert_lease_returning_displaced(lease).await?;
        Ok(())
    }

    async fn upsert_lease_returning_displaced(&self, lease: &StackLease) -> Result<Vec<StackLease>> {
        let lease = lease.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let props_json: Option<String> = tx
                .query_row(
                    "SELECT properties_json FROM projects WHERE id = ?1",
                    params![lease.project_id.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(props_json) = props_json else {
                return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
            };
            // M8: Fail closed on corrupt `properties_json` inside lease conflict validation so a
            // malformed project row can never bypass default workspace path overlap checks.
            let parsed_props: ProjectProperties = serde_json::from_str(&props_json).map_err(|e| {
                ProjectError::Store(format!(
                    "corrupt projects.properties_json for '{}': {e}",
                    lease.project_id
                ))
            })?;
            let default_ws_path: Option<String> = parsed_props
                .git_repo
                .as_acquired()
                .map(|b| b.path.clone());
            let mut displaced: Vec<StackLease> = Vec::new();
            let existing_state: Option<String> = tx
                .query_row(
                    "SELECT state FROM project_leases WHERE project_id = ?1 AND lease_id = ?2",
                    params![lease.project_id.as_str(), &lease.lease_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if existing_state.as_deref() == Some("fenced") && !lease.state.is_fenced() {
                return Err(ProjectError::InvalidTransition(format!(
                    "lease '{}' is fenced pending confirmed termination", lease.lease_id
                )));
            }
            if lease.state.is_open() {
                if let Some(ref st) = existing_state
                    && let Some(parsed) = LeaseState::parse_loose(st)
                    && !parsed.is_open()
                {
                    return Err(ProjectError::InvalidTransition(format!(
                        "cannot re-open already closed lease '{}' (state={})",
                        lease.lease_id,
                        parsed.as_str()
                    )));
                }
                // AA-003 / C4: Transactionally enforce full `StackLease::conflicts_with`
                // (`claimed_work_ids`, `owned_paths`, whole-repo locks, and canonicalized
                // `worktree_path`) across all distinct open ReadWrite leases on the same project.
                // A fence protects the worker slot and its claims even against read-only reassignment.
                {
                    let mut stmt = tx
                        .prepare(
                            "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                                    claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                                    role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                                    created_at, updated_at
                             FROM project_leases
                             WHERE project_id = ?1
                               AND lease_id != ?2
                               AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                        )
                        .map_err(sqlite_err)?;
                    let rows = stmt
                        .query_map(
                            params![lease.project_id.as_str(), &lease.lease_id],
                            map_lease_row,
                        )
                        .map_err(sqlite_err)?;
                    for row in rows {
                        let other = row.map_err(sqlite_err)??;
                        if other.state.is_fenced()
                            && ((other.worker_id == lease.worker_id && other.harness_kind == lease.harness_kind)
                                || other.claimed_work_ids.is_empty()
                                || lease.claimed_work_ids.iter().any(|id| other.claimed_work_ids.contains(id)))
                        {
                            return Err(ProjectError::InvalidTransition(format!(
                                "lease '{}' blocked by fenced lease '{}' awaiting confirmed termination",
                                lease.lease_id, other.lease_id
                            )));
                        }
                        if let Some(conflict) =
                            lease.conflicts_with(&other, default_ws_path.as_deref())
                        {
                            let mut reasons = Vec::new();
                            if !conflict.overlapping_work_ids.is_empty() {
                                let ids: Vec<String> = conflict
                                    .overlapping_work_ids
                                    .iter()
                                    .map(|w| w.to_string())
                                    .collect();
                                reasons.push(format!("work item(s) [{}]", ids.join(", ")));
                            }
                            if conflict.whole_workspace_conflict {
                                reasons.push("whole-workspace write lock".to_string());
                            } else if !conflict.overlapping_paths.is_empty() {
                                reasons.push(format!(
                                    "overlapping owned_paths [{}]",
                                    conflict.overlapping_paths.join(", ")
                                ));
                            }
                            return Err(ProjectError::InvalidTransition(format!(
                                "lease '{}' ({}@{}) conflicts with active ReadWrite lease '{}' ({}@{}): {}",
                                lease.lease_id,
                                lease.harness_kind,
                                lease.worker_id,
                                other.lease_id,
                                other.harness_kind,
                                other.worker_id,
                                reasons.join("; ")
                            )));
                        }
                    }
                }

                // Atomically read & release sibling open leases inside the same transaction (ANV-27)
                // so every displaced lease is guaranteed to emit a replicated Released event!
                {
                    let mut disp_stmt = tx
                        .prepare(
                            "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                                    claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                                    role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                                    created_at, updated_at
                             FROM project_leases
                             WHERE project_id = ?1
                               AND lease_id != ?2
                               AND worker_id = ?3
                               AND harness_kind = ?4
                               AND state IN ('active', 'negotiating', 'waiting_for_user')",
                        )
                        .map_err(sqlite_err)?;
                    let disp_rows = disp_stmt
                        .query_map(
                            params![
                                lease.project_id.as_str(),
                                &lease.lease_id,
                                lease.worker_id.as_str(),
                                lease.harness_kind.as_str(),
                            ],
                            map_lease_row,
                        )
                        .map_err(sqlite_err)?;
                    for row in disp_rows {
                        let mut rel = row.map_err(sqlite_err)??;
                        rel.state = crate::types::LeaseState::Released;
                        rel.updated_at = lease.updated_at;
                        displaced.push(rel);
                    }
                }

                let updated_str = format_ts(&lease.updated_at);
                tx.execute(
                    "UPDATE project_leases
                     SET state = 'released', updated_at = ?5
                     WHERE project_id = ?1
                       AND lease_id != ?2
                       AND worker_id = ?3
                       AND harness_kind = ?4
                       AND state IN ('active', 'negotiating', 'waiting_for_user')",
                    params![
                        lease.project_id.as_str(),
                        &lease.lease_id,
                        lease.worker_id.as_str(),
                        lease.harness_kind.as_str(),
                        &updated_str
                    ],
                )
                .map_err(sqlite_err)?;
            }
            let claimed_json = serde_json::to_string(&lease.claimed_work_ids)?;
            let owned_paths_json = serde_json::to_string(&lease.owned_paths)?;
            let skills_json = serde_json::to_string(&lease.skills)?;
            tx.execute(
                "INSERT INTO project_leases (
                    project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                    claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                    role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(project_id, lease_id) DO UPDATE SET
                   thread_id = excluded.thread_id,
                   worker_id = excluded.worker_id,
                   harness_kind = excluded.harness_kind,
                   stack_revision = excluded.stack_revision,
                   claimed_work_ids_json = excluded.claimed_work_ids_json,
                   state = excluded.state,
                   negotiation_round = excluded.negotiation_round,
                   baseline_git_head = excluded.baseline_git_head,
                   note = excluded.note,
                   role = excluded.role,
                   owned_paths_json = excluded.owned_paths_json,
                   worktree_path = excluded.worktree_path,
                   access = excluded.access,
                   skills_json = excluded.skills_json,
                   context_policy = excluded.context_policy,
                   updated_at = excluded.updated_at",
                params![
                    lease.project_id.as_str(),
                    &lease.lease_id,
                    &lease.thread_id,
                    lease.worker_id.as_str(),
                    lease.harness_kind.as_str(),
                    lease.stack_revision as i64,
                    claimed_json,
                    lease.state.as_str(),
                    lease.negotiation_round as i64,
                    &lease.baseline_git_head,
                    &lease.note,
                    &lease.role,
                    owned_paths_json,
                    &lease.worktree_path,
                    lease.access.as_str(),
                    skills_json,
                    lease.context_policy.as_str(),
                    format_ts(&lease.created_at),
                    format_ts(&lease.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(displaced)
        })
        .await
    }

    /// Close only the exact open ownership that was confirmed stopped, including a prior fence.
    async fn release_terminated_lease(&self, lease: &StackLease) -> Result<()> {
        let lease = lease.clone();
        self.with_conn(move |conn| {
            let changed = conn.execute(
                "UPDATE project_leases SET state = 'released', note = ?6, updated_at = ?7
                 WHERE project_id = ?1 AND lease_id = ?2 AND worker_id = ?3 AND harness_kind = ?4
                   AND thread_id = ?5 AND claimed_work_ids_json = ?8
                   AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                params![
                    lease.project_id.as_str(), &lease.lease_id, lease.worker_id.as_str(),
                    lease.harness_kind.as_str(), &lease.thread_id, &lease.note,
                    format_ts(&lease.updated_at), serde_json::to_string(&lease.claimed_work_ids)?,
                ],
            ).map_err(sqlite_err)?;
            if changed != 1 {
                return Err(ProjectError::InvalidTransition(format!(
                    "owner or claims changed before release of lease '{}'", lease.lease_id
                )));
            }
            Ok(())
        }).await
    }

    async fn upsert_lease_replicated(&self, lease: &StackLease) -> Result<()> {
        let lease = lease.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM projects WHERE id = ?1",
                    params![lease.project_id.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
            }
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT state, updated_at FROM project_leases
                     WHERE project_id = ?1 AND lease_id = ?2",
                    params![lease.project_id.as_str(), &lease.lease_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sqlite_err)?;
            if let Some((ex_state_str, ex_updated_str)) = existing
                && let Ok(ex_updated) = chrono::DateTime::parse_from_rfc3339(&ex_updated_str)
                    .map(|d| d.with_timezone(&Utc))
            {
                let ex_closed = matches!(ex_state_str.as_str(), "settled" | "released");
                // ANV-27: Never let wall-clock skew drop a legitimate Open -> Closed settlement,
                // while still rejecting stale replays that attempt to re-open a closed lease
                // or overwrite a newer state in the same lifecycle phase.
                if ex_closed && lease.state.is_open() {
                    tx.commit().map_err(sqlite_err)?;
                    return Ok(());
                }
                if ex_closed == !lease.state.is_open() && ex_updated > lease.updated_at {
                    tx.commit().map_err(sqlite_err)?;
                    return Ok(());
                }
            }

            let claimed_json = serde_json::to_string(&lease.claimed_work_ids)?;
            let owned_paths_json = serde_json::to_string(&lease.owned_paths)?;
            let skills_json = serde_json::to_string(&lease.skills)?;
            tx.execute(
                "INSERT INTO project_leases (
                    project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                    claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                    role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(project_id, lease_id) DO UPDATE SET
                   thread_id = excluded.thread_id,
                   worker_id = excluded.worker_id,
                   harness_kind = excluded.harness_kind,
                   stack_revision = excluded.stack_revision,
                   claimed_work_ids_json = excluded.claimed_work_ids_json,
                   state = excluded.state,
                   negotiation_round = excluded.negotiation_round,
                   baseline_git_head = excluded.baseline_git_head,
                   note = excluded.note,
                   role = excluded.role,
                   owned_paths_json = excluded.owned_paths_json,
                   worktree_path = excluded.worktree_path,
                   access = excluded.access,
                   skills_json = excluded.skills_json,
                   context_policy = excluded.context_policy,
                   created_at = excluded.created_at,
                   updated_at = excluded.updated_at",
                params![
                    lease.project_id.as_str(),
                    &lease.lease_id,
                    &lease.thread_id,
                    lease.worker_id.as_str(),
                    lease.harness_kind.as_str(),
                    lease.stack_revision as i64,
                    claimed_json,
                    lease.state.as_str(),
                    lease.negotiation_round as i64,
                    &lease.baseline_git_head,
                    &lease.note,
                    &lease.role,
                    owned_paths_json,
                    &lease.worktree_path,
                    lease.access.as_str(),
                    skills_json,
                    lease.context_policy.as_str(),
                    format_ts(&lease.created_at),
                    format_ts(&lease.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>> {
        let mut active = self.list_active_leases(project_id).await?;
        Ok(active.drain(..).next())
    }

    async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                            claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                            role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                            created_at, updated_at
                     FROM project_leases
                     WHERE project_id = ?1 AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                     ORDER BY updated_at DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&pid], map_lease_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn list_leases(&self, project_id: &ProjectId, limit: usize) -> Result<Vec<StackLease>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if limit == 0 {
                let mut stmt = conn
                    .prepare(
                        "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                                claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                                role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                                created_at, updated_at
                         FROM project_leases
                         WHERE project_id = ?1
                         ORDER BY updated_at DESC",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![&pid], map_lease_row)
                    .map_err(sqlite_err)?;
                for row in rows {
                    out.push(row.map_err(sqlite_err)??);
                }
            } else {
                let cap = i64::try_from(limit).unwrap_or(i64::MAX);
                let mut stmt = conn
                    .prepare(
                        "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                                claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                                role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                                created_at, updated_at
                         FROM project_leases
                         WHERE project_id = ?1
                         ORDER BY updated_at DESC
                         LIMIT ?2",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![&pid, cap], map_lease_row)
                    .map_err(sqlite_err)?;
                for row in rows {
                    out.push(row.map_err(sqlite_err)??);
                }
            }
            Ok(out)
        })
        .await
    }

    async fn upsert_agent_profile(&self, profile: &AgentProfile) -> Result<()> {
        let profile = profile.clone();
        self.with_conn(move |conn| {
            if profile.project_id.as_str() != GLOBAL_AGENT_SCOPE {
                let exists: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM projects WHERE id = ?1",
                        params![profile.project_id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?;
                if exists.is_none() {
                    return Err(ProjectError::ProjectNotFound(profile.project_id.to_string()));
                }
            }
            let profile_json = serde_json::to_string(&profile)?;
            conn.execute(
                "INSERT INTO project_agent_profiles (project_id, profile_id, profile_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id, profile_id) DO UPDATE SET
                   profile_json = excluded.profile_json,
                   updated_at = excluded.updated_at",
                params![
                    profile.project_id.as_str(),
                    &profile.id,
                    profile_json,
                    format_ts(&profile.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        let pid = project_id.as_str().to_string();
        let prof_id = profile_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT profile_json FROM project_agent_profiles WHERE project_id = ?1 AND profile_id = ?2",
                    params![&pid, &prof_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(json) => Ok(Some(serde_json::from_str(&json)?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT profile_json FROM project_agent_profiles WHERE project_id = ?1 ORDER BY profile_id ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&pid], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let json = row.map_err(sqlite_err)?;
                out.push(serde_json::from_str(&json)?);
            }
            Ok(out)
        })
        .await
    }

    async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool> {
        let pid = project_id.as_str().to_string();
        let prof_id = profile_id.to_string();
        self.with_conn(move |conn| {
            let changed = conn
                .execute(
                    "DELETE FROM project_agent_profiles WHERE project_id = ?1 AND profile_id = ?2",
                    params![&pid, &prof_id],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT profile_json FROM project_agent_profiles
                     ORDER BY project_id ASC, profile_id ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                out.push(serde_json::from_str(&raw)?);
            }
            Ok(out)
        })
        .await
    }

    async fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        let task = task.clone();
        self.with_conn(move |conn| {
            if !task.is_global() && !task.is_system_ops() {
                let exists: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM projects WHERE id = ?1",
                        params![task.project_id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(sqlite_err)?;
                if exists.is_none() {
                    return Err(ProjectError::ProjectNotFound(task.project_id.to_string()));
                }
            }
            let task_json = serde_json::to_string(&task)?;
            conn.execute(
                "INSERT INTO scheduled_tasks (id, project_id, task_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET
                   project_id = excluded.project_id,
                   task_json = excluded.task_json,
                   updated_at = excluded.updated_at",
                params![
                    &task.id,
                    task.project_id.as_str(),
                    task_json,
                    format_ts(&task.updated_at),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn advance_scheduled_task(
        &self,
        expected: &ScheduledTask,
        next: &ScheduledTask,
        admitted: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<bool> {
        let expected = expected.clone();
        let next = next.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT task_json FROM scheduled_tasks WHERE id = ?1",
                    [&expected.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some(raw) = raw else {
                return Ok(false);
            };
            if expected.id != next.id
                || expected.project_id != next.project_id
                || deserialize_scheduled_task_json(&raw)? != expected
                || !admitted()
            {
                return Ok(false);
            }
            let updated = tx
                .execute(
                    "UPDATE scheduled_tasks SET task_json = ?1, updated_at = ?2 WHERE id = ?3",
                    params![
                        serde_json::to_string(&next)?,
                        format_ts(&next.updated_at),
                        &next.id
                    ],
                )
                .map_err(sqlite_err)?;
            if updated != 1 || !admitted() {
                return Ok(false);
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(true)
        })
        .await
    }

    async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>> {
        let tid = task_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT task_json FROM scheduled_tasks WHERE id = ?1",
                    params![&tid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(j) => Ok(Some(deserialize_scheduled_task_json(&j)?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>> {
        let pid_opt = project_id.map(|p| p.as_str().to_string());
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if let Some(pid) = pid_opt {
                let mut stmt = conn
                    .prepare("SELECT task_json FROM scheduled_tasks WHERE project_id = ?1")
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(params![&pid], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    let raw = row.map_err(sqlite_err)?;
                    out.push(deserialize_scheduled_task_json(&raw)?);
                }
            } else {
                let mut stmt = conn
                    .prepare("SELECT task_json FROM scheduled_tasks")
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for row in rows {
                    let raw = row.map_err(sqlite_err)?;
                    out.push(deserialize_scheduled_task_json(&raw)?);
                }
            }
            out.sort_by(|a, b| {
                a.next_run_at()
                    .cmp(&b.next_run_at())
                    .then_with(|| a.id.cmp(&b.id))
            });
            Ok(out)
        })
        .await
    }

    async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool> {
        let tid = task_id.to_string();
        self.with_conn(move |conn| {
            let changed = conn
                .execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![&tid])
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn upsert_composable_context(&self, context: &ComposableContext) -> Result<()> {
        let ctx = context.clone();
        self.with_conn(move |conn| {
            let context_json = serde_json::to_string(&ctx)?;
            let updated_at = if ctx.updated_at.trim().is_empty() {
                format_ts(&Utc::now())
            } else {
                ctx.updated_at.clone()
            };
            conn.execute(
                "INSERT INTO composable_contexts (id, context_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                   context_json = excluded.context_json,
                   updated_at = excluded.updated_at",
                params![&ctx.id, context_json, updated_at],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn get_composable_context(&self, context_id: &str) -> Result<Option<ComposableContext>> {
        let cid = context_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT context_json FROM composable_contexts WHERE id = ?1",
                    params![&cid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(j) => Ok(Some(serde_json::from_str(&j)?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>> {
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT context_json FROM composable_contexts")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row.map_err(sqlite_err)?;
                out.push(serde_json::from_str::<ComposableContext>(&raw)?);
            }
            out.sort_by(|a, b| {
                a.kind
                    .cmp(&b.kind)
                    .then_with(|| b.priority.cmp(&a.priority))
                    .then_with(|| a.id.cmp(&b.id))
            });
            Ok(out)
        })
        .await
    }

    async fn delete_composable_context(&self, context_id: &str) -> Result<bool> {
        let cid = context_id.to_string();
        self.with_conn(move |conn| {
            let changed = conn
                .execute(
                    "DELETE FROM composable_contexts WHERE id = ?1",
                    params![&cid],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT last_drained_work_id FROM project_watermarks WHERE project_id = ?1",
                params![&pid],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_err)
        })
        .await
    }

    async fn claim_stack_drain(
        &self,
        project: &ProjectId,
        profile: &str,
        signature: &str,
    ) -> Result<bool> {
        let pid = project.to_string();
        let profile = profile.to_owned();
        let signature = signature.to_owned();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            if tx.query_row("SELECT 1 FROM work_items WHERE project_id = ?1 AND status IN ('queued','active')
                    UNION ALL SELECT 1 FROM project_leases WHERE project_id = ?1
                    AND state IN ('active','waiting_for_user','negotiating','fenced') LIMIT 1", params![&pid], |_| Ok(())).optional().map_err(sqlite_err)?.is_some() {
                return Ok(false);
            }
            let raw = tx
                .query_row(
                    "SELECT last_drained_work_id FROM project_watermarks WHERE project_id=?1",
                    params![&pid],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let (value, claimed) = super::claim_signature(raw, &profile, &signature)?;
            tx.execute(
                "INSERT INTO project_watermarks (project_id, last_drained_work_id, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(project_id) DO UPDATE SET
                   last_drained_work_id = excluded.last_drained_work_id,
                   updated_at = excluded.updated_at",
                params![&pid, value, format_ts(&Utc::now())],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(claimed)
        })
        .await
    }

    async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()> {
        let pid = project_id.as_str().to_string();
        let wid = work_item_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO project_watermarks (project_id, last_drained_work_id, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(project_id) DO UPDATE SET
                   last_drained_work_id = excluded.last_drained_work_id,
                   updated_at = excluded.updated_at",
                params![&pid, &wid, format_ts(&Utc::now())],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn append_harness_event(&self, event: NewHarnessEvent) -> Result<HarnessEventRecord> {
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM projects WHERE id = ?1",
                    params![event.project_id.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(event.project_id.to_string()));
            }
            let max_seq: Option<i64> = tx
                .query_row(
                    "SELECT MAX(seq) FROM harness_events WHERE project_id = ?1",
                    params![event.project_id.as_str()],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            let next_seq = (max_seq.unwrap_or(0) + 1) as u64;
            let now = Utc::now();
            tx.execute(
                "INSERT INTO harness_events (
                    project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                    stack_revision, event_type, summary, raw_json, timestamp
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    event.project_id.as_str(),
                    next_seq as i64,
                    &event.thread_id,
                    event.worker_id.as_str(),
                    event.harness_kind.as_str(),
                    &event.lease_id,
                    event.stack_revision as i64,
                    &event.event_type,
                    &event.summary,
                    &event.raw_json,
                    format_ts(&now),
                ],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(HarnessEventRecord {
                seq: next_seq,
                project_id: event.project_id,
                thread_id: event.thread_id,
                worker_id: event.worker_id,
                harness_kind: event.harness_kind,
                lease_id: event.lease_id,
                stack_revision: event.stack_revision,
                event_type: event.event_type,
                summary: event.summary,
                raw_json: event.raw_json,
                timestamp: now,
            })
        })
        .await
    }

    async fn upsert_harness_event(&self, record: &HarnessEventRecord) -> Result<()> {
        let record = record.clone();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO harness_events (
                    project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                    stack_revision, event_type, summary, raw_json, timestamp
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(project_id, seq) DO UPDATE SET
                    thread_id = excluded.thread_id,
                    worker_id = excluded.worker_id,
                    harness_kind = excluded.harness_kind,
                    lease_id = excluded.lease_id,
                    stack_revision = excluded.stack_revision,
                    event_type = excluded.event_type,
                    summary = excluded.summary,
                    raw_json = excluded.raw_json,
                    timestamp = excluded.timestamp",
                params![
                    record.project_id.as_str(),
                    record.seq as i64,
                    &record.thread_id,
                    record.worker_id.as_str(),
                    record.harness_kind.as_str(),
                    &record.lease_id,
                    record.stack_revision as i64,
                    &record.event_type,
                    &record.summary,
                    &record.raw_json,
                    format_ts(&record.timestamp),
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn upsert_harness_events_batch(&self, records: &[HarnessEventRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let records = records.to_vec();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO harness_events (
                            project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                            stack_revision, event_type, summary, raw_json, timestamp
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                         ON CONFLICT(project_id, seq) DO UPDATE SET
                            thread_id = excluded.thread_id,
                            worker_id = excluded.worker_id,
                            harness_kind = excluded.harness_kind,
                            lease_id = excluded.lease_id,
                            stack_revision = excluded.stack_revision,
                            event_type = excluded.event_type,
                            summary = excluded.summary,
                            raw_json = excluded.raw_json,
                            timestamp = excluded.timestamp",
                    )
                    .map_err(sqlite_err)?;
                for record in &records {
                    stmt.execute(params![
                        record.project_id.as_str(),
                        record.seq as i64,
                        &record.thread_id,
                        record.worker_id.as_str(),
                        record.harness_kind.as_str(),
                        &record.lease_id,
                        record.stack_revision as i64,
                        &record.event_type,
                        &record.summary,
                        &record.raw_json,
                        format_ts(&record.timestamp),
                    ])
                    .map_err(sqlite_err)?;
                }
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>> {
        let pid = project_id.as_str().to_string();
        let after = after_seq as i64;
        let cap = limit.max(1) as i64;
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                            stack_revision, event_type, summary, raw_json, timestamp
                     FROM harness_events
                     WHERE project_id = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&pid, after, cap], map_harness_event_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            Ok(out)
        })
        .await
    }

    async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)> {
        let pid = project_id.as_str().to_string();
        let cap = limit.max(1) as i64;
        self.with_conn(move |conn| {
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM harness_events WHERE project_id = ?1",
                    params![&pid],
                    |row| row.get(0),
                )
                .map_err(sqlite_err)?;
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                            stack_revision, event_type, summary, raw_json, timestamp
                     FROM harness_events
                     WHERE project_id = ?1
                     ORDER BY seq DESC
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![&pid, cap], map_harness_event_row)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sqlite_err)??);
            }
            out.reverse();
            Ok((out, total.max(0) as u64))
        })
        .await
    }

    async fn prune_harness_events(&self, max_per_project: usize) -> Result<usize> {
        let keep = max_per_project.max(1) as i64;
        let offset = keep.saturating_sub(1);
        self.with_conn(move |conn| {
            let mut pid_stmt = conn
                .prepare("SELECT DISTINCT project_id FROM harness_events")
                .map_err(sqlite_err)?;
            let pids: Vec<String> = pid_stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(sqlite_err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(sqlite_err)?;
            drop(pid_stmt);

            let mut total_deleted = 0usize;
            for pid in pids {
                let deleted = conn
                    .execute(
                        "DELETE FROM harness_events
                         WHERE project_id = ?1
                           AND seq < (
                             SELECT seq FROM harness_events
                             WHERE project_id = ?1
                             ORDER BY seq DESC
                             LIMIT 1 OFFSET ?2
                           )",
                        params![&pid, offset],
                    )
                    .map_err(sqlite_err)?;
                total_deleted += deleted;
            }
            Ok(total_deleted)
        })
        .await
    }

    async fn prune_closed_leases(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        max_keep_per_project: usize,
    ) -> Result<usize> {
        let cutoff = format_ts(&older_than);
        let keep = max_keep_per_project.max(1) as i64;
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let mut deleted = tx
                .execute(
                    "DELETE FROM project_leases
                     WHERE state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                       AND updated_at < ?1",
                    params![&cutoff],
                )
                .map_err(sqlite_err)?;
            let pids: Vec<String> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT DISTINCT project_id FROM project_leases
                         WHERE state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(sqlite_err)?);
                }
                out
            };
            for pid in pids {
                deleted += tx
                    .execute(
                        "DELETE FROM project_leases
                         WHERE project_id = ?1
                           AND state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                           AND lease_id NOT IN (
                               SELECT lease_id FROM project_leases
                               WHERE project_id = ?1
                                 AND state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                               ORDER BY updated_at DESC
                               LIMIT ?2
                           )",
                        params![&pid, keep],
                    )
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(deleted)
        })
        .await
    }

    async fn prune_purged_artifacts(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        let cutoff = format_ts(&older_than);
        self.with_conn(move |conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM project_artifacts
                     WHERE purged_at IS NOT NULL AND purged_at < ?1",
                    params![&cutoff],
                )
                .map_err(sqlite_err)?;
            Ok(deleted)
        })
        .await
    }

    async fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        let pragma = if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE);"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE);"
        };
        self.with_conn(move |conn| {
            conn.execute_batch(pragma).map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn enqueue_work(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem> {
        let pid = project_id.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let default_agent: Option<String> = tx
                .query_row(
                    "SELECT default_agent FROM projects WHERE id = ?1",
                    params![pid.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let default_agent =
                default_agent.ok_or_else(|| ProjectError::ProjectNotFound(pid.to_string()))?;

            let current: Option<i64> = tx
                .query_row(
                    "SELECT next_seq FROM work_item_counters WHERE project_id = ?1",
                    params![pid.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let seq = current.unwrap_or(1) as u64;
            tx.execute(
                "INSERT INTO work_item_counters (project_id, next_seq) VALUES (?1, ?2)
                 ON CONFLICT(project_id) DO UPDATE SET next_seq = excluded.next_seq",
                params![pid.as_str(), (seq + 1) as i64],
            )
            .map_err(sqlite_err)?;

            let now = Utc::now();
            let now_str = format_ts(&now);
            let origin = input
                .origin
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "user".to_string());
            let creation_reason = input.creation_reason.clone().or_else(|| {
                if origin == "user" {
                    Some("Created from user request".to_string())
                } else {
                    Some(format!("Created by {origin}"))
                }
            });
            let agent_name = input.agent_name.unwrap_or(default_agent);
            let delivery_kind = input
                .delivery_kind
                .unwrap_or_else(|| infer_work_delivery_kind(&agent_name, &input.title, &input.prompt));
            let mut item = WorkItem {
                id: WorkItemId::from_seq(seq),
                project_id: pid.clone(),
                title: input.title,
                prompt: input.prompt,
                status: WorkItemStatus::Queued,
                priority: input.priority,
                agent_name,
                origin: origin.clone(),
                required_harness: input.required_harness,
                required_model: input.required_model,
                source_message_ids: input.source_message_ids,
                steering_notes: Vec::new(),
                progress_note: None,
                result_summary: None,
                original_request: input.original_request,
                creation_reason: creation_reason.clone(),
                depends_on: input.depends_on,
                assigned_machine: None,
                assigned_thread_id: None,
                files_modified: Vec::new(),
                verification_evidence: Vec::new(),
                lifecycle_history: Vec::new(),
                review_status: WorkReviewStatus::NotReady,
                reopen_count: 0,
                last_reopen_reason: None,
                delivery_kind,
                created_at: now,
                updated_at: now,
            };
            if !item.depends_on.is_empty() {
                super::validate_dependencies(&list_work_items_sync(&tx, item.project_id.as_str())?, &item.id, &item.depends_on)?;
            }
            item.push_lifecycle(
                "created",
                origin,
                format!("Queued '{}' (priority {})", item.title, item.priority),
                creation_reason,
            );

            let src_json = serde_json::to_string(&item.source_message_ids)?;
            let steer_json = serde_json::to_string(&item.steering_notes)?;
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(&item))?;

            tx.execute(
                "INSERT INTO work_items (
                    project_id, id, seq, title, prompt, status, priority, agent_name,
                    source_message_ids_json, steering_notes_json, progress_note, result_summary,
                    created_at, updated_at, origin, required_harness, required_model, metadata_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    item.project_id.as_str(),
                    item.id.as_str(),
                    seq as i64,
                    &item.title,
                    &item.prompt,
                    item.status.as_str(),
                    item.priority,
                    &item.agent_name,
                    src_json,
                    steer_json,
                    &item.progress_note,
                    &item.result_summary,
                    &now_str,
                    &now_str,
                    &item.origin,
                    &item.required_harness,
                    &item.required_model,
                    metadata_json,
                ],
            )
            .map_err(sqlite_err)?;

            tx.execute(
                "UPDATE projects SET stack_revision = stack_revision + 1, last_active_at = ?2, updated_at = ?2 WHERE id = ?1",
                params![pid.as_str(), &now_str],
            )
            .map_err(sqlite_err)?;

            tx.commit().map_err(sqlite_err)?;
            Ok(item)
        })
        .await
    }

    async fn activate_next_work(&self, project_id: &ProjectId) -> Result<Option<WorkItem>> {
        let pid = project_id.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM projects WHERE id = ?1",
                    params![pid.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(pid.to_string()));
            }

            // Enforce max-1 active work item per project inside the transaction.
            if tx.query_row("SELECT 1 FROM project_leases WHERE project_id = ?1 AND state IN ('active','waiting_for_user','negotiating','fenced') AND (state='fenced' OR access='read_write') LIMIT 1", params![pid.as_str()], |_| Ok(())).optional().map_err(sqlite_err)?.is_some() {
                return Ok(None);
            }
            let active_count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM work_items WHERE project_id = ?1 AND status = 'active'",
                    params![pid.as_str()],
                    |row| row.get(0),
                )
                .map_err(sqlite_err)?;
            if active_count > 0 {
                return Ok(None);
            }

            let mut queued_stmt = tx
                .prepare(
                    "SELECT project_id, id, title, prompt, status, priority, agent_name,
                            source_message_ids_json, steering_notes_json, progress_note,
                            result_summary, created_at, updated_at, origin,
                            required_harness, required_model, metadata_json
                     FROM work_items
                     WHERE project_id = ?1 AND status = 'queued'
                     ORDER BY priority DESC, seq ASC",
                )
                .map_err(sqlite_err)?;
            let queued_rows = queued_stmt
                .query_map(params![pid.as_str()], map_work_item_row)
                .map_err(sqlite_err)?;
            let mut queued_items = Vec::new();
            for row in queued_rows {
                queued_items.push(row.map_err(sqlite_err)??);
            }
            drop(queued_stmt);

            let mut completed_stmt = tx
                .prepare(
                    "SELECT id FROM work_items
                     WHERE project_id = ?1 AND status = 'completed'",
                )
                .map_err(sqlite_err)?;
            let completed_ids: std::collections::HashSet<String> = completed_stmt
                .query_map(params![pid.as_str()], |row| row.get::<_, String>(0))
                .map_err(sqlite_err)?
                .filter_map(|r| r.ok())
                .collect();
            drop(completed_stmt);

            let Some(mut item) = queued_items.into_iter().find(|cand| {
                cand.depends_on
                    .iter()
                    .all(|dep| completed_ids.contains(dep.as_str()))
            }) else {
                return Ok(None);
            };
            let wi_id = item.id.as_str().to_string();
            let now_str = format_ts(&Utc::now());
            item.status = WorkItemStatus::Active;
            item.updated_at = Utc::now();
            item.push_lifecycle("activated", "scheduler", "Claimed as active work item", None);
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(&item))?;
            tx.execute(
                "UPDATE work_items SET status = 'active', updated_at = ?3, metadata_json = ?4
                 WHERE project_id = ?1 AND id = ?2",
                params![pid.as_str(), &wi_id, &now_str, metadata_json],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "UPDATE projects SET stack_revision = stack_revision + 1, last_active_at = ?2, updated_at = ?2 WHERE id = ?1",
                params![pid.as_str(), &now_str],
            )
            .map_err(sqlite_err)?;

            tx.commit().map_err(sqlite_err)?;
            Ok(Some(item))
        })
        .await
    }

    async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>> {
        let pid = project_id.as_str().to_string();
        let wid = id.as_str().to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, id, title, prompt, status, priority, agent_name,
                            source_message_ids_json, steering_notes_json, progress_note,
                            result_summary, created_at, updated_at, origin,
                            required_harness, required_model, metadata_json
                     FROM work_items WHERE project_id = ?1 AND id = ?2",
                )
                .map_err(sqlite_err)?;
            stmt.query_row(params![pid, wid], map_work_item_row)
                .optional()
                .map_err(sqlite_err)?
                .transpose()
        })
        .await
    }

    async fn update_work_item(&self, item: &WorkItem) -> Result<()> {
        let before = self
            .get_work_item(&item.project_id, &item.id)
            .await?
            .ok_or_else(|| ProjectError::WorkItemNotFound {
                project_id: item.project_id.to_string(),
                work_item_id: item.id.to_string(),
            })?;
        if before.status.is_terminal() && before.status != item.status {
            return Err(ProjectError::InvalidTransition(
                "use reopen for terminal work".into(),
            ));
        }
        self.compare_and_update_work(&[(before, item.clone())], None)
            .await
    }

    async fn compare_and_update_work(
        &self,
        changes: &[(WorkItem, WorkItem)],
        replacement: Option<&WorkItemId>,
    ) -> Result<()> {
        let Some((first, _)) = changes.first() else {
            return Ok(());
        };
        let pid = first.project_id.clone();
        let changes = changes.to_vec();
        let replacement = replacement.cloned();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            if let Some(rep) = replacement.as_ref() {
                super::validate_remap(&list_work_items_sync(&tx, pid.as_str())?, &changes, rep)?;
            }
            let leases = {
                let mut stmt = tx.prepare("SELECT state, access, claimed_work_ids_json FROM project_leases WHERE project_id = ?1 AND state IN ('active','negotiating','waiting_for_user','fenced')").map_err(sqlite_err)?;
                stmt.query_map(params![pid.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                    .map_err(sqlite_err)?.collect::<std::result::Result<Vec<_>, _>>().map_err(sqlite_err)?
            };
            for (before, item) in &changes {
                for (state, access, claims) in &leases {
                    super::validate_claim(before, item, state, access, claims)?;
                }
                if before.project_id != pid || item.project_id != pid || before.id != item.id {
                    return Err(ProjectError::InvalidInput("mismatched work update".into()));
                }
                if before.status == WorkItemStatus::Queued && item.status == WorkItemStatus::Active
                    && !item.depends_on.is_empty()
                {
                    super::validate_activation(&list_work_items_sync(&tx, pid.as_str())?, item)?;
                }
                if before.depends_on != item.depends_on && replacement.is_none() {
                    super::validate_dependencies(&list_work_items_sync(&tx, item.project_id.as_str())?, &item.id, &item.depends_on)?;
                }
                let src_json = serde_json::to_string(&item.source_message_ids)?;
                let steer_json = serde_json::to_string(&item.steering_notes)?;
                let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(&item))?;
                let changed = tx
                    .execute(
                        "UPDATE work_items
                         SET title = ?3,
                             prompt = ?4,
                             status = ?5,
                             priority = ?6,
                             agent_name = ?7,
                             source_message_ids_json = ?8,
                             steering_notes_json = ?9,
                             progress_note = ?10,
                             result_summary = ?11,
                             updated_at = ?12,
                             required_harness = ?13,
                             required_model = ?14,
                             metadata_json = ?15
                         WHERE project_id = ?1 AND id = ?2 AND status = ?16 AND updated_at = ?17",
                        params![
                            item.project_id.as_str(),
                            item.id.as_str(),
                            &item.title,
                            &item.prompt,
                            item.status.as_str(),
                            item.priority,
                            &item.agent_name,
                            src_json,
                            steer_json,
                            &item.progress_note,
                            &item.result_summary,
                            format_ts(&item.updated_at),
                            &item.required_harness,
                            &item.required_model,
                            metadata_json,
                            before.status.as_str(),
                            format_ts(&before.updated_at),
                        ],
                    )
                    .map_err(sqlite_err)?;
                if changed == 0 {
                    return Err(ProjectError::InvalidTransition(format!("work item {} changed concurrently", item.id)));
                }
            }
            tx.execute(
                "UPDATE projects SET stack_revision = stack_revision + 1, updated_at = ?2 WHERE id = ?1",
                params![pid.as_str(), format_ts(&Utc::now())],
            )
            .map_err(sqlite_err)?;
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn settle_work_for_lease(
        &self,
        project_id: &ProjectId,
        lease_id: &str,
        expected_thread_id: Option<&str>,
        work_ids: &[WorkItemId],
        target_status: WorkItemStatus,
        note: Option<&str>,
        release_state: Option<LeaseState>,
    ) -> Result<(Vec<WorkItem>, StackLease)> {
        let mut seen = std::collections::HashSet::new();
        let unique: Vec<_> = work_ids
            .iter()
            .filter(|id| seen.insert(*id))
            .cloned()
            .collect();
        let work_ids = unique.as_slice();
        if !matches!(
            target_status,
            WorkItemStatus::Completed | WorkItemStatus::Failed
        ) {
            return Err(ProjectError::InvalidTransition(format!(
                "settle_work_for_lease only accepts terminal Completed/Failed status, got '{}'",
                target_status.as_str()
            )));
        }
        if let Some(rel) = release_state
            && rel.is_open()
        {
            return Err(ProjectError::InvalidTransition(format!(
                "settle_work_for_lease release_state must be closed, got '{}'",
                rel.as_str()
            )));
        }
        let pid = project_id.clone();
        let lease_id = lease_id.to_string();
        let expected_tid = expected_thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let work_ids = work_ids.to_vec();
        let note = note.map(str::to_string);
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM projects WHERE id = ?1",
                    params![pid.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(pid.to_string()));
            }

            let mut lease: StackLease = tx
                .query_row(
                    "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                            claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                            role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                            created_at, updated_at
                     FROM project_leases
                     WHERE project_id = ?1 AND lease_id = ?2",
                    params![pid.as_str(), &lease_id],
                    map_lease_row,
                )
                .optional()
                .map_err(sqlite_err)?
                .transpose()?
                .ok_or_else(|| {
                    ProjectError::InvalidTransition(format!(
                        "lease '{lease_id}' not found on project '{pid}'"
                    ))
                })?;

            if !lease.state.is_open() || lease.state.is_fenced() {
                return Err(ProjectError::InvalidTransition(format!(
                    "lease '{}' is no longer open (state={})",
                    lease.lease_id,
                    lease.state.as_str()
                )));
            }
            if let Some(ref tid) = expected_tid
                && !lease.thread_id.is_empty()
                && lease.thread_id != *tid
            {
                return Err(ProjectError::InvalidTransition(format!(
                    "lease '{}' is bound to thread '{}', not '{tid}'",
                    lease.lease_id, lease.thread_id
                )));
            }

            // Check no conflicting active ReadWrite lease claims any target work item.
            if !work_ids.is_empty() {
                if lease.access.is_read_only() {
                    return Err(ProjectError::InvalidTransition(format!(
                        "read-only lease '{}' cannot settle work item(s) to '{}'",
                        lease.lease_id,
                        target_status.as_str()
                    )));
                }
                for wid in &work_ids {
                    if !lease.claimed_work_ids.is_empty() && !lease.claimed_work_ids.contains(wid) {
                        return Err(ProjectError::InvalidTransition(format!(
                            "work item '{wid}' is not claimed by lease '{}'",
                            lease.lease_id
                        )));
                    }
                }
                let mut other_stmt = tx
                    .prepare(
                        "SELECT lease_id, worker_id, harness_kind, claimed_work_ids_json, access, state
                         FROM project_leases
                         WHERE project_id = ?1
                           AND lease_id != ?2
                           AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                    )
                    .map_err(sqlite_err)?;
                let other_rows = other_stmt
                    .query_map(params![pid.as_str(), &lease.lease_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    })
                    .map_err(sqlite_err)?;
                for row in other_rows {
                    let (other_id, other_wid, other_hk, other_claimed_json, other_access, state) =
                        row.map_err(sqlite_err)?;
                    let fenced = state == "fenced";
                    if !fenced && other_access != "read_write" {
                        continue;
                    }
                    let other_claimed: Vec<WorkItemId> =
                        serde_json::from_str(&other_claimed_json)?;
                    for wid in &work_ids {
                        if other_claimed.contains(wid) || (fenced && (other_claimed.is_empty() || (other_wid == lease.worker_id.as_str() && other_hk == lease.harness_kind.as_str()))) {
                            return Err(ProjectError::InvalidTransition(format!(
                                "work item '{wid}' is currently claimed by active ReadWrite lease '{other_id}' ({other_hk}@{other_wid})"
                            )));
                        }
                    }
                }
            }

            let check_tid = expected_tid.as_deref().or_else(|| {
                if lease.thread_id.is_empty() {
                    None
                } else {
                    Some(lease.thread_id.as_str())
                }
            });

            // Load and validate every target work item BEFORE mutating.
            let mut items_to_update = Vec::with_capacity(work_ids.len());
            for wid in &work_ids {
                let item = tx
                    .query_row(
                        "SELECT project_id, id, title, prompt, status, priority, agent_name,
                                source_message_ids_json, steering_notes_json, progress_note,
                                result_summary, created_at, updated_at, origin,
                                required_harness, required_model, metadata_json
                         FROM work_items WHERE project_id = ?1 AND id = ?2",
                        params![pid.as_str(), wid.as_str()],
                        map_work_item_row,
                    )
                    .optional()
                    .map_err(sqlite_err)?
                    .transpose()?
                    .ok_or_else(|| ProjectError::WorkItemNotFound {
                        project_id: pid.to_string(),
                        work_item_id: wid.to_string(),
                    })?;
                if !item.status.is_open() {
                    return Err(ProjectError::InvalidTransition(format!(
                        "work item '{wid}' is already terminal ('{}') and cannot be settled to '{}'",
                        item.status.as_str(),
                        target_status.as_str()
                    )));
                }
                if let Some(tid) = check_tid
                    && let Some(ref assigned) = item.assigned_thread_id
                    && !assigned.trim().is_empty()
                    && assigned != tid
                {
                    return Err(ProjectError::InvalidTransition(format!(
                        "work item '{wid}' is currently assigned to thread '{assigned}', not '{tid}'"
                    )));
                }
                items_to_update.push(item);
            }

            // All fencing checks passed; apply mutations atomically inside the transaction.
            let now = Utc::now();
            let now_str = format_ts(&now);
            for item in &mut items_to_update {
                item.status = target_status;
                item.updated_at = now;
                match target_status {
                    WorkItemStatus::Completed => {
                        let summary = note
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| "Completed by builder thread".to_string());
                        item.result_summary = Some(summary.clone());
                        item.review_status = WorkReviewStatus::PendingReview;
                        item.push_lifecycle("completed", "project_manager", summary, None);
                    }
                    WorkItemStatus::Failed => {
                        item.record_failure("project_manager", note.as_deref());
                    }
                    _ => {}
                }
                let src_json = serde_json::to_string(&item.source_message_ids)?;
                let steer_json = serde_json::to_string(&item.steering_notes)?;
                let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(item))?;
                tx.execute(
                    "UPDATE work_items
                     SET title = ?3,
                         prompt = ?4,
                         status = ?5,
                         priority = ?6,
                         agent_name = ?7,
                         source_message_ids_json = ?8,
                         steering_notes_json = ?9,
                         progress_note = ?10,
                         result_summary = ?11,
                         updated_at = ?12,
                         required_harness = ?13,
                         required_model = ?14,
                         metadata_json = ?15
                     WHERE project_id = ?1 AND id = ?2",
                    params![
                        item.project_id.as_str(),
                        item.id.as_str(),
                        &item.title,
                        &item.prompt,
                        item.status.as_str(),
                        item.priority,
                        &item.agent_name,
                        src_json,
                        steer_json,
                        &item.progress_note,
                        &item.result_summary,
                        &now_str,
                        &item.required_harness,
                        &item.required_model,
                        metadata_json,
                    ],
                )
                .map_err(sqlite_err)?;
            }

            if release_state.is_some() || !work_ids.is_empty() {
                if let Some(rel) = release_state {
                    lease.state = rel;
                } else {
                    lease.claimed_work_ids.retain(|id| !work_ids.contains(id));
                }
                lease.updated_at = now;
                let claims = serde_json::to_string(&lease.claimed_work_ids)?;
                tx.execute(
                    "UPDATE project_leases SET state = ?3, updated_at = ?4, claimed_work_ids_json = ?5
                     WHERE project_id = ?1 AND lease_id = ?2",
                    params![pid.as_str(), &lease.lease_id, lease.state.as_str(), &now_str, claims],
                ).map_err(sqlite_err)?;
            }

            if !items_to_update.is_empty() {
                tx.execute(
                    "UPDATE projects
                     SET stack_revision = stack_revision + 1,
                         last_active_at = ?2,
                         updated_at = ?2
                     WHERE id = ?1",
                    params![pid.as_str(), &now_str],
                )
                .map_err(sqlite_err)?;
            } else {
                tx.execute(
                    "UPDATE projects
                     SET last_active_at = ?2,
                         updated_at = ?2
                     WHERE id = ?1",
                    params![pid.as_str(), &now_str],
                )
                .map_err(sqlite_err)?;
            }

            tx.commit().map_err(sqlite_err)?;
            Ok((items_to_update, lease))
        })
        .await
    }

    async fn upsert_work_item(&self, item: &WorkItem) -> Result<()> {
        let item = item.clone();
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            let seq = item
                .id
                .as_str()
                .strip_prefix("wi-")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(1);
            let current_next: Option<i64> = tx
                .query_row(
                    "SELECT next_seq FROM work_item_counters WHERE project_id = ?1",
                    params![item.project_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            let next_seq = (current_next.unwrap_or(1) as u64).max(seq + 1);
            tx.execute(
                "INSERT INTO work_item_counters (project_id, next_seq) VALUES (?1, ?2)
                 ON CONFLICT(project_id) DO UPDATE SET next_seq = MAX(work_item_counters.next_seq, excluded.next_seq)",
                params![item.project_id.as_str(), next_seq as i64],
            )
            .map_err(sqlite_err)?;

            let src_json = serde_json::to_string(&item.source_message_ids)?;
            let steer_json = serde_json::to_string(&item.steering_notes)?;
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(&item))?;
            tx.execute(
                "INSERT INTO work_items (
                    project_id, id, seq, title, prompt, status, priority, agent_name,
                    source_message_ids_json, steering_notes_json, progress_note, result_summary,
                    created_at, updated_at, origin, required_harness, required_model, metadata_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(project_id, id) DO UPDATE SET
                    title = excluded.title,
                    prompt = excluded.prompt,
                    status = excluded.status,
                    priority = excluded.priority,
                    agent_name = excluded.agent_name,
                    source_message_ids_json = excluded.source_message_ids_json,
                    steering_notes_json = excluded.steering_notes_json,
                    progress_note = excluded.progress_note,
                    result_summary = excluded.result_summary,
                    updated_at = excluded.updated_at,
                    origin = excluded.origin,
                    required_harness = excluded.required_harness,
                    required_model = excluded.required_model,
                    metadata_json = excluded.metadata_json",
                params![
                    item.project_id.as_str(),
                    item.id.as_str(),
                    seq as i64,
                    &item.title,
                    &item.prompt,
                    item.status.as_str(),
                    item.priority,
                    &item.agent_name,
                    src_json,
                    steer_json,
                    &item.progress_note,
                    &item.result_summary,
                    format_ts(&item.created_at),
                    format_ts(&item.updated_at),
                    &item.origin,
                    &item.required_harness,
                    &item.required_model,
                    metadata_json,
                ],
            )
            .map_err(sqlite_err)?;

            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| list_work_items_sync(conn, &pid))
            .await
    }

    async fn project_stack(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<ProjectStack> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            if get_project_sync(conn, &pid)?.is_none() {
                return Err(ProjectError::ProjectNotFound(pid));
            }
            let items = list_work_items_sync(conn, &pid)?;
            Ok(build_stack(items, recent_terminal_limit))
        })
        .await
    }

    async fn project_snapshot(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<Option<ProjectSnapshot>> {
        let pid = project_id.as_str().to_string();
        self.with_conn(move |conn| {
            let Some(project) = get_project_sync(conn, &pid)? else {
                return Ok(None);
            };
            let items = list_work_items_sync(conn, &pid)?;
            Ok(Some(ProjectSnapshot {
                project,
                stack: build_stack(items, recent_terminal_limit),
            }))
        })
        .await
    }

    async fn global_context(&self, recent_terminal_limit: usize) -> Result<GlobalProjectContext> {
        self.with_conn(move |conn| {
            let projects = list_projects_sync(conn)?;
            let mut snapshots = Vec::with_capacity(projects.len());
            for project in projects {
                let items = list_work_items_sync(conn, project.id.as_str())?;
                snapshots.push(ProjectSnapshot {
                    project,
                    stack: build_stack(items, recent_terminal_limit),
                });
            }
            Ok(GlobalProjectContext {
                projects: snapshots,
                nodes: Vec::new(),
                quota_summary: None,
            })
        })
        .await
    }

    async fn upsert_artifact(&self, artifact: &ProjectArtifact) -> Result<()> {
        let artifact = artifact.clone();
        self.with_conn(move |conn| {
            let json = serde_json::to_string(&artifact)?;
            let purged_str = artifact.purged_at.as_ref().map(format_ts);
            let viewed_str = artifact.viewed_at.as_ref().map(format_ts);
            conn.execute(
                r#"
                INSERT INTO project_artifacts (project_id, artifact_id, artifact_json, created_at, updated_at, purged_at, viewed_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(project_id, artifact_id) DO UPDATE SET
                    artifact_json = excluded.artifact_json,
                    updated_at = excluded.updated_at,
                    purged_at = excluded.purged_at,
                    viewed_at = excluded.viewed_at
                "#,
                params![
                    artifact.project_id.as_str(),
                    artifact.id.as_str(),
                    json,
                    format_ts(&artifact.created_at),
                    format_ts(&artifact.updated_at),
                    purged_str,
                    viewed_str,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn get_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<ProjectArtifact>> {
        let pid = project_id.as_str().to_string();
        let aid = artifact_id.to_string();
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT artifact_json FROM project_artifacts WHERE project_id = ?1 AND artifact_id = ?2",
                    params![pid, aid],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_err)?;
            match raw {
                Some(s) => Ok(Some(serde_json::from_str::<ProjectArtifact>(&s)?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_artifacts(
        &self,
        project_id: Option<&ProjectId>,
        include_purged: bool,
        limit: usize,
    ) -> Result<Vec<ProjectArtifact>> {
        let pid_opt = project_id.map(|p| p.as_str().to_string());
        let sql_limit: i64 = if limit > 0 { limit as i64 } else { -1 };
        self.with_conn(move |conn| {
            let mut rows_out: Vec<ProjectArtifact> = Vec::new();
            let purged_clause = if include_purged {
                "1 = 1"
            } else {
                "purged_at IS NULL"
            };
            if let Some(pid) = pid_opt {
                let sql = format!(
                    "SELECT artifact_json FROM project_artifacts
                     WHERE project_id = ?1 AND {purged_clause}
                     ORDER BY created_at DESC, artifact_id ASC
                     LIMIT ?2"
                );
                let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
                let iter = stmt
                    .query_map(params![pid, sql_limit], |row| row.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for item in iter {
                    let raw = item.map_err(sqlite_err)?;
                    if let Ok(art) = serde_json::from_str::<ProjectArtifact>(&raw)
                        && (include_purged || !art.is_purged())
                    {
                        rows_out.push(art);
                    }
                }
            } else {
                let sql = format!(
                    "SELECT artifact_json FROM project_artifacts
                     WHERE {purged_clause}
                     ORDER BY created_at DESC, artifact_id ASC
                     LIMIT ?1"
                );
                let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
                let iter = stmt
                    .query_map(params![sql_limit], |row| row.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for item in iter {
                    let raw = item.map_err(sqlite_err)?;
                    if let Ok(art) = serde_json::from_str::<ProjectArtifact>(&raw)
                        && (include_purged || !art.is_purged())
                    {
                        rows_out.push(art);
                    }
                }
            }
            Ok(rows_out)
        })
        .await
    }

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<bool> {
        let pid = project_id.as_str().to_string();
        let aid = artifact_id.to_string();
        self.with_conn(move |conn| {
            let changed = conn
                .execute(
                    "DELETE FROM project_artifacts WHERE project_id = ?1 AND artifact_id = ?2",
                    params![pid, aid],
                )
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn clear_all(&self) -> Result<()> {
        self.with_conn(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_err)?;
            for table in [
                "projects",
                "project_leases",
                "project_agent_profiles",
                "harness_events",
                "project_threads",
                "work_item_counters",
                "work_items",
                "scheduled_tasks",
                "composable_contexts",
                "project_watermarks",
                "project_artifacts",
            ] {
                tx.execute(&format!("DELETE FROM {table}"), [])
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }
}

fn get_project_sync(conn: &Connection, project_id: &str) -> Result<Option<Project>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at
             FROM projects WHERE id = ?1",
        )
        .map_err(sqlite_err)?;
    stmt.query_row(params![project_id], map_project_row)
        .optional()
        .map_err(sqlite_err)?
        .transpose()
}

fn list_projects_sync(conn: &Connection) -> Result<Vec<Project>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at
             FROM projects ORDER BY last_active_at DESC, id ASC",
        )
        .map_err(sqlite_err)?;
    let rows = stmt.query_map([], map_project_row).map_err(sqlite_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sqlite_err)??);
    }
    Ok(out)
}

fn list_work_items_sync(conn: &Connection, project_id: &str) -> Result<Vec<WorkItem>> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, id, title, prompt, status, priority, agent_name,
                    source_message_ids_json, steering_notes_json, progress_note,
                    result_summary, created_at, updated_at, origin,
                    required_harness, required_model, metadata_json
             FROM work_items
             WHERE project_id = ?1
             ORDER BY
               CASE status
                 WHEN 'active' THEN 0
                 WHEN 'queued' THEN 1
                 ELSE 2
               END,
               CASE WHEN status IN ('active', 'queued') THEN -priority ELSE 0 END ASC,
               CASE WHEN status IN ('active', 'queued') THEN seq ELSE 0 END ASC,
               CASE WHEN status NOT IN ('active', 'queued') THEN updated_at ELSE '' END DESC,
               seq DESC",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![project_id], map_work_item_row)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sqlite_err)??);
    }
    Ok(out)
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Project>> {
    let id: String = row.get(0)?;
    let name: String = row.get(1)?;
    let aliases_json: String = row.get(2)?;
    let summary: String = row.get(3)?;
    let repo_path: Option<String> = row.get(4)?;
    let properties_json: String = row.get(5)?;
    let stack_revision: i64 = row.get(6)?;
    let default_agent: String = row.get(7)?;
    let created_at: String = row.get(8)?;
    let updated_at: String = row.get(9)?;
    let last_active_at: String = row.get(10)?;

    Ok((|| -> Result<Project> {
        let mut properties: ProjectProperties = if properties_json.trim().is_empty() {
            ProjectProperties::default()
        } else {
            serde_json::from_str(&properties_json).map_err(|e| {
                ProjectError::Store(format!("corrupt properties_json for project '{id}': {e}"))
            })?
        };
        if properties.git_repo.is_missing()
            && let Some(ref p) = repo_path
            && !p.trim().is_empty()
        {
            properties.git_repo = PropertyState::Acquired(WorkspaceBinding::local(p.clone()));
        }
        Ok(Project {
            id: ProjectId::new(id),
            name,
            aliases: serde_json::from_str(&aliases_json)?,
            summary,
            repo_path: repo_path.map(PathBuf::from),
            properties,
            stack_revision: stack_revision.max(0) as u64,
            default_agent,
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
            last_active_at: parse_ts(&last_active_at)?,
        })
    })())
}

fn map_lease_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StackLease>> {
    let project_id: String = row.get(0)?;
    let lease_id: String = row.get(1)?;
    let thread_id: String = row.get(2)?;
    let worker_id: String = row.get(3)?;
    let harness_kind: String = row.get(4)?;
    let stack_revision: i64 = row.get(5)?;
    let claimed_json: String = row.get(6)?;
    let state: String = row.get(7)?;
    let negotiation_round: i64 = row.get(8)?;
    let baseline_git_head: Option<String> = row.get(9)?;
    let note: Option<String> = row.get(10)?;
    let role: Option<String> = row.get(11)?;
    let owned_paths_json: String = row.get(12)?;
    let worktree_path: Option<String> = row.get(13)?;
    let access: String = row.get(14)?;
    let skills_json: String = row.get(15)?;
    let context_policy: String = row.get(16)?;
    let created_at: String = row.get(17)?;
    let updated_at: String = row.get(18)?;

    Ok((|| -> Result<StackLease> {
        Ok(StackLease {
            lease_id,
            project_id: ProjectId::new(project_id),
            thread_id,
            worker_id: WorkerId::new(worker_id),
            harness_kind: HarnessKind::parse_loose(&harness_kind).unwrap_or_default(),
            stack_revision: stack_revision.max(0) as u64,
            claimed_work_ids: serde_json::from_str(&claimed_json).unwrap_or_default(),
            state: LeaseState::parse_loose(&state).unwrap_or_default(),
            negotiation_round: negotiation_round.clamp(0, 255) as u8,
            baseline_git_head,
            note,
            role,
            owned_paths: serde_json::from_str(&owned_paths_json).unwrap_or_default(),
            worktree_path,
            access: LeaseAccess::parse_loose(&access).unwrap_or_default(),
            skills: serde_json::from_str(&skills_json).unwrap_or_default(),
            context_policy: ContextPolicy::parse_loose(&context_policy).unwrap_or_default(),
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
        })
    })())
}

fn map_harness_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<HarnessEventRecord>> {
    let project_id: String = row.get(0)?;
    let seq: i64 = row.get(1)?;
    let thread_id: String = row.get(2)?;
    let worker_id: String = row.get(3)?;
    let harness_kind: String = row.get(4)?;
    let lease_id: Option<String> = row.get(5)?;
    let stack_revision: i64 = row.get(6)?;
    let event_type: String = row.get(7)?;
    let summary: String = row.get(8)?;
    let raw_json: String = row.get(9)?;
    let timestamp: String = row.get(10)?;

    Ok((|| -> Result<HarnessEventRecord> {
        Ok(HarnessEventRecord {
            seq: seq.max(0) as u64,
            project_id: ProjectId::new(project_id),
            thread_id,
            worker_id: WorkerId::new(worker_id),
            harness_kind: HarnessKind::parse_loose(&harness_kind).unwrap_or_default(),
            lease_id,
            stack_revision: stack_revision.max(0) as u64,
            event_type,
            summary,
            raw_json,
            timestamp: parse_ts(&timestamp)?,
        })
    })())
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TrackedThread>> {
    let project_id: String = row.get(0)?;
    let thread_id: String = row.get(1)?;
    let worker_id: String = row.get(2)?;
    let harness_kind: String = row.get(3)?;
    let session_ref: String = row.get(4)?;
    let model: String = row.get(5)?;
    let requested_model: Option<String> = row.get(6)?;
    let effective_permissions_json: Option<String> = row.get(7)?;
    let ownership: String = row.get(8)?;
    let status: String = row.get(9)?;
    let active_tool: Option<String> = row.get(10)?;
    let active_turn_id: Option<String> = row.get(11)?;
    let provider_backoff_json: Option<String> = row.get(12)?;
    let paired_state_json: Option<String> = row.get(13)?;
    let cursor: i64 = row.get(14)?;
    let rolling_summary: String = row.get(15)?;
    let active_work_ids_json: String = row.get(16)?;
    let updated_at: String = row.get(17)?;

    Ok((|| -> Result<TrackedThread> {
        let effective_permissions = effective_permissions_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let provider_backoff = provider_backoff_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let paired_state = paired_state_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        Ok(TrackedThread {
            thread_id,
            project_id: ProjectId::new(project_id),
            worker_id: WorkerId::new(worker_id),
            harness_kind: HarnessKind::parse_loose(&harness_kind).unwrap_or_default(),
            session_ref,
            model,
            requested_model,
            effective_permissions,
            ownership: if ownership == "external" {
                ThreadOwnership::External
            } else {
                ThreadOwnership::Managed
            },
            status: match status.as_str() {
                "idle" => ThreadStatus::Idle,
                "busy" => ThreadStatus::Busy,
                "waiting" => ThreadStatus::Waiting,
                "error" => ThreadStatus::Error,
                "external" => ThreadStatus::External,
                _ => ThreadStatus::Unbound,
            },
            active_tool,
            active_turn_id,
            provider_backoff,
            paired_state,
            cursor: cursor.max(0) as u64,
            rolling_summary,
            active_work_ids: serde_json::from_str(&active_work_ids_json).unwrap_or_default(),
            updated_at: parse_ts(&updated_at)?,
        })
    })())
}

fn map_work_item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<WorkItem>> {
    let project_id: String = row.get(0)?;
    let id: String = row.get(1)?;
    let title: String = row.get(2)?;
    let prompt: String = row.get(3)?;
    let status: String = row.get(4)?;
    let priority: i32 = row.get(5)?;
    let agent_name: String = row.get(6)?;
    let src_json: String = row.get(7)?;
    let steer_json: String = row.get(8)?;
    let progress_note: Option<String> = row.get(9)?;
    let result_summary: Option<String> = row.get(10)?;
    let created_at: String = row.get(11)?;
    let updated_at: String = row.get(12)?;
    let origin: String = row.get(13).unwrap_or_else(|_| "user".to_string());
    let required_harness: Option<String> = row.get(14).unwrap_or(None);
    let required_model: Option<String> = row.get(15).unwrap_or(None);
    let metadata_json: String = row.get(16).unwrap_or_else(|_| "{}".to_string());

    Ok((|| -> Result<WorkItem> {
        let meta: WorkItemMetadata = if metadata_json.trim().is_empty() {
            WorkItemMetadata::default()
        } else {
            serde_json::from_str(&metadata_json).map_err(|e| {
                ProjectError::Store(format!(
                    "corrupt metadata_json for work item '{project_id}/{id}': {e}"
                ))
            })?
        };
        Ok(WorkItem {
            id: WorkItemId::new(id),
            project_id: ProjectId::new(project_id),
            title,
            prompt,
            status: parse_status(&status)?,
            priority,
            agent_name,
            origin: if origin.trim().is_empty() {
                "user".to_string()
            } else {
                origin
            },
            required_harness,
            required_model,
            source_message_ids: serde_json::from_str(&src_json)?,
            steering_notes: serde_json::from_str(&steer_json)?,
            progress_note,
            result_summary,
            original_request: meta.original_request,
            creation_reason: meta.creation_reason,
            depends_on: meta.depends_on,
            assigned_machine: meta.assigned_machine,
            assigned_thread_id: meta.assigned_thread_id,
            files_modified: meta.files_modified,
            verification_evidence: meta.verification_evidence,
            lifecycle_history: meta.lifecycle_history,
            review_status: meta.review_status,
            reopen_count: meta.reopen_count,
            last_reopen_reason: meta.last_reopen_reason,
            delivery_kind: meta.delivery_kind,
            created_at: parse_ts(&created_at)?,
            updated_at: parse_ts(&updated_at)?,
        })
    })())
}

pub(crate) fn parse_status(raw: &str) -> Result<WorkItemStatus> {
    match raw {
        "queued" => Ok(WorkItemStatus::Queued),
        "active" => Ok(WorkItemStatus::Active),
        "completed" => Ok(WorkItemStatus::Completed),
        "cancelled" => Ok(WorkItemStatus::Cancelled),
        "failed" => Ok(WorkItemStatus::Failed),
        other => Err(ProjectError::Store(format!(
            "unknown work_item status '{other}'"
        ))),
    }
}

pub(crate) fn format_ts(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

pub(crate) fn parse_ts(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| ProjectError::Store(format!("invalid RFC3339 timestamp '{raw}': {e}")))
}

fn sqlite_err(err: rusqlite::Error) -> ProjectError {
    ProjectError::Store(err.to_string())
}

/// M8: Check `PRAGMA table_info(<table>)` before running SQLite `ALTER TABLE ... ADD COLUMN`
/// so real I/O/corruption errors propagate instead of being swallowed via `let _ =`.
fn sqlite_ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    alter_sql: &str,
) -> Result<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sqlite_err)?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(sqlite_err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_err)?;
    if cols.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        return Ok(());
    }
    match conn.execute(alter_sql, []) {
        Ok(_) => Ok(()),
        Err(err) if err.to_string().to_ascii_lowercase().contains("duplicate column name") => Ok(()),
        Err(err) => Err(sqlite_err(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn list_recent_harness_events_returns_latest_tail_past_200_events() {
        let store = SqliteProjectStore::in_memory().unwrap();
        let pid = ProjectId::new("long-run");
        store
            .upsert_project(&Project::new(pid.clone(), "Long Run"))
            .await
            .unwrap();
        for i in 1..=260u64 {
            store
                .append_harness_event(NewHarnessEvent {
                    project_id: pid.clone(),
                    thread_id: "codex-long-run".into(),
                    worker_id: WorkerId::local(),
                    harness_kind: HarnessKind::Codex,
                    lease_id: None,
                    stack_revision: i,
                    event_type: "tool_finished".into(),
                    summary: format!("step {i}"),
                    raw_json: "{}".into(),
                })
                .await
                .unwrap();
        }
        let (tail, total) = store.list_recent_harness_events(&pid, 20).await.unwrap();
        assert_eq!(total, 260);
        assert_eq!(tail.len(), 20);
        assert_eq!(tail.first().unwrap().seq, 241);
        assert_eq!(tail.last().unwrap().seq, 260);
    }

    #[tokio::test]
    async fn prune_harness_events_retains_exact_newest_tail_per_project() {
        let store = SqliteProjectStore::in_memory().unwrap();
        let pid_a = ProjectId::new("proj-a");
        let pid_b = ProjectId::new("proj-b");
        store
            .upsert_project(&Project::new(pid_a.clone(), "A"))
            .await
            .unwrap();
        store
            .upsert_project(&Project::new(pid_b.clone(), "B"))
            .await
            .unwrap();

        for i in 1..=25u64 {
            store
                .append_harness_event(NewHarnessEvent {
                    project_id: pid_a.clone(),
                    thread_id: "t-a".into(),
                    worker_id: WorkerId::local(),
                    harness_kind: HarnessKind::Codex,
                    lease_id: None,
                    stack_revision: i,
                    event_type: "tool".into(),
                    summary: format!("a-{i}"),
                    raw_json: "{}".into(),
                })
                .await
                .unwrap();
        }
        for i in 1..=5u64 {
            store
                .append_harness_event(NewHarnessEvent {
                    project_id: pid_b.clone(),
                    thread_id: "t-b".into(),
                    worker_id: WorkerId::local(),
                    harness_kind: HarnessKind::Codex,
                    lease_id: None,
                    stack_revision: i,
                    event_type: "tool".into(),
                    summary: format!("b-{i}"),
                    raw_json: "{}".into(),
                })
                .await
                .unwrap();
        }

        let deleted = store.prune_harness_events(10).await.unwrap();
        assert_eq!(deleted, 15, "only proj-a's 15 oldest rows should be pruned");
        let (tail_a, total_a) = store.list_recent_harness_events(&pid_a, 50).await.unwrap();
        assert_eq!(total_a, 10);
        assert_eq!(tail_a.first().unwrap().seq, 16);
        assert_eq!(tail_a.last().unwrap().seq, 25);

        let (tail_b, total_b) = store.list_recent_harness_events(&pid_b, 50).await.unwrap();
        assert_eq!(total_b, 5);
        assert_eq!(tail_b.first().unwrap().seq, 1);
        store.checkpoint_wal(true).await.unwrap();
    }

    #[tokio::test]
    async fn phase3_m4_legacy_projects_db_schema_backfill() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-legacy-projects-db-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("projects.db");

        // Pre-migration schema missing backfilled columns on projects, project_leases, work_items, project_threads.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    aliases_json TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    repo_path TEXT,
                    default_agent TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    last_active_at TEXT NOT NULL
                );
                CREATE TABLE project_leases (
                    project_id TEXT NOT NULL,
                    lease_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    worker_id TEXT NOT NULL,
                    harness_kind TEXT NOT NULL,
                    stack_revision INTEGER NOT NULL,
                    claimed_work_ids_json TEXT NOT NULL DEFAULT '[]',
                    state TEXT NOT NULL,
                    negotiation_round INTEGER NOT NULL DEFAULT 0,
                    baseline_git_head TEXT,
                    note TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (project_id, lease_id)
                );
                CREATE TABLE work_items (
                    project_id TEXT NOT NULL,
                    id TEXT NOT NULL,
                    seq INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    status TEXT NOT NULL,
                    priority INTEGER NOT NULL,
                    agent_name TEXT NOT NULL,
                    source_message_ids_json TEXT NOT NULL DEFAULT '[]',
                    steering_notes_json TEXT NOT NULL DEFAULT '[]',
                    progress_note TEXT,
                    result_summary TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (project_id, id)
                );
                CREATE TABLE project_threads (
                    project_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    worker_id TEXT NOT NULL,
                    harness_kind TEXT NOT NULL,
                    session_ref TEXT NOT NULL,
                    model TEXT NOT NULL,
                    ownership TEXT NOT NULL,
                    status TEXT NOT NULL,
                    active_tool TEXT,
                    cursor INTEGER NOT NULL DEFAULT 0,
                    rolling_summary TEXT NOT NULL DEFAULT '',
                    active_work_ids_json TEXT NOT NULL DEFAULT '[]',
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (project_id, thread_id)
                );",
            )
            .unwrap();
        }

        let store = SqliteProjectStore::open(&db_path).expect("backfill legacy projects.db");
        let pid = ProjectId::new("legacy-app");
        store
            .upsert_project(&Project::new(pid.clone(), "Legacy App"))
            .await
            .unwrap();
        let wi = store
            .enqueue_work(
                &pid,
                NewWorkItem {
                    title: "Verify backfilled schema".into(),
                    prompt: "Works cleanly".into(),
                    priority: 5,
                    agent_name: None,
                    origin: Some("user".into()),
                    required_harness: Some("codex".into()),
                    required_model: None,
                    source_message_ids: Vec::new(),
                    original_request: None,
                    creation_reason: None,
                    depends_on: Vec::new(),
                    delivery_kind: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(wi.id.as_str(), "wi-1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn phase3_m5_corrupt_properties_and_metadata_json_fail_closed() {
        let store = SqliteProjectStore::in_memory().unwrap();
        let pid = ProjectId::new("corrupt-check");
        store
            .upsert_project(&Project::new(pid.clone(), "Corrupt Check"))
            .await
            .unwrap();
        let wi = store
            .enqueue_work(
                &pid,
                NewWorkItem {
                    title: "Task".into(),
                    prompt: "Body".into(),
                    priority: 5,
                    agent_name: None,
                    origin: None,
                    required_harness: None,
                    required_model: None,
                    source_message_ids: Vec::new(),
                    original_request: None,
                    creation_reason: None,
                    depends_on: Vec::new(),
                    delivery_kind: None,
                },
            )
            .await
            .unwrap();

        // Corrupt work_items.metadata_json -> MUST return Err instead of .unwrap_or_default().
        store
            .with_conn({
                let pid_s = pid.to_string();
                let wid_s = wi.id.to_string();
                move |conn| {
                    conn.execute(
                        "UPDATE work_items SET metadata_json = '{corrupt' WHERE project_id = ?1 AND id = ?2",
                        params![pid_s, wid_s],
                    )
                    .map_err(sqlite_err)?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        let wi_err = store.get_work_item(&pid, &wi.id).await.unwrap_err();
        assert!(
            wi_err.to_string().contains("corrupt metadata_json"),
            "M5: corrupt metadata_json must fail closed, got: {wi_err}"
        );

        // Corrupt projects.properties_json -> MUST return Err instead of .unwrap_or_default().
        store
            .with_conn({
                let pid_s = pid.to_string();
                move |conn| {
                    conn.execute(
                        "UPDATE projects SET properties_json = '{not-json' WHERE id = ?1",
                        params![pid_s],
                    )
                    .map_err(sqlite_err)?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        let proj_err = store.get_project(&pid).await.unwrap_err();
        assert!(
            proj_err.to_string().contains("corrupt properties_json"),
            "M5: corrupt properties_json must fail closed, got: {proj_err}"
        );
    }

    #[tokio::test]
    async fn phase_d_h4_m8_artifact_sql_filter_pruning_and_corrupt_lease_fail_closed() {
        use crate::{
            ArtifactKind, ArtifactRetentionPolicy, ArtifactSourceKind, HarnessKind, LeaseState,
            ProjectArtifact, StackLease,
        };

        let store = SqliteProjectStore::in_memory().unwrap();
        let pid = ProjectId::new("phase-d-proj");
        store
            .upsert_project(&Project::new(pid.clone(), "Phase D Project"))
            .await
            .unwrap();

        let now = Utc::now();
        let old = now - chrono::Duration::days(45);
        let mk_art = |id: &str, purged_at: Option<DateTime<Utc>>, updated_at: DateTime<Utc>| {
            ProjectArtifact {
                id: id.to_string(),
                project_id: pid.clone(),
                title: format!("Artifact {id}"),
                caption: None,
                kind: ArtifactKind::Other,
                mime_type: "text/plain".to_string(),
                storage_rel_path: format!("artifacts/{id}.txt"),
                size_bytes: 12,
                sha256: Some("abc".to_string()),
                width: None,
                height: None,
                duration_ms: None,
                source_kind: ArtifactSourceKind::Operator,
                source_id: None,
                backing_project_id: None,
                work_item_id: None,
                requested_by_user: false,
                retention: ArtifactRetentionPolicy::default(),
                expires_at: None,
                purged_at,
                viewed_at: None,
                last_viewed_at: None,
                view_count: 0,
                created_at: updated_at,
                updated_at,
            }
        };

        store.upsert_artifact(&mk_art("a-live-1", None, now)).await.unwrap();
        store
            .upsert_artifact(&mk_art("a-live-2", None, now - chrono::Duration::seconds(10)))
            .await
            .unwrap();
        store
            .upsert_artifact(&mk_art("a-purged-old", Some(old), old))
            .await
            .unwrap();
        store
            .upsert_artifact(&mk_art("a-purged-recent", Some(now), now))
            .await
            .unwrap();

        // H4: SQL `purged_at IS NULL` + `LIMIT` returns only live artifacts up to limit.
        let top_one = store.list_artifacts(Some(&pid), false, 1).await.unwrap();
        assert_eq!(top_one.len(), 1);
        assert_eq!(top_one[0].id, "a-live-1");

        // H4: `prune_purged_artifacts` deletes ONLY aged purged tombstones.
        let pruned_arts = store
            .prune_purged_artifacts(now - chrono::Duration::days(30))
            .await
            .unwrap();
        assert_eq!(pruned_arts, 1);
        let all_remaining = store.list_artifacts(Some(&pid), true, 10).await.unwrap();
        assert_eq!(all_remaining.len(), 3);
        assert!(!all_remaining.iter().any(|a| a.id == "a-purged-old"));

        // Read-tracking: `mark_artifact_viewed` persists `viewed_at`, `last_viewed_at`, and `view_count`.
        let registry = crate::ProjectRegistry::new(
            std::sync::Arc::new(store.clone()),
            std::sync::Arc::new(crate::InMemoryKnowledgeBase::new()),
            std::sync::Arc::new(crate::NoopGitLogReader),
        );
        let initial = registry.get_artifact(&pid, "a-live-1").await.unwrap().unwrap();
        assert!(!initial.is_viewed());
        assert_eq!(initial.viewed_at, None);
        assert_eq!(initial.last_viewed_at, None);
        assert_eq!(initial.view_count, 0);

        let first_view = registry
            .mark_artifact_viewed(&pid, "a-live-1")
            .await
            .unwrap()
            .expect("artifact should exist");
        assert!(first_view.is_viewed());
        assert_eq!(first_view.view_count, 1);
        let original_viewed_at = first_view.viewed_at.expect("viewed_at set on first view");
        assert_eq!(first_view.last_viewed_at, Some(original_viewed_at));

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let second_view = registry
            .mark_artifact_viewed(&pid, "a-live-1")
            .await
            .unwrap()
            .expect("artifact should exist");
        assert_eq!(second_view.viewed_at, Some(original_viewed_at));
        assert!(second_view.last_viewed_at >= Some(original_viewed_at));
        assert_eq!(second_view.view_count, 2);

        let reloaded = registry.get_artifact(&pid, "a-live-1").await.unwrap().unwrap();
        assert_eq!(reloaded.viewed_at, Some(original_viewed_at));
        assert_eq!(reloaded.view_count, 2);
        assert!(registry.mark_artifact_viewed(&pid, "missing").await.unwrap().is_none());

        // H4: `prune_closed_leases` deletes ONLY aged non-Active/non-Negotiating leases.
        let mut old_closed = StackLease::new(
            "lease-old-closed",
            pid.clone(),
            "thread-old",
            "codex",
            HarnessKind::Codex,
            1,
            Vec::new(),
        );
        old_closed.state = LeaseState::Released;
        old_closed.updated_at = old;
        store.upsert_lease(&old_closed).await.unwrap();

        let active_lease = StackLease::new(
            "lease-active",
            pid.clone(),
            "thread-active",
            "agy",
            HarnessKind::Agy,
            1,
            Vec::new(),
        );
        store.upsert_lease(&active_lease).await.unwrap();

        let pruned_leases = store
            .prune_closed_leases(now - chrono::Duration::days(30), 0)
            .await
            .unwrap();
        assert_eq!(pruned_leases, 1);
        let remaining_leases = store.list_leases(&pid, 20).await.unwrap();
        assert!(!remaining_leases.iter().any(|l| l.lease_id == "lease-old-closed"));
        assert!(remaining_leases.iter().any(|l| l.lease_id == "lease-active"));

        // M8: Corrupt `projects.properties_json` MUST fail closed in `upsert_lease_returning_displaced`!
        store
            .with_conn({
                let pid_s = pid.to_string();
                move |conn| {
                    conn.execute(
                        "UPDATE projects SET properties_json = '{corrupt-props' WHERE id = ?1",
                        params![pid_s],
                    )
                    .map_err(sqlite_err)?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        let next_lease = StackLease::new(
            "lease-next",
            pid.clone(),
            "thread-next",
            "codex",
            HarnessKind::Codex,
            2,
            Vec::new(),
        );
        let err = store
            .upsert_lease_returning_displaced(&next_lease)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("corrupt projects.properties_json"),
            "M8: upsert_lease_returning_displaced must fail closed on corrupt properties_json, got: {err}"
        );
    }
}

#[cfg(test)]
pub(super) mod schedule_tests {
    use super::*;
    use crate::ScheduleTarget;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) fn schedules() -> [ScheduledTask; 2] {
        let target = ScheduleTarget::RunSystemOps { target_node: None };
        [
            ScheduledTask::new_interval("*", "interval", "test", 60, target.clone()),
            ScheduledTask::new_one_shot("*", "one-shot", "test", 60, target),
        ]
    }

    // Exercise the same storage failure, late admission veto, success and
    // stale revision scenarios against both real database engines.
    pub(crate) async fn check(store: &dyn ProjectStore, task: &ScheduledTask, fault: bool) {
        let mut next = task.clone();
        next.advance_after_fire(Utc::now());
        let side_effects = AtomicUsize::new(0);
        let dispatch = |result: Result<bool>| {
            if matches!(result, Ok(true)) {
                side_effects.fetch_add(1, Ordering::SeqCst);
            }
            result
        };
        if fault {
            store.upsert_scheduled_task(task).await.unwrap();
            assert!(
                dispatch(
                    store
                        .advance_scheduled_task(task, &next, Arc::new(|| true))
                        .await
                )
                .is_err()
            );
        } else {
            let checks = AtomicUsize::new(0);
            let admit = Arc::new(move || checks.fetch_add(1, Ordering::SeqCst) == 0);
            assert!(!dispatch(store.advance_scheduled_task(task, &next, admit).await).unwrap());
        }
        assert_eq!(side_effects.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.get_scheduled_task(&task.id).await.unwrap().as_ref(),
            Some(task)
        );
        if !fault {
            for expected in [true, false] {
                assert_eq!(
                    dispatch(
                        store
                            .advance_scheduled_task(task, &next, Arc::new(|| true))
                            .await
                    )
                    .unwrap(),
                    expected
                );
            }
            assert_eq!(side_effects.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn wi70_t11_sqlite_advancement_fault_and_restart() {
        let path = std::env::temp_dir().join(format!("schedule-{}.db", uuid::Uuid::new_v4()));
        let tasks = schedules();
        let store = SqliteProjectStore::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TRIGGER deny BEFORE UPDATE ON scheduled_tasks BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
        for task in &tasks {
            check(&store, task, true).await;
        }
        drop(store);
        conn.execute_batch("DROP TRIGGER deny").unwrap();
        drop(conn);
        let store = SqliteProjectStore::open(&path).unwrap();
        for task in &tasks {
            check(&store, task, false).await;
        }
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
}
