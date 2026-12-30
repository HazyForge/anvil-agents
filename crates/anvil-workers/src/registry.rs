use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_projects::{
    HarnessKind, LOCAL_WORKER_ID, ProjectId, TrackedThread, WorkerId, WorkspaceBinding,
};
use tokio::sync::{RwLock, broadcast};

use crate::agy_local::AgyLocalAdapter;
use crate::claude_local::ClaudeLocalAdapter;
use crate::codex_local::CodexLocalAdapter;
use crate::error::{Result, WorkerError};
use crate::master_local::MasterHarnessAdapter;
use crate::pi_local::PiLocalAdapter;
use crate::ports::WorkerHarnessAdapter;
use crate::runtime::{AbortOnDrop, HarnessCapabilities};
use crate::skills::BuilderLaunchScope;
use crate::types::{
    BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode, ExternalSessionSummary,
    RawHarnessEmit, RemovedWorktreeResult, ThreadSnapshot, WorkspaceCheckResult, WorkspaceEvidence,
    WorktreeInfo,
};
use crate::workspace::{
    create_local_git_worktree, inspect_local_worktrees, remove_local_git_worktree,
    sanitize_worktree_slug,
};
use crate::workspace_sync::{
    PathSyncReport, WorkspaceReplicationOptions, WorkspaceReplicationPort,
    WorkspaceReplicationReport,
};

type AdapterKey = (WorkerId, HarnessKind);
type RelayEvent = (Option<uuid::Uuid>, CanonicalThreadEvent);
type AdapterMap = HashMap<AdapterKey, Arc<dyn WorkerHarnessAdapter>>;

/// Default upper bound for a single `abort` / `shutdown_project` confirmation round-trip in
/// [`WorkerRegistry::terminate_confirmed`] so a wedged adapter or unresponsive remote peer cannot
/// hang global pause or project teardown indefinitely.
const DEFAULT_TERMINATE_TIMEOUT: Duration = Duration::from_secs(20);

/// Sentinel path prefix passed to a remote worker's `InitGitWorkspace` RPC when no explicit
/// path was specified, instructing the remote host to resolve its own local scratch workspace path.
pub const REMOTE_SCRATCH_PREFIX: &str = "scratch:";

/// Metadata describing one registered worker host (either the local leader or a connected peer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerHostEntry {
    pub worker_id: WorkerId,
    pub label: String,
    pub is_local: bool,
    pub online: bool,
    pub os: String,
    pub environment: String,
    pub arch: String,
    pub capabilities: Vec<String>,
    pub harnesses: Vec<HarnessKind>,
}

impl WorkerHostEntry {
    pub fn to_cluster_node_summary(&self, role: &str) -> anvil_projects::ClusterNodeSummary {
        anvil_projects::ClusterNodeSummary {
            node_id: self.worker_id.to_string(),
            label: self.label.clone(),
            role: role.to_string(),
            online: self.online,
            is_local: self.is_local,
            os: self.os.clone(),
            environment: self.environment.clone(),
            arch: self.arch.clone(),
            capabilities: self.capabilities.clone(),
            harnesses: self
                .harnesses
                .iter()
                .map(|h| h.as_str().to_string())
                .collect(),
            advertise_addr: None,
            sandbox: self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case("sandbox")),
            sandbox_root: None,
            telemetry: anvil_projects::NodePlacementTelemetry::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct WorkerHostMeta {
    label: String,
    is_local: bool,
    online: bool,
    os: String,
    environment: String,
    arch: String,
    capabilities: Vec<String>,
}

/// Multi-worker, multi-harness router (`(WorkerId, HarnessKind) -> WorkerHarnessAdapter`).
///
/// Today registers `("local", HarnessKind::Pi)` (`PiLocalAdapter`); future remote workers
/// and `Codex` / `Claude` / `OpenCode` adapters register here without changing callers.
#[derive(Clone)]
pub struct WorkerRegistry {
    adapters: Arc<RwLock<AdapterMap>>,
    worker_hosts: Arc<RwLock<HashMap<WorkerId, WorkerHostMeta>>>,
    local_worker_ids: Arc<RwLock<std::collections::HashSet<WorkerId>>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    // Latest terminal state per local harness. Subscribe under the same lock as publication
    // so a terminal transition is delivered exactly once across the replay/live boundary.
    local_terminals: Arc<RwLock<HashMap<(ProjectId, HarnessKind), RelayEvent>>>,
    relay_tx: broadcast::Sender<RelayEvent>,
    local_events_tx: broadcast::Sender<CanonicalThreadEvent>,
    local_raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    scratch_workspaces_root: PathBuf,
    replicator: Arc<RwLock<Option<Arc<dyn WorkspaceReplicationPort>>>>,
    /// AA-013: Deduplicate unchanged `configure_launch_scope` RPCs across dispatches.
    launch_scope_cache: Arc<RwLock<HashMap<(ProjectId, WorkerId, HarnessKind), BuilderLaunchScope>>>,
    /// Unified atomic admission & self-update drain gate (`C8` / `wi-68` M2): serializes drain
    /// entry against local workload admission so no racing builder, specialist, consult, ops,
    /// scheduled, or queued follow-up run can start once draining begins, and updates cannot
    /// proceed while admitted work is still live.
    admission: WorkloadAdmissionHandle,
    /// Tracked canonical + raw event forwarder tasks per registered `(WorkerId, HarnessKind)` so
    /// re-registration, `unregister_remote_host`, and registry drop cleanly abort old forwarders.
    forwarder_tasks: Arc<RwLock<HashMap<AdapterKey, Vec<AbortOnDrop<()>>>>>,
    /// Upper bound for `terminate_confirmed` abort/shutdown RPCs and post-stop verification probes.
    terminate_timeout: Duration,
}

/// Categories of local workloads tracked under the unified self-update drain admission gate (`wi-68` / M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdmittedWorkloadCategory {
    BuilderThread,
    BuilderTurn,
    SideConsultation,
    EphemeralSpecialist,
    AgentHall,
    OpsCode,
    ScheduledTask,
    QueuedFollowUp,
}

/// Workload admission request kind shared between local `WorkerRegistry` methods and peer HTTP (`wi-68` / M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadAdmissionKind {
    EnsureManagedThread,
    Dispatch(DispatchMode),
    ConsultSideThread,
    RunEphemeralSpecialist,
}

#[derive(Debug, Default)]
struct AdmissionState {
    draining_guards: usize,
    draining_manual: bool,
    globally_paused: bool,
    in_flight_workloads: usize,
    in_flight_by_category: HashMap<AdmittedWorkloadCategory, usize>,
}

/// Shared handle to the node-local workload admission & drain gate (`wi-68` / M2).
///
/// Passed to local adapters (such as `AgyLocalAdapter`, `ClaudeLocalAdapter`, `CodexLocalAdapter`)
/// and runtime subsystems (ops, scheduler, Agent Hall) so every workload entry point shares one
/// atomic admission decision with self-update drain guards.
#[derive(Clone)]
pub struct WorkloadAdmissionHandle {
    state: Arc<Mutex<AdmissionState>>,
}

impl Default for WorkloadAdmissionHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkloadAdmissionHandle {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(AdmissionState::default())),
        }
    }

    pub fn set_globally_paused(&self, paused: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).globally_paused = paused;
    }

    pub fn is_globally_paused(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).globally_paused
    }

    pub fn set_draining_for_update(&self, draining: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.draining_manual = draining;
    }

    pub fn enter_draining_for_update(&self) -> WorkerDrainGuard {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.draining_guards = st.draining_guards.saturating_add(1);
        WorkerDrainGuard {
            state: Arc::clone(&self.state),
        }
    }

    pub fn is_draining_for_update(&self) -> bool {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.draining_manual || st.draining_guards > 0
    }

    pub fn in_flight_workloads(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight_workloads
    }

    pub fn in_flight_for_category(&self, category: AdmittedWorkloadCategory) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight_by_category
            .get(&category)
            .copied()
            .unwrap_or(0)
    }

    /// Atomically admit a local workload if neither Global Pause All nor self-update drain is
    /// active, returning an RAII [`AdmittedWorkloadGuard`] that keeps the workload counted as live
    /// until dropped. Serializes on the same mutex as [`enter_draining_for_update`] so a racing
    /// dispatch can never sneak past drain start unseen.
    pub fn try_admit(
        &self,
        category: AdmittedWorkloadCategory,
        check_global_pause: bool,
    ) -> Result<AdmittedWorkloadGuard> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if check_global_pause && st.globally_paused {
            return Err(WorkerError::Process(
                "cannot start workload while daemon Global Pause All is active; run Resume All first"
                    .to_string(),
            ));
        }
        if st.draining_manual || st.draining_guards > 0 {
            return Err(WorkerError::Process(
                "node is transiently draining for a daemon self-update; new workloads are deferred until restart completes"
                    .to_string(),
            ));
        }
        st.in_flight_workloads = st.in_flight_workloads.saturating_add(1);
        *st.in_flight_by_category.entry(category).or_insert(0) += 1;
        Ok(AdmittedWorkloadGuard {
            state: Arc::clone(&self.state),
            category,
        })
    }
}

