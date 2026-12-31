use std::sync::Arc;

use anvil_tools::ComposableContext;
use chrono::{SecondsFormat, Utc};
use tokio::sync::broadcast;

use crate::error::{ProjectError, Result};
use crate::ports::{GitLogReader, KnowledgeBase, ProjectStore};
use crate::types::{
    AgentProfile, GLOBAL_AGENT_SCOPE, GLOBAL_SCHEDULE_SCOPE, GitRepoSnapshot, GlobalProjectContext,
    HarnessEventRecord, HarnessKind, KbDoc, LeaseState, NewHarnessEvent, NewWorkItem, Project,
    ProjectEvent, ProjectId, ProjectPlinthContext, ProjectProperties, ProjectSnapshot,
    ProjectStack, PropertyState, ScheduledTask, StackLease, SteeringNote, TemporaryModelOverride,
    TrackedThread, WorkItem,
    WorkItemId, WorkItemStatus, WorkReviewStatus, WorkVerificationEvidence, WorkspaceBinding,
};

/// Partial update applied to a project's coding builder policy via
/// [`ProjectRegistry::set_preferred_builder_policy`].
#[derive(Debug, Clone, Default)]
pub struct BuilderPolicyUpdate {
    /// Permanent default coding harness (omit to keep current baseline).
    pub harness: Option<HarnessKind>,
    /// Permanent default coding model (omit to keep current baseline or harness default when `harness` changes).
    pub model: Option<String>,
    /// Optional toggle for exact-model no-substitution lock.
    pub strict_model_lock: Option<bool>,
    /// `Some(Some(tier))` sets a minimum coding intelligence tier (e.g. `"frontier_xhigh"`),
    /// `Some(None)` clears it, `None` leaves unchanged.
    pub coding_min_tier: Option<Option<String>>,
    /// Optional toggle for whether non-coding tasks (research/reviews/specialists) stay flexible.
    pub non_coding_flexible: Option<bool>,
    /// `Some(Some(ov))` installs/replaces a timed temporary builder override (preserving baseline),
    /// `Some(None)` clears any temporary override, `None` leaves unchanged.
    pub temporary_model_override: Option<Option<TemporaryModelOverride>>,
}

/// Globally accessible project & job-stack registry.
///
/// Cheaply [`Clone`]able (`Arc`-backed). Used in two roles across the system:
/// 1. **Global Context Reader:** Categorizer, `?` Deep Lookback, and status views call
///    [`Self::global_context`], [`Self::project_snapshot`], and [`Self::project_plinth`].
/// 2. **Stack & Plinth Mutator:** Coordinators queue/steer/amend/cancel work items, while
///    coding agents receive a capability-scoped [`AgentProjectHandle`] via [`Self::agent_handle`]
///    to report live progress, complete work, refresh the project summary, and update `.md` KB docs.
#[derive(Clone)]
pub struct ProjectRegistry {
    routing: crate::model_routing::ModelRoutingPolicy,
    store: Arc<dyn ProjectStore>,
    kb: Arc<dyn KnowledgeBase>,
    git: Arc<dyn GitLogReader>,
    events: broadcast::Sender<ProjectEvent>,
    recent_terminal_limit: usize,
}

impl ProjectRegistry {
    pub fn new(
        store: Arc<dyn ProjectStore>,
        kb: Arc<dyn KnowledgeBase>,
        git: Arc<dyn GitLogReader>,
    ) -> Self {
        let (events, _) = broadcast::channel(2048);
        Self {
            store,
            kb,
            git,
            events,
            routing: Default::default(),
            recent_terminal_limit: 5,
        }
    }

    pub fn model_routing(&self) -> &crate::model_routing::ModelRoutingPolicy {
        &self.routing
    }

    pub fn with_model_routing(mut self, policy: crate::model_routing::ModelRoutingPolicy) -> Self {
        self.routing = policy;
        self
    }

    pub async fn reload_model_routing(&self) -> Result<()> {
        let context = self
            .store
            .get_composable_context(crate::model_routing::POLICY_ID)
            .await?;
        self.routing.observe(context.as_ref());
        Ok(())
    }

    pub fn with_recent_terminal_limit(mut self, limit: usize) -> Self {
        self.recent_terminal_limit = limit;
        self
    }

    pub fn store(&self) -> &Arc<dyn ProjectStore> {
        &self.store
    }

    pub fn kb(&self) -> &Arc<dyn KnowledgeBase> {
        &self.kb
    }

    pub fn git(&self) -> &Arc<dyn GitLogReader> {
        &self.git
    }

    /// Subscribe to real-time [`ProjectEvent`]s whenever any project, job stack, or KB changes.
    pub fn subscribe(&self) -> broadcast::Receiver<ProjectEvent> {
        self.events.subscribe()
    }

    /// Produce a strictly project-scoped handle for a coding agent working on `project_id`.
    ///
    /// Agents holding an [`AgentProjectHandle`] can read and update ONLY their own project's
    /// summary, stack items, local `.md` KB, and Git log.
    pub fn agent_handle(&self, project_id: impl Into<ProjectId>) -> AgentProjectHandle {
        AgentProjectHandle {
            registry: self.clone(),
            project_id: project_id.into(),
        }
    }

    // -----------------------------------------------------------------------
    // Global Context Read API
    // -----------------------------------------------------------------------

    /// Globally readable context across ALL tracked projects (ordered most-recently-active first),
    /// carrying each project's summary and current job stack (active + queued + recent terminal).
    pub async fn global_context(&self) -> Result<GlobalProjectContext> {
        self.store.global_context(self.recent_terminal_limit).await
    }

    pub async fn get_project(&self, project_id: &ProjectId) -> Result<Option<Project>> {
        self.store.get_project(project_id).await
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        self.store.list_projects().await
    }

    /// Resolve a project by ID, display name, or alias (case-insensitive).
    pub async fn resolve_by_label(&self, label: &str) -> Result<Option<Project>> {
        let projects = self.store.list_projects().await?;
        Ok(projects.into_iter().find(|p| p.matches_label(label)))
    }

    pub async fn project_stack(&self, project_id: &ProjectId) -> Result<ProjectStack> {
        self.store
            .project_stack(project_id, self.recent_terminal_limit)
            .await
    }

    pub async fn project_snapshot(&self, project_id: &ProjectId) -> Result<Option<ProjectSnapshot>> {
        self.store
            .project_snapshot(project_id, self.recent_terminal_limit)
            .await
    }

