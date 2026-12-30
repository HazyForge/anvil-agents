//! Ephemeral in-memory [`ProjectStore`] backed directly by [`SqliteProjectStore::in_memory`]
//! so tests and in-memory runtimes share 100% identical SQLite schema, ordering, lease-fencing,
//! and transactional semantics with persistent production storage (zero dual-store drift).

use anvil_tools::ComposableContext;
use async_trait::async_trait;

use crate::error::Result;
use crate::ports::ProjectStore;
use crate::store::sqlite::SqliteProjectStore;
use crate::types::{
    AgentProfile, GlobalProjectContext, HarnessEventRecord, LeaseState, NewHarnessEvent,
    NewWorkItem, Project, ProjectArtifact, ProjectId, ProjectProperties, ProjectSnapshot,
    ProjectStack, ScheduledTask, StackLease, TrackedThread, WorkItem, WorkItemId, WorkItemStatus,
};

/// Thread-safe ephemeral in-memory [`ProjectStore`] backed by in-memory SQLite.
#[derive(Clone)]
pub struct InMemoryProjectStore {
    inner: SqliteProjectStore,
}

impl Default for InMemoryProjectStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryProjectStore {
    pub fn new() -> Self {
        Self {
            inner: SqliteProjectStore::in_memory()
                .expect("in-memory SQLite project store initialization"),
        }
    }
}

#[async_trait]
impl ProjectStore for InMemoryProjectStore {
    async fn upsert_project(&self, project: &Project) -> Result<()> {
        self.inner.upsert_project(project).await
    }

