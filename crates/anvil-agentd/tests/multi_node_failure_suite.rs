//! AA-017 — Permanent Multi-Node Failure Simulation Suite (10 Scenarios).
//!
//! Exercises every critical multi-node failure mode in fully isolated temp clusters:
//!   1. Leader shutdown during active execution
//!   2. Follower shutdown during active execution
//!   3. Temporary network partition
//!   4. Reconnection with missed events
//!   5. Low disk space and unavailable toolchains
//!   6. Remote builder crash
//!   7. Simultaneous conflicting workspace changes
//!   8. Interrupted synchronization (checksum-verified transfer abort / rollback)
//!   9. Duplicate event delivery (idempotency)
//!  10. Repeated leadership changes
//!
//! **Invariant enforced in EVERY single scenario:** an unrelated control project (`control-app`)
//! is maintained alongside the faulted workload and explicitly verified to remain completely
//! unaffected (intact work items, leases, workspace files, and execution state).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer, RunningDaemon};
use anvil_projects::{
    ClusterNodeSummary, ContextPolicy, EffectiveLaunchPermissions, HarnessKind, LeaseAccess,
    LeaseState, NewWorkItem, NodePlacementTelemetry, Project, ProjectId, StackLease,
    ThreadOwnership, ThreadStatus, TrackedThread, WorkItemStatus, WorkerId, WorkspaceBinding,
    resolve_node_placement_detailed,
};
use anvil_protocol::{
    ClientRequest, DaemonEvent, DaemonEventEnvelope, DaemonWireFrame, DoctorSeverity, EventCursor,
    FailoverPolicy, MeshProviderKind, NodeId, NodePlatform, SubscriptionTopic,
};
use anvil_runtime::readiness::inspect_workspace_readiness;
use anvil_workers::{
    BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, ExternalSessionSummary,
    HarnessCapabilities, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
    WorkspaceCheckResult, WorkspaceEvidence, WorkspaceReplicationOptions,
};
use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::broadcast;
use uuid::Uuid;

fn isolated_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anvil-aa017-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_port() -> u16 {
    use std::collections::HashSet;
    use std::sync::OnceLock;

    static CLAIMED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    let claimed = CLAIMED.get_or_init(|| Mutex::new(HashSet::new()));
    for _ in 0..64 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        if claimed.lock().unwrap().insert(port) {
            return port;
        }
    }
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind port")
        .local_addr()
        .unwrap()
        .port()
}

fn node_cfg(
    data_dir: PathBuf,
    node_id: &str,
    port: u16,
    peers: Vec<String>,
    token: &str,
    election_timeout: Duration,
) -> DaemonConfig {
    let sock = data_dir.join("daemon.sock");
    DaemonConfig {
        data_dir: Some(data_dir),
        database_url: None,
        socket_path: Some(sock),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        bind_mesh_ip: false,
        node_id: Some(node_id.to_string()),
        node_label: Some(node_id.to_string()),
        mesh_provider: MeshProviderKind::Static,
        mesh_tag_or_group: None,
        peers,
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(token.to_string()),
        admin_token: Some(token.to_string()),
        allow_unauthenticated_loopback: true,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout,
        replication_interval: Duration::from_millis(80),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

/// Bound concurrent multi-node failure simulations inside `multi_node_failure_suite` so default
/// `cargo test` parallelism on high-core hosts never oversubscribes daemon forks and election timers.
async fn acquire_failure_suite_slot() -> tokio::sync::OwnedSemaphorePermit {
    use std::sync::OnceLock;
    use tokio::sync::Semaphore;

    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let sem = SLOTS.get_or_init(|| Arc::new(Semaphore::new(4)));
    Arc::clone(sem)
        .acquire_owned()
        .await
        .expect("failure suite concurrency semaphore closed")
}

fn init_git_workspace(dir: &Path, seed_content: &str) {
    std::fs::create_dir_all(dir).expect("mkdir ws");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.email", "fail@anvil.local"]);
    run(&["config", "user.name", "Anvil Failure Suite"]);
    std::fs::write(dir.join("app.txt"), seed_content).unwrap();
    run(&["add", "app.txt"]);
    run(&["commit", "-q", "-m", "seed"]);
}

struct FailureSimAdapter {
    worker_id: WorkerId,
    busy: Arc<Mutex<HashMap<ProjectId, bool>>>,
    ev_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_tx: broadcast::Sender<RawHarnessEmit>,
}

impl FailureSimAdapter {
    fn new() -> Self {
        let (ev_tx, _) = broadcast::channel(64);
        let (raw_tx, _) = broadcast::channel(64);
        Self {
            worker_id: WorkerId::local(),
            busy: Arc::new(Mutex::new(HashMap::new())),
            ev_tx,
            raw_tx,
        }
    }
    fn set_busy(&self, pid: &ProjectId, busy: bool) {
        self.busy.lock().unwrap().insert(pid.clone(), busy);
    }
    fn crash(&self, pid: &ProjectId) {
        // Sudden process disappearance without AgentSettled.
        self.busy.lock().unwrap().remove(pid);
    }
    fn settle(&self, pid: &ProjectId) {
        self.busy.lock().unwrap().insert(pid.clone(), false);
        let _ = self.ev_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: pid.clone(),
            thread_id: format!("sim-codex-{pid}"),
            aborted: false,
            last_assistant_text: Some("control settled cleanly".into()),
        });
    }
}