    /// Load the complete scoped plinth context for ONE project (summary + stack + local `.md` KB + Git log).
    pub async fn project_plinth(
        &self,
        project_id: &ProjectId,
        kb_max_chars: usize,
        git_commits: usize,
    ) -> Result<ProjectPlinthContext> {
        let snapshot = self
            .project_snapshot(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;

        let kb_summary = self
            .kb
            .summarize_kb(project_id, kb_max_chars)
            .await
            .unwrap_or_default();

        let git = match snapshot.project.local_repo_path() {
            Some(path) => self
                .git
                .read_repo_snapshot(&path, git_commits)
                .await
                .unwrap_or_else(|_| GitRepoSnapshot::default()),
            None => GitRepoSnapshot::default(),
        };

        Ok(ProjectPlinthContext {
            snapshot,
            kb_summary,
            git,
        })
    }

    // -----------------------------------------------------------------------
    // Project & Stack Lifecycle Mutation API
    // -----------------------------------------------------------------------

    /// Register or update a tracked project and ensure its local `.md` KB (`overview.md`) exists.
    pub async fn register_project(&self, project: Project) -> Result<Project> {
        if project.name.trim().is_empty() {
            return Err(ProjectError::InvalidInput(
                "project name must not be empty".to_string(),
            ));
        }
        self.store.upsert_project(&project).await?;
        self.kb.ensure_project_kb(&project).await?;
        let _ = self.events.send(ProjectEvent::ProjectUpserted {
            project: project.clone(),
        });
        Ok(project)
    }

    /// Update a project's rolling high-level summary (reflected immediately in global context).
    pub async fn update_summary(
        &self,
        project_id: &ProjectId,
        summary: impl Into<String>,
    ) -> Result<()> {
        let summary = summary.into();
        self.store
            .update_project_summary(project_id, &summary)
            .await?;
        let _ = self.events.send(ProjectEvent::ProjectSummaryUpdated {
            project_id: project_id.clone(),
            summary,
        });
        Ok(())
    }

    /// Acquire/bind a worker-addressed workspace (`git_repo` property -> `Acquired`).
    /// Once acquired, the Property Steward permanently turns off for `git_repo`.
    pub async fn bind_workspace(
        &self,
        project_id: &ProjectId,
        binding: WorkspaceBinding,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        let sync_gen = props.next_sync_generation();
        // Preserve any prior node's workspace binding in `workspace_replicas` when binding/switching
        // to a different node so both cluster nodes remain tracked as equivalent workspace islands.
        if let Some(prev) = props.git_repo.as_acquired().cloned()
            && prev.worker_id != binding.worker_id
            && props.replica_for_worker(prev.worker_id.as_str()).is_none()
        {
            let prev_gen = props
                .workspace_replicas
                .iter()
                .map(|r| r.sync_generation)
                .max()
                .unwrap_or(1)
                .max(1);
            props.upsert_replica(crate::types::WorkspaceReplica::from_binding(
                &prev,
                String::new(),
                prev_gen,
            ));
        }
        let existing_label = props
            .replica_for_worker(binding.worker_id.as_str())
            .map(|r| r.worker_label.clone())
            .unwrap_or_default();
        props.upsert_replica(crate::types::WorkspaceReplica::from_binding(
            &binding,
            existing_label,
            sync_gen,
        ));
        props.git_repo = PropertyState::Acquired(binding);
        self.update_properties(project_id, props).await
    }

    /// Record a freshly synced workspace replica on a target node (and optionally promote it to
    /// the project's primary active `git_repo` binding when handing off execution across nodes).
    pub async fn record_workspace_replica(
        &self,
        project_id: &ProjectId,
        mut replica: crate::types::WorkspaceReplica,
        promote_primary: bool,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        if replica.sync_generation == 0 {
            replica.sync_generation = props.next_sync_generation();
        }
        let promoted_binding = if promote_primary {
            let mut b = replica.to_binding();
            if let Some(prev) = props.git_repo.as_acquired()
                && b.git_remote.is_none()
            {
                b.git_remote = prev.git_remote.clone();
            }
            Some(b)
        } else {
            None
        };
        props.upsert_replica(replica);
        if let Some(b) = promoted_binding {
            props.git_repo = PropertyState::Acquired(b);
        }
        self.update_properties(project_id, props).await
    }

    /// Atomically record BOTH source and target replicas from a workspace sync (AA-005),
    /// ensuring both sides receive identical commit hashes, branch, dirty state, `working_tree_oid`,
    /// and `sync_generation` in a single persisted property write and single event emission.
    pub async fn record_workspace_sync_pair(
        &self,
        project_id: &ProjectId,
        source_replica: Option<crate::types::WorkspaceReplica>,
        mut target_replica: crate::types::WorkspaceReplica,
        promote_primary: bool,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        let sync_gen = if target_replica.sync_generation > 0 {
            target_replica.sync_generation
        } else if let Some(ref src) = source_replica
            && src.sync_generation > 0
        {
            src.sync_generation
        } else {
            props.next_sync_generation()
        };
        target_replica.sync_generation = sync_gen;
        if let Some(mut src) = source_replica {
            src.sync_generation = sync_gen;
            if src.worker_id != target_replica.worker_id {
                props.upsert_replica(src);
            }
        }
        let promoted_binding = if promote_primary {
            let mut b = target_replica.to_binding();
            if let Some(prev) = props.git_repo.as_acquired()
                && b.git_remote.is_none()
            {
                b.git_remote = prev.git_remote.clone();
            }
            Some(b)
        } else {
            None
        };
        props.upsert_replica(target_replica);
        if let Some(b) = promoted_binding {
            props.git_repo = PropertyState::Acquired(b);
        }
        self.update_properties(project_id, props).await
    }

    /// Permanently dismiss the `git_repo` property check ("shut up permanently").
    pub async fn dismiss_git_repo_property(&self, project_id: &ProjectId) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        props.git_repo = PropertyState::Dismissed;
        self.update_properties(project_id, props).await
    }

    /// Pause or resume autonomous builder feeding on a project floor.
    pub async fn set_builder_paused(
        &self,
        project_id: &ProjectId,
        paused: bool,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        props.builder_paused = paused;
        self.update_properties(project_id, props).await
    }

    /// Lock or unlock a project to its bound primary machine (`machine_locked = true` by default).
    /// When locked, cross-node replication/execution is blocked unless explicitly targeted by the
    /// operator or triggered automatically by disk pressure on the primary host.
    pub async fn set_machine_locked(
        &self,
        project_id: &ProjectId,
        locked: bool,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        props.machine_locked = locked;
        self.update_properties(project_id, props).await
    }

    /// Atomically assign 1-based operator focus importance ranks (`focus_rank = Some(1..=N)`) across
    /// tracked projects according to `ordered_project_ids`. Any tracked projects omitted from the
    /// input list are preserved deterministically after the listed projects in their prior order.
    pub async fn set_project_focus_order(
        &self,
        ordered_project_ids: &[String],
    ) -> Result<Vec<Project>> {
        let mut existing = self.store.list_projects().await?;
        existing.sort_by(|a, b| {
            a.properties
                .focus_rank
                .unwrap_or(u32::MAX)
                .cmp(&b.properties.focus_rank.unwrap_or(u32::MAX))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });

        let mut final_order: Vec<Project> = Vec::with_capacity(existing.len());
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for raw in ordered_project_ids {
            let needle = raw.trim();
            if needle.is_empty() {
                continue;
            }
            if let Some(proj) = existing
                .iter()
                .find(|p| p.id.as_str().eq_ignore_ascii_case(needle))
            {
                let key = proj.id.as_str().to_ascii_lowercase();
                if seen.insert(key) {
                    final_order.push(proj.clone());
                }
            }
        }
        for proj in existing {
            let key = proj.id.as_str().to_ascii_lowercase();
            if seen.insert(key) {
                final_order.push(proj);
            }
        }

        let mut updated = Vec::with_capacity(final_order.len());
        for (idx, proj) in final_order.into_iter().enumerate() {
            let desired_rank = Some((idx + 1) as u32);
            if proj.properties.focus_rank != desired_rank {
                let mut props = proj.properties;
                props.focus_rank = desired_rank;
                updated.push(self.update_properties(&proj.id, props).await?);
            } else {
                updated.push(proj);
            }
        }
        Ok(updated)
    }

    /// Switch this project's preferred coding builder harness (`pi`, `codex`, `claude`, `agy`, `master`)
    /// and optionally its preferred model, emitting [`ProjectEvent::ProjectPropertiesUpdated`].
    pub async fn set_preferred_builder(
        &self,
        project_id: &ProjectId,
        harness: HarnessKind,
        model: Option<String>,
    ) -> Result<Project> {
        self.set_preferred_builder_with_lock(project_id, harness, model, None)
            .await
    }

    /// Switch this project's preferred coding builder harness/model and optionally set or clear
    /// `strict_model_lock` (fail-closed no-substitution enforcement for read-write coding dispatches).
    pub async fn set_preferred_builder_with_lock(
        &self,
        project_id: &ProjectId,
        harness: HarnessKind,
        model: Option<String>,
        strict_model_lock: Option<bool>,
    ) -> Result<Project> {
        self.set_preferred_builder_policy(
            project_id,
            BuilderPolicyUpdate {
                harness: Some(harness),
                model,
                strict_model_lock,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_model_override: None,
            },
        )
        .await
    }

