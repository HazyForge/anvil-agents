use std::path::Path;

use anvil_tools::ComposableContext;
use async_trait::async_trait;

use crate::error::Result;
use crate::types::{
    AgentProfile, GitRepoSnapshot, GlobalProjectContext, HarnessEventRecord, KbDoc, LeaseState,
    NewHarnessEvent, NewWorkItem, Project, ProjectArtifact, ProjectId, ProjectProperties,
    ProjectSnapshot, ProjectStack, ScheduledTask, StackLease, TrackedThread, WorkItem, WorkItemId,
    WorkItemStatus,
};

/// Swappable database adapter for projects and per-project job stacks.
#[async_trait]
pub trait ProjectStore: Send + Sync {
    /// Insert or update a tracked project.
    async fn upsert_project(&self, project: &Project) -> Result<()>;

    /// Fetch a single project by canonical ID.
    async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>>;

    /// List all tracked projects ordered most-recently-active first (`last_active_at DESC`).
    async fn list_projects(&self) -> Result<Vec<Project>>;

    /// Bump a project's `last_active_at` timestamp to now.
    async fn touch_project(&self, project_id: &ProjectId) -> Result<()>;

    /// Update a project's rolling high-level summary (and `updated_at` / `last_active_at`).
    async fn update_project_summary(&self, project_id: &ProjectId, summary: &str) -> Result<()>;

    /// Persist updated dedicated project properties (e.g. `git_repo`, preferred harness/model, pause state).
    async fn update_project_properties(
        &self,
        project_id: &ProjectId,
        properties: &ProjectProperties,
    ) -> Result<Project>;

    /// Upsert a tracked builder thread (managed or external read-only) for a project.
    async fn upsert_thread(&self, thread: &TrackedThread) -> Result<()>;

    /// List all tracked builder threads for a project (managed first, then newest updated).
    async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>>;

    /// Upsert a `StackLease` record (at most one open lease per `(worker_id, harness_kind)` per project,
    /// allowing distinct builders to hold concurrent scoped leases without clobbering each other, while
    /// transactionally rejecting overlapping `claimed_work_ids` across distinct open ReadWrite owners).
    async fn upsert_lease(&self, lease: &StackLease) -> Result<()>;

    /// Atomically upsert a `StackLease` AND return the exact sibling leases displaced to `Released`
    /// inside the same storage transaction (preventing TOCTOU dropped release events — ANV-27).
    async fn upsert_lease_returning_displaced(&self, lease: &StackLease) -> Result<Vec<StackLease>> {
        self.upsert_lease(lease).await?;
        Ok(Vec::new())
    }

    /// Close only the exact open ownership that was confirmed stopped, including a prior fence.
    async fn release_terminated_lease(&self, lease: &StackLease) -> Result<()> {
        let _ = lease;
        Err(crate::error::ProjectError::Store(
            "store does not support confirmed lease release".into(),
        ))
    }

    /// Idempotent, side-effect-free lease replication upsert (AA-002): preserves exact timestamps,
    /// does not mutate sibling leases, and ignores stale updates with older `updated_at` or attempts
    /// to re-open an already closed lease at `<= updated_at`.
    async fn upsert_lease_replicated(&self, lease: &StackLease) -> Result<()> {
        self.upsert_lease(lease).await
    }

    /// Fetch the most recent open `StackLease` (`Active`, `Negotiating`, or `WaitingForUser`), if any.
    async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>>;

    /// List ALL currently open `StackLease`s (`Active`, `Negotiating`, or `WaitingForUser`) for a project (newest first).
    async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>>;

    /// List `StackLease` history for a project (newest first).
    async fn list_leases(&self, project_id: &ProjectId, limit: usize) -> Result<Vec<StackLease>>;

    /// Insert or replace a per-project Floor / Specialist [`AgentProfile`].
    async fn upsert_agent_profile(&self, profile: &AgentProfile) -> Result<()>;

    /// Fetch one [`AgentProfile`] by `(project_id, profile_id)`.
    async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>>;

    /// List all [`AgentProfile`]s registered on a project (ordered by `id ASC`).
    async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>>;

    /// List all [`AgentProfile`]s registered across all scopes (including global `"*"` profiles).
    async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>>;

    /// Remove an [`AgentProfile`] from a scope/project (returns `true` if one existed).
    async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool>;

    /// Insert or update a durable [`ScheduledTask`] on the Global Scheduler.
    async fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()>;