/// RAII permit representing one admitted in-flight local workload (`wi-68` / M2).
pub struct AdmittedWorkloadGuard {
    state: Arc<Mutex<AdmissionState>>,
    category: AdmittedWorkloadCategory,
}

impl Drop for AdmittedWorkloadGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(st.in_flight_workloads > 0, "AdmittedWorkloadGuard underflow");
        st.in_flight_workloads = st.in_flight_workloads.saturating_sub(1);
        if let Some(slot) = st.in_flight_by_category.get_mut(&self.category) {
            *slot = slot.saturating_sub(1);
            if *slot == 0 {
                st.in_flight_by_category.remove(&self.category);
            }
        }
    }
}

/// Refcounted RAII guard keeping [`WorkerRegistry::is_draining_for_update`] active until dropped (`C8`).
pub struct WorkerDrainGuard {
    state: Arc<Mutex<AdmissionState>>,
}

impl Drop for WorkerDrainGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(st.draining_guards > 0, "WorkerDrainGuard refcount underflow");
        st.draining_guards = st.draining_guards.saturating_sub(1);
    }
}

/// Structured per-worker outcome of an abort or shutdown attempt (`wi-68` / H6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerTerminationOutcome {
    pub worker_id: WorkerId,
    pub harness_kind: HarnessKind,
    /// True ONLY when worker termination was positively confirmed (child & process group exited,
    /// remote peer confirmed stop, or target confirmed not running).
    pub confirmed: bool,
    /// True when a live process was running before stop (false when confirmed already idle/not running).
    pub was_running: bool,
    /// Explicit failure reason when `confirmed == false`.
    pub error: Option<String>,
}

/// Durable recovery record persisted when a Layer-2 adapter follow-up queue cannot launch a
/// queued turn because self-update drain or Global Pause All is active (`wi-68` / M2 / T14).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeferredFollowUpRecoveryRecord {
    pub project_id: String,
    pub thread_id: String,
    pub worker_id: String,
    pub harness_kind: String,
    pub reason: String,
    pub queued_messages: Vec<String>,
    pub deferred_at: chrono::DateTime<chrono::Utc>,
}

