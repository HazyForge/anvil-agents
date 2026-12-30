use std::collections::HashSet;
use std::path::PathBuf;
use std::str::FromStr;

use anvil_tools::ComposableContext;
use async_trait::async_trait;
use chrono::Utc;
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use tokio_postgres::{Config as PgConfig, NoTls, Row};

use crate::error::{ProjectError, Result};
use crate::ports::ProjectStore;
use crate::store::memory::build_stack;
use crate::store::sqlite::{
    WorkItemMetadata, deserialize_scheduled_task_json, format_ts, parse_status, parse_ts,
};
use crate::types::{
    AgentProfile, ContextPolicy, GLOBAL_AGENT_SCOPE, GlobalProjectContext, HarnessEventRecord,
    HarnessKind, LeaseAccess, LeaseState, NewHarnessEvent, NewWorkItem, Project, ProjectArtifact,
    ProjectId, ProjectProperties, ProjectSnapshot, ProjectStack, PropertyState, ScheduledTask,
    StackLease, ThreadOwnership, ThreadStatus, TrackedThread, WorkItem, WorkItemId, WorkItemStatus,
    WorkReviewStatus, WorkerId, WorkspaceBinding, infer_work_delivery_kind,
};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    aliases_json TEXT NOT NULL,
    summary TEXT NOT NULL,
    repo_path TEXT,
    properties_json TEXT NOT NULL DEFAULT '{}',
    stack_revision BIGINT NOT NULL DEFAULT 0,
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
    stack_revision BIGINT NOT NULL,
    claimed_work_ids_json TEXT NOT NULL DEFAULT '[]',
    state TEXT NOT NULL,
    negotiation_round BIGINT NOT NULL DEFAULT 0,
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
    seq BIGINT NOT NULL,
    thread_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness_kind TEXT NOT NULL,
    lease_id TEXT,
    stack_revision BIGINT NOT NULL DEFAULT 0,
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
    cursor BIGINT NOT NULL DEFAULT 0,
    rolling_summary TEXT NOT NULL DEFAULT '',
    active_work_ids_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, thread_id)
);