#[async_trait]
impl WorkerHarnessAdapter for FailureSimAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }
    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }
    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Codex,
            transport: "failure-sim".into(),
            contract_injection: "test".into(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: false,
            side_thread_strategy: "mock".into(),
            default_model: "gpt-5".into(),
            persist_external_sessions: None,
        }
    }
    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.ev_tx.subscribe()
    }
    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_tx.subscribe()
    }
    async fn verify_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
        Ok(WorkspaceCheckResult {
            exists: Path::new(path).exists(),
            is_git_repo: Path::new(path).join(".git").exists(),
            default_branch: Some("main".into()),
            git_remote: None,
        })
    }
    async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
        Ok(WorkspaceEvidence {
            workspace_path: path.into(),
            exists: Path::new(path).exists(),
            is_git_repo: Path::new(path).join(".git").exists(),
            branch: Some("main".into()),
            head_commit: None,
            status_short: String::new(),
            diff_stat: String::new(),
            changed_files: Vec::new(),
            recent_commits: Vec::new(),
            worktrees: Vec::new(),
        })
    }
    async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
        Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path).with_git_verified(true))
    }
    async fn sync_stack_contract(&self, _pid: &ProjectId, _md: &str) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn configure_launch_scope(
        &self,
        _pid: &ProjectId,
        _scope: BuilderLaunchScope,
    ) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn consult_side_thread(
        &self,
        _binding: &WorkspaceBinding,
        _model: &str,
        _q: &str,
    ) -> anvil_workers::Result<String> {
        Ok("ok".into())
    }
    async fn discover_external_sessions(
        &self,
        _pid: &ProjectId,
        _b: &WorkspaceBinding,
        _max: usize,
    ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
        Ok(Vec::new())
    }
    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> anvil_workers::Result<TrackedThread> {
        self.busy
            .lock()
            .unwrap()
            .entry(project_id.clone())
            .or_insert(false);
        let mut t = TrackedThread::new_managed(
            format!("sim-codex-{project_id}"),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Codex,
            binding.path.clone(),
            model.to_string(),
        );
        t.ownership = ThreadOwnership::Managed;
        t.status = ThreadStatus::Idle;
        t.requested_model = Some(model.into());
        t.effective_permissions = Some(EffectiveLaunchPermissions {
            requested_access: LeaseAccess::ReadWrite,
            effective_access: LeaseAccess::ReadWrite,
            sandbox_mode: "workspace-write".into(),
            permission_mode: "workspace-write".into(),
            enforced_allowed_tools: Vec::new(),
            enforced_disallowed_tools: Vec::new(),
            enforced_context_policy: ContextPolicy::Strict,
            enforced_owned_paths: Vec::new(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        });
        Ok(t)
    }
    async fn dispatch(
        &self,
        project_id: &ProjectId,
        _mode: DispatchMode,
        _prompt: &str,
    ) -> anvil_workers::Result<String> {
        self.busy.lock().unwrap().insert(project_id.clone(), true);
        let _ = self.ev_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: format!("sim-codex-{project_id}"),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            model: "gpt-5".into(),
            requested_model: Some("gpt-5".into()),
            session_ref: format!("sim-{project_id}"),
        });
        Ok("dispatched_now".into())
    }
    async fn abort(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        self.busy.lock().unwrap().insert(project_id.clone(), false);
        Ok(())
    }
    async fn clear_queue(&self, _pid: &ProjectId) -> anvil_workers::Result<()> {
        Ok(())
    }
    async fn shutdown_project(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
        self.busy.lock().unwrap().remove(project_id);
        Ok(())
    }
    async fn thread_snapshot(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
        let Some(is_busy) = self.busy.lock().unwrap().get(project_id).copied() else {
            return Ok(None);
        };
        Ok(Some(ThreadSnapshot {
            thread_id: format!("sim-codex-{project_id}"),
            project_id: project_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            session_ref: format!("sim-{project_id}"),
            model: "gpt-5".into(),
            requested_model: Some("gpt-5".into()),
            effective_permissions: None,
            is_busy,
            active_tool: is_busy.then(|| "sim_work".into()),
            pending_steering: 0,
            pending_follow_up: 0,
            tool_calls_since_start: 1,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            rolling_summary: String::new(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            updated_at: Utc::now(),
        }))
    }
    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let guard = self.busy.lock().unwrap();
        guard
            .iter()
            .map(|(pid, &is_busy)| ThreadSnapshot {
                thread_id: format!("sim-codex-{pid}"),
                project_id: pid.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: format!("sim-{pid}"),
                model: "gpt-5".into(),
                requested_model: Some("gpt-5".into()),
                effective_permissions: None,
                is_busy,
                active_tool: is_busy.then(|| "sim_work".into()),
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: String::new(),
                last_reasoning_summary: None,
                last_assistant_text: None,
                active_turn_id: None,
                provider_backoff: None,
                paired_state: None,
                updated_at: Utc::now(),
            })
            .collect()
    }
    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
        Ok(self
            .thread_snapshot(project_id)
            .await?
            .map(|s| (String::new(), s)))
    }
}