/// Atomically persist a [`DeferredFollowUpRecoveryRecord`] to `path` (temp file + rename) so
/// queued turns deferred by drain or Global Pause never disappear silently (`wi-68` / M2 / T14).
pub fn persist_deferred_follow_up_recovery(
    path: &Path,
    record: &DeferredFollowUpRecoveryRecord,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Read a previously persisted [`DeferredFollowUpRecoveryRecord`] from `path`, if present.
pub fn read_deferred_follow_up_recovery(path: &Path) -> Option<DeferredFollowUpRecoveryRecord> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Aggregated per-worker outcomes from shutting down adapters for a project (`wi-68` / H6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectShutdownReport {
    pub outcomes: Vec<WorkerTerminationOutcome>,
}

impl ProjectShutdownReport {
    pub fn all_confirmed(&self) -> bool {
        self.outcomes.iter().all(|o| o.confirmed)
    }

    pub fn confirmed_running_count(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.confirmed && o.was_running)
            .count()
    }

    pub fn unconfirmed(&self) -> impl Iterator<Item = &WorkerTerminationOutcome> {
        self.outcomes.iter().filter(|o| !o.confirmed)
    }
}

impl WorkerRegistry {
    pub fn new(scratch_workspaces_root: PathBuf) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        let (local_events_tx, _) = broadcast::channel(512);
        let (local_raw_events_tx, _) = broadcast::channel(1024);
        let mut local_ids = std::collections::HashSet::new();
        local_ids.insert(WorkerId::local());
        Self {
            adapters: Arc::new(RwLock::new(HashMap::new())),
            worker_hosts: Arc::new(RwLock::new(HashMap::new())),
            local_worker_ids: Arc::new(RwLock::new(local_ids)),
            events_tx,
            raw_events_tx,
            local_terminals: Default::default(),
            relay_tx: broadcast::channel(512).0,
            local_events_tx,
            local_raw_events_tx,
            scratch_workspaces_root,
            replicator: Arc::new(RwLock::new(None)),
            launch_scope_cache: Arc::new(RwLock::new(HashMap::new())),
            admission: WorkloadAdmissionHandle::new(),
            forwarder_tasks: Arc::new(RwLock::new(HashMap::new())),
            terminate_timeout: DEFAULT_TERMINATE_TIMEOUT,
        }
    }

    pub fn with_terminate_timeout(mut self, timeout: Duration) -> Self {
        self.terminate_timeout = timeout.max(Duration::from_millis(50));
        self
    }

    /// Return a cloneable handle to this node's unified workload admission & drain gate (`wi-68` / M2).
    pub fn admission_handle(&self) -> WorkloadAdmissionHandle {
        self.admission.clone()
    }

    /// Synchronize the daemon-wide Global Pause All admission flag (`wi-67` / H1).
    pub fn set_globally_paused(&self, paused: bool) {
        self.admission.set_globally_paused(paused);
    }

    /// True while daemon-wide Global Pause All is active (`wi-67` / H1).
    pub fn is_globally_paused(&self) -> bool {
        self.admission.is_globally_paused()
    }

    /// Enable or disable the transient local self-update drain gate.
    pub fn set_draining_for_update(&self, draining: bool) {
        self.admission.set_draining_for_update(draining);
    }

    /// Acquire a refcounted RAII drain guard (`C8`). While at least one guard is alive,
    /// [`is_draining_for_update`] returns `true` and no new local workload can be admitted.
    pub fn enter_draining_for_update(&self) -> WorkerDrainGuard {
        self.admission.enter_draining_for_update()
    }

    /// True while this node is transiently draining local builders/workloads for a daemon self-update.
    pub fn is_draining_for_update(&self) -> bool {
        self.admission.is_draining_for_update()
    }

    /// Count of currently live local workloads holding an [`AdmittedWorkloadGuard`].
    pub fn in_flight_local_workloads(&self) -> usize {
        self.admission.in_flight_workloads()
    }

    /// Atomically admit a non-builder local workload (e.g. ops script or scheduled task) under
    /// the shared self-update drain gate (`wi-68` / M2).
    pub fn try_admit_local_workload(
        &self,
        category: AdmittedWorkloadCategory,
    ) -> Result<AdmittedWorkloadGuard> {
        let check_pause = !matches!(category, AdmittedWorkloadCategory::OpsCode);
        self.admission.try_admit(category, check_pause)
    }

    /// Centralized workload admission check matching peer HTTP drain policy (`wi-68` / M2).
    ///
    /// Returns `Ok(Some(AdmittedWorkloadGuard))` for admitted local workloads that should be
    /// tracked as live until their call/launch completes, `Ok(None)` for remote targets or
    /// exempted cooperative mid-turn steering, and `Err(...)` when blocked by Global Pause All
    /// or self-update drain.
    pub async fn check_workload_admission(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        kind: WorkloadAdmissionKind,
        extra_draining: bool,
    ) -> Result<Option<AdmittedWorkloadGuard>> {
        let steer = kind == WorkloadAdmissionKind::Dispatch(DispatchMode::Steer);
        if !self.is_local_worker(worker_id).await {
            if !steer && self.is_globally_paused() {
                return Err(WorkerError::Process("daemon Global Pause All is active".into()));
            }
            return Ok(None);
        }
        let category = match kind {
            WorkloadAdmissionKind::EnsureManagedThread => AdmittedWorkloadCategory::BuilderThread,
            WorkloadAdmissionKind::Dispatch(_) => AdmittedWorkloadCategory::BuilderTurn,
            WorkloadAdmissionKind::ConsultSideThread => AdmittedWorkloadCategory::SideConsultation,
            WorkloadAdmissionKind::RunEphemeralSpecialist => AdmittedWorkloadCategory::EphemeralSpecialist,
        };
        let admission = if extra_draining {
            Err(WorkerError::Process("peer is draining for update; retry after restart".into()))
        } else {
            self.admission.try_admit(category, true)
        };
        match admission {
            Ok(guard) => Ok(Some(guard)),
            Err(_) if steer && self.adapter_for(worker_id, harness).await
                .is_ok_and(|a| a.capabilities().supports_mid_turn_steer) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Early HTTP rejection uses the same policy. The actual RPC acquires its own permit.
    pub async fn check_peer_drain_admission(
        &self,
        harness: HarnessKind,
        kind: WorkloadAdmissionKind,
        peer_updater_draining: bool,
    ) -> std::result::Result<(), String> {
        if !peer_updater_draining && !self.is_draining_for_update() {
            return Ok(());
        }
        self.check_workload_admission(&WorkerId::local(), harness, kind, true)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Build a default local registry pre-wired with [`PiLocalAdapter`] on `worker_id = "local"`.
    pub async fn with_local_pi(base_runtime_dir: PathBuf) -> Self {
        let scratch = base_runtime_dir.join("workspaces");
        let sessions = base_runtime_dir.join("pi-sessions");
        let reg = Self::new(scratch);
        let pi = Arc::new(PiLocalAdapter::new(sessions));
        reg.register(pi).await;
        reg
    }

    /// Build a default local registry pre-wired with [`PiLocalAdapter`] (`pi`),
    /// [`CodexLocalAdapter`] (`codex`), [`ClaudeLocalAdapter`] (`claude`, default `claude-opus-5-6`),
    /// AND [`AgyLocalAdapter`] (`agy`, default `gemini-4-neon-high`) on `worker_id = "local"`, so
    /// projects can run or switch seamlessly across coding harnesses behind the identical
    /// [`WorkerHarnessAdapter`] contract.
    pub async fn with_local_defaults(base_runtime_dir: PathBuf) -> Self {
        let scratch = base_runtime_dir.join("workspaces");
        let pi_sessions = base_runtime_dir.join("pi-sessions");
        let codex_contracts = base_runtime_dir.join("codex-sessions");
        let claude_contracts = base_runtime_dir.join("claude-sessions");
        let agy_contracts = base_runtime_dir.join("agy-sessions");
        let master_sessions = base_runtime_dir.join("master-sessions");
        let reg = Self::new(scratch);
        reg.register(Arc::new(PiLocalAdapter::new(pi_sessions))).await;
        reg.register(Arc::new(CodexLocalAdapter::new(codex_contracts)))
            .await;
        reg.register(Arc::new(ClaudeLocalAdapter::new(claude_contracts)))
            .await;
        reg.register(Arc::new(AgyLocalAdapter::new(agy_contracts)))
            .await;
        reg.register(Arc::new(MasterHarnessAdapter::new(master_sessions)))
            .await;
        reg
    }

    /// Build a default local registry registered under BOTH `WorkerId::local()` and this daemon's
    /// persistent `node_id`, so legacy `"local"` bindings and host-addressed peer bindings resolve
    /// cleanly to the exact same local adapters without duplicating event forwarders.
    pub async fn with_local_defaults_for_node(
        base_runtime_dir: PathBuf,
        node_id: WorkerId,
    ) -> Self {
        let reg = Self::with_local_defaults(base_runtime_dir).await;
        reg.alias_local_node(node_id).await;
        reg
    }

    /// Alias all adapters currently registered under `"local"` to also answer for `node_id`.
    pub async fn alias_local_node(&self, node_id: WorkerId) {
        if node_id.is_local() {
            return;
        }
        self.local_worker_ids.write().await.insert(node_id.clone());
        self.alias_worker(&WorkerId::local(), &node_id).await;
    }

    /// Record a human-readable host label for a local or remote worker machine so the Project
    /// Manager and UI can enumerate all connected worker targets (e.g. `ubuntu-wsl`, `archlinux`).
    pub async fn register_worker_host(&self, worker_id: WorkerId, label: String, is_local: bool) {
        self.register_worker_host_with_platform(
            worker_id,
            label,
            is_local,
            true,
            String::new(),
            String::new(),
            String::new(),
            Vec::new(),
        )
        .await;
    }

    /// Record a worker host together with its probed OS/environment/capabilities and live online status.
    #[allow(clippy::too_many_arguments)]
    pub async fn register_worker_host_with_platform(
        &self,
        worker_id: WorkerId,
        label: String,
        is_local: bool,
        online: bool,
        os: String,
        environment: String,
        arch: String,
        capabilities: Vec<String>,
    ) {
        let clean = label.trim().to_string();
        if is_local {
            let mut local_ids = self.local_worker_ids.write().await;
            local_ids.insert(worker_id.clone());
            if !clean.is_empty() {
                local_ids.insert(WorkerId::new(clean.clone()));
            }
        }
        let mut hosts = self.worker_hosts.write().await;
        let prev = hosts.get(&worker_id).cloned();
        let meta = WorkerHostMeta {
            label: if clean.is_empty() {
                prev.as_ref().map(|p| p.label.clone()).unwrap_or_default()
            } else {
                clean
            },
            is_local,
            online,
            os: if os.is_empty() {
                prev.as_ref().map(|p| p.os.clone()).unwrap_or_default()
            } else {
                os
            },
            environment: if environment.is_empty() {
                prev.as_ref()
                    .map(|p| p.environment.clone())
                    .unwrap_or_default()
            } else {
                environment
            },
            arch: if arch.is_empty() {
                prev.as_ref().map(|p| p.arch.clone()).unwrap_or_default()
            } else {
                arch
            },
            capabilities: if capabilities.is_empty() {
                prev.map(|p| p.capabilities).unwrap_or_default()
            } else {
                capabilities
            },
        };
        hosts.insert(worker_id, meta);
    }

    /// Update the live online/offline status of an already-registered remote worker host.
    pub async fn set_worker_host_online(&self, worker_id: &WorkerId, online: bool) {
        if let Some(entry) = self.worker_hosts.write().await.get_mut(worker_id) {
            entry.online = online;
        }
        // Invalidate cached launch scopes for this worker on connectivity state transitions
        // so reconnecting or restarted peers always receive fresh launch-scope configuration.
        self.launch_scope_cache
            .write()
            .await
            .retain(|(_, cached_wid, _), _| cached_wid != worker_id);
    }

    /// True if `worker_id` resolves to this local daemon host (`"local"`, local `NodeId`, or local label).
    pub async fn is_local_worker(&self, worker_id: &WorkerId) -> bool {
        if worker_id.is_local() {
            return true;
        }
        self.local_worker_ids.read().await.contains(worker_id)
    }

    /// Resolve a worker label, alias, `"local"`, or node ID to its canonical registered [`WorkerId`].
    pub async fn resolve_worker_id(&self, candidate: &str) -> WorkerId {
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(LOCAL_WORKER_ID) {
            // Prefer the local node's persistent NodeId if registered; otherwise `"local"`.
            let hosts = self.worker_hosts.read().await;
            if let Some((wid, _)) = hosts.iter().find(|(_, meta)| meta.is_local) {
                return wid.clone();
            }
            return WorkerId::local();
        }
        let hosts = self.worker_hosts.read().await;
        for (wid, meta) in hosts.iter() {
            if wid.as_str().eq_ignore_ascii_case(trimmed)
                || (!meta.label.is_empty() && meta.label.eq_ignore_ascii_case(trimmed))
            {
                return wid.clone();
            }
        }
        WorkerId::new(trimmed)
    }

    /// Return the human label (e.g. `"ubuntu-wsl"`, `"archlinux"`) for a worker ID if known.
    pub async fn worker_label_for(&self, worker_id: &WorkerId) -> String {
        if self.is_local_worker(worker_id).await {
            let hosts = self.worker_hosts.read().await;
            if let Some((_, meta)) = hosts.iter().find(|(_, meta)| meta.is_local)
                && !meta.label.is_empty()
            {
                return meta.label.clone();
            }
        }
        let hosts = self.worker_hosts.read().await;
        if let Some(meta) = hosts.get(worker_id)
            && !meta.label.is_empty()
        {
            return meta.label.clone();
        }
        for (wid, meta) in hosts.iter() {
            if wid.as_str().eq_ignore_ascii_case(worker_id.as_str())
                || meta.label.eq_ignore_ascii_case(worker_id.as_str())
            {
                return if meta.label.is_empty() {
                    wid.to_string()
                } else {
                    meta.label.clone()
                };
            }
        }
        worker_id.to_string()
    }

    /// True if `a` and `b` refer to the exact same cluster machine (accounting for `"local"`,
    /// persistent `NodeId`, and human host labels).
    pub async fn is_same_worker(&self, a: &WorkerId, b: &WorkerId) -> bool {
        if a == b || a.as_str().eq_ignore_ascii_case(b.as_str()) {
            return true;
        }
        if self.is_local_worker(a).await && self.is_local_worker(b).await {
            return true;
        }
        let ra = self.resolve_worker_id(a.as_str()).await;
        let rb = self.resolve_worker_id(b.as_str()).await;
        ra == rb
    }

    /// Attach a pluggable peer-to-peer workspace replicator (implemented by `anvil-agentd::PeerMeshManager`).
    pub async fn attach_workspace_replicator(&self, replicator: Arc<dyn WorkspaceReplicationPort>) {
        *self.replicator.write().await = Some(replicator);
    }

    /// True when cross-node peer-to-peer workspace replication is wired on this runtime.
    pub async fn has_workspace_replicator(&self) -> bool {
        self.replicator.read().await.is_some()
    }

    /// Replicate a project's git repository (plus dirty working-tree snapshot) Just-In-Time from
    /// `source_worker` to `target_worker` via the attached [`WorkspaceReplicationPort`].
    pub async fn replicate_workspace(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
    ) -> Result<WorkspaceReplicationReport> {
        self.replicate_workspace_with_options(
            project_id,
            source_worker,
            source_path,
            target_worker,
            target_path,
            WorkspaceReplicationOptions::default(),
        )
        .await
    }

    /// Replicate a project's git repository with explicit baseline & conflict-handling options.
    pub async fn replicate_workspace_with_options(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
        options: WorkspaceReplicationOptions,
    ) -> Result<WorkspaceReplicationReport> {
        let port = self.replicator.read().await.clone().ok_or_else(|| {
            WorkerError::Process(
                "cross-node workspace replication is unavailable in standalone single-node mode"
                    .into(),
            )
        })?;
        port.replicate_workspace_with_options(
            project_id,
            source_worker,
            source_path,
            target_worker,
            target_path,
            options,
        )
        .await
    }

    /// Copy or sync any path (git repo, non-git directory, or single file) Just-In-Time from
    /// `source_worker:source_path` to `target_worker:target_path` over Anvil's authenticated mesh.
    pub async fn sync_path_between_nodes(
        &self,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: &str,
        exclude_build_artifacts: bool,
    ) -> Result<PathSyncReport> {
        let port = self.replicator.read().await.clone().ok_or_else(|| {
            WorkerError::Process(
                "cross-node path sync is unavailable in standalone single-node mode".into(),
            )
        })?;
        port.sync_path_between_nodes(
            source_worker,
            source_path,
            target_worker,
            target_path,
            exclude_build_artifacts,
        )
        .await
    }

    /// List all registered worker machines (local first, then connected remote peers sorted by label).
    pub async fn list_worker_hosts(&self) -> Vec<WorkerHostEntry> {
        let hosts = self.worker_hosts.read().await.clone();
        let adapters = self.adapters.read().await;
        let mut out = Vec::with_capacity(hosts.len());
        for (wid, meta) in hosts {
            let mut harnesses: Vec<HarnessKind> = adapters
                .keys()
                .filter(|(k_wid, _)| k_wid == &wid || (meta.is_local && k_wid.is_local()))
                .map(|(_, h)| *h)
                .collect();
            harnesses.sort_by_key(|h| h.as_str());
            harnesses.dedup();
            out.push(WorkerHostEntry {
                label: if meta.label.is_empty() {
                    wid.to_string()
                } else {
                    meta.label
                },
                worker_id: wid,
                is_local: meta.is_local,
                online: meta.online,
                os: meta.os,
                environment: meta.environment,
                arch: meta.arch,
                capabilities: meta.capabilities,
                harnesses,
            });
        }
        out.sort_by(|a, b| {
            b.is_local
                .cmp(&a.is_local)
                .then_with(|| b.online.cmp(&a.online))
                .then_with(|| a.label.cmp(&b.label))
        });
        out
    }

    /// Alias all adapters registered under `source_worker` to also resolve under `alias_worker`
    /// without creating duplicate event-forwarding tasks.
    pub async fn alias_worker(&self, source_worker: &WorkerId, alias_worker: &WorkerId) {
        if source_worker == alias_worker {
            return;
        }
        let mut map = self.adapters.write().await;
        let entries: Vec<(HarnessKind, Arc<dyn WorkerHarnessAdapter>)> = map
            .iter()
            .filter(|((wid, _), _)| wid == source_worker)
            .map(|((_, harness), adapter)| (*harness, Arc::clone(adapter)))
            .collect();
        for (harness, adapter) in entries {
            map.insert((alias_worker.clone(), harness), adapter);
        }
    }

    /// Check whether an adapter is already registered for `(worker_id, harness)`.
    pub async fn has_adapter(&self, worker_id: &WorkerId, harness: HarnessKind) -> bool {
        self.adapters
            .read()
            .await
            .contains_key(&(worker_id.clone(), harness))
    }

    /// List declared capabilities for all registered harness adapters on `worker_id`.
    pub async fn list_capabilities(&self, worker_id: &WorkerId) -> Vec<HarnessCapabilities> {
        let mut caps: Vec<HarnessCapabilities> = self
            .adapters
            .read()
            .await
            .iter()
            .filter(|((wid, _), _)| wid == worker_id)
            .map(|(_, adapter)| adapter.capabilities())
            .collect();
        caps.sort_by(|a, b| a.harness_kind.as_str().cmp(b.harness_kind.as_str()));
        caps
    }

    /// Toggle whether `harness` on `worker_id` persists Anvil-managed threads into its external
    /// app/CLI session list (e.g., Codex `thread/start { ephemeral: !persist }`).
    pub async fn set_persist_external_sessions(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        persist: bool,
    ) -> Result<bool> {
        self.adapter_for(worker_id, harness)
            .await?
            .set_persist_external_sessions(persist)
            .await
    }

    pub fn scratch_workspaces_root(&self) -> &PathBuf {
        &self.scratch_workspaces_root
    }

    /// Suggested safe isolated scratch repo path for a brand-new or test project (never touches existing user repos).
    pub fn scratch_workspace_path(&self, project_id: &ProjectId) -> String {
        self.scratch_workspaces_root
            .join(project_id.as_str())
            .to_string_lossy()
            .into_owned()
    }

    /// Suggested path for an Anvil-managed linked git worktree, kept outside the repo tree so
    /// untracked `.worktrees/` folders never pollute `git status` in user repositories.
    pub fn worktree_checkout_path(
        &self,
        project_id: &ProjectId,
        branch_or_label: &str,
    ) -> PathBuf {
        let base = self
            .scratch_workspaces_root
            .parent()
            .unwrap_or(&self.scratch_workspaces_root);
        let slug = sanitize_worktree_slug(branch_or_label);
        base.join("worktrees")
            .join(project_id.as_str())
            .join(slug)
    }

    /// Inspect live git worktrees for a bound workspace (currently supported on local workers).
    pub async fn inspect_worktrees(
        &self,
        worker_id: &WorkerId,
        workspace_path: &str,
        target_branch: Option<&str>,
    ) -> Result<Vec<WorktreeInfo>> {
        if !self.is_local_worker(worker_id).await {
            return Ok(Vec::new());
        }
        inspect_local_worktrees(workspace_path, target_branch).await
    }

    /// Create a linked git worktree on the worker host under `target_dir` (or Anvil's managed
    /// `worktrees/<project_id>/<slug>` directory when `target_dir` is `None`).
    pub async fn create_worktree(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        workspace_path: &str,
        branch: &str,
        base_ref: Option<&str>,
        target_dir: Option<&Path>,
    ) -> Result<WorktreeInfo> {
        if !self.is_local_worker(worker_id).await {
            return Err(WorkerError::InvalidArgument(format!(
                "worktree creation is not yet supported on remote worker '{}'",
                worker_id
            )));
        }
        let dir = match target_dir {
            Some(p) => p.to_path_buf(),
            None => self.worktree_checkout_path(project_id, branch),
        };
        create_local_git_worktree(workspace_path, &dir, branch, base_ref).await
    }

    /// Safely remove a linked git worktree (never the main checkout) on the worker host.
    pub async fn remove_worktree(
        &self,
        worker_id: &WorkerId,
        workspace_path: &str,
        target_worktree_path: &str,
        force: bool,
        delete_branch: bool,
    ) -> Result<RemovedWorktreeResult> {
        if !self.is_local_worker(worker_id).await {
            return Err(WorkerError::InvalidArgument(format!(
                "worktree removal is not yet supported on remote worker '{}'",
                worker_id
            )));
        }
        remove_local_git_worktree(workspace_path, target_worktree_path, force, delete_branch).await
    }

    /// Register a local host adapter (its events emit on BOTH `subscribe*` and `subscribe_local*`).
    pub async fn register(&self, adapter: Arc<dyn WorkerHarnessAdapter>) {
        self.register_with_locality(adapter, true).await;
    }

    /// Register a remote peer worker proxy adapter (its events emit on `subscribe*` for our local
    /// runtime/UI, but NEVER re-emit on `subscribe_local*` so peer event relays cannot echo-loop).
    pub async fn register_remote(&self, adapter: Arc<dyn WorkerHarnessAdapter>) {
        self.register_with_locality(adapter, false).await;
    }

    async fn register_with_locality(&self, adapter: Arc<dyn WorkerHarnessAdapter>, is_local: bool) {
        let key = (adapter.worker_id().clone(), adapter.harness_kind());
        let mut rx = adapter.subscribe();
        let tx = self.events_tx.clone();
        let local_tx = is_local.then(|| self.local_events_tx.clone());
        let terminals = self.local_terminals.clone();
        let relay = self.relay_tx.clone();
        let key_canon = key.clone();
        let canonical_task = AbortOnDrop::new(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if let Some(ref ltx) = local_tx {
                            let mut latest = terminals.write().await;
                            let slot = (ev.project_id().clone(), key_canon.1);
                            let mut id = None;
                            match &ev {
                                CanonicalThreadEvent::Error { .. }
                                | CanonicalThreadEvent::AgentSettled { .. } => {
                                    id = Some(uuid::Uuid::new_v4());
                                    latest.insert(slot, (id, ev.clone()));
                                }
                                CanonicalThreadEvent::TurnStarted { .. }
                                | CanonicalThreadEvent::ThreadStarted { .. } => {
                                    latest.remove(&slot);
                                }
                                _ => (),
                            }
                            let _ = relay.send((id, ev.clone()));
                            let _ = ltx.send(ev.clone());
                        }
                        let _ = tx.send(ev);
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            worker_id = %key_canon.0,
                            harness = %key_canon.1,
                            skipped,
                            "worker registry canonical event forwarder lagged; continuing"
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));
        let mut raw_rx = adapter.subscribe_raw();
        let raw_tx = self.raw_events_tx.clone();
        let local_raw_tx = is_local.then(|| self.local_raw_events_tx.clone());
        let key_raw = key.clone();
        let raw_task = AbortOnDrop::new(tokio::spawn(async move {
            loop {
                match raw_rx.recv().await {
                    Ok(ev) => {
                        if let Some(ref ltx) = local_raw_tx {
                            let _ = ltx.send(ev.clone());
                        }
                        let _ = raw_tx.send(ev);
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            worker_id = %key_raw.0,
                            harness = %key_raw.1,
                            skipped,
                            "worker registry raw event forwarder lagged; continuing"
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));
        let (ref wid, harness) = key;
        if is_local {
            adapter.attach_admission_handle(self.admission.clone());
        }
        self.launch_scope_cache
            .write()
            .await
            .retain(|(_, cached_wid, cached_harness), _| !(cached_wid == wid && *cached_harness == harness));
        self.forwarder_tasks
            .write()
            .await
            .insert(key.clone(), vec![canonical_task, raw_task]);
        self.adapters.write().await.insert(key, adapter);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.events_tx.subscribe()
    }

    pub fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_events_tx.subscribe()
    }

    pub async fn subscribe_local_with_terminals(
        &self,
    ) -> (broadcast::Receiver<RelayEvent>, Vec<RelayEvent>) {
        let latest = self.local_terminals.read().await;
        (
            self.relay_tx.subscribe(),
            latest.values().cloned().collect(),
        )
    }

    pub async fn unregister_remote_host(&self, wid: &WorkerId) {
        if self.is_local_worker(wid).await {
            return;
        }
        let mut removed_keys = Vec::new();
        {
            let mut adapters = self.adapters.write().await;
            adapters.retain(|key, adapter| {
                let keep = adapter.worker_id() != wid;
                if !keep {
                    removed_keys.push(key.clone());
                }
                keep
            });
        }
        {
            let mut forwarders = self.forwarder_tasks.write().await;
            for key in &removed_keys {
                forwarders.remove(key);
            }
            forwarders.retain(|(fwid, _), _| fwid != wid);
        }
        self.worker_hosts.write().await.remove(wid);
        self.launch_scope_cache
            .write()
            .await
            .retain(|(_, id, _), _| id != wid);
    }

    /// Subscribe ONLY to canonical events produced by local adapters on this machine (used by
    /// `/v1/peer/worker/ws` so remote events are never bounced back across the peer mesh).
    pub fn subscribe_local(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.local_events_tx.subscribe()
    }

    /// Subscribe ONLY to raw harness records produced by local adapters on this machine.
    pub fn subscribe_local_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.local_raw_events_tx.subscribe()
    }

    pub async fn adapter_for(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> Result<Arc<dyn WorkerHarnessAdapter>> {
        self.adapters
            .read()
            .await
            .get(&(worker_id.clone(), harness))
            .cloned()
            .ok_or_else(|| WorkerError::AdapterNotFound {
                worker_id: worker_id.to_string(),
                harness: harness.to_string(),
            })
    }

    pub async fn verify_workspace(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        path: &str,
    ) -> Result<WorkspaceCheckResult> {
        self.adapter_for(worker_id, harness)
            .await?
            .verify_workspace(path)
            .await
    }

    pub async fn inspect_workspace_diff(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        path: &str,
    ) -> Result<WorkspaceEvidence> {
        self.adapter_for(worker_id, harness)
            .await?
            .inspect_workspace_diff(path)
            .await
    }

    pub async fn inspect_workspace_diff_with_baseline(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        path: &str,
        baseline_commit: Option<&str>,
    ) -> Result<WorkspaceEvidence> {
        self.adapter_for(worker_id, harness)
            .await?
            .inspect_workspace_diff_with_baseline(path, baseline_commit)
            .await
    }

    pub async fn init_git_workspace(
        &self,
        worker_id: &WorkerId,
        harness: HarnessKind,
        path: &str,
    ) -> Result<WorkspaceBinding> {
        self.adapter_for(worker_id, harness)
            .await?
            .init_git_workspace(path)
            .await
    }

    pub async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
        contract_markdown: &str,
    ) -> Result<()> {
        self.adapter_for(worker_id, harness)
            .await?
            .sync_stack_contract(project_id, contract_markdown)
            .await
    }

    pub async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
        scope: BuilderLaunchScope,
    ) -> Result<()> {
        let key = (project_id.clone(), worker_id.clone(), harness);
        if self.launch_scope_cache.read().await.get(&key) == Some(&scope) {
            return Ok(());
        }
        self.adapter_for(worker_id, harness)
            .await?
            .configure_launch_scope(project_id, scope.clone())
            .await?;
        self.launch_scope_cache.write().await.insert(key, scope);
        Ok(())
    }

    pub async fn consult_side_thread(
        &self,
        binding: &WorkspaceBinding,
        harness: HarnessKind,
        model: &str,
        question: &str,
    ) -> Result<String> {
        let _admitted = self
            .check_workload_admission(
                &binding.worker_id,
                harness,
                WorkloadAdmissionKind::ConsultSideThread,
                false,
            )
            .await?;
        self.adapter_for(&binding.worker_id, harness)
            .await?
            .consult_side_thread(binding, model, question)
            .await
    }

    pub async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        harness: HarnessKind,
        spec: &crate::types::EphemeralHarnessRunSpec,
    ) -> Result<crate::types::EphemeralHarnessRunOutput> {
        let _admitted = self
            .check_workload_admission(
                &binding.worker_id,
                harness,
                WorkloadAdmissionKind::RunEphemeralSpecialist,
                false,
            )
            .await?;
        self.adapter_for(&binding.worker_id, harness)
            .await?
            .run_ephemeral_specialist(binding, spec)
            .await
    }

    pub async fn discover_external_sessions(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        harness: HarnessKind,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>> {
        self.adapter_for(&binding.worker_id, harness)
            .await?
            .discover_external_sessions(project_id, binding, max_sessions)
            .await
    }

    pub async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        harness: HarnessKind,
        model: &str,
    ) -> Result<TrackedThread> {
        let _admitted = self
            .check_workload_admission(
                &binding.worker_id,
                harness,
                WorkloadAdmissionKind::EnsureManagedThread,
                false,
            )
            .await?;
        self.adapter_for(&binding.worker_id, harness)
            .await?
            .ensure_managed_thread(project_id, binding, model)
            .await
    }

    pub async fn dispatch(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
        mode: DispatchMode,
        message: &str,
    ) -> Result<String> {
        let _admitted = self
            .check_workload_admission(worker_id, harness, WorkloadAdmissionKind::Dispatch(mode), false)
            .await?;
        let adapter = self.adapter_for(worker_id, harness).await?;
        // Several local adapters implement idle Steer by starting a fresh prompt.
        if mode == DispatchMode::Steer && _admitted.is_none()
            && self.is_local_worker(worker_id).await
            && adapter.thread_snapshot(project_id).await?.is_some_and(|s| !s.is_busy)
        {
            return Err(WorkerError::Process("cannot start an idle thread while draining or paused".into()));
        }
        adapter.dispatch(project_id, mode, message).await
    }

    pub async fn respond_to_user_input(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
        request_id: &str,
        resolution: BuilderUserInputResolution,
    ) -> Result<()> {
        self.adapter_for(worker_id, harness)
            .await?
            .respond_to_user_input(project_id, request_id, resolution)
            .await
    }

    pub async fn abort(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> Result<()> {
        self.adapter_for(worker_id, harness)
            .await?
            .abort(project_id)
            .await
    }

    /// Abort the active turn on `(worker_id, harness)` for `project_id` and positively verify
    /// termination before returning a structured [`WorkerTerminationOutcome`] (`wi-68` / H6).
    ///
    /// - If the target is a **local** worker with no registered adapter, returns `confirmed: true, was_running: false`.
    /// - If the target is a **remote** worker with no registered adapter (e.g. disconnected peer),
    ///   returns `confirmed: false` with an explicit error so leases remain fenced.
    /// - If `adapter.abort()` succeeds or returns `ThreadNotRunning`, re-checks `thread_snapshot`
    ///   and only confirms termination when the adapter no longer reports `is_busy == true`.
    pub async fn abort_confirmed(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> WorkerTerminationOutcome {
        self.terminate_confirmed(project_id, worker_id, harness, false).await
    }

    async fn terminate_confirmed(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
        shutdown: bool,
    ) -> WorkerTerminationOutcome {
        let local = self.is_local_worker(worker_id).await;
        let outcome = |was_running, error: Option<String>| WorkerTerminationOutcome {
            worker_id: worker_id.clone(),
            harness_kind: harness,
            confirmed: error.is_none(),
            was_running,
            error,
        };
        let adapter = match self.adapter_for(worker_id, harness).await {
            Ok(adapter) => adapter,
            Err(_) if local => return outcome(false, None),
            Err(err) => return outcome(true, Some(format!(
                "remote worker '{worker_id}' ({harness}) unreachable/unregistered: {err}"
            ))),
        };
        let probe_timeout = self.terminate_timeout.min(Duration::from_secs(10));
        let before = tokio::time::timeout(probe_timeout, adapter.thread_snapshot(project_id)).await;
        let was_running = match before {
            Ok(Ok(Some(snap))) => shutdown || snap.is_busy,
            Ok(Ok(None)) => false,
            Ok(Err(_)) | Err(_) => true,
        };
        let action = if shutdown { "shutdown" } else { "abort" };
        let result = match tokio::time::timeout(self.terminate_timeout, async {
            if shutdown {
                adapter.shutdown_project(project_id).await
            } else {
                adapter.abort(project_id).await
            }
        })
        .await
        {
            Ok(res) => res,
            Err(_) => {
                return outcome(
                    true,
                    Some(format!(
                        "worker '{worker_id}' ({harness}) {action} timed out after {}ms",
                        self.terminate_timeout.as_millis()
                    )),
                );
            }
        };
        if let Err(err) = result
            && !matches!(err, WorkerError::ThreadNotRunning(_))
        {
            return outcome(was_running || !local, Some(err.to_string()));
        }
        // ThreadNotRunning requires the same verification as an acknowledged stop.
        match tokio::time::timeout(probe_timeout, adapter.thread_snapshot(project_id)).await {
            Ok(Ok(Some(snap))) if snap.is_busy => outcome(
                true,
                Some(format!(
                    "worker '{worker_id}' ({harness}) thread '{}' is still busy after {action}",
                    snap.thread_id
                )),
            ),
            Ok(Ok(_)) => outcome(was_running, None),
            Ok(Err(err)) => outcome(
                was_running || !local,
                Some(format!(
                    "worker '{worker_id}' ({harness}) post-{action} verification failed: {err}"
                )),
            ),
            Err(_) => outcome(
                true,
                Some(format!(
                    "worker '{worker_id}' ({harness}) post-{action} verification timed out after {}ms",
                    probe_timeout.as_millis()
                )),
            ),
        }
    }

    pub async fn thread_snapshot(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> Result<Option<ThreadSnapshot>> {
        let Ok(adapter) = self.adapter_for(worker_id, harness).await else {
            return Ok(None);
        };
        adapter.thread_snapshot(project_id).await
    }

    pub async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> Result<Option<(String, ThreadSnapshot)>> {
        let Ok(adapter) = self.adapter_for(worker_id, harness).await else {
            return Ok(None);
        };
        adapter.take_delta_since_last_check(project_id).await
    }

    /// Shut down ONLY the specific `(worker_id, harness)` adapter for `project_id`, leaving
    /// unrelated sibling builder adapters on the same project completely untouched (`wi-67` / C1).
    pub async fn shutdown_for_project(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> Result<()> {
        let adapter = self.adapter_for(worker_id, harness).await?;
        adapter.shutdown_project(project_id).await
    }

    /// Shut down `(worker_id, harness)` for `project_id` and return a structured confirmation
    /// outcome (`wi-68` / H6), never discarding errors or treating unreachable remote peers as stopped.
    pub async fn shutdown_for_project_confirmed(
        &self,
        project_id: &ProjectId,
        worker_id: &WorkerId,
        harness: HarnessKind,
    ) -> WorkerTerminationOutcome {
        self.terminate_confirmed(project_id, worker_id, harness, true).await
    }

    /// Shut down all distinct registered adapters for `project_id` and return structured per-worker
    /// confirmation outcomes instead of discarding adapter errors (`wi-68` / H6).
    pub async fn shutdown_all_for_project(&self, project_id: &ProjectId) -> ProjectShutdownReport {
        self.shutdown_all_for_project_excluding(project_id, &[])
            .await
    }

    /// Shut down all distinct registered adapters for `project_id` except those matching an
    /// excluded `(worker_id, harness)` slot (e.g. preserved `WaitingForUser` leases), returning
    /// structured per-worker termination outcomes (`wi-68` / H6).
    pub async fn shutdown_all_for_project_excluding(
        &self,
        project_id: &ProjectId,
        excluded_slots: &[(WorkerId, HarnessKind)],
    ) -> ProjectShutdownReport {
        self.shutdown_adapters(project_id, excluded_slots, false).await
    }

    /// Shut down all distinct **local** registered adapters for `project_id` except those matching
    /// an excluded `(worker_id, harness)` slot, returning structured confirmation outcomes (`wi-68` / H6).
    ///
    /// Used by `handoff_interrupted_project_builders` for catching lease-less local processes
    /// without spamming unrelated offline remote peer adapters that hold no lease/thread on `project_id`.
    pub async fn shutdown_all_local_for_project_excluding(
        &self,
        project_id: &ProjectId,
        excluded_slots: &[(WorkerId, HarnessKind)],
    ) -> ProjectShutdownReport {
        self.shutdown_adapters(project_id, excluded_slots, true).await
    }

    async fn shutdown_adapters(
        &self,
        project_id: &ProjectId,
        excluded_slots: &[(WorkerId, HarnessKind)],
        local_only: bool,
    ) -> ProjectShutdownReport {
        let local_ids = self.local_worker_ids.read().await.clone();
        let entries: Vec<((WorkerId, HarnessKind), Arc<dyn WorkerHarnessAdapter>)> = self
            .adapters
            .read()
            .await
            .iter()
            .filter(|((wid, _), _)| !local_only || wid.is_local() || local_ids.contains(wid))
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let mut seen_ptrs: HashSet<usize> = HashSet::new();
        let mut report = ProjectShutdownReport::default();

        for ((wid, harness), adapter) in entries {
            let ptr = Arc::as_ptr(&adapter) as *const () as usize;
            if !seen_ptrs.insert(ptr) {
                continue;
            }
            let mut skip = false;
            for (ex_wid, ex_h) in excluded_slots {
                if *ex_h == harness && self.is_same_worker(&wid, ex_wid).await {
                    skip = true;
                    break;
                }
            }
            if skip {
                continue;
            }
            let outcome = self
                .shutdown_for_project_confirmed(project_id, &wid, harness)
                .await;
            report.outcomes.push(outcome);
        }
        report
    }

    /// Enumerate live snapshots across all local harness adapters on this node (AA-003 / AA-004).
    pub async fn list_local_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let local_ids = self.local_worker_ids.read().await.clone();
        let local_adapters: Vec<Arc<dyn WorkerHarnessAdapter>> = self
            .adapters
            .read()
            .await
            .iter()
            .filter(|((wid, _), _)| wid.is_local() || local_ids.contains(wid))
            .map(|(_, adapter)| Arc::clone(adapter))
            .collect();
        let mut out = Vec::new();
        // Local, node ID and host label may all point at the same adapter.
        // Keep every Arc alive while comparing identities across awaits.
        let mut seen = HashSet::new();
        for adapter in &local_adapters {
            if seen.insert(Arc::as_ptr(adapter) as *const () as usize) {
                out.extend(adapter.list_active_snapshots().await);
            }
        }
        out
    }

    /// Gracefully shut down all currently running local managed builder processes on this node (AA-003).
    pub async fn shutdown_all_local_projects(&self) -> Vec<(ProjectId, WorkerTerminationOutcome)> {
        let mut seen = HashSet::new();
        let mut outcomes = Vec::new();
        for snap in self.list_local_active_snapshots().await {
            if seen.insert((snap.project_id.clone(), snap.harness_kind)) {
                let stop = self.shutdown_for_project_confirmed(
                    &snap.project_id, &snap.worker_id, snap.harness_kind,
                ).await;
                outcomes.push((snap.project_id, stop));
            }
        }
        outcomes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::WorkerHarnessAdapter;
    use crate::runtime::HarnessCapabilities;
    use crate::types::{DispatchMode, ExternalSessionSummary, WorkspaceCheckResult, WorkspaceEvidence};
    use anvil_projects::{TrackedThread, WorkspaceBinding};
    use async_trait::async_trait;

    struct BurstMockAdapter {
        events_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }

    impl BurstMockAdapter {
        fn new() -> Self {
            let (events_tx, _) = broadcast::channel(8);
            let (raw_tx, _) = broadcast::channel(8);
            Self { events_tx, raw_tx }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for BurstMockAdapter {
        fn worker_id(&self) -> &WorkerId {
            static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
            LOCAL.get_or_init(WorkerId::local)
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "mock".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _: &str) -> Result<WorkspaceCheckResult> {
            unimplemented!()
        }
        async fn inspect_workspace_diff(&self, _: &str) -> Result<WorkspaceEvidence> {
            unimplemented!()
        }
        async fn init_git_workspace(&self, _: &str) -> Result<WorkspaceBinding> {
            unimplemented!()
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: BuilderLaunchScope,
        ) -> Result<()> {
            Ok(())
        }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> Result<String> {
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: &str,
        ) -> Result<TrackedThread> {
            unimplemented!()
        }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> Result<String> {
            Ok("ok".into())
        }
        async fn abort(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.events_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn shutdown_project(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn worker_registry_forwarder_survives_broadcast_lag_and_delivers_subsequent_events() {
        let reg = WorkerRegistry::new(std::env::temp_dir());
        let adapter = Arc::new(BurstMockAdapter::new());
        reg.register(adapter.clone()).await;
        let mut rx = reg.subscribe();

        // Burst more than the adapter's 8-slot channel capacity before yielding to force RecvError::Lagged.
        let pid = ProjectId::new("lag-test");
        for i in 0..64u32 {
            let _ = adapter.events_tx.send(CanonicalThreadEvent::TurnStarted {
                project_id: pid.clone(),
                thread_id: format!("t-{i}"),
            });
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // Now send an AgentSettled event after lag; the forwarder must still be alive and deliver it.
        let _ = adapter.events_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: pid.clone(),
            thread_id: "t-final".into(),
            last_assistant_text: Some("all done".into()),
            aborted: false,
        });

        let mut saw_settled = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
                Ok(Ok(CanonicalThreadEvent::AgentSettled { thread_id, .. }))
                    if thread_id == "t-final" =>
                {
                    saw_settled = true;
                    break;
                }
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => break,
            }
        }
        assert!(
            saw_settled,
            "WorkerRegistry forwarder must survive RecvError::Lagged and continue forwarding AgentSettled"
        );
    }

    #[tokio::test]
    async fn draining_for_update_blocks_prompt_and_followup_but_allows_cooperative_steer() {
        let reg = WorkerRegistry::new(std::env::temp_dir());
        let adapter = Arc::new(BurstMockAdapter::new());
        reg.register(adapter).await;

        let pid = ProjectId::new("sibling-proj");
        let wid = WorkerId::local();

        // While not draining, Prompt succeeds.
        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::Prompt, "start")
                .await
                .is_ok()
        );

        // Enable transient update drain: Prompt & FollowUp are deferred, Steer still gets through!
        reg.set_draining_for_update(true);
        assert!(reg.is_draining_for_update());
        let prompt_err = reg
            .dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::Prompt, "new work")
            .await
            .unwrap_err();
        assert!(prompt_err.to_string().contains("draining"));
        let fup_err = reg
            .dispatch(
                &pid,
                &wid,
                HarnessKind::Codex,
                DispatchMode::FollowUp,
                "follow up",
            )
            .await
            .unwrap_err();
        assert!(fup_err.to_string().contains("draining"));
        assert!(
            reg.dispatch(
                &pid,
                &wid,
                HarnessKind::Codex,
                DispatchMode::Steer,
                "Please reach a safe stopping point"
            )
            .await
            .is_ok()
        );

        // Clearing drain re-enables Prompt immediately.
        reg.set_draining_for_update(false);
        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::Prompt, "resumed")
                .await
                .is_ok()
        );
    }

    struct ConfigurableMockAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        supports_steer: bool,
        events_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
        started_notify: Option<Arc<tokio::sync::Notify>>,
        release_notify: Option<Arc<tokio::sync::Notify>>,
    }

    impl ConfigurableMockAdapter {
        fn new(harness: HarnessKind, supports_steer: bool) -> Self {
            let (events_tx, _) = broadcast::channel(8);
            let (raw_tx, _) = broadcast::channel(8);
            Self {
                worker_id: WorkerId::local(),
                harness,
                supports_steer,
                events_tx,
                raw_tx,
                started_notify: None,
                release_notify: None,
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for ConfigurableMockAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: self.harness,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: self.supports_steer,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "mock".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _: &str) -> Result<WorkspaceCheckResult> {
            unimplemented!()
        }
        async fn inspect_workspace_diff(&self, _: &str) -> Result<WorkspaceEvidence> {
            unimplemented!()
        }
        async fn init_git_workspace(&self, _: &str) -> Result<WorkspaceBinding> {
            unimplemented!()
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: BuilderLaunchScope,
        ) -> Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _: &WorkspaceBinding,
            _: &str,
            _: &str,
        ) -> Result<String> {
            Ok("consult_ok".into())
        }
        async fn run_ephemeral_specialist(
            &self,
            _: &WorkspaceBinding,
            _: &crate::types::EphemeralHarnessRunSpec,
        ) -> Result<crate::types::EphemeralHarnessRunOutput> {
            if let Some(ref n) = self.started_notify {
                n.notify_one();
            }
            if let Some(ref r) = self.release_notify {
                r.notified().await;
            }
            Ok(crate::types::EphemeralHarnessRunOutput {
                final_text: "specialist_ok".into(),
                resolved_model: Some("mock".into()),
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            })
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            pid: &ProjectId,
            _: &WorkspaceBinding,
            model: &str,
        ) -> Result<TrackedThread> {
            Ok(TrackedThread::new_managed(
                format!("thr-{}", self.harness.as_str()),
                pid.clone(),
                self.worker_id.clone(),
                self.harness,
                "sess-mock",
                model,
            ))
        }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> Result<String> {
            Ok("dispatched".into())
        }
        async fn abort(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.events_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn shutdown_project(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn wi68_t12_local_drain_admission_matches_peer_http_policy_across_all_workloads() {
        let reg = WorkerRegistry::new(std::env::temp_dir());
        reg.register(Arc::new(ConfigurableMockAdapter::new(
            HarnessKind::Codex,
            true,
        )))
        .await;
        reg.register(Arc::new(ConfigurableMockAdapter::new(
            HarnessKind::Agy,
            false,
        )))
        .await;

        let pid = ProjectId::new("t12-proj");
        let wid = WorkerId::local();
        let binding = WorkspaceBinding::local("/tmp/t12-ws");
        let spec = crate::types::EphemeralHarnessRunSpec {
            model: "mock".into(),
            prompt: "audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 30,
        };

        // Pre-drain baseline: all workload types admitted.
        assert!(
            reg.run_ephemeral_specialist(&binding, HarnessKind::Codex, &spec)
                .await
                .is_ok()
        );
        assert!(
            reg.consult_side_thread(&binding, HarnessKind::Codex, "mock", "q")
                .await
                .is_ok()
        );
        assert!(
            reg.ensure_managed_thread(&pid, &binding, HarnessKind::Codex, "mock")
                .await
                .is_ok()
        );

        // Enter refcounted drain gate.
        let drain_guard = reg.enter_draining_for_update();
        assert!(reg.is_draining_for_update());

        // 1. Local specialist run, side-thread consultation, managed-thread creation, prompt, and
        //    follow-up MUST ALL be blocked locally AND rejected by peer drain policy!
        assert!(
            reg.run_ephemeral_specialist(&binding, HarnessKind::Codex, &spec)
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::RunEphemeralSpecialist,
                false
            )
            .await
            .is_err()
        );

        assert!(
            reg.consult_side_thread(&binding, HarnessKind::Codex, "mock", "q")
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::ConsultSideThread,
                false
            )
            .await
            .is_err()
        );

        assert!(
            reg.ensure_managed_thread(&pid, &binding, HarnessKind::Codex, "mock")
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::EnsureManagedThread,
                false
            )
            .await
            .is_err()
        );

        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::Prompt, "p")
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::Dispatch(DispatchMode::Prompt),
                false
            )
            .await
            .is_err()
        );

        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::FollowUp, "f")
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::Dispatch(DispatchMode::FollowUp),
                false
            )
            .await
            .is_err()
        );

        // 2. Cooperative Steer: ALLOWED on mid-turn-steer adapters (Codex) and BLOCKED on
        //    non-mid-turn-steer adapters (Agy) — identical locally and via peer HTTP policy!
        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Codex, DispatchMode::Steer, "stop safely")
                .await
                .is_ok()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Codex,
                WorkloadAdmissionKind::Dispatch(DispatchMode::Steer),
                false
            )
            .await
            .is_ok()
        );

        assert!(
            reg.dispatch(&pid, &wid, HarnessKind::Agy, DispatchMode::Steer, "stop safely")
                .await
                .is_err()
        );
        assert!(
            reg.check_peer_drain_admission(
                HarnessKind::Agy,
                WorkloadAdmissionKind::Dispatch(DispatchMode::Steer),
                false
            )
            .await
            .is_err()
        );

        // 3. Releasing drain guard immediately restores full workload admission.
        drop(drain_guard);
        assert!(!reg.is_draining_for_update());
        assert!(
            reg.run_ephemeral_specialist(&binding, HarnessKind::Codex, &spec)
                .await
                .is_ok()
        );
        assert!(
            reg.ensure_managed_thread(&pid, &binding, HarnessKind::Agy, "mock")
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn wi68_m2_admitted_workload_racing_with_drain_start_is_tracked_until_completion() {
        let reg = WorkerRegistry::new(std::env::temp_dir());
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut slow_adapter = ConfigurableMockAdapter::new(HarnessKind::Codex, true);
        slow_adapter.started_notify = Some(Arc::clone(&started));
        slow_adapter.release_notify = Some(Arc::clone(&release));
        reg.register(Arc::new(slow_adapter)).await;

        let reg_c = reg.clone();
        let binding = WorkspaceBinding::local("/tmp/race-ws");
        let spec = crate::types::EphemeralHarnessRunSpec {
            model: "mock".into(),
            prompt: "slow audit".into(),
            allow_web_research: false,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 30,
        };
        let task = tokio::spawn(async move {
            reg_c
                .run_ephemeral_specialist(&binding, HarnessKind::Codex, &spec)
                .await
        });

        // Wait until the specialist was admitted and entered execution.
        started.notified().await;

        // Now drain starts concurrently: the admitted workload MUST remain visible as in-flight
        // so an update cannot proceed, while any new racing dispatch is immediately rejected!
        let drain_guard = reg.enter_draining_for_update();
        assert_eq!(reg.in_flight_local_workloads(), 1);
        assert!(
            reg.consult_side_thread(&WorkspaceBinding::local("/tmp/race-ws"), HarnessKind::Codex, "mock", "late")
                .await
                .is_err()
        );

        // Once the in-flight specialist finishes, in-flight count drops cleanly to 0.
        release.notify_one();
        assert!(task.await.unwrap().is_ok());
        assert_eq!(reg.in_flight_local_workloads(), 0);
        drop(drain_guard);
    }

    struct HangingTerminateAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        events_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }

    impl HangingTerminateAdapter {
        fn new(worker_id: WorkerId, harness: HarnessKind) -> Self {
            let (events_tx, _) = broadcast::channel(16);
            let (raw_tx, _) = broadcast::channel(16);
            Self {
                worker_id,
                harness,
                events_tx,
                raw_tx,
            }
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for HangingTerminateAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: self.harness,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: false,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "mock".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _: &str) -> Result<WorkspaceCheckResult> {
            unimplemented!()
        }
        async fn inspect_workspace_diff(&self, _: &str) -> Result<WorkspaceEvidence> {
            unimplemented!()
        }
        async fn init_git_workspace(&self, _: &str) -> Result<WorkspaceBinding> {
            unimplemented!()
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> Result<()> {
            Ok(())
        }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> Result<String> {
            Ok(String::new())
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: usize,
        ) -> Result<Vec<ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn ensure_managed_thread(
            &self,
            _: &ProjectId,
            _: &WorkspaceBinding,
            _: &str,
        ) -> Result<TrackedThread> {
            unimplemented!()
        }
        async fn dispatch(&self, _: &ProjectId, _: DispatchMode, _: &str) -> Result<String> {
            Ok("ok".into())
        }
        async fn abort(&self, _: &ProjectId) -> Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, _: &ProjectId) -> Result<Option<ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
            self.events_tx.subscribe()
        }
        fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
        async fn shutdown_project(&self, _: &ProjectId) -> Result<()> {
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn wi93_terminate_confirmed_bounds_hanging_abort_and_shutdown_with_timeout() {
        let reg = WorkerRegistry::new(std::env::temp_dir())
            .with_terminate_timeout(Duration::from_millis(120));
        let wid = WorkerId::new("remote-hung");
        let adapter = Arc::new(HangingTerminateAdapter::new(wid.clone(), HarnessKind::Codex));
        reg.register_remote(adapter).await;

        let pid = ProjectId::new("hung-proj");
        let start = std::time::Instant::now();
        let abort_outcome = reg.abort_confirmed(&pid, &wid, HarnessKind::Codex).await;
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!abort_outcome.confirmed);
        assert!(
            abort_outcome
                .error
                .as_deref()
                .unwrap_or("")
                .contains("timed out"),
            "expected timeout error on hanging abort, got: {abort_outcome:?}"
        );

        let start = std::time::Instant::now();
        let stop_outcome = reg
            .shutdown_for_project_confirmed(&pid, &wid, HarnessKind::Codex)
            .await;
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!stop_outcome.confirmed);
        assert!(
            stop_outcome
                .error
                .as_deref()
                .unwrap_or("")
                .contains("timed out"),
            "expected timeout error on hanging shutdown, got: {stop_outcome:?}"
        );
    }

    #[tokio::test]
    async fn wi93_reregister_and_unregister_remote_aborts_stale_forwarders_without_duplicates() {
        let reg = WorkerRegistry::new(std::env::temp_dir());
        let wid = WorkerId::new("peer-reconn");
        let first = Arc::new(HangingTerminateAdapter::new(wid.clone(), HarnessKind::Agy));
        let second = Arc::new(HangingTerminateAdapter::new(wid.clone(), HarnessKind::Agy));

        reg.register_remote(first.clone()).await;
        let mut rx = reg.subscribe();

        // Re-registering the same (worker_id, harness) must abort the first adapter's forwarder.
        reg.register_remote(second.clone()).await;
        tokio::task::yield_now().await;

        let pid = ProjectId::new("reconn-proj");
        let _ = first.events_tx.send(CanonicalThreadEvent::TurnStarted {
            project_id: pid.clone(),
            thread_id: "stale-from-first".into(),
        });
        let _ = second.events_tx.send(CanonicalThreadEvent::TurnStarted {
            project_id: pid.clone(),
            thread_id: "fresh-from-second".into(),
        });

        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("must receive event from second adapter")
            .unwrap();
        match ev {
            CanonicalThreadEvent::TurnStarted { thread_id, .. } => {
                assert_eq!(thread_id, "fresh-from-second");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(80), rx.recv())
                .await
                .is_err(),
            "stale forwarder from replaced adapter must not emit duplicate events"
        );

        // Unregistering the remote host must abort `second`'s forwarder too.
        reg.unregister_remote_host(&wid).await;
        tokio::task::yield_now().await;
        let _ = second.events_tx.send(CanonicalThreadEvent::TurnStarted {
            project_id: pid,
            thread_id: "after-unregister".into(),
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(80), rx.recv())
                .await
                .is_err(),
            "unregistered remote host forwarder must be aborted"
        );
    }
}