    async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        self.inner.get_project(project_id).await
    }

    async fn list_projects(&self) -> Result<Vec<Project>> {
        self.inner.list_projects().await
    }

    async fn touch_project(&self, project_id: &ProjectId) -> Result<()> {
        self.inner.touch_project(project_id).await
    }

    async fn update_project_summary(&self, project_id: &ProjectId, summary: &str) -> Result<()> {
        self.inner.update_project_summary(project_id, summary).await
    }

    async fn update_project_properties(
        &self,
        project_id: &ProjectId,
        properties: &ProjectProperties,
    ) -> Result<Project> {
        self.inner
            .update_project_properties(project_id, properties)
            .await
    }

    async fn upsert_thread(&self, thread: &TrackedThread) -> Result<()> {
        self.inner.upsert_thread(thread).await
    }

    async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>> {
        self.inner.list_threads(project_id).await
    }

    async fn upsert_lease(&self, lease: &StackLease) -> Result<()> {
        self.inner.upsert_lease(lease).await
    }

    async fn upsert_lease_returning_displaced(&self, lease: &StackLease) -> Result<Vec<StackLease>> {
        self.inner.upsert_lease_returning_displaced(lease).await
    }

    /// Close only the exact open ownership that was confirmed stopped, including a prior fence.
    async fn release_terminated_lease(&self, lease: &StackLease) -> Result<()> {
        self.inner.release_terminated_lease(lease).await
    }

    async fn upsert_lease_replicated(&self, lease: &StackLease) -> Result<()> {
        self.inner.upsert_lease_replicated(lease).await
    }

    async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>> {
        self.inner.get_active_lease(project_id).await
    }

    async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>> {
        self.inner.list_active_leases(project_id).await
    }

    async fn list_leases(&self, project_id: &ProjectId, limit: usize) -> Result<Vec<StackLease>> {
        self.inner.list_leases(project_id, limit).await
    }

    async fn upsert_agent_profile(&self, profile: &AgentProfile) -> Result<()> {
        self.inner.upsert_agent_profile(profile).await
    }

    async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        self.inner.get_agent_profile(project_id, profile_id).await
    }

    async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>> {
        self.inner.list_agent_profiles(project_id).await
    }

    async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        self.inner.list_all_agent_profiles().await
    }

    async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool> {
        self.inner
            .delete_agent_profile(project_id, profile_id)
            .await
    }

    async fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        self.inner.upsert_scheduled_task(task).await
    }

    async fn advance_scheduled_task(
        &self,
        expected: &ScheduledTask,
        next: &ScheduledTask,
        admitted: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<bool> {
        self.inner
            .advance_scheduled_task(expected, next, admitted)
            .await
    }

    async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>> {
        self.inner.get_scheduled_task(task_id).await
    }

    async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>> {
        self.inner.list_scheduled_tasks(project_id).await
    }

    async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool> {
        self.inner.delete_scheduled_task(task_id).await
    }

    async fn upsert_composable_context(&self, context: &ComposableContext) -> Result<()> {
        self.inner.upsert_composable_context(context).await
    }

    async fn get_composable_context(&self, context_id: &str) -> Result<Option<ComposableContext>> {
        self.inner.get_composable_context(context_id).await
    }

    async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>> {
        self.inner.list_composable_contexts().await
    }

    async fn delete_composable_context(&self, context_id: &str) -> Result<bool> {
        self.inner.delete_composable_context(context_id).await
    }

    async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>> {
        self.inner.get_stack_drain_watermark(project_id).await
    }

    async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()> {
        self.inner
            .set_stack_drain_watermark(project_id, work_item_id)
            .await
    }

    async fn append_harness_event(&self, event: NewHarnessEvent) -> Result<HarnessEventRecord> {
        self.inner.append_harness_event(event).await
    }

    async fn upsert_harness_event(&self, record: &HarnessEventRecord) -> Result<()> {
        self.inner.upsert_harness_event(record).await
    }

    async fn upsert_harness_events_batch(&self, records: &[HarnessEventRecord]) -> Result<()> {
        self.inner.upsert_harness_events_batch(records).await
    }

    async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>> {
        self.inner
            .list_harness_events(project_id, after_seq, limit)
            .await
    }

    async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)> {
        self.inner
            .list_recent_harness_events(project_id, limit)
            .await
    }

    async fn prune_harness_events(&self, max_per_project: usize) -> Result<usize> {
        self.inner.prune_harness_events(max_per_project).await
    }

    async fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        self.inner.checkpoint_wal(truncate).await
    }

    async fn enqueue_work(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem> {
        self.inner.enqueue_work(project_id, input).await
    }

    async fn activate_next_work(&self, project_id: &ProjectId) -> Result<Option<WorkItem>> {
        self.inner.activate_next_work(project_id).await
    }

    async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>> {
        self.inner.get_work_item(project_id, id).await
    }

    async fn prune_closed_leases(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        keep: usize,
    ) -> Result<usize> {
        self.inner.prune_closed_leases(older_than, keep).await
    }

    async fn prune_purged_artifacts(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        self.inner.prune_purged_artifacts(older_than).await
    }

    async fn compare_and_update_work(
        &self,
        changes: &[(WorkItem, WorkItem)],
        replacement: Option<&WorkItemId>,
    ) -> Result<()> {
        self.inner
            .compare_and_update_work(changes, replacement)
            .await
    }

    async fn claim_stack_drain(
        &self,
        project: &ProjectId,
        profile: &str,
        signature: &str,
    ) -> Result<bool> {
        self.inner
            .claim_stack_drain(project, profile, signature)
            .await
    }

    async fn update_work_item(&self, item: &WorkItem) -> Result<()> {
        self.inner.update_work_item(item).await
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
        self.inner
            .settle_work_for_lease(
                project_id,
                lease_id,
                expected_thread_id,
                work_ids,
                target_status,
                note,
                release_state,
            )
            .await
    }

    async fn upsert_work_item(&self, item: &WorkItem) -> Result<()> {
        self.inner.upsert_work_item(item).await
    }

    async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>> {
        self.inner.list_work_items(project_id).await
    }

    async fn project_stack(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<ProjectStack> {
        self.inner
            .project_stack(project_id, recent_terminal_limit)
            .await
    }

    async fn project_snapshot(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<Option<ProjectSnapshot>> {
        self.inner
            .project_snapshot(project_id, recent_terminal_limit)
            .await
    }

    async fn global_context(&self, recent_terminal_limit: usize) -> Result<GlobalProjectContext> {
        self.inner.global_context(recent_terminal_limit).await
    }

    async fn upsert_artifact(&self, artifact: &ProjectArtifact) -> Result<()> {
        self.inner.upsert_artifact(artifact).await
    }

    async fn get_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<ProjectArtifact>> {
        self.inner.get_artifact(project_id, artifact_id).await
    }

    async fn list_artifacts(
        &self,
        project_id: Option<&ProjectId>,
        include_purged: bool,
        limit: usize,
    ) -> Result<Vec<ProjectArtifact>> {
        self.inner
            .list_artifacts(project_id, include_purged, limit)
            .await
    }

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<bool> {
        self.inner.delete_artifact(project_id, artifact_id).await
    }

    async fn clear_all(&self) -> Result<()> {
        self.inner.clear_all().await
    }
}

pub(crate) fn build_stack(items: Vec<WorkItem>, recent_terminal_limit: usize) -> ProjectStack {
    let mut active_items = Vec::new();
    let mut queued = Vec::new();
    let mut recent_terminal = Vec::new();

    for item in items {
        match item.status {
            WorkItemStatus::Active => active_items.push(item),
            WorkItemStatus::Queued => queued.push(item),
            _ => {
                if recent_terminal.len() < recent_terminal_limit {
                    recent_terminal.push(item);
                }
            }
        }
    }

    let active = active_items.first().cloned();
    ProjectStack {
        active,
        active_items,
        queued,
        recent_terminal,
    }
}