    /// Commit only against the enumerated revision. Recheck admission after waiting
    /// for the database lock and before commit. Unsupported stores fail closed.
    async fn advance_scheduled_task(
        &self,
        _expected: &ScheduledTask,
        _next: &ScheduledTask,
        _admitted: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Fetch one [`ScheduledTask`] by ID.
    async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>>;

    /// List [`ScheduledTask`]s globally (`project_id = None`) or filtered to one project.
    async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>>;

    /// Delete a [`ScheduledTask`] by ID (returns `true` if one existed).
    async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool>;

    /// Insert or update an application-level named [`ComposableContext`].
    async fn upsert_composable_context(&self, context: &ComposableContext) -> Result<()>;

    /// Fetch one [`ComposableContext`] by ID.
    async fn get_composable_context(&self, context_id: &str) -> Result<Option<ComposableContext>>;

    /// List all application-level [`ComposableContext`]s ordered by priority/id.
    async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>>;

    /// Delete a [`ComposableContext`] by ID (returns `true` if one existed).
    async fn delete_composable_context(&self, context_id: &str) -> Result<bool>;

    /// Durable stack-drain watermark (`last_drained_work_id`) per project so daemon restarts never re-fire old batches.
    async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>>;

    /// Persist stack-drain watermark (`last_drained_work_id`) for a project.
    async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()>;

    /// Durably append one verbatim event record emitted by a builder harness.
    async fn append_harness_event(&self, event: NewHarnessEvent) -> Result<HarnessEventRecord>;

    /// Insert or replace a harness event record preserving its exact `(project_id, seq)` and timestamp
    /// (used for profile switching and snapshot restore).
    async fn upsert_harness_event(&self, record: &HarnessEventRecord) -> Result<()>;

    /// Batch-insert or replace harness event records in one transaction (used during snapshot restore).
    async fn upsert_harness_events_batch(&self, records: &[HarnessEventRecord]) -> Result<()> {
        for rec in records {
            self.upsert_harness_event(rec).await?;
        }
        Ok(())
    }

    /// Query stored verbatim harness events for a project (`seq > after_seq`, ascending, capped at `limit`).
    async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>>;

    /// Query the latest `limit` stored verbatim harness events for a project (returned oldest -> newest
    /// in ascending `seq` order) alongside the true total stored event count for that project.
    async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)>;

    /// Retain at most the newest `max_per_project` verbatim harness events per project so long-running
    /// SQLite stores and snapshots stay bounded. Returns total rows deleted across all projects.
    async fn prune_harness_events(&self, max_per_project: usize) -> Result<usize> {
        let _ = max_per_project;
        Ok(0)
    }

    /// Prune closed (`released`/`aborted`/`superseded`/`expired`) `project_leases` rows older than
    /// `older_than` while keeping at most `max_keep_per_project` recent closed leases per project (`H4`).
    async fn prune_closed_leases(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        max_keep_per_project: usize,
    ) -> Result<usize> {
        let _ = (older_than, max_keep_per_project);
        Ok(0)
    }

    /// Delete aged purged `project_artifacts` tombstones whose `purged_at < older_than` (`H4`).
    async fn prune_purged_artifacts(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        let _ = older_than;
        Ok(0)
    }