CREATE TABLE IF NOT EXISTS work_item_counters (
    project_id TEXT PRIMARY KEY,
    next_seq BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_items (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    seq BIGINT NOT NULL,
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
ALTER TABLE project_artifacts ADD COLUMN IF NOT EXISTS purged_at TEXT;
ALTER TABLE project_artifacts ADD COLUMN IF NOT EXISTS viewed_at TEXT;

CREATE INDEX IF NOT EXISTS idx_project_artifacts_created
    ON project_artifacts (project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_project_artifacts_purged
    ON project_artifacts (project_id, purged_at, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_project_artifacts_viewed
    ON project_artifacts (project_id, viewed_at, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_project_leases_closed_updated
    ON project_leases (project_id, state, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_work_items_stack
    ON work_items (project_id, status, priority DESC, seq ASC);

ALTER TABLE projects ADD COLUMN IF NOT EXISTS properties_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE projects ADD COLUMN IF NOT EXISTS stack_revision BIGINT NOT NULL DEFAULT 0;
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS role TEXT;
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS owned_paths_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS worktree_path TEXT;
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS access TEXT NOT NULL DEFAULT 'read_write';
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS skills_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE project_leases ADD COLUMN IF NOT EXISTS context_policy TEXT NOT NULL DEFAULT 'project_only';
ALTER TABLE work_items ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'user';
ALTER TABLE work_items ADD COLUMN IF NOT EXISTS required_harness TEXT;
ALTER TABLE work_items ADD COLUMN IF NOT EXISTS required_model TEXT;
ALTER TABLE work_items ADD COLUMN IF NOT EXISTS metadata_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE project_threads ADD COLUMN IF NOT EXISTS requested_model TEXT;
ALTER TABLE project_threads ADD COLUMN IF NOT EXISTS effective_permissions_json TEXT;
ALTER TABLE project_threads ADD COLUMN IF NOT EXISTS active_turn_id TEXT;
ALTER TABLE project_threads ADD COLUMN IF NOT EXISTS provider_backoff_json TEXT;
ALTER TABLE project_threads ADD COLUMN IF NOT EXISTS paired_state_json TEXT;
"#;

/// Build a `deadpool-postgres` connection pool from a standard `postgres://` URL.
pub fn build_pg_pool(database_url: &str, max_size: usize) -> Result<Pool> {
    let pg_cfg = PgConfig::from_str(database_url)
        .map_err(|e| ProjectError::Store(format!("invalid postgres database URL: {e}")))?;
    let mgr_cfg = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let mgr = Manager::from_config(pg_cfg, NoTls, mgr_cfg);
    Pool::builder(mgr)
        .max_size(max_size.max(2))
        .build()
        .map_err(|e| ProjectError::Store(format!("build postgres pool: {e}")))
}

/// PostgreSQL adapter implementing [`ProjectStore`] with row-level `FOR UPDATE` locking,
/// connection pooling, and atomic transactions.
#[derive(Clone)]
pub struct PostgresProjectStore {
    pool: Pool,
}

impl PostgresProjectStore {
    /// Connect to PostgreSQL at `database_url` and initialize all project tables & indexes.
    pub async fn connect(database_url: &str) -> Result<Self> {
        let pool = build_pg_pool(database_url, 16)?;
        Self::from_pool(pool).await
    }

    /// Wrap an existing [`Pool`] and initialize all project tables & indexes idempotently.
    pub async fn from_pool(pool: Pool) -> Result<Self> {
        let client = pool.get().await.map_err(pool_err)?;
        client.batch_execute(SCHEMA_SQL).await.map_err(pg_err)?;
        Ok(Self { pool })
    }

    /// Borrow the underlying PostgreSQL connection pool.
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Atomically clear and replace all project runtime tables inside a caller-owned PostgreSQL
    /// transaction (`H1`) so snapshot restores and profile switches roll back cleanly on any fault.
    #[allow(clippy::too_many_arguments)]
    pub async fn replace_all_in_tx(
        tx: &tokio_postgres::Transaction<'_>,
        projects: &[Project],
        work_items: &[WorkItem],
        leases: &[StackLease],
        threads: &[TrackedThread],
        harness_events: &[HarnessEventRecord],
        agent_profiles: &[AgentProfile],
        schedules: &[ScheduledTask],
        contexts: &[ComposableContext],
        watermarks: &[(String, String)],
        artifacts: &[ProjectArtifact],
    ) -> Result<()> {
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
            tx.execute(&format!("DELETE FROM {table}"), &[])
                .await
                .map_err(pg_err)?;
        }

        for project in projects {
            let aliases_json = serde_json::to_string(&project.aliases)?;
            let properties_json = serde_json::to_string(&project.properties)?;
            let repo_path = project
                .local_repo_path()
                .map(|p| p.to_string_lossy().into_owned());
            let stack_rev = project.stack_revision as i64;
            let created = format_ts(&project.created_at);
            let updated = format_ts(&project.updated_at);
            let last_active = format_ts(&project.last_active_at);
            tx.execute(
                "INSERT INTO projects (id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (id) DO UPDATE SET
                   name = EXCLUDED.name,
                   aliases_json = EXCLUDED.aliases_json,
                   summary = EXCLUDED.summary,
                   repo_path = EXCLUDED.repo_path,
                   properties_json = EXCLUDED.properties_json,
                   stack_revision = GREATEST(projects.stack_revision, EXCLUDED.stack_revision),
                   default_agent = EXCLUDED.default_agent,
                   updated_at = EXCLUDED.updated_at,
                   last_active_at = EXCLUDED.last_active_at",
                &[
                    &project.id.as_str(),
                    &project.name,
                    &aliases_json,
                    &project.summary,
                    &repo_path,
                    &properties_json,
                    &stack_rev,
                    &project.default_agent,
                    &created,
                    &updated,
                    &last_active,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        for item in work_items {
            let seq = item
                .id
                .as_str()
                .strip_prefix("wi-")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(1);
            let next_seq = (seq + 1) as i64;
            tx.execute(
                "INSERT INTO work_item_counters (project_id, next_seq) VALUES ($1, $2)
                 ON CONFLICT (project_id) DO UPDATE SET next_seq = GREATEST(work_item_counters.next_seq, EXCLUDED.next_seq)",
                &[&item.project_id.as_str(), &next_seq],
            )
            .await
            .map_err(pg_err)?;
            let src_json = serde_json::to_string(&item.source_message_ids)?;
            let steer_json = serde_json::to_string(&item.steering_notes)?;
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(item))?;
            let seq_i = seq as i64;
            let created_str = format_ts(&item.created_at);
            let updated_str = format_ts(&item.updated_at);
            tx.execute(
                "INSERT INTO work_items (
                    project_id, id, seq, title, prompt, status, priority, agent_name,
                    source_message_ids_json, steering_notes_json, progress_note, result_summary,
                    created_at, updated_at, origin, required_harness, required_model, metadata_json
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
                 ON CONFLICT (project_id, id) DO UPDATE SET
                    title = EXCLUDED.title,
                    prompt = EXCLUDED.prompt,
                    status = EXCLUDED.status,
                    priority = EXCLUDED.priority,
                    agent_name = EXCLUDED.agent_name,
                    source_message_ids_json = EXCLUDED.source_message_ids_json,
                    steering_notes_json = EXCLUDED.steering_notes_json,
                    progress_note = EXCLUDED.progress_note,
                    result_summary = EXCLUDED.result_summary,
                    updated_at = EXCLUDED.updated_at,
                    origin = EXCLUDED.origin,
                    required_harness = EXCLUDED.required_harness,
                    required_model = EXCLUDED.required_model,
                    metadata_json = EXCLUDED.metadata_json",
                &[
                    &item.project_id.as_str(),
                    &item.id.as_str(),
                    &seq_i,
                    &item.title,
                    &item.prompt,
                    &item.status.as_str(),
                    &item.priority,
                    &item.agent_name,
                    &src_json,
                    &steer_json,
                    &item.progress_note,
                    &item.result_summary,
                    &created_str,
                    &updated_str,
                    &item.origin,
                    &item.required_harness,
                    &item.required_model,
                    &metadata_json,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        for lease in leases {
            let claimed_json = serde_json::to_string(&lease.claimed_work_ids)?;
            let owned_paths_json = serde_json::to_string(&lease.owned_paths)?;
            let skills_json = serde_json::to_string(&lease.skills)?;
            let stack_rev = lease.stack_revision as i64;
            let neg_round = lease.negotiation_round as i64;
            let created_str = format_ts(&lease.created_at);
            let updated_str = format_ts(&lease.updated_at);
            tx.execute(
                "INSERT INTO project_leases (
                    project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                    claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                    role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                    created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
                 ON CONFLICT (project_id, lease_id) DO UPDATE SET
                    thread_id = EXCLUDED.thread_id,
                    worker_id = EXCLUDED.worker_id,
                    harness_kind = EXCLUDED.harness_kind,
                    stack_revision = EXCLUDED.stack_revision,
                    claimed_work_ids_json = EXCLUDED.claimed_work_ids_json,
                    state = EXCLUDED.state,
                    negotiation_round = EXCLUDED.negotiation_round,
                    baseline_git_head = EXCLUDED.baseline_git_head,
                    note = EXCLUDED.note,
                    role = EXCLUDED.role,
                    owned_paths_json = EXCLUDED.owned_paths_json,
                    worktree_path = EXCLUDED.worktree_path,
                    access = EXCLUDED.access,
                    skills_json = EXCLUDED.skills_json,
                    context_policy = EXCLUDED.context_policy,
                    created_at = EXCLUDED.created_at,
                    updated_at = EXCLUDED.updated_at",
                &[
                    &lease.project_id.as_str(),
                    &lease.lease_id,
                    &lease.thread_id,
                    &lease.worker_id.as_str(),
                    &lease.harness_kind.as_str(),
                    &stack_rev,
                    &claimed_json,
                    &lease.state.as_str(),
                    &neg_round,
                    &lease.baseline_git_head,
                    &lease.note,
                    &lease.role,
                    &owned_paths_json,
                    &lease.worktree_path,
                    &lease.access.as_str(),
                    &skills_json,
                    &lease.context_policy.as_str(),
                    &created_str,
                    &updated_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        for thread in threads {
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
            let cursor_i = thread.cursor as i64;
            let ownership_str = match thread.ownership {
                ThreadOwnership::Managed => "managed",
                ThreadOwnership::External => "external",
            };
            let status_str = match thread.status {
                ThreadStatus::Idle => "idle",
                ThreadStatus::Busy => "busy",
                ThreadStatus::Waiting => "waiting",
                ThreadStatus::Error => "error",
                ThreadStatus::External => "external",
                ThreadStatus::Unbound => "unbound",
            };
            let updated = format_ts(&thread.updated_at);
            tx.execute(
                "INSERT INTO project_threads (
                    project_id, thread_id, worker_id, harness_kind, session_ref, model,
                    requested_model, effective_permissions_json,
                    ownership, status, active_tool, active_turn_id, provider_backoff_json,
                    paired_state_json, cursor, rolling_summary, active_work_ids_json, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
                 ON CONFLICT (project_id, thread_id) DO UPDATE SET
                   worker_id = EXCLUDED.worker_id,
                   harness_kind = EXCLUDED.harness_kind,
                   session_ref = EXCLUDED.session_ref,
                   model = EXCLUDED.model,
                   requested_model = EXCLUDED.requested_model,
                   effective_permissions_json = EXCLUDED.effective_permissions_json,
                   ownership = EXCLUDED.ownership,
                   status = EXCLUDED.status,
                   active_tool = EXCLUDED.active_tool,
                   active_turn_id = EXCLUDED.active_turn_id,
                   provider_backoff_json = EXCLUDED.provider_backoff_json,
                   paired_state_json = EXCLUDED.paired_state_json,
                   cursor = EXCLUDED.cursor,
                   rolling_summary = EXCLUDED.rolling_summary,
                   active_work_ids_json = EXCLUDED.active_work_ids_json,
                   updated_at = EXCLUDED.updated_at",
                &[
                    &thread.project_id.as_str(),
                    &thread.thread_id,
                    &thread.worker_id.as_str(),
                    &thread.harness_kind.as_str(),
                    &thread.session_ref,
                    &thread.model,
                    &thread.requested_model,
                    &effective_permissions_json,
                    &ownership_str,
                    &status_str,
                    &thread.active_tool,
                    &thread.active_turn_id,
                    &provider_backoff_json,
                    &paired_state_json,
                    &cursor_i,
                    &thread.rolling_summary,
                    &active_ids_json,
                    &updated,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        if !harness_events.is_empty() {
            let stmt = tx
                .prepare(
                    "INSERT INTO harness_events (
                        project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                        stack_revision, event_type, summary, raw_json, timestamp
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                     ON CONFLICT (project_id, seq) DO UPDATE SET
                        thread_id = EXCLUDED.thread_id,
                        worker_id = EXCLUDED.worker_id,
                        harness_kind = EXCLUDED.harness_kind,
                        lease_id = EXCLUDED.lease_id,
                        stack_revision = EXCLUDED.stack_revision,
                        event_type = EXCLUDED.event_type,
                        summary = EXCLUDED.summary,
                        raw_json = EXCLUDED.raw_json,
                        timestamp = EXCLUDED.timestamp",
                )
                .await
                .map_err(pg_err)?;
            for record in harness_events {
                let seq_i = record.seq as i64;
                let stack_rev = record.stack_revision as i64;
                let ts_str = format_ts(&record.timestamp);
                tx.execute(
                    &stmt,
                    &[
                        &record.project_id.as_str(),
                        &seq_i,
                        &record.thread_id,
                        &record.worker_id.as_str(),
                        &record.harness_kind.as_str(),
                        &record.lease_id,
                        &stack_rev,
                        &record.event_type,
                        &record.summary,
                        &record.raw_json,
                        &ts_str,
                    ],
                )
                .await
                .map_err(pg_err)?;
            }
        }

        for profile in agent_profiles {
            let json = serde_json::to_string(profile)?;
            let updated = format_ts(&profile.updated_at);
            tx.execute(
                "INSERT INTO project_agent_profiles (project_id, profile_id, profile_json, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (project_id, profile_id) DO UPDATE SET
                   profile_json = EXCLUDED.profile_json,
                   updated_at = EXCLUDED.updated_at",
                &[&profile.project_id.as_str(), &profile.id, &json, &updated],
            )
            .await
            .map_err(pg_err)?;
        }

        for task in schedules {
            let json = serde_json::to_string(task)?;
            let updated = format_ts(&task.updated_at);
            tx.execute(
                "INSERT INTO scheduled_tasks (id, project_id, task_json, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (id) DO UPDATE SET
                   project_id = EXCLUDED.project_id,
                   task_json = EXCLUDED.task_json,
                   updated_at = EXCLUDED.updated_at",
                &[&task.id, &task.project_id.as_str(), &json, &updated],
            )
            .await
            .map_err(pg_err)?;
        }

        for ctx in contexts {
            let json = serde_json::to_string(ctx)?;
            tx.execute(
                "INSERT INTO composable_contexts (id, context_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (id) DO UPDATE SET
                   context_json = EXCLUDED.context_json,
                   updated_at = EXCLUDED.updated_at",
                &[&ctx.id, &json, &ctx.updated_at],
            )
            .await
            .map_err(pg_err)?;
        }

        let wm_now = format_ts(&Utc::now());
        for (pid, wid) in watermarks {
            tx.execute(
                "INSERT INTO project_watermarks (project_id, last_drained_work_id, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (project_id) DO UPDATE SET
                   last_drained_work_id = EXCLUDED.last_drained_work_id,
                   updated_at = EXCLUDED.updated_at",
                &[pid, wid, &wm_now],
            )
            .await
            .map_err(pg_err)?;
        }

        // C7: Restore `project_artifacts` inside the same ACID transaction so profile switches
        // and snapshot restores never wipe artifact metadata.
        for artifact in artifacts {
            let json = serde_json::to_string(artifact)?;
            let created_str = format_ts(&artifact.created_at);
            let updated_str = format_ts(&artifact.updated_at);
            let purged_str = artifact.purged_at.as_ref().map(format_ts);
            let viewed_str = artifact.viewed_at.as_ref().map(format_ts);
            tx.execute(
                "INSERT INTO project_artifacts (project_id, artifact_id, artifact_json, created_at, updated_at, purged_at, viewed_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (project_id, artifact_id) DO UPDATE SET
                   artifact_json = EXCLUDED.artifact_json,
                   updated_at = EXCLUDED.updated_at,
                   purged_at = EXCLUDED.purged_at,
                   viewed_at = EXCLUDED.viewed_at",
                &[
                    &artifact.project_id.as_str(),
                    &artifact.id.as_str(),
                    &json,
                    &created_str,
                    &updated_str,
                    &purged_str,
                    &viewed_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        Ok(())
    }
}

#[async_trait]
impl ProjectStore for PostgresProjectStore {
    async fn upsert_project(&self, project: &Project) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let aliases_json = serde_json::to_string(&project.aliases)?;
        let properties_json = serde_json::to_string(&project.properties)?;
        let repo_path = project
            .local_repo_path()
            .map(|p| p.to_string_lossy().into_owned());
        let stack_rev = project.stack_revision as i64;
        let created = format_ts(&project.created_at);
        let updated = format_ts(&project.updated_at);
        let last_active = format_ts(&project.last_active_at);

        client
            .execute(
                "INSERT INTO projects (id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (id) DO UPDATE SET
                   name = EXCLUDED.name,
                   aliases_json = EXCLUDED.aliases_json,
                   summary = EXCLUDED.summary,
                   repo_path = EXCLUDED.repo_path,
                   properties_json = EXCLUDED.properties_json,
                   stack_revision = GREATEST(projects.stack_revision, EXCLUDED.stack_revision),
                   default_agent = EXCLUDED.default_agent,
                   updated_at = EXCLUDED.updated_at,
                   last_active_at = EXCLUDED.last_active_at",
                &[
                    &project.id.as_str(),
                    &project.name,
                    &aliases_json,
                    &project.summary,
                    &repo_path,
                    &properties_json,
                    &stack_rev,
                    &project.default_agent,
                    &created,
                    &updated,
                    &last_active,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        get_project_pg(&client, project_id.as_str()).await
    }

    async fn list_projects(&self) -> Result<Vec<Project>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        list_projects_pg(&client).await
    }

    async fn touch_project(&self, project_id: &ProjectId) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let now = format_ts(&Utc::now());
        let changed = client
            .execute(
                "UPDATE projects SET last_active_at = $2, updated_at = $2 WHERE id = $1",
                &[&project_id.as_str(), &now],
            )
            .await
            .map_err(pg_err)?;
        if changed == 0 {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        Ok(())
    }

    async fn update_project_summary(&self, project_id: &ProjectId, summary: &str) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let now = format_ts(&Utc::now());
        let changed = client
            .execute(
                "UPDATE projects SET summary = $2, updated_at = $3, last_active_at = $3 WHERE id = $1",
                &[&project_id.as_str(), &summary, &now],
            )
            .await
            .map_err(pg_err)?;
        if changed == 0 {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        Ok(())
    }

    async fn update_project_properties(
        &self,
        project_id: &ProjectId,
        properties: &ProjectProperties,
    ) -> Result<Project> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let now = format_ts(&Utc::now());
        let properties_json = serde_json::to_string(properties)?;
        let repo_path: Option<String> = properties
            .git_repo
            .as_acquired()
            .filter(|b| b.worker_id.is_local())
            .map(|b| b.path.clone());
        let default_agent = properties.preferred_harness.as_str();
        let changed = client
            .execute(
                "UPDATE projects
                 SET properties_json = $2, repo_path = $3, default_agent = $4, updated_at = $5, last_active_at = $5
                 WHERE id = $1",
                &[
                    &project_id.as_str(),
                    &properties_json,
                    &repo_path,
                    &default_agent,
                    &now,
                ],
            )
            .await
            .map_err(pg_err)?;
        if changed == 0 {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        get_project_pg(&client, project_id.as_str())
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))
    }

    async fn upsert_thread(&self, thread: &TrackedThread) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let exists = client
            .query_opt(
                "SELECT 1 FROM projects WHERE id = $1",
                &[&thread.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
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
        let cursor_i = thread.cursor as i64;
        let updated = format_ts(&thread.updated_at);

        client
            .execute(
                "INSERT INTO project_threads (
                    project_id, thread_id, worker_id, harness_kind, session_ref, model,
                    requested_model, effective_permissions_json,
                    ownership, status, active_tool, active_turn_id, provider_backoff_json,
                    paired_state_json, cursor, rolling_summary, active_work_ids_json, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
                 ON CONFLICT (project_id, thread_id) DO UPDATE SET
                   worker_id = EXCLUDED.worker_id,
                   harness_kind = EXCLUDED.harness_kind,
                   session_ref = EXCLUDED.session_ref,
                   model = EXCLUDED.model,
                   requested_model = EXCLUDED.requested_model,
                   effective_permissions_json = EXCLUDED.effective_permissions_json,
                   ownership = EXCLUDED.ownership,
                   status = EXCLUDED.status,
                   active_tool = EXCLUDED.active_tool,
                   active_turn_id = EXCLUDED.active_turn_id,
                   provider_backoff_json = EXCLUDED.provider_backoff_json,
                   paired_state_json = EXCLUDED.paired_state_json,
                   cursor = EXCLUDED.cursor,
                   rolling_summary = EXCLUDED.rolling_summary,
                   active_work_ids_json = EXCLUDED.active_work_ids_json,
                   updated_at = EXCLUDED.updated_at",
                &[
                    &thread.project_id.as_str(),
                    &thread.thread_id,
                    &thread.worker_id.as_str(),
                    &thread.harness_kind.as_str(),
                    &thread.session_ref,
                    &thread.model,
                    &thread.requested_model,
                    &effective_permissions_json,
                    &thread.ownership.as_str(),
                    &thread.status.as_str(),
                    &thread.active_tool,
                    &thread.active_turn_id,
                    &provider_backoff_json,
                    &paired_state_json,
                    &cursor_i,
                    &thread.rolling_summary,
                    &active_ids_json,
                    &updated,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = client
            .query(
                "SELECT project_id, thread_id, worker_id, harness_kind, session_ref, model,
                        requested_model, effective_permissions_json,
                        ownership, status, active_tool, active_turn_id, provider_backoff_json,
                        paired_state_json, cursor, rolling_summary, active_work_ids_json, updated_at
                 FROM project_threads
                 WHERE project_id = $1
                 ORDER BY CASE ownership WHEN 'managed' THEN 0 ELSE 1 END, updated_at DESC, thread_id ASC",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        rows.iter().map(map_thread_row_pg).collect()
    }

    async fn upsert_lease(&self, lease: &StackLease) -> Result<()> {
        let _ = self.upsert_lease_returning_displaced(lease).await?;
        Ok(())
    }

    async fn upsert_lease_returning_displaced(&self, lease: &StackLease) -> Result<Vec<StackLease>> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let props_row = tx
            .query_opt(
                "SELECT properties_json FROM projects WHERE id = $1 FOR UPDATE",
                &[&lease.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        let Some(props_row) = props_row else {
            return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
        };
        let props_json: String = props_row.get(0);
        // M8: Fail closed on corrupt `properties_json` inside lease conflict validation.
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
            .query_opt(
                "SELECT state FROM project_leases WHERE project_id = $1 AND lease_id = $2 FOR UPDATE",
                &[&lease.project_id.as_str(), &lease.lease_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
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
            // `worktree_path`) under row locks (`FOR UPDATE`).
            // A fence protects the worker slot and its claims even against read-only reassignment.
            {
                let rows = tx
                    .query(
                        "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                                claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                                role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                                created_at, updated_at
                         FROM project_leases
                         WHERE project_id = $1
                           AND lease_id != $2
                           AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                         FOR UPDATE",
                        &[&lease.project_id.as_str(), &lease.lease_id],
                    )
                    .await
                    .map_err(pg_err)?;
                for row in &rows {
                    let other = map_lease_row_pg(row)?;
                    if other.state.is_fenced()
                        && ((other.worker_id == lease.worker_id && other.harness_kind == lease.harness_kind)
                            || other.claimed_work_ids.is_empty()
                            || lease
                                .claimed_work_ids
                                .iter()
                                .any(|id| other.claimed_work_ids.contains(id)))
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

            let disp_rows = tx
                .query(
                    "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                            claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                            role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                            created_at, updated_at
                     FROM project_leases
                     WHERE project_id = $1
                       AND lease_id != $2
                       AND worker_id = $3
                       AND harness_kind = $4
                       AND state IN ('active', 'negotiating', 'waiting_for_user')",
                    &[
                        &lease.project_id.as_str(),
                        &lease.lease_id,
                        &lease.worker_id.as_str(),
                        &lease.harness_kind.as_str(),
                    ],
                )
                .await
                .map_err(pg_err)?;
            for row in &disp_rows {
                let mut rel = map_lease_row_pg(row)?;
                rel.state = LeaseState::Released;
                rel.updated_at = lease.updated_at;
                displaced.push(rel);
            }

            let updated_str = format_ts(&lease.updated_at);
            tx.execute(
                "UPDATE project_leases
                 SET state = 'released', updated_at = $5
                 WHERE project_id = $1
                   AND lease_id != $2
                   AND worker_id = $3
                   AND harness_kind = $4
                   AND state IN ('active', 'negotiating', 'waiting_for_user')",
                &[
                    &lease.project_id.as_str(),
                    &lease.lease_id,
                    &lease.worker_id.as_str(),
                    &lease.harness_kind.as_str(),
                    &updated_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        let claimed_json = serde_json::to_string(&lease.claimed_work_ids)?;
        let owned_paths_json = serde_json::to_string(&lease.owned_paths)?;
        let skills_json = serde_json::to_string(&lease.skills)?;
        let stack_rev = lease.stack_revision as i64;
        let neg_round = lease.negotiation_round as i64;
        let created_str = format_ts(&lease.created_at);
        let updated_str = format_ts(&lease.updated_at);

        tx.execute(
            "INSERT INTO project_leases (
                project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
             ON CONFLICT (project_id, lease_id) DO UPDATE SET
               thread_id = EXCLUDED.thread_id,
               worker_id = EXCLUDED.worker_id,
               harness_kind = EXCLUDED.harness_kind,
               stack_revision = EXCLUDED.stack_revision,
               claimed_work_ids_json = EXCLUDED.claimed_work_ids_json,
               state = EXCLUDED.state,
               negotiation_round = EXCLUDED.negotiation_round,
               baseline_git_head = EXCLUDED.baseline_git_head,
               note = EXCLUDED.note,
               role = EXCLUDED.role,
               owned_paths_json = EXCLUDED.owned_paths_json,
               worktree_path = EXCLUDED.worktree_path,
               access = EXCLUDED.access,
               skills_json = EXCLUDED.skills_json,
               context_policy = EXCLUDED.context_policy,
               updated_at = EXCLUDED.updated_at",
            &[
                &lease.project_id.as_str(),
                &lease.lease_id,
                &lease.thread_id,
                &lease.worker_id.as_str(),
                &lease.harness_kind.as_str(),
                &stack_rev,
                &claimed_json,
                &lease.state.as_str(),
                &neg_round,
                &lease.baseline_git_head,
                &lease.note,
                &lease.role,
                &owned_paths_json,
                &lease.worktree_path,
                &lease.access.as_str(),
                &skills_json,
                &lease.context_policy.as_str(),
                &created_str,
                &updated_str,
            ],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(displaced)
    }

    /// Close only the exact open ownership that was confirmed stopped, including a prior fence.
    async fn release_terminated_lease(&self, lease: &StackLease) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let changed = client.execute(
            "UPDATE project_leases SET state = 'released', note = $6, updated_at = $7
             WHERE project_id = $1 AND lease_id = $2 AND worker_id = $3 AND harness_kind = $4
               AND thread_id = $5 AND claimed_work_ids_json = $8
               AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
            &[
                &lease.project_id.as_str(), &lease.lease_id, &lease.worker_id.as_str(),
                &lease.harness_kind.as_str(), &lease.thread_id, &lease.note,
                &format_ts(&lease.updated_at), &serde_json::to_string(&lease.claimed_work_ids)?,
            ],
        ).await.map_err(pg_err)?;
        if changed != 1 {
            return Err(ProjectError::InvalidTransition(format!(
                "owner or claims changed before release of lease '{}'", lease.lease_id
            )));
        }
        Ok(())
    }

    async fn upsert_lease_replicated(&self, lease: &StackLease) -> Result<()> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let exists = tx
            .query_opt(
                "SELECT 1 FROM projects WHERE id = $1 FOR UPDATE",
                &[&lease.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        if exists.is_none() {
            return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
        }

        let existing = tx
            .query_opt(
                "SELECT state, updated_at FROM project_leases
                 WHERE project_id = $1 AND lease_id = $2",
                &[&lease.project_id.as_str(), &lease.lease_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)));

        if let Some((ex_state_str, ex_updated_str)) = existing
            && let Ok(ex_updated) = chrono::DateTime::parse_from_rfc3339(&ex_updated_str)
                .map(|d| d.with_timezone(&Utc))
        {
            let ex_closed = matches!(ex_state_str.as_str(), "settled" | "released");
            if ex_closed && lease.state.is_open() {
                tx.commit().await.map_err(pg_err)?;
                return Ok(());
            }
            if ex_closed == !lease.state.is_open() && ex_updated > lease.updated_at {
                tx.commit().await.map_err(pg_err)?;
                return Ok(());
            }
        }

        let claimed_json = serde_json::to_string(&lease.claimed_work_ids)?;
        let owned_paths_json = serde_json::to_string(&lease.owned_paths)?;
        let skills_json = serde_json::to_string(&lease.skills)?;
        let stack_rev = lease.stack_revision as i64;
        let neg_round = lease.negotiation_round as i64;
        let created_str = format_ts(&lease.created_at);
        let updated_str = format_ts(&lease.updated_at);

        tx.execute(
            "INSERT INTO project_leases (
                project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
             ON CONFLICT (project_id, lease_id) DO UPDATE SET
               thread_id = EXCLUDED.thread_id,
               worker_id = EXCLUDED.worker_id,
               harness_kind = EXCLUDED.harness_kind,
               stack_revision = EXCLUDED.stack_revision,
               claimed_work_ids_json = EXCLUDED.claimed_work_ids_json,
               state = EXCLUDED.state,
               negotiation_round = EXCLUDED.negotiation_round,
               baseline_git_head = EXCLUDED.baseline_git_head,
               note = EXCLUDED.note,
               role = EXCLUDED.role,
               owned_paths_json = EXCLUDED.owned_paths_json,
               worktree_path = EXCLUDED.worktree_path,
               access = EXCLUDED.access,
               skills_json = EXCLUDED.skills_json,
               context_policy = EXCLUDED.context_policy,
               created_at = EXCLUDED.created_at,
               updated_at = EXCLUDED.updated_at",
            &[
                &lease.project_id.as_str(),
                &lease.lease_id,
                &lease.thread_id,
                &lease.worker_id.as_str(),
                &lease.harness_kind.as_str(),
                &stack_rev,
                &claimed_json,
                &lease.state.as_str(),
                &neg_round,
                &lease.baseline_git_head,
                &lease.note,
                &lease.role,
                &owned_paths_json,
                &lease.worktree_path,
                &lease.access.as_str(),
                &skills_json,
                &lease.context_policy.as_str(),
                &created_str,
                &updated_str,
            ],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }

    async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>> {
        let mut active = self.list_active_leases(project_id).await?;
        Ok(active.drain(..).next())
    }

    async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = client
            .query(
                "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                        claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                        role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                        created_at, updated_at
                 FROM project_leases
                 WHERE project_id = $1 AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                 ORDER BY updated_at DESC",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        rows.iter().map(map_lease_row_pg).collect()
    }

    async fn list_leases(&self, project_id: &ProjectId, limit: usize) -> Result<Vec<StackLease>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = if limit == 0 {
            client
                .query(
                    "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                            claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                            role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                            created_at, updated_at
                     FROM project_leases
                     WHERE project_id = $1
                     ORDER BY updated_at DESC",
                    &[&project_id.as_str()],
                )
                .await
                .map_err(pg_err)?
        } else {
            let cap = i64::try_from(limit).unwrap_or(i64::MAX);
            client
                .query(
                    "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                            claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                            role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                            created_at, updated_at
                     FROM project_leases
                     WHERE project_id = $1
                     ORDER BY updated_at DESC
                     LIMIT $2",
                    &[&project_id.as_str(), &cap],
                )
                .await
                .map_err(pg_err)?
        };
        rows.iter().map(map_lease_row_pg).collect()
    }

    async fn upsert_agent_profile(&self, profile: &AgentProfile) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        if profile.project_id.as_str() != GLOBAL_AGENT_SCOPE {
            let exists = client
                .query_opt(
                    "SELECT 1 FROM projects WHERE id = $1",
                    &[&profile.project_id.as_str()],
                )
                .await
                .map_err(pg_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(profile.project_id.to_string()));
            }
        }
        let profile_json = serde_json::to_string(profile)?;
        let updated = format_ts(&profile.updated_at);
        client
            .execute(
                "INSERT INTO project_agent_profiles (project_id, profile_id, profile_json, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (project_id, profile_id) DO UPDATE SET
                   profile_json = EXCLUDED.profile_json,
                   updated_at = EXCLUDED.updated_at",
                &[
                    &profile.project_id.as_str(),
                    &profile.id,
                    &profile_json,
                    &updated,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let raw: Option<String> = client
            .query_opt(
                "SELECT profile_json FROM project_agent_profiles WHERE project_id = $1 AND profile_id = $2",
                &[&project_id.as_str(), &profile_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = client
            .query(
                "SELECT profile_json FROM project_agent_profiles WHERE project_id = $1 ORDER BY profile_id ASC",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let json: String = row.get(0);
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    }

    async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = client
            .query(
                "SELECT profile_json FROM project_agent_profiles ORDER BY project_id ASC, profile_id ASC",
                &[],
            )
            .await
            .map_err(pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let json: String = row.get(0);
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    }

    async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let changed = client
            .execute(
                "DELETE FROM project_agent_profiles WHERE project_id = $1 AND profile_id = $2",
                &[&project_id.as_str(), &profile_id],
            )
            .await
            .map_err(pg_err)?;
        Ok(changed > 0)
    }

    async fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        if !task.is_global() && !task.is_system_ops() {
            let exists = client
                .query_opt(
                    "SELECT 1 FROM projects WHERE id = $1",
                    &[&task.project_id.as_str()],
                )
                .await
                .map_err(pg_err)?;
            if exists.is_none() {
                return Err(ProjectError::ProjectNotFound(task.project_id.to_string()));
            }
        }
        let task_json = serde_json::to_string(task)?;
        let updated = format_ts(&task.updated_at);
        client
            .execute(
                "INSERT INTO scheduled_tasks (id, project_id, task_json, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (id) DO UPDATE SET
                   project_id = EXCLUDED.project_id,
                   task_json = EXCLUDED.task_json,
                   updated_at = EXCLUDED.updated_at",
                &[&task.id, &task.project_id.as_str(), &task_json, &updated],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn advance_scheduled_task(
        &self,
        expected: &ScheduledTask,
        next: &ScheduledTask,
        admitted: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<bool> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let Some(row) = tx
            .query_opt(
                "SELECT task_json FROM scheduled_tasks WHERE id = $1 FOR UPDATE",
                &[&expected.id],
            )
            .await
            .map_err(pg_err)?
        else {
            return Ok(false);
        };
        if expected.id != next.id
            || expected.project_id != next.project_id
            || deserialize_scheduled_task_json(row.get(0))? != *expected
            || !admitted()
        {
            return Ok(false);
        }
        let updated = tx
            .execute(
                "UPDATE scheduled_tasks SET task_json = $1, updated_at = $2 WHERE id = $3",
                &[
                    &serde_json::to_string(next)?,
                    &format_ts(&next.updated_at),
                    &next.id,
                ],
            )
            .await
            .map_err(pg_err)?;
        if updated != 1 || !admitted() {
            return Ok(false);
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(true)
    }

    async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let raw: Option<String> = client
            .query_opt(
                "SELECT task_json FROM scheduled_tasks WHERE id = $1",
                &[&task_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        match raw {
            Some(j) => Ok(Some(deserialize_scheduled_task_json(&j)?)),
            None => Ok(None),
        }
    }

    async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = if let Some(pid) = project_id {
            client
                .query(
                    "SELECT task_json FROM scheduled_tasks WHERE project_id = $1",
                    &[&pid.as_str()],
                )
                .await
                .map_err(pg_err)?
        } else {
            client
                .query("SELECT task_json FROM scheduled_tasks", &[])
                .await
                .map_err(pg_err)?
        };
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.get(0);
            out.push(deserialize_scheduled_task_json(&raw)?);
        }
        out.sort_by(|a, b| {
            a.next_run_at()
                .cmp(&b.next_run_at())
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let changed = client
            .execute("DELETE FROM scheduled_tasks WHERE id = $1", &[&task_id])
            .await
            .map_err(pg_err)?;
        Ok(changed > 0)
    }

    async fn upsert_composable_context(&self, context: &ComposableContext) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let context_json = serde_json::to_string(context)?;
        let updated_at = if context.updated_at.trim().is_empty() {
            format_ts(&Utc::now())
        } else {
            context.updated_at.clone()
        };
        client
            .execute(
                "INSERT INTO composable_contexts (id, context_json, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (id) DO UPDATE SET
                   context_json = EXCLUDED.context_json,
                   updated_at = EXCLUDED.updated_at",
                &[&context.id, &context_json, &updated_at],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn get_composable_context(&self, context_id: &str) -> Result<Option<ComposableContext>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let raw: Option<String> = client
            .query_opt(
                "SELECT context_json FROM composable_contexts WHERE id = $1",
                &[&context_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        match raw {
            Some(j) => Ok(Some(serde_json::from_str(&j)?)),
            None => Ok(None),
        }
    }

    async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let rows = client
            .query("SELECT context_json FROM composable_contexts", &[])
            .await
            .map_err(pg_err)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.get(0);
            out.push(serde_json::from_str::<ComposableContext>(&raw)?);
        }
        out.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    async fn delete_composable_context(&self, context_id: &str) -> Result<bool> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let changed = client
            .execute(
                "DELETE FROM composable_contexts WHERE id = $1",
                &[&context_id],
            )
            .await
            .map_err(pg_err)?;
        Ok(changed > 0)
    }

    async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        Ok(client
            .query_opt(
                "SELECT last_drained_work_id FROM project_watermarks WHERE project_id = $1",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0)))
    }

    async fn claim_stack_drain(
        &self,
        project: &ProjectId,
        profile: &str,
        signature: &str,
    ) -> Result<bool> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let pid = project.as_str();
        tx.query_one("SELECT id FROM projects WHERE id=$1 FOR UPDATE", &[&pid])
            .await
            .map_err(pg_err)?;
        if tx
            .query_opt(
                "SELECT 1 FROM work_items WHERE project_id = $1 AND status IN ('queued','active')
                    UNION ALL SELECT 1 FROM project_leases WHERE project_id = $1
                    AND state IN ('active','waiting_for_user','negotiating','fenced') LIMIT 1",
                &[&pid],
            )
            .await
            .map_err(pg_err)?
            .is_some()
        {
            return Ok(false);
        }
        let raw = tx
            .query_opt(
                "SELECT last_drained_work_id FROM project_watermarks WHERE project_id=$1",
                &[&pid],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        let (value, claimed) = super::claim_signature(raw, profile, signature)?;
        tx.execute(
            "INSERT INTO project_watermarks (project_id, last_drained_work_id, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (project_id) DO UPDATE SET
                   last_drained_work_id = EXCLUDED.last_drained_work_id,
                   updated_at = EXCLUDED.updated_at",
            &[&pid, &value, &format_ts(&Utc::now())],
        )
        .await
        .map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(claimed)
    }

    async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let now = format_ts(&Utc::now());
        client
            .execute(
                "INSERT INTO project_watermarks (project_id, last_drained_work_id, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (project_id) DO UPDATE SET
                   last_drained_work_id = EXCLUDED.last_drained_work_id,
                   updated_at = EXCLUDED.updated_at",
                &[&project_id.as_str(), &work_item_id, &now],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn append_harness_event(&self, event: NewHarnessEvent) -> Result<HarnessEventRecord> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let exists = tx
            .query_opt(
                "SELECT 1 FROM projects WHERE id = $1 FOR UPDATE",
                &[&event.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        if exists.is_none() {
            return Err(ProjectError::ProjectNotFound(event.project_id.to_string()));
        }
        let max_seq: Option<i64> = tx
            .query_one(
                "SELECT MAX(seq) FROM harness_events WHERE project_id = $1",
                &[&event.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .get(0);
        let next_seq = (max_seq.unwrap_or(0) + 1) as u64;
        let next_seq_i = next_seq as i64;
        let stack_rev = event.stack_revision as i64;
        let now = Utc::now();
        let now_str = format_ts(&now);

        tx.execute(
            "INSERT INTO harness_events (
                project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                stack_revision, event_type, summary, raw_json, timestamp
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            &[
                &event.project_id.as_str(),
                &next_seq_i,
                &event.thread_id,
                &event.worker_id.as_str(),
                &event.harness_kind.as_str(),
                &event.lease_id,
                &stack_rev,
                &event.event_type,
                &event.summary,
                &event.raw_json,
                &now_str,
            ],
        )
        .await
        .map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;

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
    }

    async fn upsert_harness_event(&self, record: &HarnessEventRecord) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let seq_i = record.seq as i64;
        let stack_rev = record.stack_revision as i64;
        let ts_str = format_ts(&record.timestamp);
        client
            .execute(
                "INSERT INTO harness_events (
                    project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                    stack_revision, event_type, summary, raw_json, timestamp
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (project_id, seq) DO UPDATE SET
                    thread_id = EXCLUDED.thread_id,
                    worker_id = EXCLUDED.worker_id,
                    harness_kind = EXCLUDED.harness_kind,
                    lease_id = EXCLUDED.lease_id,
                    stack_revision = EXCLUDED.stack_revision,
                    event_type = EXCLUDED.event_type,
                    summary = EXCLUDED.summary,
                    raw_json = EXCLUDED.raw_json,
                    timestamp = EXCLUDED.timestamp",
                &[
                    &record.project_id.as_str(),
                    &seq_i,
                    &record.thread_id,
                    &record.worker_id.as_str(),
                    &record.harness_kind.as_str(),
                    &record.lease_id,
                    &stack_rev,
                    &record.event_type,
                    &record.summary,
                    &record.raw_json,
                    &ts_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn upsert_harness_events_batch(&self, records: &[HarnessEventRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let stmt = tx
            .prepare(
                "INSERT INTO harness_events (
                    project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                    stack_revision, event_type, summary, raw_json, timestamp
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (project_id, seq) DO UPDATE SET
                    thread_id = EXCLUDED.thread_id,
                    worker_id = EXCLUDED.worker_id,
                    harness_kind = EXCLUDED.harness_kind,
                    lease_id = EXCLUDED.lease_id,
                    stack_revision = EXCLUDED.stack_revision,
                    event_type = EXCLUDED.event_type,
                    summary = EXCLUDED.summary,
                    raw_json = EXCLUDED.raw_json,
                    timestamp = EXCLUDED.timestamp",
            )
            .await
            .map_err(pg_err)?;
        for record in records {
            let seq_i = record.seq as i64;
            let stack_rev = record.stack_revision as i64;
            let ts_str = format_ts(&record.timestamp);
            tx.execute(
                &stmt,
                &[
                    &record.project_id.as_str(),
                    &seq_i,
                    &record.thread_id,
                    &record.worker_id.as_str(),
                    &record.harness_kind.as_str(),
                    &record.lease_id,
                    &stack_rev,
                    &record.event_type,
                    &record.summary,
                    &record.raw_json,
                    &ts_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }

    async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let after = after_seq as i64;
        let cap = limit.max(1) as i64;
        let rows = client
            .query(
                "SELECT project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                        stack_revision, event_type, summary, raw_json, timestamp
                 FROM harness_events
                 WHERE project_id = $1 AND seq > $2
                 ORDER BY seq ASC
                 LIMIT $3",
                &[&project_id.as_str(), &after, &cap],
            )
            .await
            .map_err(pg_err)?;
        rows.iter().map(map_harness_event_row_pg).collect()
    }

    async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let cap = limit.max(1) as i64;
        let total: i64 = client
            .query_one(
                "SELECT COUNT(*) FROM harness_events WHERE project_id = $1",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .get(0);
        let rows = client
            .query(
                "SELECT project_id, seq, thread_id, worker_id, harness_kind, lease_id,
                        stack_revision, event_type, summary, raw_json, timestamp
                 FROM harness_events
                 WHERE project_id = $1
                 ORDER BY seq DESC
                 LIMIT $2",
                &[&project_id.as_str(), &cap],
            )
            .await
            .map_err(pg_err)?;
        let mut out: Vec<HarnessEventRecord> = rows
            .iter()
            .map(map_harness_event_row_pg)
            .collect::<Result<Vec<_>>>()?;
        out.reverse();
        Ok((out, total.max(0) as u64))
    }

    async fn prune_harness_events(&self, max_per_project: usize) -> Result<usize> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let keep = max_per_project.max(1) as i64;
        let offset = keep.saturating_sub(1);
        let pid_rows = client
            .query("SELECT DISTINCT project_id FROM harness_events", &[])
            .await
            .map_err(pg_err)?;
        let mut total_deleted = 0usize;
        for row in pid_rows {
            let pid: String = row.get(0);
            let deleted = client
                .execute(
                    "DELETE FROM harness_events
                     WHERE project_id = $1
                       AND seq < (
                         SELECT seq FROM harness_events
                         WHERE project_id = $1
                         ORDER BY seq DESC
                         LIMIT 1 OFFSET $2
                       )",
                    &[&pid, &offset],
                )
                .await
                .map_err(pg_err)?;
            total_deleted += deleted as usize;
        }
        Ok(total_deleted)
    }

    async fn checkpoint_wal(&self, _truncate: bool) -> Result<()> {
        // PostgreSQL manages WAL checkpoints automatically via its background checkpointer.
        Ok(())
    }

    async fn enqueue_work(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let default_agent: Option<String> = tx
            .query_opt(
                "SELECT default_agent FROM projects WHERE id = $1 FOR UPDATE",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        let default_agent =
            default_agent.ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;

        let current: Option<i64> = tx
            .query_opt(
                "SELECT next_seq FROM work_item_counters WHERE project_id = $1 FOR UPDATE",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        let seq = current.unwrap_or(1) as u64;
        let next_seq = (seq + 1) as i64;
        tx.execute(
            "INSERT INTO work_item_counters (project_id, next_seq) VALUES ($1, $2)
             ON CONFLICT (project_id) DO UPDATE SET next_seq = EXCLUDED.next_seq",
            &[&project_id.as_str(), &next_seq],
        )
        .await
        .map_err(pg_err)?;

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
            project_id: project_id.clone(),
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
            super::validate_dependencies(
                &list_work_items_pg(&tx, item.project_id.as_str()).await?,
                &item.id,
                &item.depends_on,
            )?;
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
        let seq_i = seq as i64;

        tx.execute(
            "INSERT INTO work_items (
                project_id, id, seq, title, prompt, status, priority, agent_name,
                source_message_ids_json, steering_notes_json, progress_note, result_summary,
                created_at, updated_at, origin, required_harness, required_model, metadata_json
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
            &[
                &item.project_id.as_str(),
                &item.id.as_str(),
                &seq_i,
                &item.title,
                &item.prompt,
                &item.status.as_str(),
                &item.priority,
                &item.agent_name,
                &src_json,
                &steer_json,
                &item.progress_note,
                &item.result_summary,
                &now_str,
                &now_str,
                &item.origin,
                &item.required_harness,
                &item.required_model,
                &metadata_json,
            ],
        )
        .await
        .map_err(pg_err)?;

        tx.execute(
            "UPDATE projects SET stack_revision = stack_revision + 1, last_active_at = $2, updated_at = $2 WHERE id = $1",
            &[&project_id.as_str(), &now_str],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(item)
    }

    async fn activate_next_work(&self, project_id: &ProjectId) -> Result<Option<WorkItem>> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let exists = tx
            .query_opt(
                "SELECT id FROM projects WHERE id = $1 FOR UPDATE",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        if exists.is_none() {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }

        if tx.query_opt("SELECT 1 FROM project_leases WHERE project_id = $1 AND state IN ('active','waiting_for_user','negotiating','fenced') AND (state='fenced' OR access='read_write') LIMIT 1", &[&project_id.as_str()]).await.map_err(pg_err)?.is_some() {
            return Ok(None);
        }
        let active_count: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM work_items WHERE project_id = $1 AND status = 'active'",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .get(0);
        if active_count > 0 {
            return Ok(None);
        }

        let queued_rows = tx
            .query(
                "SELECT project_id, id, title, prompt, status, priority, agent_name,
                        source_message_ids_json, steering_notes_json, progress_note,
                        result_summary, created_at, updated_at, origin,
                        required_harness, required_model, metadata_json
                 FROM work_items
                 WHERE project_id = $1 AND status = 'queued'
                 ORDER BY priority DESC, seq ASC",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        let mut queued_items = Vec::with_capacity(queued_rows.len());
        for row in &queued_rows {
            queued_items.push(map_work_item_row_pg(row)?);
        }

        let completed_rows = tx
            .query(
                "SELECT id FROM work_items WHERE project_id = $1 AND status = 'completed'",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        let completed_ids: HashSet<String> = completed_rows
            .into_iter()
            .map(|r| r.get::<_, String>(0))
            .collect();

        let Some(mut item) = queued_items.into_iter().find(|cand| {
            cand.depends_on
                .iter()
                .all(|dep| completed_ids.contains(dep.as_str()))
        }) else {
            return Ok(None);
        };

        let now = Utc::now();
        let now_str = format_ts(&now);
        item.status = WorkItemStatus::Active;
        item.updated_at = now;
        item.push_lifecycle("activated", "scheduler", "Claimed as active work item", None);
        let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(&item))?;
        tx.execute(
            "UPDATE work_items SET status = 'active', updated_at = $3, metadata_json = $4
             WHERE project_id = $1 AND id = $2",
            &[
                &project_id.as_str(),
                &item.id.as_str(),
                &now_str,
                &metadata_json,
            ],
        )
        .await
        .map_err(pg_err)?;
        tx.execute(
            "UPDATE projects SET stack_revision = stack_revision + 1, last_active_at = $2, updated_at = $2 WHERE id = $1",
            &[&project_id.as_str(), &now_str],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(Some(item))
    }

    async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let row = client
            .query_opt(
                "SELECT project_id, id, title, prompt, status, priority, agent_name,
                        source_message_ids_json, steering_notes_json, progress_note,
                        result_summary, created_at, updated_at, origin,
                        required_harness, required_model, metadata_json
                 FROM work_items WHERE project_id = $1 AND id = $2",
                &[&project_id.as_str(), &id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        row.as_ref().map(map_work_item_row_pg).transpose()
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
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        // H3: Acquire the project row lock FIRST to match the canonical lock order
        // (`projects` -> `work_item_counters` -> `project_leases` -> `work_items`) used by
        // `enqueue_work`, `activate_next_work`, and `settle_work_for_lease`, preventing `40P01`.
        let locked_project = tx
            .query_opt(
                "SELECT 1 FROM projects WHERE id = $1 FOR UPDATE",
                &[&pid.as_str()],
            )
            .await
            .map_err(pg_err)?;
        if locked_project.is_none() {
            return Err(ProjectError::WorkItemNotFound {
                project_id: pid.to_string(),
                work_item_id: changes[0].0.id.to_string(),
            });
        }
        if let Some(rep) = replacement.as_ref() {
            super::validate_remap(&list_work_items_pg(&tx, pid.as_str()).await?, &changes, rep)?;
        }
        let leases = tx.query("SELECT state, access, claimed_work_ids_json FROM project_leases WHERE project_id = $1 AND state IN ('active','negotiating','waiting_for_user','fenced') FOR UPDATE", &[&pid.as_str()]).await.map_err(pg_err)?;
        for (before, item) in changes {
            for row in &leases {
                super::validate_claim(before, item, row.get(0), row.get(1), row.get(2))?;
            }
            if before.project_id != pid || item.project_id != pid || before.id != item.id {
                return Err(ProjectError::InvalidInput("mismatched work update".into()));
            }
            if before.status == WorkItemStatus::Queued
                && item.status == WorkItemStatus::Active
                && !item.depends_on.is_empty()
            {
                super::validate_activation(&list_work_items_pg(&tx, pid.as_str()).await?, item)?;
            }
            if before.depends_on != item.depends_on && replacement.is_none() {
                super::validate_dependencies(
                    &list_work_items_pg(&tx, item.project_id.as_str()).await?,
                    &item.id,
                    &item.depends_on,
                )?;
            }
            let src_json = serde_json::to_string(&item.source_message_ids)?;
            let steer_json = serde_json::to_string(&item.steering_notes)?;
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(item))?;
            let updated_str = format_ts(&item.updated_at);
            let changed = tx
                .execute(
                    "UPDATE work_items
                     SET title = $3,
                         prompt = $4,
                         status = $5,
                         priority = $6,
                         agent_name = $7,
                         source_message_ids_json = $8,
                         steering_notes_json = $9,
                         progress_note = $10,
                         result_summary = $11,
                         updated_at = $12,
                         required_harness = $13,
                         required_model = $14,
                         metadata_json = $15
                     WHERE project_id = $1 AND id = $2 AND status = $16 AND updated_at = $17",
                    &[
                        &item.project_id.as_str(),
                        &item.id.as_str(),
                        &item.title,
                        &item.prompt,
                        &item.status.as_str(),
                        &item.priority,
                        &item.agent_name,
                        &src_json,
                        &steer_json,
                        &item.progress_note,
                        &item.result_summary,
                        &updated_str,
                        &item.required_harness,
                        &item.required_model,
                        &metadata_json,
                        &before.status.as_str(),
                        &format_ts(&before.updated_at),
                    ],
                )
                .await
                .map_err(pg_err)?;
            if changed == 0 {
                return Err(ProjectError::InvalidTransition(format!(
                    "work item {} changed concurrently",
                    item.id
                )));
            }
        }
        let now_str = format_ts(&Utc::now());
        tx.execute(
            "UPDATE projects SET stack_revision = stack_revision + 1, updated_at = $2 WHERE id = $1",
            &[&pid.as_str(), &now_str],
        )
        .await
        .map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(())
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
        let expected_tid = expected_thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let exists = tx
            .query_opt(
                "SELECT 1 FROM projects WHERE id = $1 FOR UPDATE",
                &[&project_id.as_str()],
            )
            .await
            .map_err(pg_err)?;
        if exists.is_none() {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }

        let lease_row = tx
            .query_opt(
                "SELECT project_id, lease_id, thread_id, worker_id, harness_kind, stack_revision,
                        claimed_work_ids_json, state, negotiation_round, baseline_git_head, note,
                        role, owned_paths_json, worktree_path, access, skills_json, context_policy,
                        created_at, updated_at
                 FROM project_leases
                 WHERE project_id = $1 AND lease_id = $2",
                &[&project_id.as_str(), &lease_id],
            )
            .await
            .map_err(pg_err)?;
        let mut lease = lease_row
            .as_ref()
            .map(map_lease_row_pg)
            .transpose()?
            .ok_or_else(|| {
                ProjectError::InvalidTransition(format!(
                    "lease '{lease_id}' not found on project '{project_id}'"
                ))
            })?;

        if !lease.state.is_open() || lease.state.is_fenced() {
            return Err(ProjectError::InvalidTransition(format!(
                "lease '{}' is no longer open (state={})",
                lease.lease_id,
                lease.state.as_str()
            )));
        }
        if let Some(tid) = expected_tid
            && !lease.thread_id.is_empty()
            && lease.thread_id != tid
        {
            return Err(ProjectError::InvalidTransition(format!(
                "lease '{}' is bound to thread '{}', not '{tid}'",
                lease.lease_id, lease.thread_id
            )));
        }

        if !work_ids.is_empty() {
            if lease.access.is_read_only() {
                return Err(ProjectError::InvalidTransition(format!(
                    "read-only lease '{}' cannot settle work item(s) to '{}'",
                    lease.lease_id,
                    target_status.as_str()
                )));
            }
            for wid in work_ids {
                if !lease.claimed_work_ids.is_empty() && !lease.claimed_work_ids.contains(wid) {
                    return Err(ProjectError::InvalidTransition(format!(
                        "work item '{wid}' is not claimed by lease '{}'",
                        lease.lease_id
                    )));
                }
            }
            let other_rows = tx
                .query(
                    "SELECT lease_id, worker_id, harness_kind, claimed_work_ids_json, access, state
                     FROM project_leases
                     WHERE project_id = $1
                       AND lease_id != $2
                       AND state IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                    &[&project_id.as_str(), &lease.lease_id],
                )
                .await
                .map_err(pg_err)?;
            for row in other_rows {
                let other_id: String = row.get(0);
                let other_wid: String = row.get(1);
                let other_hk: String = row.get(2);
                let other_claimed_json: String = row.get(3);
                let other_access: String = row.get(4);
                let fenced = row.get::<_, &str>(5) == "fenced";
                if !fenced && other_access != "read_write" {
                    continue;
                }
                let other_claimed: Vec<WorkItemId> =
                    serde_json::from_str(&other_claimed_json)?;
                for wid in work_ids {
                    if other_claimed.contains(wid)
                        || (fenced
                            && (other_claimed.is_empty()
                                || (other_wid == lease.worker_id.as_str()
                                    && other_hk == lease.harness_kind.as_str())))
                    {
                        return Err(ProjectError::InvalidTransition(format!(
                            "work item '{wid}' is currently claimed by active ReadWrite lease '{other_id}' ({other_hk}@{other_wid})"
                        )));
                    }
                }
            }
        }

        let check_tid = expected_tid.or_else(|| {
            if lease.thread_id.is_empty() {
                None
            } else {
                Some(lease.thread_id.as_str())
            }
        });

        let mut items_to_update = Vec::with_capacity(work_ids.len());
        for wid in work_ids {
            let row = tx
                .query_opt(
                    "SELECT project_id, id, title, prompt, status, priority, agent_name,
                            source_message_ids_json, steering_notes_json, progress_note,
                            result_summary, created_at, updated_at, origin,
                            required_harness, required_model, metadata_json
                     FROM work_items WHERE project_id = $1 AND id = $2",
                    &[&project_id.as_str(), &wid.as_str()],
                )
                .await
                .map_err(pg_err)?;
            let item = row
                .as_ref()
                .map(map_work_item_row_pg)
                .transpose()?
                .ok_or_else(|| ProjectError::WorkItemNotFound {
                    project_id: project_id.to_string(),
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

        let now = Utc::now();
        let now_str = format_ts(&now);
        for item in &mut items_to_update {
            item.status = target_status;
            item.updated_at = now;
            match target_status {
                WorkItemStatus::Completed => {
                    let summary = note
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| "Completed by builder thread".to_string());
                    item.result_summary = Some(summary.clone());
                    item.review_status = WorkReviewStatus::PendingReview;
                    item.push_lifecycle("completed", "project_manager", summary, None);
                }
                WorkItemStatus::Failed => {
                    item.record_failure("project_manager", note);
                }
                _ => {}
            }
            let src_json = serde_json::to_string(&item.source_message_ids)?;
            let steer_json = serde_json::to_string(&item.steering_notes)?;
            let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(item))?;
            tx.execute(
                "UPDATE work_items
                 SET title = $3,
                     prompt = $4,
                     status = $5,
                     priority = $6,
                     agent_name = $7,
                     source_message_ids_json = $8,
                     steering_notes_json = $9,
                     progress_note = $10,
                     result_summary = $11,
                     updated_at = $12,
                     required_harness = $13,
                     required_model = $14,
                     metadata_json = $15
                 WHERE project_id = $1 AND id = $2",
                &[
                    &item.project_id.as_str(),
                    &item.id.as_str(),
                    &item.title,
                    &item.prompt,
                    &item.status.as_str(),
                    &item.priority,
                    &item.agent_name,
                    &src_json,
                    &steer_json,
                    &item.progress_note,
                    &item.result_summary,
                    &now_str,
                    &item.required_harness,
                    &item.required_model,
                    &metadata_json,
                ],
            )
            .await
            .map_err(pg_err)?;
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
                "UPDATE project_leases SET state = $3, updated_at = $4, claimed_work_ids_json = $5
                 WHERE project_id = $1 AND lease_id = $2",
                &[
                    &project_id.as_str(),
                    &lease.lease_id,
                    &lease.state.as_str(),
                    &now_str,
                    &claims,
                ],
            )
            .await
            .map_err(pg_err)?;
        }

        if !items_to_update.is_empty() {
            tx.execute(
                "UPDATE projects
                 SET stack_revision = stack_revision + 1,
                     last_active_at = $2,
                     updated_at = $2
                 WHERE id = $1",
                &[&project_id.as_str(), &now_str],
            )
            .await
            .map_err(pg_err)?;
        } else {
            tx.execute(
                "UPDATE projects
                 SET last_active_at = $2,
                     updated_at = $2
                 WHERE id = $1",
                &[&project_id.as_str(), &now_str],
            )
            .await
            .map_err(pg_err)?;
        }

        tx.commit().await.map_err(pg_err)?;
        Ok((items_to_update, lease))
    }

    async fn upsert_work_item(&self, item: &WorkItem) -> Result<()> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let seq = item
            .id
            .as_str()
            .strip_prefix("wi-")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1);
        let current_next: Option<i64> = tx
            .query_opt(
                "SELECT next_seq FROM work_item_counters WHERE project_id = $1 FOR UPDATE",
                &[&item.project_id.as_str()],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        let next_seq = (current_next.unwrap_or(1) as u64).max(seq + 1) as i64;
        tx.execute(
            "INSERT INTO work_item_counters (project_id, next_seq) VALUES ($1, $2)
             ON CONFLICT (project_id) DO UPDATE SET next_seq = GREATEST(work_item_counters.next_seq, EXCLUDED.next_seq)",
            &[&item.project_id.as_str(), &next_seq],
        )
        .await
        .map_err(pg_err)?;

        let src_json = serde_json::to_string(&item.source_message_ids)?;
        let steer_json = serde_json::to_string(&item.steering_notes)?;
        let metadata_json = serde_json::to_string(&WorkItemMetadata::from_item(item))?;
        let seq_i = seq as i64;
        let created_str = format_ts(&item.created_at);
        let updated_str = format_ts(&item.updated_at);

        tx.execute(
            "INSERT INTO work_items (
                project_id, id, seq, title, prompt, status, priority, agent_name,
                source_message_ids_json, steering_notes_json, progress_note, result_summary,
                created_at, updated_at, origin, required_harness, required_model, metadata_json
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
             ON CONFLICT (project_id, id) DO UPDATE SET
                title = EXCLUDED.title,
                prompt = EXCLUDED.prompt,
                status = EXCLUDED.status,
                priority = EXCLUDED.priority,
                agent_name = EXCLUDED.agent_name,
                source_message_ids_json = EXCLUDED.source_message_ids_json,
                steering_notes_json = EXCLUDED.steering_notes_json,
                progress_note = EXCLUDED.progress_note,
                result_summary = EXCLUDED.result_summary,
                updated_at = EXCLUDED.updated_at,
                origin = EXCLUDED.origin,
                required_harness = EXCLUDED.required_harness,
                required_model = EXCLUDED.required_model,
                metadata_json = EXCLUDED.metadata_json",
            &[
                &item.project_id.as_str(),
                &item.id.as_str(),
                &seq_i,
                &item.title,
                &item.prompt,
                &item.status.as_str(),
                &item.priority,
                &item.agent_name,
                &src_json,
                &steer_json,
                &item.progress_note,
                &item.result_summary,
                &created_str,
                &updated_str,
                &item.origin,
                &item.required_harness,
                &item.required_model,
                &metadata_json,
            ],
        )
        .await
        .map_err(pg_err)?;

        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }

    async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        list_work_items_pg(&client, project_id.as_str()).await
    }

    async fn project_stack(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<ProjectStack> {
        let client = self.pool.get().await.map_err(pool_err)?;
        if get_project_pg(&client, project_id.as_str()).await?.is_none() {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        let items = list_work_items_pg(&client, project_id.as_str()).await?;
        Ok(build_stack(items, recent_terminal_limit))
    }

    async fn project_snapshot(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<Option<ProjectSnapshot>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let Some(project) = get_project_pg(&client, project_id.as_str()).await? else {
            return Ok(None);
        };
        let items = list_work_items_pg(&client, project_id.as_str()).await?;
        Ok(Some(ProjectSnapshot {
            project,
            stack: build_stack(items, recent_terminal_limit),
        }))
    }

    async fn global_context(&self, recent_terminal_limit: usize) -> Result<GlobalProjectContext> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let projects = list_projects_pg(&client).await?;
        let mut snapshots = Vec::with_capacity(projects.len());
        for project in projects {
            let items = list_work_items_pg(&client, project.id.as_str()).await?;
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
    }

    async fn upsert_artifact(&self, artifact: &ProjectArtifact) -> Result<()> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let json = serde_json::to_string(artifact)?;
        let created_str = format_ts(&artifact.created_at);
        let updated_str = format_ts(&artifact.updated_at);
        let purged_str = artifact.purged_at.as_ref().map(format_ts);
        let viewed_str = artifact.viewed_at.as_ref().map(format_ts);
        client
            .execute(
                "INSERT INTO project_artifacts (project_id, artifact_id, artifact_json, created_at, updated_at, purged_at, viewed_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (project_id, artifact_id) DO UPDATE SET
                   artifact_json = EXCLUDED.artifact_json,
                   updated_at = EXCLUDED.updated_at,
                   purged_at = EXCLUDED.purged_at,
                   viewed_at = EXCLUDED.viewed_at",
                &[
                    &artifact.project_id.as_str(),
                    &artifact.id.as_str(),
                    &json,
                    &created_str,
                    &updated_str,
                    &purged_str,
                    &viewed_str,
                ],
            )
            .await
            .map_err(pg_err)?;
        Ok(())
    }

    async fn get_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<ProjectArtifact>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let raw: Option<String> = client
            .query_opt(
                "SELECT artifact_json FROM project_artifacts WHERE project_id = $1 AND artifact_id = $2",
                &[&project_id.as_str(), &artifact_id],
            )
            .await
            .map_err(pg_err)?
            .map(|r| r.get(0));
        match raw {
            Some(s) => Ok(Some(serde_json::from_str::<ProjectArtifact>(&s)?)),
            None => Ok(None),
        }
    }

    async fn list_artifacts(
        &self,
        project_id: Option<&ProjectId>,
        include_purged: bool,
        limit: usize,
    ) -> Result<Vec<ProjectArtifact>> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let purged_clause = if include_purged {
            "TRUE"
        } else {
            "purged_at IS NULL"
        };
        let limit_clause = if limit > 0 {
            format!(" LIMIT {}", limit as i64)
        } else {
            String::new()
        };
        let rows = if let Some(pid) = project_id {
            let sql = format!(
                "SELECT artifact_json FROM project_artifacts
                 WHERE project_id = $1 AND {purged_clause}
                 ORDER BY created_at DESC, artifact_id ASC{limit_clause}"
            );
            client
                .query(&sql, &[&pid.as_str()])
                .await
                .map_err(pg_err)?
        } else {
            let sql = format!(
                "SELECT artifact_json FROM project_artifacts
                 WHERE {purged_clause}
                 ORDER BY created_at DESC, artifact_id ASC{limit_clause}"
            );
            client.query(&sql, &[]).await.map_err(pg_err)?
        };
        let mut out = Vec::new();
        for row in rows {
            let raw: String = row.get(0);
            if let Ok(art) = serde_json::from_str::<ProjectArtifact>(&raw)
                && (include_purged || !art.is_purged())
            {
                out.push(art);
            }
        }
        Ok(out)
    }

    async fn prune_closed_leases(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        max_keep_per_project: usize,
    ) -> Result<usize> {
        let cutoff = format_ts(&older_than);
        let keep = max_keep_per_project.max(1) as i64;
        let mut client = self.pool.get().await.map_err(pool_err)?;
        let tx = client.transaction().await.map_err(pg_err)?;
        let mut deleted = tx
            .execute(
                "DELETE FROM project_leases
                 WHERE state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                   AND updated_at < $1",
                &[&cutoff],
            )
            .await
            .map_err(pg_err)? as usize;
        let pid_rows = tx
            .query(
                "SELECT DISTINCT project_id FROM project_leases
                 WHERE state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')",
                &[],
            )
            .await
            .map_err(pg_err)?;
        for row in pid_rows {
            let pid: String = row.get(0);
            deleted += tx
                .execute(
                    "DELETE FROM project_leases
                     WHERE project_id = $1
                       AND state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                       AND lease_id NOT IN (
                           SELECT lease_id FROM project_leases
                           WHERE project_id = $1
                             AND state NOT IN ('active', 'negotiating', 'waiting_for_user', 'fenced')
                           ORDER BY updated_at DESC
                           LIMIT $2
                       )",
                    &[&pid, &keep],
                )
                .await
                .map_err(pg_err)? as usize;
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(deleted)
    }

    async fn prune_purged_artifacts(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        let cutoff = format_ts(&older_than);
        let client = self.pool.get().await.map_err(pool_err)?;
        let deleted = client
            .execute(
                "DELETE FROM project_artifacts
                 WHERE purged_at IS NOT NULL AND purged_at < $1",
                &[&cutoff],
            )
            .await
            .map_err(pg_err)?;
        Ok(deleted as usize)
    }

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<bool> {
        let client = self.pool.get().await.map_err(pool_err)?;
        let changed = client
            .execute(
                "DELETE FROM project_artifacts WHERE project_id = $1 AND artifact_id = $2",
                &[&project_id.as_str(), &artifact_id],
            )
            .await
            .map_err(pg_err)?;
        Ok(changed > 0)
    }

    async fn clear_all(&self) -> Result<()> {
        let mut client = self.pool.get().await.map_err(pool_err)?;
        // L2: Use transactional `DELETE FROM` instead of `TRUNCATE TABLE` to avoid ACCESS EXCLUSIVE locks.
        let tx = client.transaction().await.map_err(pg_err)?;
        for table in [
            "project_artifacts",
            "project_watermarks",
            "composable_contexts",
            "scheduled_tasks",
            "work_items",
            "work_item_counters",
            "project_threads",
            "harness_events",
            "project_agent_profiles",
            "project_leases",
            "projects",
        ] {
            tx.execute(&format!("DELETE FROM {table}"), &[])
                .await
                .map_err(pg_err)?;
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }
}

async fn get_project_pg(
    client: &deadpool_postgres::Client,
    project_id: &str,
) -> Result<Option<Project>> {
    let row = client
        .query_opt(
            "SELECT id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at
             FROM projects WHERE id = $1",
            &[&project_id],
        )
        .await
        .map_err(pg_err)?;
    row.as_ref().map(map_project_row_pg).transpose()
}

async fn list_projects_pg(client: &deadpool_postgres::Client) -> Result<Vec<Project>> {
    let rows = client
        .query(
            "SELECT id, name, aliases_json, summary, repo_path, properties_json, stack_revision, default_agent, created_at, updated_at, last_active_at
             FROM projects ORDER BY last_active_at DESC, id ASC",
            &[],
        )
        .await
        .map_err(pg_err)?;
    rows.iter().map(map_project_row_pg).collect()
}

async fn list_work_items_pg(
    client: &impl deadpool_postgres::GenericClient,
    project_id: &str,
) -> Result<Vec<WorkItem>> {
    let rows = client
        .query(
            "SELECT project_id, id, title, prompt, status, priority, agent_name,
                    source_message_ids_json, steering_notes_json, progress_note,
                    result_summary, created_at, updated_at, origin,
                    required_harness, required_model, metadata_json
             FROM work_items
             WHERE project_id = $1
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
            &[&project_id],
        )
        .await
        .map_err(pg_err)?;
    rows.iter().map(map_work_item_row_pg).collect()
}

fn map_project_row_pg(row: &Row) -> Result<Project> {
    let id: String = row.get(0);
    let name: String = row.get(1);
    let aliases_json: String = row.get(2);
    let summary: String = row.get(3);
    let repo_path: Option<String> = row.get(4);
    let properties_json: String = row.get(5);
    let stack_revision: i64 = row.get(6);
    let default_agent: String = row.get(7);
    let created_at: String = row.get(8);
    let updated_at: String = row.get(9);
    let last_active_at: String = row.get(10);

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
}

fn map_lease_row_pg(row: &Row) -> Result<StackLease> {
    let project_id: String = row.get(0);
    let lease_id: String = row.get(1);
    let thread_id: String = row.get(2);
    let worker_id: String = row.get(3);
    let harness_kind: String = row.get(4);
    let stack_revision: i64 = row.get(5);
    let claimed_json: String = row.get(6);
    let state: String = row.get(7);
    let negotiation_round: i64 = row.get(8);
    let baseline_git_head: Option<String> = row.get(9);
    let note: Option<String> = row.get(10);
    let role: Option<String> = row.get(11);
    let owned_paths_json: String = row.get(12);
    let worktree_path: Option<String> = row.get(13);
    let access: String = row.get(14);
    let skills_json: String = row.get(15);
    let context_policy: String = row.get(16);
    let created_at: String = row.get(17);
    let updated_at: String = row.get(18);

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
}

fn map_harness_event_row_pg(row: &Row) -> Result<HarnessEventRecord> {
    let project_id: String = row.get(0);
    let seq: i64 = row.get(1);
    let thread_id: String = row.get(2);
    let worker_id: String = row.get(3);
    let harness_kind: String = row.get(4);
    let lease_id: Option<String> = row.get(5);
    let stack_revision: i64 = row.get(6);
    let event_type: String = row.get(7);
    let summary: String = row.get(8);
    let raw_json: String = row.get(9);
    let timestamp: String = row.get(10);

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
}

fn map_thread_row_pg(row: &Row) -> Result<TrackedThread> {
    let project_id: String = row.get(0);
    let thread_id: String = row.get(1);
    let worker_id: String = row.get(2);
    let harness_kind: String = row.get(3);
    let session_ref: String = row.get(4);
    let model: String = row.get(5);
    let requested_model: Option<String> = row.get(6);
    let effective_permissions_json: Option<String> = row.get(7);
    let ownership: String = row.get(8);
    let status: String = row.get(9);
    let active_tool: Option<String> = row.get(10);
    let active_turn_id: Option<String> = row.get(11);
    let provider_backoff_json: Option<String> = row.get(12);
    let paired_state_json: Option<String> = row.get(13);
    let cursor: i64 = row.get(14);
    let rolling_summary: String = row.get(15);
    let active_work_ids_json: String = row.get(16);
    let updated_at: String = row.get(17);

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
}

fn map_work_item_row_pg(row: &Row) -> Result<WorkItem> {
    let project_id: String = row.get(0);
    let id: String = row.get(1);
    let title: String = row.get(2);
    let prompt: String = row.get(3);
    let status: String = row.get(4);
    let priority: i32 = row.get(5);
    let agent_name: String = row.get(6);
    let src_json: String = row.get(7);
    let steer_json: String = row.get(8);
    let progress_note: Option<String> = row.get(9);
    let result_summary: Option<String> = row.get(10);
    let created_at: String = row.get(11);
    let updated_at: String = row.get(12);
    let origin: String = row.get(13);
    let required_harness: Option<String> = row.get(14);
    let required_model: Option<String> = row.get(15);
    let metadata_json: String = row.get(16);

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
}

fn pg_err(err: tokio_postgres::Error) -> ProjectError {
    ProjectError::Store(err.to_string())
}

fn pool_err(err: deadpool_postgres::PoolError) -> ProjectError {
    ProjectError::Store(err.to_string())
}

#[cfg(test)]
#[tokio::test]
async fn wi70_t11_t21_postgres_advancement_fault_and_restart() {
    use super::sqlite::schedule_tests::{check, schedules};
    let Ok(url) = std::env::var("ANVIL_TEST_WI70_POSTGRES_URL") else {
        return;
    };
    let (client, conn) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(conn);
    let schema = format!("schedules_{}", uuid::Uuid::new_v4().simple());
    client
        .batch_execute(&format!(
            "CREATE SCHEMA {schema}; SET search_path TO {schema}"
        ))
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let dsn = format!("{url}{sep}options=-csearch_path%3D{schema}");
    let store = PostgresProjectStore::connect(&dsn).await.unwrap();
    client.batch_execute("CREATE FUNCTION deny_update() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'blocked'; END $$;
        CREATE TRIGGER deny BEFORE UPDATE ON scheduled_tasks FOR EACH ROW EXECUTE FUNCTION deny_update()").await.unwrap();
    let tasks = schedules();
    for task in &tasks {
        check(&store, task, true).await;
    }
    drop(store);
    client
        .batch_execute("DROP TRIGGER deny ON scheduled_tasks")
        .await
        .unwrap();
    let store = PostgresProjectStore::connect(&dsn).await.unwrap();
    for task in &tasks {
        check(&store, task, false).await;
    }
    drop(store);
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