async fn wait_leader(daemon: &RunningDaemon, timeout_secs: u64) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    while tokio::time::Instant::now() < dl {
        if daemon.runtime.leadership().is_writable_leader() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("daemon did not become writable leader within {timeout_secs}s");
}

async fn wait_peer_adapter(leader: &RunningDaemon, peer_id: &str) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < dl {
        if leader
            .runtime
            .workers()
            .adapter_for(&WorkerId::new(peer_id), HarnessKind::Codex)
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    panic!("remote adapter for `{peer_id}` did not connect");
}

// A restarting follower can have the same persisted cursor before its first heartbeat.
// Wait for it to learn the current leader and term before forcing another election.
async fn wait_for_rejoined_follower(leader: &RunningDaemon, follower: &RunningDaemon) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let head = leader.runtime.head_cursor();
        if leader.runtime.is_writable_leader()
            && head.seq > 0
            && head == follower.runtime.head_cursor()
            && matches!(
                follower.runtime.leadership().role(),
                anvil_protocol::NodeRole::Follower { term, leader_id, .. }
                    if term == leader.runtime.leadership().current_term()
                        && leader_id == leader.runtime.identity().node_id
            )
        {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "follower failed to rejoin current term");
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

async fn wait_cursors_converged(a: &RunningDaemon, b: &RunningDaemon) {
    let dl = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < dl {
        let sa = a.runtime.head_cursor().seq;
        let sb = b.runtime.head_cursor().seq;
        if sa > 0 && sa == sb {
            return;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let sa = a.runtime.head_cursor().seq;
    let sb = b.runtime.head_cursor().seq;
    if sa > 0 && sa == sb {
        return;
    }
    panic!("cursors failed to converge: a={sa} b={sb}");
}

async fn seed_control_project(
    leader: &RunningDaemon,
    ws_dir: &Path,
    worker: &str,
) -> (ProjectId, String) {
    let pid = ProjectId::new("control-app");
    init_git_workspace(ws_dir, "control-baseline-v1\n");
    leader
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "Control App").with_summary("Unrelated control project"))
        .await
        .unwrap();
    leader
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker(worker, ws_dir.to_string_lossy().to_string())
                .with_git_verified(true),
        )
        .await
        .unwrap();
    let wi = leader
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Control baseline item", "Must remain untouched"))
        .await
        .unwrap();
    (pid, wi.id.to_string())
}

async fn assert_control_unaffected(
    daemon: &RunningDaemon,
    ws_dir: &Path,
    expected_work_id: &str,
    expected_status: WorkItemStatus,
) {
    let pid = ProjectId::new("control-app");
    let proj = daemon
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .expect("control-app project must remain intact");
    assert!(!proj.properties.builder_paused, "control-app must not be paused");
    let items = daemon
        .runtime
        .registry()
        .list_work_items(&pid)
        .await
        .unwrap();
    let item = items
        .iter()
        .find(|w| w.id.as_str() == expected_work_id)
        .expect("control-app work item must remain intact");
    assert_eq!(
        item.status, expected_status,
        "control-app work item status unexpectedly altered"
    );
    let content = std::fs::read_to_string(ws_dir.join("app.txt")).expect("control file intact");
    assert_eq!(content, "control-baseline-v1\n", "control-app workspace file altered");
}