    /// Run a SQLite WAL checkpoint (`PASSIVE` or `TRUNCATE`) to prevent unbounded `-wal` file growth.
    async fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        let _ = truncate;
        Ok(())
    }

    /// Atomically allocate the next monotonic `wi-N` ID and enqueue a new `Queued` work item.
    async fn enqueue_work(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem>;

    /// Atomically claim the top `Queued` work item (by `priority DESC, created_at ASC`) and
    /// transition it to `Active` ONLY if no `Active` work item currently exists on this project.
    ///
    /// Returns `Ok(None)` if an item is already `Active` or the queue is empty.
    async fn activate_next_work(&self, project_id: &ProjectId) -> Result<Option<WorkItem>>;

    /// Fetch a specific work item.
    async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>>;

    /// Persist changes to an existing work item (status, steering notes, progress, prompt, result).
    async fn update_work_item(&self, item: &WorkItem) -> Result<()>;

    /// Compare original status and revision and check lease ownership under the project lock.
    async fn compare_and_update_work(
        &self,
        _changes: &[(WorkItem, WorkItem)],
        _replacement: Option<&WorkItemId>,
    ) -> Result<()> {
        Err(crate::error::ProjectError::Store(
            "atomic work updates unsupported".into(),
        ))
    }

    async fn claim_stack_drain(
        &self,
        _project: &ProjectId,
        _profile: &str,
        _signature: &str,
    ) -> Result<bool> {
        Err(crate::error::ProjectError::Store(
            "atomic drain claims unsupported".into(),
        ))
    }

    /// Atomically validate that `lease_id` is still open (and matches `expected_thread_id`, if
    /// provided) and that none of `work_ids` are claimed by a different open ReadWrite lease or
    /// assigned to a different thread, then transition `work_ids` to `target_status` (`Completed`
    /// or `Failed`) and optionally close the lease (`release_state`).
    ///
    /// Returns `(updated_work_items, updated_lease)` on success, or `ProjectError::InvalidTransition`
    /// without mutating any work item or lease if the originating execution identity is stale.
    #[allow(clippy::too_many_arguments)]
    async fn settle_work_for_lease(
        &self,
        project_id: &ProjectId,
        lease_id: &str,
        expected_thread_id: Option<&str>,
        work_ids: &[WorkItemId],
        target_status: WorkItemStatus,
        note: Option<&str>,
        release_state: Option<LeaseState>,
    ) -> Result<(Vec<WorkItem>, StackLease)>;

    /// Insert or replace a work item preserving its exact `WorkItemId` (used for peer replication
    /// and snapshot restore) while advancing the project's work-item sequence counter past it.
    async fn upsert_work_item(&self, item: &WorkItem) -> Result<()>;

    /// List all work items for a project ordered: Active -> Queued (priority DESC, created_at ASC) -> Terminal (updated_at DESC).
    async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>>;

    /// Assemble the current [`ProjectStack`] for a project.
    async fn project_stack(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<ProjectStack>;

    /// Assemble one [`ProjectSnapshot`] (`project + stack`).
    async fn project_snapshot(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<Option<ProjectSnapshot>>;

    /// Assemble the global [`GlobalProjectContext`] across all tracked projects (most recently active first).
    async fn global_context(&self, recent_terminal_limit: usize) -> Result<GlobalProjectContext>;

    /// Persist or update a first-class [`ProjectArtifact`] (image, video, audio, document).
    async fn upsert_artifact(&self, _artifact: &ProjectArtifact) -> Result<()> {
        Ok(())
    }

    /// Fetch a single [`ProjectArtifact`] by `(project_id, artifact_id)`.
    async fn get_artifact(
        &self,
        _project_id: &ProjectId,
        _artifact_id: &str,
    ) -> Result<Option<ProjectArtifact>> {
        Ok(None)
    }

    /// List [`ProjectArtifact`]s (newest first) for one project or across all projects (`None`).
    async fn list_artifacts(
        &self,
        _project_id: Option<&ProjectId>,
        _include_purged: bool,
        _limit: usize,
    ) -> Result<Vec<ProjectArtifact>> {
        Ok(Vec::new())
    }

    /// Permanently remove a [`ProjectArtifact`] metadata row (returns `true` if one existed).
    async fn delete_artifact(
        &self,
        _project_id: &ProjectId,
        _artifact_id: &str,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Clear all project, work-item, thread, lease, harness-event, profile, context, schedule,
    /// watermark, and artifact tables (used by `ResetRuntime` and transactional snapshot restore).
    async fn clear_all(&self) -> Result<()>;
}

/// Swappable adapter for per-project knowledge base documents (local `.md` files first).
#[async_trait]
pub trait KnowledgeBase: Send + Sync {
    async fn ensure_project_kb(&self, project: &Project) -> Result<()>;
    async fn list_docs(&self, project_id: &ProjectId) -> Result<Vec<KbDoc>>;
    async fn read_doc(&self, project_id: &ProjectId, slug: &str) -> Result<Option<KbDoc>>;
    async fn write_doc(
        &self,
        project_id: &ProjectId,
        slug: &str,
        title: &str,
        content: &str,
    ) -> Result<KbDoc>;
    async fn search_docs(&self, project_id: &ProjectId, query: &str) -> Result<Vec<KbDoc>>;
    async fn summarize_kb(&self, project_id: &ProjectId, max_chars: usize) -> Result<String>;
}

/// Swappable adapter for reading a project's local Git log plinth.
#[async_trait]
pub trait GitLogReader: Send + Sync {
    async fn read_repo_snapshot(
        &self,
        repo_path: &Path,
        max_commits: usize,
    ) -> Result<GitRepoSnapshot>;
}