    /// Update a project's coding builder policy (permanent harness/model, `strict_model_lock`,
    /// `coding_min_tier` floor, `non_coding_flexible`, and/or timed `temporary_model_override`),
    /// emitting [`ProjectEvent::ProjectPropertiesUpdated`].
    pub async fn set_preferred_builder_policy(
        &self,
        project_id: &ProjectId,
        update: BuilderPolicyUpdate,
    ) -> Result<Project> {
        let project = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = project.properties;
        let permanent_target_changed = update.harness.is_some() || update.model.is_some();
        if let Some(harness) = update.harness {
            props.preferred_harness = harness;
            props.preferred_model = update
                .model
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| harness.default_model().to_string());
        } else if let Some(model) = update.model {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                props.preferred_model = trimmed.to_string();
            }
        }
        if let Some(lock) = update.strict_model_lock {
            props.strict_model_lock = lock;
        }
        if let Some(min_tier) = update.coding_min_tier {
            props.coding_min_tier = min_tier
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty() && t != "none" && t != "clear" && t != "any");
        }
        if let Some(flex) = update.non_coding_flexible {
            props.non_coding_flexible = flex;
        }
        if let Some(temp_override) = update.temporary_model_override {
            props.temporary_model_override = temp_override;
        } else if permanent_target_changed {
            // Permanent baseline update supersedes any stale temporary override unless explicitly supplied.
            props.temporary_model_override = None;
        }
        self.update_properties(project_id, props).await
    }

    /// Compare-and-clear `temporary_model_override` only when the currently persisted override
    /// still matches `expected`, preventing an auto-revert sweep from clobbering a newer override
    /// installed concurrently between snapshot and clear.
    ///
    /// Returns `Ok(Some(updated_project))` when the matching override was cleared, or `Ok(None)`
    /// if the project was missing, no override was set, or a different override is now persisted.
    pub async fn clear_temporary_override_if_matches(
        &self,
        project_id: &ProjectId,
        expected: &TemporaryModelOverride,
    ) -> Result<Option<Project>> {
        let Some(project) = self.store.get_project(project_id).await? else {
            return Ok(None);
        };
        if project.properties.temporary_model_override.as_ref() != Some(expected) {
            return Ok(None);
        }
        let mut props = project.properties;
        props.temporary_model_override = None;
        let updated = self.update_properties(project_id, props).await?;
        Ok(Some(updated))
    }

    /// Configure the project's soft desired maximum worktree count (`1..=12`).
    pub async fn set_desired_worktree_limit(
        &self,
        project_id: &ProjectId,
        limit: u8,
    ) -> Result<Project> {
        let proj = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = proj.properties;
        props.desired_worktree_limit = limit.clamp(1, 12);
        self.update_properties(project_id, props).await
    }

    /// Update anti-habit soft-override tracking on the project's worktree policy.
    pub async fn set_worktree_override_state(
        &self,
        project_id: &ProjectId,
        consecutive_overrides: u8,
        last_reason: Option<String>,
    ) -> Result<Project> {
        let proj = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = proj.properties;
        props.consecutive_worktree_overrides = consecutive_overrides;
        props.last_worktree_override_reason = last_reason.filter(|s| !s.trim().is_empty());
        self.update_properties(project_id, props).await
    }

    /// Update per-project composable context overrides, isolation policy, default skills,
    /// shared preview/launch defaults, and strictly per-project Shared Agent Hall tunings.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_project_context_config(
        &self,
        project_id: &ProjectId,
        default_context_policy: Option<crate::types::ContextPolicy>,
        attached_contexts: Option<Vec<String>>,
        disabled_contexts: Option<Vec<String>>,
        default_skills: Option<Vec<String>>,
        preview_url: Option<String>,
        launch_hint: Option<String>,
        agent_tunings: Option<std::collections::BTreeMap<String, crate::types::ProjectAgentTuning>>,
    ) -> Result<Project> {
        let proj = self
            .store
            .get_project(project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(project_id.to_string()))?;
        let mut props = proj.properties;
        if let Some(policy) = default_context_policy {
            props.default_context_policy = policy;
        }
        if let Some(attached) = attached_contexts {
            props.attached_contexts = attached
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(disabled) = disabled_contexts {
            props.disabled_contexts = disabled
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(skills) = default_skills {
            props.default_skills = skills
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(url) = preview_url {
            let trimmed = url.trim().to_string();
            props.preview_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        if let Some(hint) = launch_hint {
            let trimmed = hint.trim().to_string();
            props.launch_hint = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        if let Some(tunings) = agent_tunings {
            let mut clean = std::collections::BTreeMap::new();
            for (raw_pid, tuning) in tunings {
                let Ok(key) = crate::validate_and_sanitize_profile_id(&raw_pid) else {
                    continue;
                };
                let norm = tuning.normalized();
                if !norm.is_empty() {
                    clean.insert(key, norm);
                }
            }
            props.agent_tunings = clean;
        }
        self.update_properties(project_id, props).await
    }

    /// Persist updated project properties and emit [`ProjectEvent::ProjectPropertiesUpdated`].
    pub async fn update_properties(
        &self,
        project_id: &ProjectId,
        properties: ProjectProperties,
    ) -> Result<Project> {
        let updated = self
            .store
            .update_project_properties(project_id, &properties)
            .await?;
        let _ = self.events.send(ProjectEvent::ProjectPropertiesUpdated {
            project_id: project_id.clone(),
            properties: updated.properties.clone(),
        });
        Ok(updated)
    }

    /// Upsert a tracked builder thread (managed or read-only external) and emit [`ProjectEvent::ThreadUpdated`].
    pub async fn upsert_thread(&self, thread: TrackedThread) -> Result<()> {
        self.store.upsert_thread(&thread).await?;
        let _ = self.events.send(ProjectEvent::ThreadUpdated { thread });
        Ok(())
    }

    /// List tracked builder threads for a project.
    pub async fn list_threads(&self, project_id: &ProjectId) -> Result<Vec<TrackedThread>> {
        self.store.list_threads(project_id).await
    }

    /// Upsert a brokered `StackLease` (at most 1 open lease per `(worker_id, harness_kind)` per project,
    /// enabling distinct builders to hold concurrent disjoint leases) and emit [`ProjectEvent::LeaseUpdated`]
    /// for both any displaced sibling open lease and the upserted lease (AA-002).
    pub async fn upsert_lease(&self, lease: StackLease) -> Result<()> {
        let displaced = self.store.upsert_lease_returning_displaced(&lease).await?;
        for rel in displaced {
            let _ = self.events.send(ProjectEvent::LeaseUpdated { lease: rel });
        }
        let _ = self.events.send(ProjectEvent::LeaseUpdated { lease });
        Ok(())
    }

    /// Publish a release only after a confirmed stop and a durable compare-and-set on ownership.
    pub async fn release_terminated_lease(&self, mut lease: StackLease) -> Result<()> {
        lease.state = LeaseState::Released;
        self.store.release_terminated_lease(&lease).await?;
        let _ = self.events.send(ProjectEvent::LeaseUpdated { lease });
        Ok(())
    }

    /// Clear a confirmed stopped builder that had no durable lease (e.g. startup failure).
    pub async fn clear_interrupted_slot(
        &self,
        pid: &ProjectId,
        worker: &crate::WorkerId,
        harness: HarnessKind,
        reason: &str,
    ) -> Result<()> {
        let mut claims = Vec::new();
        for t in self.list_threads(pid).await? {
            if t.worker_id == *worker && t.harness_kind == harness {
                claims.extend(t.active_work_ids);
            }
        }
        self.cleanup_interruption(pid, worker, harness, &claims, claims.is_empty(), reason)
            .await
    }

    /// Call only after the worker has positively acknowledged termination.
    /// A failed release must leave both the thread and its work protected.
    pub async fn release_interrupted_lease(
        &self,
        mut lease: StackLease,
        reason: &str,
    ) -> Result<()> {
        lease.note = Some(format!("Interrupted: {reason}"));
        lease.updated_at = Utc::now();
        self.release_terminated_lease(lease.clone()).await?;
        self.cleanup_interruption(
            &lease.project_id,
            &lease.worker_id,
            lease.harness_kind,
            &lease.claimed_work_ids,
            !lease.access.is_read_only() && lease.claimed_work_ids.is_empty(),
            reason,
        )
        .await
    }

    async fn cleanup_interruption(
        &self,
        pid: &ProjectId,
        worker: &crate::WorkerId,
        harness: HarnessKind,
        claims: &[WorkItemId],
        unscoped: bool,
        reason: &str,
    ) -> Result<()> {
        let mut failure = None;
        let open = self.list_active_leases(pid).await?;
        if !open
            .iter()
            .any(|l| l.worker_id == *worker && l.harness_kind == harness)
        {
            for mut t in self.list_threads(pid).await? {
                if t.harness_kind != harness || t.worker_id != *worker || !t.status.is_active_turn()
                {
                    continue;
                }
                t.status = crate::ThreadStatus::Idle;
                t.active_work_ids.clear();
                t.active_tool = None;
                t.active_turn_id = None;
                t.provider_backoff = None;
                t.updated_at = Utc::now();
                if let Err(e) = self.upsert_thread(t).await {
                    failure = Some(e);
                }
            }
        }
        for item in self.project_stack(pid).await?.all_active() {
            if (claims.contains(&item.id) || unscoped)
                && !open.iter().any(|l| {
                    !l.access.is_read_only()
                        && (l.claimed_work_ids.is_empty() || l.claimed_work_ids.contains(&item.id))
                })
                && let Err(e) = self
                    .sync_work_status(
                        pid,
                        &item.id,
                        WorkItemStatus::Queued,
                        Some(
                            format!(
                                "{} [Interrupted: {reason}]",
                                item.progress_note.as_deref().unwrap_or_default()
                            )
                            .trim()
                            .to_string(),
                        ),
                    )
                    .await
            {
                failure = Some(e);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Fetch the most recent open `StackLease` (`Active`, `Negotiating`, or `WaitingForUser`), if any.
    pub async fn get_active_lease(&self, project_id: &ProjectId) -> Result<Option<StackLease>> {
        self.store.get_active_lease(project_id).await
    }

    /// Fetch ALL currently open `StackLease`s across all active builders on a project (newest first).
    pub async fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<StackLease>> {
        self.store.list_active_leases(project_id).await
    }

    /// Fetch the currently open `StackLease` held by a specific `harness` on `project_id`, if any.
    pub async fn get_active_lease_for_harness(
        &self,
        project_id: &ProjectId,
        harness: HarnessKind,
    ) -> Result<Option<StackLease>> {
        let leases = self.store.list_active_leases(project_id).await?;
        Ok(leases.into_iter().find(|l| l.harness_kind == harness))
    }

    /// List recent `StackLease` records for a project (newest first).
    pub async fn list_leases(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<Vec<StackLease>> {
        self.store.list_leases(project_id, limit).await
    }

    /// Upsert a shared global (or legacy project-scoped) Agent Hall [`AgentProfile`] and broadcast `AgentProfileChanged`.
    pub async fn upsert_agent_profile(&self, mut profile: AgentProfile) -> Result<AgentProfile> {
        profile.validate()?;
        let mut normalized_tools = Vec::with_capacity(profile.allowed_tools.len());
        for raw in profile.allowed_tools {
            let lower = raw.trim().to_ascii_lowercase();
            if !normalized_tools.contains(&lower) {
                normalized_tools.push(lower);
            }
        }
        profile.allowed_tools = normalized_tools;
        self.store.upsert_agent_profile(&profile).await?;
        let _ = self.events.send(ProjectEvent::AgentProfileChanged {
            profile: profile.clone(),
            action: "upserted".to_string(),
        });
        Ok(profile)
    }

    /// Fetch a single [`AgentProfile`] directly from global scope (`"*"`) WITHOUT `bound_projects`
    /// visibility filtering, propagating store errors cleanly.
    pub async fn get_global_agent_profile_raw(
        &self,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        self.store
            .get_agent_profile(&ProjectId::new(GLOBAL_AGENT_SCOPE), profile_id)
            .await
    }

    /// Fetch a single [`AgentProfile`] directly from one exact scope (`project_id` or `"*"`)
    /// WITHOUT fallback or `bound_projects` visibility filtering, propagating store errors cleanly.
    pub async fn get_agent_profile_exact(
        &self,
        scope: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        self.store.get_agent_profile(scope, profile_id).await
    }

    /// Idempotently seed built-in Shared Agent Hall profiles (`human-trier`, `videographer`)
    /// when absent from global scope (`"*"`), without overwriting operator edits or pause state.
    /// Returns the profiles that were newly seeded.
    pub async fn ensure_builtin_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        let global_scope = ProjectId::new(GLOBAL_AGENT_SCOPE);
        let mut seeded = Vec::new();
        for profile in crate::builtin_agent_hall_profiles() {
            if self
                .store
                .get_agent_profile(&global_scope, &profile.id)
                .await?
                .is_none()
            {
                let saved = self.upsert_agent_profile(profile).await?;
                seeded.push(saved);
            }
        }
        Ok(seeded)
    }

    /// Fetch a single [`AgentProfile`] by ID, checking `project_id` first and falling back to global `"*"` profiles.
    pub async fn get_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<Option<AgentProfile>> {
        if let Some(local) = self.store.get_agent_profile(project_id, profile_id).await? {
            return Ok(Some(local));
        }
        let global_scope = ProjectId::new(GLOBAL_AGENT_SCOPE);
        if project_id != &global_scope
            && let Some(global) = self.store.get_agent_profile(&global_scope, profile_id).await?
            && global.applies_to_project(project_id.as_str())
        {
            return Ok(Some(global));
        }
        Ok(None)
    }

    /// List all [`AgentProfile`]s applicable to `project_id` (shared global profiles bound to all/this project, plus any legacy project-local ones).
    pub async fn list_agent_profiles(&self, project_id: &ProjectId) -> Result<Vec<AgentProfile>> {
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let global_scope = ProjectId::new(GLOBAL_AGENT_SCOPE);
        if project_id != &global_scope {
            for p in self.store.list_agent_profiles(project_id).await? {
                if seen.insert(p.id.clone()) {
                    out.push(p);
                }
            }
        }
        for p in self.store.list_agent_profiles(&global_scope).await? {
            if (project_id == &global_scope || p.applies_to_project(project_id.as_str()))
                && seen.insert(p.id.clone())
            {
                out.push(p);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// List ALL shared global [`AgentProfile`]s hosted on the Global Agent Hall (`project_id == "*"`).
    pub async fn list_global_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        self.store
            .list_agent_profiles(&ProjectId::new(GLOBAL_AGENT_SCOPE))
            .await
    }

    /// List ALL [`AgentProfile`]s across all scopes.
    pub async fn list_all_agent_profiles(&self) -> Result<Vec<AgentProfile>> {
        self.store.list_all_agent_profiles().await
    }

    /// Delete an [`AgentProfile`] from `project_id` (or `"*"` for global profiles) and broadcast `AgentProfileChanged`.
    pub async fn delete_agent_profile(
        &self,
        project_id: &ProjectId,
        profile_id: &str,
    ) -> Result<bool> {
        let existing = self.store.get_agent_profile(project_id, profile_id).await?;
        let deleted = self
            .store
            .delete_agent_profile(project_id, profile_id)
            .await?;
        if deleted && let Some(mut profile) = existing {
            profile.enabled = false;
            let _ = self.events.send(ProjectEvent::AgentProfileChanged {
                profile,
                action: "deleted".to_string(),
            });
        }
        Ok(deleted)
    }

    /// Insert or update a durable [`ScheduledTask`] on the Global Scheduler and broadcast `ScheduledTaskChanged`.
    pub async fn upsert_scheduled_task(&self, task: ScheduledTask) -> Result<ScheduledTask> {
        let action = if task.fire_count > 0 && task.last_fired_at == Some(task.updated_at) {
            "fired"
        } else {
            "upserted"
        };
        self.upsert_scheduled_task_with_action(task, action).await
    }

    /// Persist a [`ScheduledTask`] update and broadcast an explicit scheduler lifecycle `action`
    /// (e.g. `"upserted"`, `"fired"`, `"skipped_unchanged"`, `"skipped_in_flight"`).
    pub async fn upsert_scheduled_task_with_action(
        &self,
        mut task: ScheduledTask,
        action: &str,
    ) -> Result<ScheduledTask> {
        task.id = task.id.trim().to_string();
        if task.id.is_empty() {
            task.id = format!("sched-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        }
        task.title = task.title.trim().to_string();
        task.prompt = task.prompt.trim().to_string();
        if task.title.is_empty() || task.prompt.is_empty() {
            return Err(ProjectError::InvalidInput(
                "scheduled task requires non-empty `title` and `prompt`".to_string(),
            ));
        }
        task.excluded_projects = task
            .excluded_projects
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if !task.is_global() {
            task.excluded_projects.clear();
        }
        self.store.upsert_scheduled_task(&task).await?;
        let _ = self.events.send(ProjectEvent::ScheduledTaskChanged {
            task: task.clone(),
            action: action.to_string(),
        });
        Ok(task)
    }

    /// Conditional scheduler transition. A stale tick must never recreate a deleted
    /// task or overwrite a newer operator edit.
    pub async fn advance_scheduled_task(
        &self,
        expected: &ScheduledTask,
        next: &ScheduledTask,
        action: &str,
        admitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<()> {
        let admitted = std::sync::Arc::new(admitted);
        if !self
            .store
            .advance_scheduled_task(expected, next, admitted.clone())
            .await?
            || !admitted()
        {
            return Err(ProjectError::InvalidTransition(format!(
                "schedule {} changed or admission expired",
                expected.id
            )));
        }
        let _ = self.events.send(ProjectEvent::ScheduledTaskChanged {
            task: next.clone(),
            action: action.to_string(),
        });
        Ok(())
    }

    /// Fetch a single [`ScheduledTask`] by ID.
    pub async fn get_scheduled_task(&self, task_id: &str) -> Result<Option<ScheduledTask>> {
        self.store.get_scheduled_task(task_id).await
    }

    /// List durable [`ScheduledTask`]s globally (`None`), global-only (`Some("*")`), or all
    /// tasks applicable to one project (`Some(&pid)`, including matching global `"*"` schedules).
    pub async fn list_scheduled_tasks(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Result<Vec<ScheduledTask>> {
        let Some(pid) = project_id else {
            return self.store.list_scheduled_tasks(None).await;
        };
        let global_scope = ProjectId::new(GLOBAL_SCHEDULE_SCOPE);
        if pid == &global_scope {
            return self.store.list_scheduled_tasks(Some(&global_scope)).await;
        }
        let ops_scope = ProjectId::new(crate::SYSTEM_OPS_SCHEDULE_SCOPE);
        if pid == &ops_scope {
            return self.store.list_scheduled_tasks(Some(&ops_scope)).await;
        }
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for t in self.store.list_scheduled_tasks(Some(pid)).await? {
            if seen.insert(t.id.clone()) {
                out.push(t);
            }
        }
        for t in self.store.list_scheduled_tasks(Some(&global_scope)).await? {
            if t.applies_to_project(pid.as_str()) && seen.insert(t.id.clone()) {
                out.push(t);
            }
        }
        out.sort_by(|a, b| a.next_run_at().cmp(&b.next_run_at()).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Delete a durable [`ScheduledTask`] by ID and broadcast `ScheduledTaskChanged`.
    pub async fn delete_scheduled_task(&self, task_id: &str) -> Result<bool> {
        let existing = self.store.get_scheduled_task(task_id).await?;
        let deleted = self.store.delete_scheduled_task(task_id).await?;
        if deleted && let Some(mut task) = existing {
            task.enabled = false;
            let _ = self.events.send(ProjectEvent::ScheduledTaskChanged {
                task,
                action: "deleted".to_string(),
            });
        }
        Ok(deleted)
    }

    /// Insert or update an application-level named [`ComposableContext`] and emit [`ProjectEvent::ComposableContextChanged`].
    pub async fn upsert_composable_context(
        &self,
        mut context: ComposableContext,
    ) -> Result<ComposableContext> {
        context.normalize();
        if context.name.is_empty() || context.directive.is_empty() {
            return Err(ProjectError::InvalidInput(
                "composable context requires non-empty `name` and `directive`".to_string(),
            ));
        }
        if anvil_tools::find_process_context(&context.id).is_some() {
            return Err(ProjectError::InvalidInput(format!(
                "context id `{}` is reserved for a built-in runtime Process Context",
                context.id
            )));
        }
        context.builtin = false;
        context.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        self.store.upsert_composable_context(&context).await?;
        self.routing.observe(Some(&context));
        let _ = self.events.send(ProjectEvent::ComposableContextChanged {
            context: context.clone(),
            action: "upserted".to_string(),
        });
        Ok(context)
    }

    /// Idempotently seed or refresh the built-in `capability-suite-steward` [`ComposableContext`]
    /// for registered backing capability projects (such as `hazy-media-suite` or any registered
    /// project referenced as `backing_project_id` on an `ArtifactProducer` profile).
    ///
    /// Never overwrites an operator-edited copy (`builtin == false`). Returns `Some(ctx)` when
    /// newly created or when newly registered backing projects were added.
    pub async fn ensure_builtin_backing_steward_contexts(&self) -> Result<Option<ComposableContext>> {
        let projects = self.store.list_projects().await?;
        if projects.is_empty() {
            return Ok(None);
        }
        let registered_ids: std::collections::BTreeMap<String, String> = projects
            .into_iter()
            .map(|p| (p.id.as_str().to_ascii_lowercase(), p.id.to_string()))
            .collect();

        let mut backing_ids: Vec<String> = Vec::new();
        let mut push_registered = |raw: &str| {
            let key = raw.trim().to_ascii_lowercase();
            if let Some(canonical) = registered_ids.get(&key)
                && !backing_ids
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(canonical))
            {
                backing_ids.push(canonical.clone());
            }
        };

        push_registered("hazy-media-suite");
        for profile in self.store.list_all_agent_profiles().await? {
            if let Some(ref bpid) = profile.backing_project_id {
                push_registered(bpid);
            }
        }
        if backing_ids.is_empty() {
            return Ok(None);
        }
        backing_ids.sort();

        if let Some(mut existing) = self
            .store
            .get_composable_context(anvil_tools::CAPABILITY_SUITE_STEWARD_CONTEXT_ID)
            .await?
        {
            // Respect operator customizations once they edit/save the context (`builtin == false`).
            if !existing.builtin {
                return Ok(None);
            }
            let mut changed = false;
            for bpid in backing_ids {
                if !existing
                    .bound_projects
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&bpid))
                {
                    existing.bound_projects.push(bpid);
                    changed = true;
                }
            }
            if !changed {
                return Ok(None);
            }
            existing.normalize();
            existing.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
            self.store.upsert_composable_context(&existing).await?;
            let _ = self.events.send(ProjectEvent::ComposableContextChanged {
                context: existing.clone(),
                action: "upserted".to_string(),
            });
            return Ok(Some(existing));
        }

        let mut ctx = anvil_tools::builtin_backing_suite_steward_context(backing_ids);
        ctx.updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        self.store.upsert_composable_context(&ctx).await?;
        let _ = self.events.send(ProjectEvent::ComposableContextChanged {
            context: ctx.clone(),
            action: "upserted".to_string(),
        });
        Ok(Some(ctx))
    }

    /// Fetch one application-level [`ComposableContext`] by ID.
    pub async fn get_composable_context(
        &self,
        context_id: &str,
    ) -> Result<Option<ComposableContext>> {
        self.store.get_composable_context(context_id).await
    }

    /// List all application-level [`ComposableContext`]s.
    pub async fn list_composable_contexts(&self) -> Result<Vec<ComposableContext>> {
        self.store.list_composable_contexts().await
    }

    /// Delete one application-level [`ComposableContext`] by ID and emit [`ProjectEvent::ComposableContextChanged`].
    pub async fn delete_composable_context(&self, context_id: &str) -> Result<bool> {
        let existing = self.store.get_composable_context(context_id).await?;
        let deleted = self.store.delete_composable_context(context_id).await?;
        if deleted && let Some(mut ctx) = existing {
            ctx.enabled = false;
            self.routing.observe(Some(&ctx));
            let _ = self.events.send(ProjectEvent::ComposableContextChanged {
                context: ctx,
                action: "deleted".to_string(),
            });
        }
        Ok(deleted)
    }

    /// Read durable stack-drain watermark (`last_drained_work_id`) for `project_id`.
    pub async fn get_stack_drain_watermark(&self, project_id: &ProjectId) -> Result<Option<String>> {
        self.store.get_stack_drain_watermark(project_id).await
    }

    /// Persist durable stack-drain watermark (`last_drained_work_id`) for `project_id`.
    pub async fn set_stack_drain_watermark(
        &self,
        project_id: &ProjectId,
        work_item_id: &str,
    ) -> Result<()> {
        self.store
            .set_stack_drain_watermark(project_id, work_item_id)
            .await
    }

    /// Persist or update a first-class [`ProjectArtifact`].
    pub async fn upsert_artifact(
        &self,
        artifact: crate::types::ProjectArtifact,
    ) -> Result<crate::types::ProjectArtifact> {
        self.store.upsert_artifact(&artifact).await?;
        Ok(artifact)
    }

    /// Fetch a single [`ProjectArtifact`] by `(project_id, artifact_id)`.
    pub async fn get_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<crate::types::ProjectArtifact>> {
        self.store.get_artifact(project_id, artifact_id).await
    }

    /// List [`ProjectArtifact`]s (newest first) for one project or all projects (`None`).
    pub async fn list_artifacts(
        &self,
        project_id: Option<&ProjectId>,
        include_purged: bool,
        limit: usize,
    ) -> Result<Vec<crate::types::ProjectArtifact>> {
        self.store
            .list_artifacts(project_id, include_purged, limit)
            .await
    }

    /// Mark a [`ProjectArtifact`] as viewed/read by an operator, persisting `viewed_at`,
    /// `last_viewed_at`, and incremented `view_count`. Returns `Ok(None)` if not found.
    pub async fn mark_artifact_viewed(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<Option<crate::types::ProjectArtifact>> {
        let Some(mut artifact) = self.store.get_artifact(project_id, artifact_id).await? else {
            return Ok(None);
        };
        artifact.mark_viewed_at(chrono::Utc::now());
        self.store.upsert_artifact(&artifact).await?;
        Ok(Some(artifact))
    }

    /// Delete one [`ProjectArtifact`] metadata row.
    pub async fn delete_artifact(
        &self,
        project_id: &ProjectId,
        artifact_id: &str,
    ) -> Result<bool> {
        self.store.delete_artifact(project_id, artifact_id).await
    }

    /// Durably append one verbatim record emitted by a builder harness (`pi`, `codex`, `claude`, `opencode`).
    pub async fn append_harness_event(
        &self,
        event: NewHarnessEvent,
    ) -> Result<HarnessEventRecord> {
        self.store.append_harness_event(event).await
    }

    /// Query stored verbatim harness events for a project (`seq > after_seq`, ascending).
    pub async fn list_harness_events(
        &self,
        project_id: &ProjectId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>> {
        self.store
            .list_harness_events(project_id, after_seq, limit)
            .await
    }

    /// Query the latest `limit` stored verbatim harness events for a project (ascending `seq`)
    /// alongside the true total event count so long-running projects never stall past 200 events.
    pub async fn list_recent_harness_events(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<(Vec<HarnessEventRecord>, u64)> {
        self.store
            .list_recent_harness_events(project_id, limit)
            .await
    }

    /// Prune older verbatim harness events beyond `max_per_project` per project.
    pub async fn prune_harness_events(&self, max_per_project: usize) -> Result<usize> {
        self.store.prune_harness_events(max_per_project).await
    }

    /// Prune old closed `project_leases` rows while retaining a bounded audit tail per project (`H4`).
    pub async fn prune_closed_leases(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
        max_keep_per_project: usize,
    ) -> Result<usize> {
        self.store
            .prune_closed_leases(older_than, max_keep_per_project)
            .await
    }

    /// Permanently delete aged purged `project_artifacts` tombstone rows (`H4`).
    pub async fn prune_purged_artifacts(
        &self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        self.store.prune_purged_artifacts(older_than).await
    }

    /// Checkpoint the underlying projects SQLite WAL file.
    pub async fn checkpoint_wal(&self, truncate: bool) -> Result<()> {
        self.store.checkpoint_wal(truncate).await
    }

    /// A builder can fail before the PM receives its final report. Only use an
    /// error from the assigned thread during this attempt, never a project-wide one.
    async fn record_work_failure(
        &self,
        item: &mut WorkItem,
        actor: &str,
        note: Option<&str>,
    ) -> String {
        if note.is_none_or(WorkItem::is_failure_placeholder)
            && item.failure_reason().is_none()
            && let Some(id) = item.assigned_thread_id.as_deref()
            && let Ok(threads) = self.list_threads(&item.project_id).await
        {
            let start = item
                .lifecycle_history
                .iter()
                .rev()
                .find(|e| matches!(e.kind.as_str(), "activated" | "reopened" | "assigned"))
                .map_or(item.created_at, |e| e.timestamp);
            if let Some(thread) = threads.iter().find(|t| {
                t.thread_id == id
                    && t.status == crate::ThreadStatus::Error
                    && t.updated_at >= start
                    && (t.active_work_ids.is_empty() || t.active_work_ids.contains(&item.id))
            }) {
                return item.record_failure(actor, Some(&thread.rolling_summary));
            }
        }
        item.record_failure(actor, note)
    }

    /// Reconcile a work item's execution status from observed builder thread progress.
    ///
    /// Supports transitioning `Queued` -> `Active` (with live progress note), updating progress on
    /// `Active`, completing an `Active` or `Queued` item (when a builder completes multiple bundled
    /// items in one run), or marking an item `Failed` / `Cancelled`.
    pub async fn sync_work_status(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        target_status: WorkItemStatus,
        note: Option<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        let prev = item.status;
        if prev != target_status && self.list_active_leases(project_id).await?.iter().any(|l| {
            l.state.is_fenced() && ((!l.access.is_read_only() && l.claimed_work_ids.is_empty()) || l.claims_item(id))
        }) {
            return Err(ProjectError::InvalidTransition(format!(
                "work item {id} is fenced pending confirmed worker termination"
            )));
        }
        if prev.is_terminal() && prev != target_status {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot transition terminal work item {} from '{}' to '{}' via sync_work_status; use reopen() first",
                item.id,
                prev.as_str(),
                target_status.as_str()
            )));
        }
        let now = Utc::now();
        item.status = target_status;
        item.updated_at = now;
        match target_status {
            WorkItemStatus::Active => {
                if let Some(ref p) = note
                    && !p.trim().is_empty()
                {
                    item.progress_note = Some(p.clone());
                }
                if prev != WorkItemStatus::Active {
                    item.push_lifecycle(
                        "activated",
                        "project_manager",
                        format!("Status synced {} -> active", prev.as_str()),
                        note.clone(),
                    );
                } else if let Some(ref p) = note
                    && !p.trim().is_empty()
                {
                    item.push_lifecycle("progress", "project_manager", p.clone(), None);
                }
                self.store
                    .compare_and_update_work(&[(before, item.clone())], None)
                    .await?;
                let _ = self.store.touch_project(project_id).await;
                if prev != WorkItemStatus::Active {
                    let _ = self.events.send(ProjectEvent::WorkActivated {
                        project_id: project_id.clone(),
                        work_item: item.clone(),
                    });
                }
                if let Some(p) = note
                    && !p.trim().is_empty()
                {
                    let _ = self.events.send(ProjectEvent::WorkProgressUpdated {
                        project_id: project_id.clone(),
                        work_item_id: item.id.clone(),
                        progress: p,
                    });
                }
            }
            WorkItemStatus::Completed => {
                let summary = note
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Completed by builder thread".to_string());
                item.result_summary = Some(summary.clone());
                item.review_status = WorkReviewStatus::PendingReview;
                item.push_lifecycle("completed", "project_manager", summary, None);
                self.store
                    .compare_and_update_work(&[(before, item.clone())], None)
                    .await?;
                let _ = self.store.touch_project(project_id).await;
                let _ = self.events.send(ProjectEvent::WorkCompleted {
                    project_id: project_id.clone(),
                    work_item: item.clone(),
                });
            }
            WorkItemStatus::Failed => {
                let err = self
                    .record_work_failure(&mut item, "project_manager", note.as_deref())
                    .await;
                self.store
                    .compare_and_update_work(&[(before, item.clone())], None)
                    .await?;
                let _ = self.store.touch_project(project_id).await;
                let _ = self.events.send(ProjectEvent::WorkFailed {
                    project_id: project_id.clone(),
                    work_item: item.clone(),
                    error: err,
                });
            }
            WorkItemStatus::Cancelled => {
                let reason = note
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Cancelled during stack sync".to_string());
                item.result_summary = Some(reason.clone());
                item.push_lifecycle("cancelled", "project_manager", reason.clone(), None);
                self.store
                    .compare_and_update_work(&[(before, item.clone())], None)
                    .await?;
                let _ = self.store.touch_project(project_id).await;
                let _ = self.events.send(ProjectEvent::WorkCancelled {
                    project_id: project_id.clone(),
                    work_item: item.clone(),
                    reason,
                });
            }
            WorkItemStatus::Queued => {
                if let Some(ref p) = note
                    && !p.trim().is_empty()
                {
                    item.progress_note = Some(p.clone());
                }
                item.assigned_machine = None;
                item.assigned_thread_id = None;
                item.push_lifecycle(
                    "amended",
                    "project_manager",
                    format!("Returned to queued from {}", prev.as_str()),
                    note.clone(),
                );
                self.store
                    .compare_and_update_work(&[(before, item.clone())], None)
                    .await?;
                let _ = self.store.touch_project(project_id).await;
                let _ = self.events.send(ProjectEvent::WorkAmended {
                    project_id: project_id.clone(),
                    work_item: item.clone(),
                });
            }
        }
        Ok(item)
    }

    /// Atomically fence and settle work item(s) under an originating `StackLease`,
    /// rejecting stale/released/displaced leases without mutating any work item or active lease.
    #[allow(clippy::too_many_arguments)]
    pub async fn settle_work_for_lease(
        &self,
        project_id: &ProjectId,
        lease_id: &str,
        expected_thread_id: Option<&str>,
        work_ids: &[WorkItemId],
        target_status: WorkItemStatus,
        note: Option<&str>,
        release_state: Option<LeaseState>,
    ) -> Result<(Vec<WorkItem>, StackLease)> {
        let (items, lease) = self
            .store
            .settle_work_for_lease(
                project_id,
                lease_id,
                expected_thread_id,
                work_ids,
                target_status,
                note,
                release_state,
            )
            .await?;
        for item in &items {
            match item.status {
                WorkItemStatus::Completed => {
                    let _ = self.events.send(ProjectEvent::WorkCompleted {
                        project_id: project_id.clone(),
                        work_item: item.clone(),
                    });
                }
                WorkItemStatus::Failed => {
                    let _ = self.events.send(ProjectEvent::WorkFailed {
                        project_id: project_id.clone(),
                        work_item: item.clone(),
                        error: item
                            .failure_reason()
                            .unwrap_or("Work item failed")
                            .to_owned(),
                    });
                }
                _ => {}
            }
        }
        if release_state.is_some() || !items.is_empty() {
            let _ = self.events.send(ProjectEvent::LeaseUpdated {
                lease: lease.clone(),
            });
        }
        Ok((items, lease))
    }

    /// Push a new `Queued` work item onto `project_id`'s job stack (allocating `wi-N`).
    pub async fn enqueue(
        &self,
        project_id: &ProjectId,
        input: NewWorkItem,
    ) -> Result<WorkItem> {
        if input.title.trim().is_empty() || input.prompt.trim().is_empty() {
            return Err(ProjectError::InvalidInput(
                "work item title and prompt must not be empty".to_string(),
            ));
        }
        let item = self.store.enqueue_work(project_id, input).await?;
        let _ = self.events.send(ProjectEvent::WorkQueued {
            project_id: project_id.clone(),
            work_item: item.clone(),
        });
        Ok(item)
    }

    /// Atomically claim the top `Queued` work item and mark it `Active` (if project is currently idle).
    pub async fn claim_next(&self, project_id: &ProjectId) -> Result<Option<WorkItem>> {
        let activated = self.store.activate_next_work(project_id).await?;
        if let Some(ref item) = activated {
            let _ = self.events.send(ProjectEvent::WorkActivated {
                project_id: project_id.clone(),
                work_item: item.clone(),
            });
        }
        Ok(activated)
    }

    /// Record a live progress breadcrumb on an `Active` work item (called by coding agents mid-run).
    pub async fn update_progress(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        progress: impl Into<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if item.status != WorkItemStatus::Active {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot update progress on {} in status '{}'",
                item.id,
                item.status.as_str()
            )));
        }
        let progress = progress.into();
        item.progress_note = Some(progress.clone());
        item.updated_at = Utc::now();
        item.push_lifecycle("progress", "builder", progress.clone(), None);
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkProgressUpdated {
            project_id: project_id.clone(),
            work_item_id: item.id.clone(),
            progress,
        });
        Ok(item)
    }

    /// Attach a steering directive to an open work item (defaults to the project's top open item).
    pub async fn steer(
        &self,
        project_id: &ProjectId,
        target_id: Option<&WorkItemId>,
        directive: impl Into<String>,
        source_message_ids: Vec<String>,
    ) -> Result<WorkItem> {
        let directive = directive.into();
        if directive.trim().is_empty() {
            return Err(ProjectError::InvalidInput(
                "steering directive must not be empty".to_string(),
            ));
        }

        let before = match target_id {
            Some(id) => self.require_item(project_id, id).await?,
            None => {
                let stack = self.project_stack(project_id).await?;
                stack.top().cloned().ok_or_else(|| {
                    ProjectError::InvalidTransition(format!(
                        "project '{project_id}' has no active or queued work item to steer"
                    ))
                })?
            }
        };

        let mut item = before.clone();
        if !item.status.is_open() {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot steer terminal work item {} ('{}')",
                item.id,
                item.status.as_str()
            )));
        }

        let note = SteeringNote::new(directive, source_message_ids);
        item.steering_notes.push(note.clone());
        item.updated_at = Utc::now();
        item.push_lifecycle("steered", "operator", note.directive.clone(), None);
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkSteered {
            project_id: project_id.clone(),
            work_item_id: item.id.clone(),
            note,
        });
        Ok(item)
    }

    /// Amend a `Queued` work item's prompt (and optionally title/priority) before execution begins.
    pub async fn amend_queued(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        updated_prompt: impl Into<String>,
        updated_title: Option<String>,
    ) -> Result<WorkItem> {
        let updated_prompt = updated_prompt.into();
        if updated_prompt.trim().is_empty() {
            return Err(ProjectError::InvalidInput(
                "amended prompt must not be empty".to_string(),
            ));
        }
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if item.status != WorkItemStatus::Queued {
            return Err(ProjectError::InvalidTransition(format!(
                "can only amend queued work items; {} is '{}'",
                item.id,
                item.status.as_str()
            )));
        }
        item.prompt = updated_prompt;
        if let Some(title) = updated_title
            && !title.trim().is_empty()
        {
            item.title = title;
        }
        item.updated_at = Utc::now();
        item.push_lifecycle(
            "amended",
            "manager",
            format!("Amended queued item `{}`", item.title),
            None,
        );
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkAmended {
            project_id: project_id.clone(),
            work_item: item.clone(),
        });
        Ok(item)
    }

    /// Reorganize a `Queued` work item's priority (and optionally title/prompt) on the stack.
    pub async fn reprioritize_queued(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        priority: i32,
        updated_title: Option<String>,
        updated_prompt: Option<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if item.status != WorkItemStatus::Queued {
            return Err(ProjectError::InvalidTransition(format!(
                "can only reprioritize queued work items; {} is '{}'",
                item.id,
                item.status.as_str()
            )));
        }
        item.priority = priority;
        if let Some(title) = updated_title
            && !title.trim().is_empty()
        {
            item.title = title;
        }
        if let Some(prompt) = updated_prompt
            && !prompt.trim().is_empty()
        {
            item.prompt = prompt;
        }
        item.updated_at = Utc::now();
        item.push_lifecycle(
            "reprioritized",
            "manager",
            format!("Reprioritized queued item to priority {priority}"),
            None,
        );
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkAmended {
            project_id: project_id.clone(),
            work_item: item.clone(),
        });
        Ok(item)
    }

    /// Mark an `Active` work item `Completed`, optionally updating the project's global rolling summary.
    pub async fn complete(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        result_summary: impl Into<String>,
        updated_project_summary: Option<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if item.status != WorkItemStatus::Active {
            return Err(ProjectError::InvalidTransition(format!(
                "can only complete active work items; {} is '{}'",
                item.id,
                item.status.as_str()
            )));
        }
        let summary_str = result_summary.into();
        item.status = WorkItemStatus::Completed;
        item.result_summary = Some(summary_str.clone());
        item.review_status = WorkReviewStatus::PendingReview;
        item.updated_at = Utc::now();
        item.push_lifecycle("completed", "builder", summary_str, None);
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;

        if let Some(summary) = updated_project_summary {
            self.update_summary(project_id, summary).await?;
        } else {
            let _ = self.store.touch_project(project_id).await;
        }

        let _ = self.events.send(ProjectEvent::WorkCompleted {
            project_id: project_id.clone(),
            work_item: item.clone(),
        });
        Ok(item)
    }

    /// Cancel an `Active` or `Queued` work item (defaults to the project's top open item).
    pub async fn cancel(
        &self,
        project_id: &ProjectId,
        target_id: Option<&WorkItemId>,
        reason: impl Into<String>,
    ) -> Result<WorkItem> {
        self.cancel_with_superseder(project_id, target_id, reason, None)
            .await
    }

    /// Cancel an `Active` or `Queued` work item, optionally remapping any open downstream items
    /// that `depends_on` it to `superseded_by` (preventing permanent dependency deadlocks).
    pub async fn cancel_with_superseder(
        &self,
        project_id: &ProjectId,
        target_id: Option<&WorkItemId>,
        reason: impl Into<String>,
        superseded_by: Option<&WorkItemId>,
    ) -> Result<WorkItem> {
        let reason = reason.into();
        let before = match target_id {
            Some(id) => self.require_item(project_id, id).await?,
            None => {
                let stack = self.project_stack(project_id).await?;
                stack.top().cloned().ok_or_else(|| {
                    ProjectError::InvalidTransition(format!(
                        "project '{project_id}' has no active or queued work item to cancel"
                    ))
                })?
            }
        };
        let mut item = before.clone();
        if !item.status.is_open() {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot cancel terminal work item {} ('{}')",
                item.id,
                item.status.as_str()
            )));
        }
        if let Some(rep) = superseded_by {
            if rep == &item.id {
                return Err(ProjectError::InvalidTransition(format!(
                    "cannot supersede work item {} with itself",
                    item.id
                )));
            }
            self.require_item(project_id, rep).await?;
        }

        let all_items = self.list_work_items(project_id).await?;
        let mut dependents: Vec<WorkItem> = all_items
            .into_iter()
            .filter(|w| w.status.is_open() && w.id != item.id && w.depends_on.contains(&item.id))
            .collect();

        let mut changes = Vec::new();
        let mut dep_note: Option<String> = None;
        if let Some(rep) = superseded_by {
            let mut remapped_ids = Vec::new();
            for dep in &mut dependents {
                let original = dep.clone();
                let mut next_deps: Vec<WorkItemId> = Vec::with_capacity(dep.depends_on.len());
                for existing in &dep.depends_on {
                    let mapped = if existing == &item.id {
                        rep.clone()
                    } else {
                        existing.clone()
                    };
                    if !next_deps.contains(&mapped) {
                        next_deps.push(mapped);
                    }
                }
                dep.depends_on = next_deps;
                dep.updated_at = Utc::now();
                dep.push_lifecycle(
                    "dependency_remapped",
                    "operator",
                    format!("Remapped dependency {} -> {}", item.id, rep),
                    None,
                );
                changes.push((original, dep.clone()));
                remapped_ids.push(dep.id.to_string());
            }
            if !remapped_ids.is_empty() {
                dep_note = Some(format!(
                    "Remapped open dependent(s) [{}] from {} -> {}",
                    remapped_ids.join(", "),
                    item.id,
                    rep
                ));
            }
        } else if !dependents.is_empty() {
            let dep_ids: Vec<String> = dependents.iter().map(|w| w.id.to_string()).collect();
            dep_note = Some(format!(
                "WARNING: open dependent(s) [{}] still depend on cancelled {}",
                dep_ids.join(", "),
                item.id
            ));
        }

        item.status = WorkItemStatus::Cancelled;
        item.result_summary = Some(match &dep_note {
            Some(note) => format!("Cancelled: {reason} ({note})"),
            None => format!("Cancelled: {reason}"),
        });
        item.updated_at = Utc::now();
        item.push_lifecycle("cancelled", "operator", reason.clone(), dep_note);
        changes.insert(0, (before, item.clone()));
        self.store
            .compare_and_update_work(&changes, superseded_by)
            .await?;
        for (_, dep) in changes.into_iter().skip(1) {
            let _ = self.events.send(ProjectEvent::WorkAmended {
                project_id: project_id.clone(),
                work_item: dep,
            });
        }
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkCancelled {
            project_id: project_id.clone(),
            work_item: item.clone(),
            reason,
        });
        Ok(item)
    }

    /// Mark an `Active` work item `Failed` with an error summary.
    pub async fn fail(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        error: impl Into<String>,
    ) -> Result<WorkItem> {
        let error = error.into();
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if item.status != WorkItemStatus::Active {
            return Err(ProjectError::InvalidTransition(format!(
                "can only fail active work items; {} is '{}'",
                item.id,
                item.status.as_str()
            )));
        }
        item.status = WorkItemStatus::Failed;
        item.updated_at = Utc::now();
        let error = self
            .record_work_failure(&mut item, "builder", Some(&error))
            .await;
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkFailed {
            project_id: project_id.clone(),
            work_item: item.clone(),
            error,
        });
        Ok(item)
    }

    /// Fetch a single work item by project & ID (`ANV-18`).
    pub async fn get_work_item(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
    ) -> Result<Option<WorkItem>> {
        self.store.get_work_item(project_id, id).await
    }

    /// List all work items (active, queued, and full terminal history) for a project (`ANV-18`).
    pub async fn list_work_items(&self, project_id: &ProjectId) -> Result<Vec<WorkItem>> {
        self.store.list_work_items(project_id).await
    }

    /// Reopen a completed, failed, or cancelled work item back to `Queued` with explicit rationale (`ANV-23`).
    pub async fn reopen(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        reason: impl Into<String>,
        actor: impl Into<String>,
    ) -> Result<WorkItem> {
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(ProjectError::InvalidInput(
                "reopen reason must not be empty".to_string(),
            ));
        }
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        let prev = item.status;
        if prev.is_open() {
            return Err(ProjectError::InvalidTransition(format!(
                "work item {} is already open ('{}')",
                item.id,
                prev.as_str()
            )));
        }
        let actor_str = actor.into();
        item.status = WorkItemStatus::Queued;
        item.review_status = WorkReviewStatus::Reopened;
        item.reopen_count = item.reopen_count.saturating_add(1);
        item.last_reopen_reason = Some(reason.clone());
        item.assigned_machine = None;
        item.assigned_thread_id = None;
        item.result_summary = None;
        let note = SteeringNote::new(format!("[REOPENED] {reason}"), Vec::new());
        item.steering_notes.push(note);
        item.updated_at = Utc::now();
        item.push_lifecycle(
            "reopened",
            actor_str,
            format!("Reopened from {} (#{}): {}", prev.as_str(), item.reopen_count, reason),
            None,
        );
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkReopened {
            project_id: project_id.clone(),
            work_item: item.clone(),
            reason,
        });
        Ok(item)
    }

    /// Attach structured verification evidence to a work item (`ANV-18` / `ANV-23`).
    pub async fn record_verification_evidence(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        evidence: WorkVerificationEvidence,
    ) -> Result<WorkItem> {
        self.record_verification_evidence_with_broadcast(project_id, id, evidence, true)
            .await
    }

    pub async fn record_verification_evidence_with_broadcast(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        evidence: WorkVerificationEvidence,
        broadcast: bool,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        let summary = format!("[{}] {}: {}", evidence.status, evidence.title, evidence.summary);
        let actor = evidence
            .recorded_by
            .clone()
            .unwrap_or_else(|| "verifier".to_string());
        item.verification_evidence.push(evidence.clone());
        item.updated_at = Utc::now();
        item.push_lifecycle("evidence_recorded", actor, summary, None);
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        if broadcast {
            let _ = self.events.send(ProjectEvent::WorkEvidenceRecorded {
                project_id: project_id.clone(),
                work_item_id: item.id.clone(),
                evidence,
            });
        }
        Ok(item)
    }

    /// Record operator review disposition on a completed work item (`ANV-16` / `ANV-23`).
    pub async fn set_work_review_status(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        review_status: WorkReviewStatus,
        note: Option<String>,
        actor: impl Into<String>,
    ) -> Result<WorkItem> {
        self.set_work_review_status_with_broadcast(
            project_id,
            id,
            review_status,
            note,
            actor,
            true,
        )
        .await
    }

    pub async fn set_work_review_status_with_broadcast(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        review_status: WorkReviewStatus,
        note: Option<String>,
        actor: impl Into<String>,
        broadcast: bool,
    ) -> Result<WorkItem> {
        self.set_work_review_status_if(
            project_id,
            id,
            review_status,
            note,
            actor,
            broadcast,
            || true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn set_work_review_status_if(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        review_status: WorkReviewStatus,
        note: Option<String>,
        actor: impl Into<String>,
        broadcast: bool,
        admitted: impl Fn() -> bool + Send + Sync,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        item.review_status = review_status;
        item.updated_at = Utc::now();
        let kind = match review_status {
            WorkReviewStatus::Approved => "review_approved",
            WorkReviewStatus::Reopened => "reopened",
            _ => "review_updated",
        };
        let summary = note
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Review status set to {}", review_status.as_str()));
        item.push_lifecycle(kind, actor, summary, None);
        if !admitted() {
            return Err(ProjectError::InvalidTransition(
                "work review admission expired".into(),
            ));
        }
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        if admitted() {
            let _ = self.store.touch_project(project_id).await;
        }
        if broadcast && admitted() {
            let _ = self.events.send(ProjectEvent::WorkReviewUpdated {
                project_id: project_id.clone(),
                work_item_id: item.id.clone(),
                review_status,
                note,
            });
        }
        Ok(item)
    }

    /// Update a work item's scope (title, prompt, priority, or dependencies) in place (`ANV-18` / `ANV-21`).
    pub async fn update_work_scope(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        title: Option<String>,
        prompt: Option<String>,
        priority: Option<i32>,
        depends_on: Option<Vec<WorkItemId>>,
        actor: impl Into<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        if !item.status.is_open() {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot update scope of terminal item {id}"
            )));
        }
        let mut changes = Vec::new();
        if let Some(t) = title
            && !t.trim().is_empty()
        {
            item.title = t;
            changes.push("title".to_string());
        }
        if let Some(p) = prompt
            && !p.trim().is_empty()
        {
            item.prompt = p;
            changes.push("prompt".to_string());
        }
        if let Some(pr) = priority {
            item.priority = pr;
            changes.push(format!("priority={pr}"));
        }
        if let Some(deps) = depends_on {
            item.depends_on = deps;
            changes.push(format!("deps={}", item.depends_on.len()));
        }
        if changes.is_empty() {
            return Ok(item);
        }
        item.updated_at = Utc::now();
        item.push_lifecycle(
            "scope_updated",
            actor,
            format!("Updated scope: {}", changes.join(", ")),
            None,
        );
        self.store
            .compare_and_update_work(&[(before, item.clone())], None)
            .await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::WorkAmended {
            project_id: project_id.clone(),
            work_item: item.clone(),
        });
        Ok(item)
    }

    /// Record runtime machine/thread assignment and touched files onto a work item (`ANV-18`).
    pub async fn update_work_assignment(
        &self,
        project_id: &ProjectId,
        id: &WorkItemId,
        assigned_machine: Option<String>,
        assigned_thread_id: Option<String>,
        agent_name: Option<String>,
        files_modified: Vec<String>,
    ) -> Result<WorkItem> {
        let before = self.require_item(project_id, id).await?;
        let mut item = before.clone();
        let mut changed = false;
        if let Some(machine) = assigned_machine
            && !machine.trim().is_empty()
            && item.assigned_machine.as_deref() != Some(machine.as_str())
        {
            item.assigned_machine = Some(machine.clone());
            item.push_lifecycle(
                "assigned",
                "scheduler",
                format!("Assigned to machine `{machine}`"),
                None,
            );
            changed = true;
        }
        if let Some(tid) = assigned_thread_id
            && !tid.trim().is_empty()
            && item.assigned_thread_id.as_deref() != Some(tid.as_str())
        {
            item.assigned_thread_id = Some(tid);
            changed = true;
        }
        if let Some(agent) = agent_name
            && !agent.trim().is_empty()
            && item.agent_name != agent
        {
            item.agent_name = agent;
            changed = true;
        }
        let before_files = item.files_modified.len();
        item.merge_files_modified(files_modified);
        if item.files_modified.len() != before_files {
            changed = true;
        }
        if changed {
            item.updated_at = Utc::now();
            self.store
                .compare_and_update_work(&[(before, item.clone())], None)
                .await?;
            let _ = self.events.send(ProjectEvent::WorkAssignmentUpdated {
                project_id: project_id.clone(),
                work_item: item.clone(),
            });
        }
        Ok(item)
    }

    /// Create or update a local Markdown KB document for `project_id` and broadcast [`ProjectEvent::KbUpdated`].
    pub async fn write_kb(
        &self,
        project_id: &ProjectId,
        slug: &str,
        title: &str,
        content: &str,
    ) -> Result<KbDoc> {
        if self.store.get_project(project_id).await?.is_none() {
            return Err(ProjectError::ProjectNotFound(project_id.to_string()));
        }
        let doc = self.kb.write_doc(project_id, slug, title, content).await?;
        let _ = self.store.touch_project(project_id).await;
        let _ = self.events.send(ProjectEvent::KbUpdated {
            project_id: project_id.clone(),
            slug: doc.slug.clone(),
        });
        Ok(doc)
    }

    /// Return completed work items from this project's Work Stack History (newest first, up to `limit`)
    /// so Listeners, Specialist Agents, and follow-up builders (e.g. AGY running `grill-me`) can
    /// receive full structured context on what was completed.
    pub async fn completed_work_history(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> Result<Vec<WorkItem>> {
        let items = self.store.list_work_items(project_id).await?;
        Ok(items
            .into_iter()
            .filter(|w| w.status == WorkItemStatus::Completed)
            .take(limit)
            .collect())
    }

    async fn require_item(&self, project_id: &ProjectId, id: &WorkItemId) -> Result<WorkItem> {
        self.store
            .get_work_item(project_id, id)
            .await?
            .ok_or_else(|| ProjectError::WorkItemNotFound {
                project_id: project_id.to_string(),
                work_item_id: id.to_string(),
            })
    }
}