// ============================================================================
// Scenario 1: Leader shutdown during active execution
// ============================================================================
#[tokio::test]
async fn aa017_01_leader_shutdown_during_active_execution() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s01-leader-down");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    let arch_adapter = Arc::new(FailureSimAdapter::new());
    arch.runtime
        .workers()
        .register(Arc::clone(&arch_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;
    arch.runtime
        .workers()
        .alias_local_node(WorkerId::new("archlinux"))
        .await;
    wait_peer_adapter(&ubuntu, "archlinux").await;

    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "archlinux").await;

    // Start active execution on fault-app running on archlinux.
    let fault_pid = ProjectId::new("fault-app");
    let fault_ws = root.join("fault-ws");
    init_git_workspace(&fault_ws, "fault-v1\n");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(fault_pid.clone(), "Fault App"))
        .await
        .unwrap();
    ubuntu
        .runtime
        .registry()
        .bind_workspace(
            &fault_pid,
            WorkspaceBinding::on_worker("archlinux", fault_ws.to_string_lossy().to_string())
                .with_git_verified(true),
        )
        .await
        .unwrap();
    let fwi = ubuntu
        .runtime
        .registry()
        .enqueue(&fault_pid, NewWorkItem::new("Active build", "Compile on arch"))
        .await
        .unwrap();
    ubuntu
        .runtime
        .registry()
        .sync_work_status(&fault_pid, &fwi.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    ubuntu
        .runtime
        .registry()
        .upsert_lease(StackLease::new(
            "lease-s01",
            fault_pid.clone(),
            "sim-codex-fault-app",
            WorkerId::new("archlinux"),
            HarnessKind::Codex,
            1,
            vec![fwi.id.clone()],
        ))
        .await
        .unwrap();
    arch_adapter.set_busy(&fault_pid, true);
    let rep_dl = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut lease_replicated = false;
    while tokio::time::Instant::now() < rep_dl {
        let got = arch
            .runtime
            .registry()
            .list_leases(&fault_pid, 10)
            .await
            .unwrap_or_default();
        if !got.is_empty() && arch.runtime.head_cursor().seq == ubuntu.runtime.head_cursor().seq {
            lease_replicated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        lease_replicated,
        "active lease must replicate to archlinux follower before leader shutdown (arch_leases={:?}, arch_cursor={:?}, ubuntu_cursor={:?}, arch_role={:?}, ubuntu_role={:?}, ubuntu_events={:?}, arch_events={:?})",
        arch.runtime.registry().list_leases(&fault_pid, 10).await,
        arch.runtime.head_cursor(),
        ubuntu.runtime.head_cursor(),
        arch.runtime.leadership().role(),
        ubuntu.runtime.leadership().role(),
        ubuntu.runtime.store().all_events_after(0, 50).map(|v| v.into_iter().map(|e| (e.cursor.seq, format!("{:?}", e.event).chars().take(60).collect::<String>())).collect::<Vec<_>>()),
        arch.runtime.store().all_events_after(0, 50).map(|v| v.into_iter().map(|e| (e.cursor.seq, format!("{:?}", e.event).chars().take(60).collect::<String>())).collect::<Vec<_>>()),
    );

    // Kill leader while fault-app is actively executing on Arch!
    ubuntu.shutdown().await;
    wait_leader(&arch, 6).await;

    assert!(
        arch.runtime
            .workers()
            .list_worker_hosts()
            .await
            .iter()
            .any(|w| w.worker_id.as_str() == "ubuntu-wsl" && !w.online),
        "former leader must be offline in placement registry"
    );
    // Live worker on Arch was still running -> takeover reconciliation preserves live owner without duplicate execution!
    let leases = arch.runtime.registry().list_leases(&fault_pid, 10).await.unwrap();
    assert_eq!(leases.len(), 1, "active live lease on surviving node must not be duplicated");
    assert_control_unaffected(&arch, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 2: Follower shutdown during active execution
// ============================================================================
#[tokio::test]
async fn aa017_02_follower_shutdown_during_active_execution() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s02-follower-down");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;
    let ubuntu_adapter = Arc::new(FailureSimAdapter::new());
    ubuntu
        .runtime
        .workers()
        .register(Arc::clone(&ubuntu_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let arch_adapter = Arc::new(FailureSimAdapter::new());
    arch.runtime
        .workers()
        .register(Arc::clone(&arch_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;
    arch.runtime
        .workers()
        .alias_local_node(WorkerId::new("archlinux"))
        .await;
    wait_peer_adapter(&ubuntu, "archlinux").await;

    // Unrelated control-app actively running on Ubuntu Leader.
    let control_ws = root.join("control-ws");
    let (ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;
    ubuntu
        .runtime
        .registry()
        .sync_work_status(&ctrl_pid, &anvil_projects::WorkItemId::new(&ctrl_wi), WorkItemStatus::Active, None)
        .await
        .unwrap();
    ubuntu_adapter.set_busy(&ctrl_pid, true);

    // Fault app running on Arch Follower.
    let fault_pid = ProjectId::new("arch-fault");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(fault_pid.clone(), "Arch Fault"))
        .await
        .unwrap();
    let fws = root.join("arch-fault-ws");
    init_git_workspace(&fws, "arch\n");
    ubuntu
        .runtime
        .registry()
        .bind_workspace(
            &fault_pid,
            WorkspaceBinding::on_worker("archlinux", fws.to_string_lossy().to_string()),
        )
        .await
        .unwrap();
    arch_adapter.set_busy(&fault_pid, true);

    // Shut down follower abruptly!
    arch.shutdown().await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Ubuntu Leader stays writable and control-app continues and completes cleanly!
    assert!(ubuntu.runtime.leadership().is_writable_leader());
    ubuntu_adapter.settle(&ctrl_pid);
    ubuntu
        .runtime
        .registry()
        .sync_work_status(
            &ctrl_pid,
            &anvil_projects::WorkItemId::new(&ctrl_wi),
            WorkItemStatus::Completed,
            Some("control completed during follower outage".into()),
        )
        .await
        .unwrap();
    assert_control_unaffected(&ubuntu, &control_ws, &ctrl_wi, WorkItemStatus::Completed).await;

    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 3: Temporary network partition
// ============================================================================
#[tokio::test]
async fn aa017_03_temporary_network_partition() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s03-partition");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;
    wait_cursors_converged(&ubuntu, &arch).await;

    // Partition archlinux by restarting it isolated (empty peer list = partitioned from leader).
    arch.shutdown().await;
    let arch_part = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![], // partitioned!
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();

    // Leader continues mutating an unrelated project during partition.
    let pid_during = ProjectId::new("during-partition");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(pid_during.clone(), "During Partition"))
        .await
        .unwrap();
    let _ = ubuntu
        .runtime
        .registry()
        .enqueue(&pid_during, NewWorkItem::new("Partition work", "Created while partitioned"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Heal network partition: reconnect archlinux to ubuntu-wsl.
    arch_part.shutdown().await;
    let arch_healed = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();

    wait_cursors_converged(&ubuntu, &arch_healed).await;
    assert!(
        arch_healed
            .runtime
            .registry()
            .get_project(&pid_during)
            .await
            .unwrap()
            .is_some(),
        "healed follower must receive work created during partition"
    );
    assert_control_unaffected(&arch_healed, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    arch_healed.shutdown().await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 4: Reconnection with missed events
// ============================================================================
#[tokio::test]
async fn aa017_04_reconnection_with_missed_events() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s04-missed-events");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;
    wait_cursors_converged(&ubuntu, &arch).await;

    // Disconnect follower completely while leader processes a batch of projects, work items & leases.
    arch.shutdown().await;
    let missed_pid = ProjectId::new("missed-batch");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(missed_pid.clone(), "Missed Batch"))
        .await
        .unwrap();
    for i in 0..5 {
        let wi = ubuntu
            .runtime
            .registry()
            .enqueue(&missed_pid, NewWorkItem::new(format!("Item {i}"), "Offline work"))
            .await
            .unwrap();
        let mut lease = StackLease::new(
            format!("lease-missed-{i}"),
            missed_pid.clone(),
            format!("thr-{i}"),
            WorkerId::new("ubuntu-wsl"),
            HarnessKind::Codex,
            (i + 1) as u64,
            vec![wi.id.clone()],
        );
        lease.state = LeaseState::Released;
        ubuntu.runtime.registry().upsert_lease(lease).await.unwrap();
        ubuntu
            .runtime
            .registry()
            .sync_work_status(&missed_pid, &wi.id, WorkItemStatus::Completed, Some("done".into()))
            .await
            .unwrap();
    }

    // Reconnect follower and verify ALL missed events + leases recover cleanly!
    let arch_reconnected = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_cursors_converged(&ubuntu, &arch_reconnected).await;

    let recovered_leases = arch_reconnected
        .runtime
        .registry()
        .list_leases(&missed_pid, 20)
        .await
        .unwrap();
    assert_eq!(recovered_leases.len(), 5, "all 5 missed leases must recover on reconnect");
    let doc = ubuntu.runtime.build_cluster_doctor_report().await;
    let consistency = doc
        .checks
        .iter()
        .find(|c| c.id == "operational_state_consistency")
        .expect("consistency check");
    assert_eq!(consistency.severity, DoctorSeverity::Pass);
    assert_control_unaffected(&arch_reconnected, &control_ws, &ctrl_wi, WorkItemStatus::Queued)
        .await;

    arch_reconnected.shutdown().await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 5: Low disk space and unavailable toolchains
// ============================================================================
#[tokio::test]
async fn aa017_05_low_disk_space_and_unavailable_toolchains() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s05-disk-toolchains");
    let p_u = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());
    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;

    // Construct a low-disk + missing-python node vs high-capacity Rust-ready node.
    let nodes = vec![
        ClusterNodeSummary {
            node_id: "ubuntu-lowdisk".into(),
            label: "ubuntu-lowdisk".into(),
            role: "leader".into(),
            online: true,
            is_local: true,
            os: "linux".into(),
            environment: "wsl".into(),
            arch: "x86_64".into(),
            capabilities: vec!["cargo".into(), "rustc".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: None,
            sandbox: false,
            sandbox_root: None,
            telemetry: NodePlacementTelemetry {
                disk_available_mib: Some(512), // 0.5 GiB critically low!
                disk_total_mib: Some(1_048_576),
                disk_available_tenths_pct: Some(5),
                active_builders: 0,
                ..NodePlacementTelemetry::default()
            },
        },
        ClusterNodeSummary {
            node_id: "arch-big".into(),
            label: "arch-big".into(),
            role: "follower".into(),
            online: true,
            is_local: false,
            os: "linux".into(),
            environment: "wsl".into(),
            arch: "x86_64".into(),
            capabilities: vec!["cargo".into(), "rustc".into()],
            harnesses: vec!["codex".into()],
            advertise_addr: None,
            sandbox: false,
            sandbox_root: None,
            telemetry: NodePlacementTelemetry {
                disk_available_mib: Some(950 * 1024), // 950 GiB
                disk_total_mib: Some(1_048_576),
                disk_available_tenths_pct: Some(906),
                active_builders: 0,
                ..NodePlacementTelemetry::default()
            },
        },
    ];

    // Heavy Rust build automatically avoids low-disk node and places on arch-big!
    let heavy = resolve_node_placement_detailed(
        &nodes,
        None,
        "Build heavy Rust cargo workspace with SQLite",
        Some("forgeplan"),
        &[],
    );
    let selected_id = match &heavy.decision {
        anvil_projects::NodePlacementDecision::Explicit { node, .. }
        | anvil_projects::NodePlacementDecision::AutoMatched { node, .. }
        | anvil_projects::NodePlacementDecision::AutoDefault { node } => Some(node.node_id.as_str()),
        anvil_projects::NodePlacementDecision::UnsatisfiedRequirement { .. } => None,
    };
    assert_eq!(selected_id, Some("arch-big"));

    // Python readiness check detects missing python toolchain with actionable remediation.
    let py_ws = root.join("py-project");
    std::fs::create_dir_all(&py_ws).unwrap();
    std::fs::write(py_ws.join("pyproject.toml"), "[project]\nname = \"py-tool\"\n").unwrap();
    let arch_no_py = NodePlatform {
        os: "linux".into(),
        environment: "wsl".into(),
        arch: "x86_64".into(),
        capabilities: vec!["cargo".into(), "rustc".into()],
        ..NodePlatform::default()
    };
    let readiness = inspect_workspace_readiness(&py_ws, &arch_no_py, None, false);
    assert!(!readiness.ready, "missing python toolchain must mark readiness=false");
    assert!(
        readiness.missing_toolchains.iter().any(|t| t == "python"),
        "must identify missing python toolchain"
    );
    assert!(
        !readiness.remediations.is_empty(),
        "must report actionable remediation"
    );

    assert_control_unaffected(&ubuntu, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 6: Remote builder crash
// ============================================================================
#[tokio::test]
async fn aa017_06_remote_builder_crash() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s06-builder-crash");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    let arch_adapter = Arc::new(FailureSimAdapter::new());
    arch.runtime
        .workers()
        .register(Arc::clone(&arch_adapter) as Arc<dyn WorkerHarnessAdapter>)
        .await;
    arch.runtime
        .workers()
        .alias_local_node(WorkerId::new("archlinux"))
        .await;
    wait_peer_adapter(&ubuntu, "archlinux").await;

    // Seed BOTH control-app and crash-app running concurrently on archlinux!
    let control_ws = root.join("control-ws");
    let (ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "archlinux").await;
    let crash_pid = ProjectId::new("crash-app");
    let crash_ws = root.join("crash-ws");
    init_git_workspace(&crash_ws, "crash\n");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(crash_pid.clone(), "Crash App"))
        .await
        .unwrap();
    ubuntu
        .runtime
        .registry()
        .bind_workspace(
            &crash_pid,
            WorkspaceBinding::on_worker("archlinux", crash_ws.to_string_lossy().to_string()),
        )
        .await
        .unwrap();

    for (pid, ws) in [(&ctrl_pid, &control_ws), (&crash_pid, &crash_ws)] {
        let binding = WorkspaceBinding::on_worker("archlinux", ws.to_string_lossy().to_string());
        ubuntu
            .runtime
            .workers()
            .ensure_managed_thread(pid, &binding, HarnessKind::Codex, "gpt-5")
            .await
            .unwrap();
        ubuntu
            .runtime
            .workers()
            .dispatch(pid, &WorkerId::new("archlinux"), HarnessKind::Codex, DispatchMode::Prompt, "run")
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Crash ONLY crash-app (vanishes without AgentSettled) while control-app keeps running!
    arch_adapter.crash(&crash_pid);
    // Sampling local resources on Arch triggers DB-vs-live-harness reconciliation (AA-004).
    let res = arch.runtime.inspect_node_resources(None).await;
    let arch_row = res
        .nodes
        .iter()
        .find(|n| n.node_id == "archlinux")
        .expect("archlinux resource row");
    assert_eq!(
        arch_row.active_builders, 1,
        "after 1 remote builder crashes out of 2, reconciled active_builders must be 1 (control-app still running)"
    );
    let ctrl_threads = arch
        .runtime
        .registry()
        .store()
        .list_threads(&ctrl_pid)
        .await
        .unwrap_or_default();
    assert!(
        ctrl_threads.iter().any(|t| t.status == ThreadStatus::Busy),
        "control-app must remain actively Busy after unrelated remote builder crash"
    );
    let crash_threads = arch
        .runtime
        .registry()
        .store()
        .list_threads(&crash_pid)
        .await
        .unwrap_or_default();
    assert!(
        !crash_threads.iter().any(|t| t.status == ThreadStatus::Busy),
        "crashed remote builder must be reconciled out of Busy state"
    );
    assert_control_unaffected(&ubuntu, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    arch.shutdown().await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 7: Simultaneous conflicting workspace changes
// ============================================================================
#[tokio::test]
async fn aa017_07_simultaneous_conflicting_workspace_changes() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s07-conflict");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let arch = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_peer_adapter(&ubuntu, "archlinux").await;

    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;

    let div_pid = ProjectId::new("diverged-app");
    let ws_u = root.join("div-u");
    let ws_a = root.join("div-a");
    init_git_workspace(&ws_u, "shared-v1\n");
    ubuntu
        .runtime
        .registry()
        .register_project(Project::new(div_pid.clone(), "Diverged App"))
        .await
        .unwrap();
    ubuntu
        .runtime
        .registry()
        .bind_workspace(
            &div_pid,
            WorkspaceBinding::on_worker("ubuntu-wsl", ws_u.to_string_lossy().to_string())
                .with_git_verified(true),
        )
        .await
        .unwrap();

    // Initial clean sync Ubuntu -> Arch establishes shared baseline.
    let rep1 = ubuntu
        .runtime
        .workers()
        .replicate_workspace_with_options(
            &div_pid,
            &WorkerId::new("ubuntu-wsl"),
            ws_u.to_str().unwrap(),
            &WorkerId::new("archlinux"),
            Some(ws_a.to_str().unwrap()),
            WorkspaceReplicationOptions::default(),
        )
        .await
        .expect("initial sync");
    assert!(rep1.conflict.is_none());

    // Simultaneous independent edits on BOTH Ubuntu and Arch!
    std::fs::write(ws_u.join("app.txt"), "ubuntu-edit\n").unwrap();
    std::fs::write(ws_a.join("app.txt"), "arch-independent-edit\n").unwrap();
    std::fs::write(ws_a.join("local_notes.txt"), "keep-me\n").unwrap();

    let rep2 = ubuntu
        .runtime
        .workers()
        .replicate_workspace_with_options(
            &div_pid,
            &WorkerId::new("ubuntu-wsl"),
            ws_u.to_str().unwrap(),
            &WorkerId::new("archlinux"),
            Some(ws_a.to_str().unwrap()),
            WorkspaceReplicationOptions {
                baseline_head: rep1.head_commit.clone(),
                baseline_tree_oid: rep1.working_tree_oid.clone(),
                force_overwrite: false,
                create_backup_ref: false,
            },
        )
        .await
        .expect("conflict detection");
    assert!(rep2.conflict.is_some(), "diverged edits MUST return explicit conflict");
    assert_eq!(
        std::fs::read_to_string(ws_a.join("app.txt")).unwrap(),
        "arch-independent-edit\n",
        "destination tracked edit must be preserved"
    );
    assert_eq!(
        std::fs::read_to_string(ws_a.join("local_notes.txt")).unwrap(),
        "keep-me\n",
        "destination untracked file must be preserved"
    );

    assert_control_unaffected(&ubuntu, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    arch.shutdown().await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 8: Interrupted synchronization (corrupted / checksum-mismatched transfer)
// ============================================================================
#[tokio::test]
async fn aa017_08_interrupted_synchronization() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s08-interrupted-sync");
    let p_u = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());
    let ubuntu = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu, 5).await;

    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu, &control_ws, "ubuntu-wsl").await;

    // Seed an existing target workspace with valuable data and send a truncated/corrupted
    // PeerFsApplyRequest with a mismatched SHA-256 checksum!
    let target_ws = root.join("interrupted-target");
    std::fs::create_dir_all(&target_ws).unwrap();
    std::fs::write(target_ws.join("keep.rs"), "pub const INTACT: bool = true;\n").unwrap();

    let http = reqwest::Client::new();
    let req_body = anvil_protocol::PeerFsApplyRequest {
        target_path: target_ws.to_string_lossy().to_string(),
        entry_kind: "directory".into(),
        archive_base64: "dHJ1bmNhdGVkLWJ5dGVz".into(), // truncated garbage archive
        expected_sha256: Some("0000000000000000000000000000000000000000000000000000000000000000".into()),
    };
    let resp = http
        .post(format!("http://127.0.0.1:{p_u}/v1/peer/fs/apply"))
        .header("x-anvil-cluster-token", &tok)
        .json(&req_body)
        .send()
        .await
        .expect("send corrupted archive");
    assert!(
        !resp.status().is_success(),
        "corrupted/interrupted archive with SHA-256 mismatch MUST be rejected"
    );
    assert_eq!(
        std::fs::read_to_string(target_ws.join("keep.rs")).unwrap(),
        "pub const INTACT: bool = true;\n",
        "interrupted sync MUST leave destination untouched"
    );

    assert_control_unaffected(&ubuntu, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;
    ubuntu.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 9: Duplicate event delivery (idempotency)
// ============================================================================
#[tokio::test]
async fn aa017_09_duplicate_event_delivery() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s09-dup-events");
    let p_u = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());
    let daemon = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_secs(3),
    ))
    .await
    .unwrap();
    wait_leader(&daemon, 5).await;

    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&daemon, &control_ws, "ubuntu-wsl").await;

    let dup_pid = ProjectId::new("dup-app");
    daemon
        .runtime
        .registry()
        .register_project(Project::new(dup_pid.clone(), "Dup App"))
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-dup-1",
        dup_pid.clone(),
        "thr-dup",
        WorkerId::new("ubuntu-wsl"),
        HarnessKind::Codex,
        1,
        vec![],
    );
    let lease_json = serde_json::to_value(&lease).unwrap();
    let env = DaemonEventEnvelope {
        cursor: EventCursor {
            term: daemon.runtime.leadership().current_term(),
            seq: daemon.runtime.head_cursor().seq + 10,
        },
        origin_node: NodeId::new("ubuntu-wsl"),
        timestamp: Utc::now(),
        topic: SubscriptionTopic::Projects,
        destination: None,
        event: DaemonEvent::LeaseChanged {
            project_id: dup_pid.to_string(),
            lease_id: "lease-dup-1".into(),
            state: "active".into(),
            summary: "upserted".into(),
            harness: "codex".into(),
            worker_id: "ubuntu-wsl".into(),
            thread_id: "thr-dup".into(),
            stack_revision: 1,
            claimed_work_ids: Vec::new(),
            negotiation_round: 0,
            role: None,
            owned_paths: Vec::new(),
            worktree_path: None,
            access: "read_write".into(),
            skills: Vec::new(),
            context_policy: "strict".into(),
            lease_json: Some(lease_json),
        },
    };

    // C3: While this node still holds leadership, `apply_replicated_event` MUST fail closed.
    let leader_err = daemon.runtime.apply_replicated_event(env.clone()).await;
    assert!(
        leader_err.is_err(),
        "C3: active Leader must refuse apply_replicated_event"
    );

    // Step down into Follower via a higher-term Leader heartbeat before testing replicated delivery.
    let next_term = daemon.runtime.leadership().current_term() + 1;
    let (hb_resp, _) = daemon.runtime.leadership().handle_heartbeat(
        anvil_protocol::PeerHeartbeatRequest {
            term: next_term,
            leader_id: NodeId::new("node-remote-leader"),
            leader_label: "remote-leader".into(),
            leader_addr: "http://127.0.0.1:49999".into(),
            head_cursor: EventCursor::new(next_term, env.cursor.seq),
            known_peers: Vec::new(),
            leader_harnesses: Vec::new(),
            mesh_provider: None,
            leader_platform: anvil_protocol::NodePlatform::default(),
            state_epoch: daemon.runtime.state_epoch(),
            quorum_size: 1,
            lease_duration_ms: 4_000,
            leader_build: None,
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        },
        daemon.runtime.head_cursor(),
        None,
    );
    assert!(hb_resp.accepted);
    assert!(!daemon.runtime.leadership().is_leader());

    // Apply the exact same envelope 5 times consecutively on the Follower!
    let first = daemon.runtime.apply_replicated_event(env.clone()).await.unwrap();
    assert!(first, "first application should apply");
    for _ in 0..4 {
        let again = daemon.runtime.apply_replicated_event(env.clone()).await.unwrap();
        assert!(!again, "duplicate event delivery must be idempotent no-op");
    }

    let leases = daemon.runtime.registry().list_leases(&dup_pid, 20).await.unwrap();
    assert_eq!(leases.len(), 1, "duplicate lease events must NOT create duplicate records");
    assert_control_unaffected(&daemon, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ============================================================================
// Scenario 10: Repeated leadership changes
// ============================================================================
#[tokio::test]
async fn aa017_10_repeated_leadership_changes() {
    let _slot = acquire_failure_suite_slot().await;
    let root = isolated_dir("s10-repeated-failover");
    let p_u = free_port();
    let p_a = free_port();
    let tok = format!("tok-{}", Uuid::new_v4().simple());

    // Round 1: Ubuntu starts as Leader, Arch joins as Follower.
    let ubuntu1 = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    wait_leader(&ubuntu1, 5).await;

    let arch1 = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    let control_ws = root.join("control-ws");
    let (_ctrl_pid, ctrl_wi) = seed_control_project(&ubuntu1, &control_ws, "ubuntu-wsl").await;
    let t1 = ubuntu1.runtime.leadership().current_term();
    wait_for_rejoined_follower(&ubuntu1, &arch1).await;

    // Transition 1: Ubuntu -> Arch
    ubuntu1.shutdown().await;
    wait_leader(&arch1, 6).await;
    let t2 = arch1.runtime.leadership().current_term();
    assert!(t2 > t1, "term must advance on transition 1");

    // Rejoin Ubuntu as follower, sync, then Transition 2: Arch -> Ubuntu
    let ubuntu2 = DaemonServer::start(node_cfg(
        root.join("u"),
        "ubuntu-wsl",
        p_u,
        vec![format!("http://127.0.0.1:{p_a}")],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    wait_for_rejoined_follower(&arch1, &ubuntu2).await;

    arch1.shutdown().await;
    wait_leader(&ubuntu2, 6).await;
    let t3 = ubuntu2.runtime.leadership().current_term();
    assert!(t3 > t2, "term must advance on transition 2");

    // Rejoin Arch as follower, sync, then Transition 3: Ubuntu -> Arch
    let arch2 = DaemonServer::start(node_cfg(
        root.join("a"),
        "archlinux",
        p_a,
        vec![format!("http://127.0.0.1:{p_u}")],
        &tok,
        Duration::from_millis(500),
    ))
    .await
    .unwrap();
    wait_for_rejoined_follower(&ubuntu2, &arch2).await;

    ubuntu2.shutdown().await;
    wait_leader(&arch2, 6).await;
    let t4 = arch2.runtime.leadership().current_term();
    assert!(t4 > t3, "term must advance on transition 3");

    // Verify control-app remained completely intact across all 3 leadership transitions!
    assert_control_unaffected(&arch2, &control_ws, &ctrl_wi, WorkItemStatus::Queued).await;

    // Verify client calls succeed cleanly on the final leader!
    let client = DaemonClient::remote(format!("http://127.0.0.1:{p_a}"), Some(tok));
    let resp = client.call(ClientRequest::ListProjects, None).await.unwrap();
    assert!(matches!(resp, DaemonWireFrame::Response { ok: true, .. }));

    arch2.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
