use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anvil_tools::ComposableContext;
use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::RwLock;

use crate::error::{ProjectError, Result};
use crate::ports::ProjectStore;
use crate::types::{
    AgentProfile, GLOBAL_AGENT_SCOPE, GlobalProjectContext, HarnessEventRecord, LeaseAccess,
    LeaseState, NewHarnessEvent, NewWorkItem, Project, ProjectArtifact, ProjectId,
    ProjectProperties, ProjectSnapshot, ProjectStack, ScheduledTask, StackLease, ThreadOwnership,
    TrackedThread, WorkItem, WorkItemId, WorkItemStatus, WorkReviewStatus,
};

#[derive(Default)]
struct Inner {
    projects: HashMap<ProjectId, Project>,
    counters: HashMap<ProjectId, u64>,
    items: HashMap<ProjectId, Vec<WorkItem>>,
    threads: HashMap<ProjectId, Vec<TrackedThread>>,
    leases: HashMap<ProjectId, Vec<StackLease>>,
    agent_profiles: HashMap<ProjectId, Vec<AgentProfile>>,
    scheduled_tasks: HashMap<String, ScheduledTask>,
    composable_contexts: HashMap<String, ComposableContext>,
    stack_drain_watermarks: HashMap<ProjectId, String>,
    harness_events: HashMap<ProjectId, Vec<HarnessEventRecord>>,
    harness_event_seq: HashMap<ProjectId, u64>,
    artifacts: HashMap<ProjectId, Vec<ProjectArtifact>>,
}

/// Thread-safe in-memory [`ProjectStore`] adapter (zero DB dependencies).
#[derive(Clone, Default)]
pub struct InMemoryProjectStore {
    inner: Arc<RwLock<Inner>>,
}

impl InMemoryProjectStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ProjectStore for InMemoryProjectStore {
    async fn upsert_project(&self, project: &Project) -> Result<()> {
        let mut guard = self.inner.write().await;
        guard.projects.insert(project.id.clone(), project.clone());
        Ok(())
    }