/// Capability-scoped handle passed to a coding agent executing on ONE project's floor.
///
/// Prevents cross-project mutation or leakage: every read/write is permanently bound to `project_id`.
#[derive(Clone)]
pub struct AgentProjectHandle {
    registry: ProjectRegistry,
    project_id: ProjectId,
}

impl AgentProjectHandle {
    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub async fn snapshot(&self) -> Result<ProjectSnapshot> {
        self.registry
            .project_snapshot(&self.project_id)
            .await?
            .ok_or_else(|| ProjectError::ProjectNotFound(self.project_id.to_string()))
    }

    pub async fn plinth(
        &self,
        kb_max_chars: usize,
        git_commits: usize,
    ) -> Result<ProjectPlinthContext> {
        self.registry
            .project_plinth(&self.project_id, kb_max_chars, git_commits)
            .await
    }

    pub async fn claim_next(&self) -> Result<Option<WorkItem>> {
        self.registry.claim_next(&self.project_id).await
    }

    pub async fn update_progress(
        &self,
        work_item_id: &WorkItemId,
        progress: impl Into<String>,
    ) -> Result<WorkItem> {
        self.registry
            .update_progress(&self.project_id, work_item_id, progress)
            .await
    }

    pub async fn complete(
        &self,
        work_item_id: &WorkItemId,
        result_summary: impl Into<String>,
        updated_project_summary: Option<String>,
    ) -> Result<WorkItem> {
        self.registry
            .complete(
                &self.project_id,
                work_item_id,
                result_summary,
                updated_project_summary,
            )
            .await
    }