    async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        let guard = self.inner.read().await;
        Ok(guard.projects.get(project_id).cloned())
    }

    async fn list_projects(&self) -> Result<Vec<Project>> {
        let guard = self.inner.read().await;
        Ok(sorted_projects(&guard.projects))
    }

    async fn touch_project(&self, project_id: &ProjectId) -> Result<()> {
        let mut guard = self.inner.write().await;
        let project = guard
            .projects
            .get_mut(project_id)
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let now = Utc::now();
        project.last_active_at = now;
        project.updated_at = now;
        Ok(())
    }

    async fn update_project_summary(&self, project_id: &ProjectId, summary: &str) -> Result<()> {
        let mut guard = self.inner.write().await;
        let project = guard
            .projects
            .get_mut(project_id)
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let now = Utc::now();
        project.summary = summary.to_string();
        project.updated_at = now;
        project.last_active_at = now;
        Ok(())
    }

    async fn update_project_properties(
        &self,
        project_id: &ProjectId,
        properties: &ProjectProperties,
    ) -> Result<Project> {
        let mut guard = self.inner.write().await;
        let project = guard
            .projects
            .get_mut(project_id)
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let now = Utc::now();
        project.properties = properties.clone();
        project.default_agent = properties.preferred_harness.as_str().to_string();
        if let Some(binding) = properties.git_repo.as_acquired()
            && binding.worker_id.is_local()
        {
            project.repo_path = Some(PathBuf::from(&binding.path));
        } else if !properties.git_repo.is_acquired() {
            project.repo_path = None;
        }
        project.updated_at = now;
        project.last_active_at = now;
        Ok(project.clone())
    }

    async fn upsert_thread(&self, thread: &TrackedThread) -> Result<()> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(&thread.project_id) {
            return Err(ProjectError::ProjectNotFound(thread.project_id.to_string()));
        }
        let list = guard.threads.entry(thread.project_id.clone()).or_default();
        if let Some(existing) = list.iter_mut().find(|t| t.thread_id == thread.thread_id) {
            *existing = thread.clone();
        } else {
            list.push(thread.clone());
        }
        Ok(())
    }

    async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>> {
        let guard = self.inner.read().await;
        let mut list = guard.threads.get(project_id).cloned().unwrap_or_default();
        list.sort_by(|a, b| {
            let a_rank = matches!(a.ownership, ThreadOwnership::External);
            let b_rank = matches!(b.ownership, ThreadOwnership::External);
            a_rank
                .cmp(&b_rank)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        Ok(list)
    }

    async fn upsert_lease(&self, lease: &StackLease) -> Result<()> {
        let _ = self.upsert_lease_returning_displaced(lease).await?;
        Ok(())
    }

    async fn upsert_lease_returning_displaced(&self, lease: &StackLease) -> Result<Vec<StackLease>> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(&lease.project_id) {
            return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
        }
        let list = guard.leases.entry(lease.project_id.clone()).or_default();
        let mut displaced: Vec<StackLease> = Vec::new();
        if lease.state.is_open() {
            // Never allow re-opening an already-closed lease_id (prevents a stale worker upsert
            // from displacing a reassigned active lease on the same `(worker_id, harness_kind)`).
            if let Some(existing) = list.iter().find(|l| l.lease_id == lease.lease_id)
                && !existing.state.is_open()
            {
                return Err(ProjectError::InvalidTransition(format!(
                    "cannot re-open already closed lease '{}' (state={})",
                    lease.lease_id,
                    existing.state.as_str()
                )));
            }
            // AA-003: Atomically enforce single execution owner per work item across distinct
            // open ReadWrite leases on the same project.
            if lease.access == crate::types::LeaseAccess::ReadWrite
                && !lease.claimed_work_ids.is_empty()
            {
                for other in list.iter() {
                    if other.lease_id != lease.lease_id
                        && other.state.is_open()
                        && other.access == crate::types::LeaseAccess::ReadWrite
                        && (other.worker_id != lease.worker_id
                            || other.harness_kind != lease.harness_kind)
                    {
                        let overlap: Vec<String> = lease
                            .claimed_work_ids
                            .iter()
                            .filter(|w| other.claimed_work_ids.contains(w))
                            .map(|w| w.to_string())
                            .collect();
                        if !overlap.is_empty() {
                            return Err(ProjectError::InvalidTransition(format!(
                                "work item(s) [{}] already claimed by active ReadWrite lease '{}' ({}@{})",
                                overlap.join(", "),
                                other.lease_id,
                                other.harness_kind,
                                other.worker_id
                            )));
                        }
                    }
                }
            }
            // At most one open lease per `(worker_id, harness_kind)` on a project, allowing
            // distinct builders (e.g. codex + claude) to hold concurrent scoped leases!
            for other in list.iter_mut() {
                if other.lease_id != lease.lease_id
                    && other.state.is_open()
                    && other.worker_id == lease.worker_id
                    && other.harness_kind == lease.harness_kind
                {
                    other.state = crate::types::LeaseState::Released;
                    other.updated_at = lease.updated_at;
                    displaced.push(other.clone());
                }
            }
        }
        if let Some(existing) = list.iter_mut().find(|l| l.lease_id == lease.lease_id) {
            *existing = lease.clone();
        } else {
            list.push(lease.clone());
        }
        Ok(displaced)
    }

    async fn upsert_lease_replicated(&self, lease: &StackLease) -> Result<()> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(&lease.project_id) {
            return Err(ProjectError::ProjectNotFound(lease.project_id.to_string()));
        }
        let list = guard.leases.entry(lease.project_id.clone()).or_default();
        if let Some(existing) = list.iter_mut().find(|l| l.lease_id == lease.lease_id) {
            let ex_closed = !existing.state.is_open();
            if ex_closed && lease.state.is_open() {
                return Ok(());
            }
            if ex_closed == !lease.state.is_open() && existing.updated_at > lease.updated_at {
                return Ok(());
            }
            *existing = lease.clone();
        } else {
            list.push(lease.clone());
        }
        Ok(())
    }

    async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>> {
        let mut active = self.list_active_leases(project_id).await?;
        Ok(active.drain(..).next())
    }

    async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>> {
        let guard = self.inner.read().await;
        let mut list: Vec<StackLease> = guard
            .leases
            .get(project_id)
            .map(|all| all.iter().filter(|l| l.state.is_open()).cloned().collect())
            .unwrap_or_default();
        list.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(list)
    }

    async fn list_leases(&self, project_id: &ProjectId, limit: usize) -> Result<Vec<StackLease>> {
        let guard = self.inner.read().await;
        let mut list = guard.leases.get(project_id).cloned().unwrap_or_default();
        list.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        if limit > 0 {
            list.truncate(limit);
        }
        Ok(list)
    }

    async fn upsert_agent_profile(&self, profile: &AgentProfile) -> Result<()> {
        let mut guard = self.inner.write().await;
        if profile.project_id.as_str() != GLOBAL_AGENT_SCOPE
            && !guard.projects.contains_key(&profile.project_id)
        {
            return Err(ProjectError::ProjectNotFound(profile.project_id.to_string()));
        }
        let entry = guard
            .agent_profiles
            .entry(profile.project_id.clone())
            .or_default();
        if let Some(existing) = entry.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile.clone();
        } else {
            entry.push(profile.clone());
        }
        Ok(())
    }

    async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        let guard = self.inner.read().await;
        Ok(guard
            .agent_profiles
            .get(project_id)
            .and_then(|list| list.iter().find(|p| p.id == profile_id).cloned()))
    }

    async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>> {
        let guard = self.inner.read().await;
        let mut list = guard
            .agent_profiles
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        let guard = self.inner.read().await;
        let mut list: Vec<AgentProfile> = guard
            .agent_profiles
            .values()
            .flat_map(|v| v.iter().cloned())
            .collect();
        list.sort_by(|a, b| {
            a.project_id
                .as_str()
                .cmp(b.project_id.as_str())
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(list)
    }

    async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool> {
        let mut guard = self.inner.write().await;
        if let Some(list) = guard.agent_profiles.get_mut(project_id) {
            let before = list.len();
            list.retain(|p| p.id != profile_id);
            return Ok(list.len() != before);
        }
        Ok(false)
    }

    async fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        let mut guard = self.inner.write().await;
        if !task.is_global() && !task.is_system_ops() && !guard.projects.contains_key(&task.project_id) {
            return Err(ProjectError::ProjectNotFound(task.project_id.to_string()));
        }
        guard
            .scheduled_tasks
            .insert(task.id.clone(), task.clone());
        Ok(())
    }

    async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>> {
        let guard = self.inner.read().await;
        Ok(guard.scheduled_tasks.get(task_id).cloned())
    }

    async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>> {
        let guard = self.inner.read().await;
        let mut list: Vec<ScheduledTask> = guard
            .scheduled_tasks
            .values()
            .filter(|t| project_id.is_none_or(|pid| &t.project_id == pid))
            .cloned()
            .collect();
        list.sort_by(|a, b| a.next_run_at().cmp(&b.next_run_at()).then_with(|| a.id.cmp(&b.id)));
        Ok(list)
    }

    async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool> {
        let mut guard = self.inner.write().await;
        Ok(guard.scheduled_tasks.remove(task_id).is_some())
    }

    async fn upsert_composable_context(&self, context: &ComposableContext) -> Result<()> {
        let mut guard = self.inner.write().await;
        guard
            .composable_contexts
            .insert(context.id.clone(), context.clone());
        Ok(())
    }

    async fn get_composable_context(&self, context_id: &str) -> Result<Option<ComposableContext>> {
        let guard = self.inner.read().await;
        Ok(guard.composable_contexts.get(context_id).cloned())
    }

    async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>> {
        let guard = self.inner.read().await;
        let mut list: Vec<ComposableContext> = guard.composable_contexts.values().cloned().collect();
        list.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(list)
    }

    async fn delete_composable_context(&self, context_id: &str) -> Result<bool> {
        let mut guard = self.inner.write().await;
        Ok(guard.composable_contexts.remove(context_id).is_some())
    }

    async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>> {
        let guard = self.inner.read().await;
        Ok(guard.stack_drain_watermarks.get(project_id).cloned())
    }

    async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()> {
        let mut guard = self.inner.write().await;
        guard
            .stack_drain_watermarks
            .insert(project_id.clone(), work_item_id.to_string());
        Ok(())
    }

    async fn append_harness_event(&self, event: NewHarnessEvent) -> Result<HarnessEventRecord> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(&event.project_id) {
            return Err(ProjectError::ProjectNotFound(event.project_id.to_string()));
        }
        let seq = {
            let entry = guard
                .harness_event_seq
                .entry(event.project_id.clone())
                .or_insert(0);
            *entry += 1;
            *entry
        };
        let rec = HarnessEventRecord {
            seq,
            project_id: event.project_id.clone(),
            thread_id: event.thread_id,
            worker_id: event.worker_id,
            harness_kind: event.harness_kind,
            lease_id: event.lease_id,
            stack_revision: event.stack_revision,
            event_type: event.event_type,
            summary: event.summary,
            raw_json: event.raw_json,
            timestamp: Utc::now(),
        };
        guard
            .harness_events
            .entry(event.project_id)
            .or_default()
            .push(rec.clone());
        Ok(rec)
    }

    async fn upsert_harness_event(&self, record: &HarnessEventRecord) -> Result<()> {
        let mut guard = self.inner.write().await;
        let list = guard
            .harness_events
            .entry(record.project_id.clone())
            .or_default();
        if let Some(slot) = list.iter_mut().find(|e| e.seq == record.seq) {
            *slot = record.clone();
        } else {
            list.push(record.clone());
            list.sort_by_key(|e| e.seq);
        }
        let seq_entry = guard
            .harness_event_seq
            .entry(record.project_id.clone())
            .or_insert(0);
        if record.seq > *seq_entry {
            *seq_entry = record.seq;
        }
        Ok(())
    }

    async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>> {
        let guard = self.inner.read().await;
        let out = guard
            .harness_events
            .get(project_id)
            .map(|list| {
                list.iter()
                    .filter(|e| e.seq > after_seq)
                    .take(limit.max(1))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Ok(out)
    }

    async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)> {
        let guard = self.inner.read().await;
        let Some(list) = guard.harness_events.get(project_id) else {
            return Ok((Vec::new(), 0));
        };
        let total = list.len() as u64;
        let cap = limit.max(1);
        let start = list.len().saturating_sub(cap);
        Ok((list[start..].to_vec(), total))
    }

    async fn enqueue_work(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem> {
        let mut guard = self.inner.write().await;
        let default_agent = guard
            .projects
            .get(project_id)
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?
            .default_agent
            .clone();

        let seq = {
            let entry = guard.counters.entry(project_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };

        let now = Utc::now();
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
        let delivery_kind = input.delivery_kind.unwrap_or_else(|| {
            crate::types::infer_work_delivery_kind(&agent_name, &input.title, &input.prompt)
        });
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
            review_status: crate::types::WorkReviewStatus::NotReady,
            reopen_count: 0,
            last_reopen_reason: None,
            delivery_kind,
            created_at: now,
            updated_at: now,
        };
        item.push_lifecycle(
            "created",
            origin,
            format!("Queued '{}' (priority {})", item.title, item.priority),
            creation_reason,
        );

        guard
            .items
            .entry(project_id.clone())
            .or_default()
            .push(item.clone());
        if let Some(proj) = guard.projects.get_mut(project_id) {
            proj.stack_revision += 1;
            proj.last_active_at = now;
            proj.updated_at = now;
        }
        Ok(item)
    }

    async fn activate_next_work(&self, project_id: &ProjectId) -> Result<Option<WorkItem>> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(project_id) {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }

        let list = match guard.items.get_mut(project_id) {
            Some(l) => l,
            None => return Ok(None),
        };

        // Enforce at most 1 active item per project.
        if list.iter().any(|w| w.status == WorkItemStatus::Active) {
            return Ok(None);
        }

        let completed_ids: std::collections::HashSet<&str> = list
            .iter()
            .filter(|w| w.status == WorkItemStatus::Completed)
            .map(|w| w.id.as_str())
            .collect();

        let best_idx = list
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                w.status == WorkItemStatus::Queued
                    && w.depends_on
                        .iter()
                        .all(|dep| completed_ids.contains(dep.as_str()))
            })
            .min_by(|(_, a), (_, b)| compare_queue_order(a, b))
            .map(|(i, _)| i);

        let Some(idx) = best_idx else {
            return Ok(None);
        };

        let now = Utc::now();
        list[idx].status = WorkItemStatus::Active;
        list[idx].updated_at = now;
        list[idx].push_lifecycle("activated", "scheduler", "Claimed as active work item", None);
        let activated = list[idx].clone();

        if let Some(proj) = guard.projects.get_mut(project_id) {
            proj.stack_revision += 1;
            proj.last_active_at = now;
            proj.updated_at = now;
        }
        Ok(Some(activated))
    }

    async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>> {
        let guard = self.inner.read().await;
        Ok(guard
            .items
            .get(project_id)
            .and_then(|list| list.iter().find(|w| &w.id == id).cloned()))
    }

    async fn update_work_item(&self, item: &WorkItem) -> Result<()> {
        let mut guard = self.inner.write().await;
        let list = guard
            .items
            .get_mut(&item.project_id)
            .ok_or_else(|| ProjectError::WorkItemNotFound {
                project_id: item.project_id.to_string(),
                work_item_id: item.id.to_string(),
            })?;
        let slot = list
            .iter_mut()
            .find(|w| w.id == item.id)
            .ok_or_else(|| ProjectError::WorkItemNotFound {
                project_id: item.project_id.to_string(),
                work_item_id: item.id.to_string(),
            })?;
        *slot = item.clone();
        if let Some(proj) = guard.projects.get_mut(&item.project_id) {
            proj.stack_revision += 1;
            proj.updated_at = Utc::now();
        }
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
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(project_id) {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }

        let leases = guard.leases.get(project_id).ok_or_else(|| {
            ProjectError::InvalidTransition(format!(
                "lease '{lease_id}' not found on project '{project_id}'"
            ))
        })?;
        let lease_idx = leases
            .iter()
            .position(|l| l.lease_id == lease_id)
            .ok_or_else(|| {
                ProjectError::InvalidTransition(format!(
                    "lease '{lease_id}' not found on project '{project_id}'"
                ))
            })?;
        let lease_snapshot = leases[lease_idx].clone();
        if !lease_snapshot.state.is_open() {
            return Err(ProjectError::InvalidTransition(format!(
                "lease '{}' is no longer open (state={})",
                lease_snapshot.lease_id,
                lease_snapshot.state.as_str()
            )));
        }
        let expected_tid = expected_thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(tid) = expected_tid
            && !lease_snapshot.thread_id.is_empty()
            && lease_snapshot.thread_id != tid
        {
            return Err(ProjectError::InvalidTransition(format!(
                "lease '{}' is bound to thread '{}', not '{tid}'",
                lease_snapshot.lease_id, lease_snapshot.thread_id
            )));
        }

        // Validate every target work item BEFORE mutating anything.
        for wid in work_ids {
            if !lease_snapshot.claimed_work_ids.is_empty()
                && !lease_snapshot.claimed_work_ids.contains(wid)
            {
                return Err(ProjectError::InvalidTransition(format!(
                    "work item '{wid}' is not claimed by lease '{}'",
                    lease_snapshot.lease_id
                )));
            }
            for other in leases.iter() {
                if other.lease_id != lease_snapshot.lease_id
                    && other.state.is_open()
                    && other.access == LeaseAccess::ReadWrite
                    && other.claimed_work_ids.contains(wid)
                {
                    return Err(ProjectError::InvalidTransition(format!(
                        "work item '{wid}' is currently claimed by active ReadWrite lease '{}' ({}@{})",
                        other.lease_id, other.harness_kind, other.worker_id
                    )));
                }
            }
        }

        let check_tid = expected_tid.or_else(|| {
            if lease_snapshot.thread_id.is_empty() {
                None
            } else {
                Some(lease_snapshot.thread_id.as_str())
            }
        });
        let items_list = guard.items.get(project_id);
        let mut target_indices = Vec::with_capacity(work_ids.len());
        for wid in work_ids {
            let list = items_list.ok_or_else(|| ProjectError::WorkItemNotFound {
                project_id: project_id.to_string(),
                work_item_id: wid.to_string(),
            })?;
            let idx = list.iter().position(|w| &w.id == wid).ok_or_else(|| {
                ProjectError::WorkItemNotFound {
                    project_id: project_id.to_string(),
                    work_item_id: wid.to_string(),
                }
            })?;
            if let Some(tid) = check_tid
                && let Some(ref assigned) = list[idx].assigned_thread_id
                && !assigned.trim().is_empty()
                && assigned != tid
            {
                return Err(ProjectError::InvalidTransition(format!(
                    "work item '{wid}' is currently assigned to thread '{assigned}', not '{tid}'"
                )));
            }
            target_indices.push(idx);
        }

        // All fencing checks passed; apply work-item and lease mutations atomically.
        let now = Utc::now();
        let mut updated_items = Vec::with_capacity(target_indices.len());
        if let Some(list) = guard.items.get_mut(project_id) {
            for idx in target_indices {
                let item = &mut list[idx];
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
                        let err = note
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| "Builder reported failure/blocker".to_string());
                        item.result_summary = Some(err.clone());
                        item.push_lifecycle("failed", "project_manager", err, None);
                    }
                    _ => {}
                }
                updated_items.push(item.clone());
            }
        }

        let updated_lease = {
            let leases_mut = guard.leases.get_mut(project_id).expect("checked above");
            let slot = &mut leases_mut[lease_idx];
            if let Some(rel) = release_state {
                slot.state = rel;
                slot.updated_at = now;
            }
            slot.clone()
        };

        if let Some(proj) = guard.projects.get_mut(project_id) {
            if !updated_items.is_empty() {
                proj.stack_revision += 1;
            }
            proj.last_active_at = now;
            proj.updated_at = now;
        }

        Ok((updated_items, updated_lease))
    }

    async fn upsert_work_item(&self, item: &WorkItem) -> Result<()> {
        let mut guard = self.inner.write().await;
        if !guard.projects.contains_key(&item.project_id) {
            return Err(ProjectError::ProjectNotFound(item.project_id.to_string()));
        }
        if let Some(num) = item
            .id
            .as_str()
            .strip_prefix("wi-")
            .and_then(|s| s.parse::<u64>().ok())
        {
            let entry = guard.counters.entry(item.project_id.clone()).or_insert(0);
            if num > *entry {
                *entry = num;
            }
        }
        let list = guard.items.entry(item.project_id.clone()).or_default();
        if let Some(slot) = list.iter_mut().find(|w| w.id == item.id) {
            *slot = item.clone();
        } else {
            list.push(item.clone());
        }
        Ok(())
    }

    async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>> {
        let guard = self.inner.read().await;
        Ok(sorted_work_items(guard.items.get(project_id)))
    }

    async fn project_stack(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<ProjectStack> {
        let guard = self.inner.read().await;
        if !guard.projects.contains_key(project_id) {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        Ok(build_stack(
            sorted_work_items(guard.items.get(project_id)),
            recent_terminal_limit,
        ))
    }

    async fn project_snapshot(
        &self,
        project_id: &ProjectId,
        recent_terminal_limit: usize,
    ) -> Result<Option<ProjectSnapshot>> {
        let guard = self.inner.read().await;
        let Some(project) = guard.projects.get(project_id).cloned() else {
            return Ok(None);
        };
        let stack = build_stack(
            sorted_work_items(guard.items.get(project_id)),
            recent_terminal_limit,
        );
        Ok(Some(ProjectSnapshot { project, stack }))
    }

    async fn global_context(&self, recent_terminal_limit: usize) -> Result<GlobalProjectContext> {
        let guard = self.inner.read().await;
        let projects = sorted_projects(&guard.projects)
            .into_iter()
            .map(|project| {
                let stack = build_stack(
                    sorted_work_items(guard.items.get(&project.id)),
                    recent_terminal_limit,
                );
                ProjectSnapshot { project, stack }
            })
            .collect();
        Ok(GlobalProjectContext {
            projects,
            nodes: Vec::new(),
            quota_summary: None,
        })
    }

    async fn upsert_artifact(&self, artifact: &ProjectArtifact) -> Result<()> {
        let mut guard = self.inner.write().await;
        let list = guard
            .artifacts
            .entry(artifact.project_id.clone())
            .or_default();
        if let Some(existing) = list.iter_mut().find(|a| a.id == artifact.id) {
            *existing = artifact.clone();
        } else {
            list.push(artifact.clone());
        }
        Ok(())
    }

    async fn get_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<ProjectArtifact>> {
        let guard = self.inner.read().await;
        Ok(guard
            .artifacts
            .get(project_id)
            .and_then(|list| list.iter().find(|a| a.id == artifact_id).cloned()))
    }

    async fn list_artifacts(
        &self,
        project_id: Option<&ProjectId>,
        include_purged: bool,
        limit: usize,
    ) -> Result<Vec<ProjectArtifact>> {
        let guard = self.inner.read().await;
        let mut out: Vec<ProjectArtifact> = match project_id {
            Some(pid) => guard.artifacts.get(pid).cloned().unwrap_or_default(),
            None => guard
                .artifacts
                .values()
                .flat_map(|v| v.iter().cloned())
                .collect(),
        };
        if !include_purged {
            out.retain(|a| !a.is_purged());
        }
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<bool> {
        let mut guard = self.inner.write().await;
        let Some(list) = guard.artifacts.get_mut(project_id) else {
            return Ok(false);
        };
        let before = list.len();
        list.retain(|a| a.id != artifact_id);
        Ok(list.len() < before)
    }
}

fn sorted_projects(map: &HashMap<ProjectId, Project>) -> Vec<Project> {
    let mut projects: Vec<Project> = map.values().cloned().collect();
    projects.sort_by(|a, b| {
        b.last_active_at
            .cmp(&a.last_active_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    projects
}

fn compare_queue_order(a: &WorkItem, b: &WorkItem) -> Ordering {
    b.priority
        .cmp(&a.priority)
        .then_with(|| a.id.seq().cmp(&b.id.seq()))
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

fn sorted_work_items(raw: Option<&Vec<WorkItem>>) -> Vec<WorkItem> {
    let mut items = raw.cloned().unwrap_or_default();
    items.sort_by(|a, b| {
        let rank = |s: WorkItemStatus| match s {
            WorkItemStatus::Active => 0u8,
            WorkItemStatus::Queued => 1u8,
            _ => 2u8,
        };
        rank(a.status).cmp(&rank(b.status)).then_with(|| {
            if a.status.is_open() {
                compare_queue_order(a, b)
            } else {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| b.id.seq().cmp(&a.id.seq()))
                    .then_with(|| b.id.cmp(&a.id))
            }
        })
    });
    items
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