    pub async fn fail(
        &self,
        work_item_id: &WorkItemId,
        error: impl Into<String>,
    ) -> Result<WorkItem> {
        self.registry
            .fail(&self.project_id, work_item_id, error)
            .await
    }

    /// Queue a follow-up work item discovered by the coding agent onto this project's own stack.
    pub async fn queue_followup(&self, input: NewWorkItem) -> Result<WorkItem> {
        self.registry.enqueue(&self.project_id, input).await
    }

    pub async fn update_summary(&self, summary: impl Into<String>) -> Result<()> {
        self.registry.update_summary(&self.project_id, summary).await
    }

    pub async fn list_kb(&self) -> Result<Vec<KbDoc>> {
        self.registry.kb().list_docs(&self.project_id).await
    }

    pub async fn read_kb(&self, slug: &str) -> Result<Option<KbDoc>> {
        self.registry.kb().read_doc(&self.project_id, slug).await
    }

    pub async fn search_kb(&self, query: &str) -> Result<Vec<KbDoc>> {
        self.registry.kb().search_docs(&self.project_id, query).await
    }

    pub async fn write_kb(&self, slug: &str, title: &str, content: &str) -> Result<KbDoc> {
        self.registry
            .write_kb(&self.project_id, slug, title, content)
            .await
    }
}
