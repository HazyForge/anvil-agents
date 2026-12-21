//! Phase 2 Consensus, Leader Fencing & Restart/Failover Recovery E2E Tests (`wi-46` / `wi-44` C5–C8, H5–H8, M1–M3).

use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_agentd::peer_mesh::{CLUSTER_TOKEN_HEADER, LEADER_ID_HEADER, LEADER_TERM_HEADER};
use anvil_agentd::remote_worker::PeerWorkerRpcRequest;
use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_projects::{
    HarnessKind, LeaseState, NewWorkItem, Project, ProjectId, StackLease, TrackedThread, WorkerId,
    WorkspaceBinding,
};
use anvil_protocol::{
    AuthScope, ClientRequest, ClientRequestFrame, ClientSurface, ClusterHealthState, DaemonEvent,
    DaemonWireFrame, FailoverPolicy, MeshProviderKind, PeerFsApplyRequest,
    PeerRepoBundleApplyRequest, PeerUpdateApplyRequest, PeerUpdateRollbackRequest,
    PeerWorkspaceCheckpointRequest,
};
use anvil_workers::{
    BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
    ExternalSessionSummary, HarnessCapabilities, RawHarnessEmit, Result as WorkerResult,
    ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult, WorkspaceEvidence,
};
use async_trait::async_trait;
use chrono::Utc;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use uuid::Uuid;

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    l.local_addr().unwrap().port()
}

fn temp_dir(prefix: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "anvil-p2-e2e-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn cluster_cfg(
    dir: PathBuf,
    node_id: &str,
    port: u16,
    peers: Vec<String>,
    cluster_token: &str,
) -> DaemonConfig {
    let sock = dir.join("daemon.sock");
    DaemonConfig {
        data_dir: Some(dir),
        socket_path: Some(sock),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some(node_id.to_string()),
        node_label: Some(node_id.to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers,
        failover_policy: FailoverPolicy::Availability,
        cluster_token: Some(cluster_token.to_string()),
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(450),
        replication_interval: Duration::from_millis(100),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

async fn wait_for_leader(client: &DaemonClient, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if client
            .health()
            .await
            .ok()
            .is_some_and(|h| h.role.is_leader())
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    false
}

async fn wait_for_follower_of(
    client: &DaemonClient,
    expected_leader: &str,
    timeout: Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if let Ok(st) = client.cluster_status().await
            && !st.role.is_leader()
            && st.leader_id.as_ref().map(|id| id.as_str()) == Some(expected_leader)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    false
}

/// Minimal in-process busy adapter so we can simulate a live builder process surviving on a
/// `--worker-only` peer across a Leader daemon restart (`C8`).
struct SimulatedBusyAdapter {
    worker_id: WorkerId,
    harness: HarnessKind,
    busy_projects: Arc<Mutex<HashMap<ProjectId, String>>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_tx: broadcast::Sender<RawHarnessEmit>,
}

impl SimulatedBusyAdapter {
    fn new(worker_id: &str, harness: HarnessKind) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let (raw_tx, _) = broadcast::channel(64);
        Self {
            worker_id: WorkerId::new(worker_id),
            harness,
            busy_projects: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
            raw_tx,
        }
    }

    fn set_busy(&self, project_id: ProjectId, thread_id: &str) {
        self.busy_projects
            .lock()
            .unwrap()
            .insert(project_id, thread_id.to_string());
    }
}

#[async_trait]
impl WorkerHarnessAdapter for SimulatedBusyAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        self.harness
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: self.harness,
            transport: "sim".into(),
            contract_injection: "test".into(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: false,
            side_thread_strategy: "mock".into(),
            default_model: "sim-model".into(),
            persist_external_sessions: None,
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.events_tx.subscribe()
    }

    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_tx.subscribe()
    }

    async fn verify_workspace(&self, _path: &str) -> WorkerResult<WorkspaceCheckResult> {
        Ok(WorkspaceCheckResult {
            exists: true,
            is_git_repo: true,
            default_branch: Some("master".into()),
            git_remote: None,
        })
    }

    async fn inspect_workspace_diff(&self, path: &str) -> WorkerResult<WorkspaceEvidence> {
        Ok(WorkspaceEvidence {
            workspace_path: path.into(),
            exists: true,
            is_git_repo: true,
            branch: Some("master".into()),
            head_commit: None,
            status_short: String::new(),
            diff_stat: String::new(),
            changed_files: Vec::new(),
            recent_commits: Vec::new(),
            worktrees: Vec::new(),
        })
    }

    async fn init_git_workspace(&self, path: &str) -> WorkerResult<WorkspaceBinding> {
        Ok(WorkspaceBinding {
            worker_id: self.worker_id.clone(),
            path: path.to_string(),
            verified_git: true,
            default_branch: Some("master".into()),
            git_remote: None,
        })
    }

    async fn sync_stack_contract(&self, _pid: &ProjectId, _md: &str) -> WorkerResult<()> {
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        _pid: &ProjectId,
        _scope: BuilderLaunchScope,
    ) -> WorkerResult<()> {
        Ok(())
    }

    async fn consult_side_thread(
        &self,
        _binding: &WorkspaceBinding,
        _model: &str,
        _question: &str,
    ) -> WorkerResult<String> {
        Ok("consult ok".into())
    }

    async fn discover_external_sessions(
        &self,
        _project_id: &ProjectId,
        _binding: &WorkspaceBinding,
        _max_sessions: usize,
    ) -> WorkerResult<Vec<ExternalSessionSummary>> {
        Ok(Vec::new())
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        _binding: &WorkspaceBinding,
        model: &str,
    ) -> WorkerResult<TrackedThread> {
        Ok(TrackedThread::new_managed(
            format!("sim-thr-{}", project_id.as_str()),
            project_id.clone(),
            self.worker_id.clone(),
            self.harness,
            "sim-sess",
            model,
        ))
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        _mode: DispatchMode,
        _message: &str,
    ) -> WorkerResult<String> {
        self.set_busy(project_id.clone(), &format!("sim-thr-{}", project_id.as_str()));
        Ok("turn-sim".into())
    }

    async fn respond_to_user_input(
        &self,
        _project_id: &ProjectId,
        _request_id: &str,
        _resolution: BuilderUserInputResolution,
    ) -> WorkerResult<()> {
        Ok(())
    }

    async fn abort(&self, project_id: &ProjectId) -> WorkerResult<()> {
        self.busy_projects.lock().unwrap().remove(project_id);
        Ok(())
    }

    async fn clear_queue(&self, _project_id: &ProjectId) -> WorkerResult<()> {
        Ok(())
    }

    async fn thread_snapshot(&self, project_id: &ProjectId) -> WorkerResult<Option<ThreadSnapshot>> {
        let map = self.busy_projects.lock().unwrap();
        Ok(map.get(project_id).map(|tid| ThreadSnapshot {
            project_id: project_id.clone(),
            thread_id: tid.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: self.harness,
            session_ref: "sim-sess".into(),
            model: "sim-model".into(),
            requested_model: None,
            effective_permissions: None,
            is_busy: true,
            active_tool: Some("sim_tool".into()),
            pending_steering: 0,
            pending_follow_up: 0,
            tool_calls_since_start: 1,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            rolling_summary: "simulated live builder".into(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            updated_at: Utc::now(),
        }))
    }

    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        self.busy_projects
            .lock()
            .unwrap()
            .iter()
            .map(|(pid, tid)| ThreadSnapshot {
                project_id: pid.clone(),
                thread_id: tid.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: self.harness,
                session_ref: "sim-sess".into(),
                model: "sim-model".into(),
                requested_model: None,
                effective_permissions: None,
                is_busy: true,
                active_tool: Some("sim_tool".into()),
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: "simulated live builder".into(),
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
        _project_id: &ProjectId,
    ) -> WorkerResult<Option<(String, ThreadSnapshot)>> {
        Ok(None)
    }

    async fn shutdown_project(&self, project_id: &ProjectId) -> WorkerResult<()> {
        self.busy_projects.lock().unwrap().remove(project_id);
        Ok(())
    }
}

#[tokio::test]
async fn c7_fail_closed_leader_fencing_matrix_across_peer_endpoints() {
    let dir_a = temp_dir("c7-a");
    let dir_b = temp_dir("c7-b");
    let port_a = free_port();
    let port_b = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = "phase2-fencing-secret";

    let daemon_a = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-c7-leader",
        port_a,
        vec![addr_b.clone()],
        token,
    ))
    .await
    .expect("start leader A");
    let client_a = DaemonClient::unix(daemon_a.socket_path.as_ref().unwrap());
    assert!(
        wait_for_leader(&client_a, Duration::from_secs(5)).await,
        "node A should elect itself leader"
    );

    let daemon_b = DaemonServer::start(cluster_cfg(
        dir_b.clone(),
        "node-c7-follower",
        port_b,
        vec![addr_a.clone()],
        token,
    ))
    .await
    .expect("start follower B");
    let client_b = DaemonClient::unix(daemon_b.socket_path.as_ref().unwrap());
    assert!(
        wait_for_follower_of(&client_b, "node-c7-leader", Duration::from_secs(5)).await,
        "node B should follow node A"
    );

    let term = daemon_a.runtime.leadership().current_term();
    let http = reqwest::Client::new();

    let mutating_requests: Vec<(&str, serde_json::Value)> = vec![
        (
            "/v1/peer/worker/rpc",
            serde_json::to_value(&PeerWorkerRpcRequest::ConsultSideThread {
                harness: HarnessKind::Codex,
                binding: WorkspaceBinding {
                    worker_id: WorkerId::new("node-c7-follower"),
                    path: dir_b.to_string_lossy().into_owned(),
                    verified_git: false,
                    default_branch: None,
                    git_remote: None,
                },
                model: "gpt-5".into(),
                question: "hi".into(),
            })
            .unwrap(),
        ),
        (
            "/v1/peer/workspace/checkpoint",
            serde_json::to_value(&PeerWorkspaceCheckpointRequest {
                project_id: "p1".into(),
                path: dir_b.to_string_lossy().into_owned(),
                checkpoint_id: "cp-1".into(),
            })
            .unwrap(),
        ),
        (
            "/v1/peer/fs/apply",
            serde_json::to_value(&PeerFsApplyRequest {
                target_path: dir_b.to_string_lossy().into_owned(),
                entry_kind: "dir".into(),
                archive_base64: String::new(),
                expected_sha256: None,
            })
            .unwrap(),
        ),
        (
            "/v1/peer/repo/apply",
            serde_json::to_value(&PeerRepoBundleApplyRequest {
                project_id: "p1".into(),
                target_path: Some(dir_b.to_string_lossy().into_owned()),
                source_node_id: "node-c7-leader".into(),
                source_label: None,
                source_path: None,
                branch: None,
                head_commit: None,
                sync_ref: None,
                sync_commit: None,
                working_tree_oid: None,
                source_tree_oid: None,
                source_changed_files: Vec::new(),
                baseline_head: None,
                baseline_tree_oid: None,
                has_dirty_snapshot: false,
                empty_repo: true,
                skipped_up_to_date: false,
                force_overwrite: false,
                create_backup_ref: false,
                bundle_base64: String::new(),
                source_branch_refs: Default::default(),
                source_tag_refs: Default::default(),
            })
            .unwrap(),
        ),
        (
            "/v1/peer/update/apply",
            serde_json::to_value(&PeerUpdateApplyRequest {
                target_triple: "x86_64-unknown-linux-gnu".into(),
                expected_sha256: "a".repeat(64),
                version: "0.1.0".into(),
                git_sha: "abc1234".into(),
                built_at_epoch_secs: 1000,
                download_url: format!("{addr_a}/v1/peer/update/artifact/x86_64-unknown-linux-gnu"),
                force: false,
                allow_downgrade: false,
                drain_timeout_secs: 5,
                health_verify_timeout_secs: 5,
            })
            .unwrap(),
        ),
        (
            "/v1/peer/update/rollback",
            serde_json::to_value(&PeerUpdateRollbackRequest {
                force: false,
                drain_timeout_secs: 5,
                health_verify_timeout_secs: 5,
            })
            .unwrap(),
        ),
    ];

    // 1. Follower B MUST reject missing headers, wrong leader_id, stale term, AND higher-than-follower term!
    for (path, body) in &mutating_requests {
        let url = format!("{addr_b}{path}");

        // Missing leader headers -> 409 Conflict (fail closed!)
        let r_missing = http
            .post(&url)
            .header(CLUSTER_TOKEN_HEADER, token)
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_missing.status(),
            reqwest::StatusCode::CONFLICT,
            "C7: {path} must reject missing leader headers with 409"
        );

        // Wrong leader_id with matching term -> 409 Conflict
        let r_wrong_id = http
            .post(&url)
            .header(CLUSTER_TOKEN_HEADER, token)
            .header(LEADER_TERM_HEADER, term.to_string())
            .header(LEADER_ID_HEADER, "node-impostor")
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_wrong_id.status(),
            reqwest::StatusCode::CONFLICT,
            "C7: {path} must reject mismatched leader_id with 409"
        );

        // Higher term than Follower's active term -> 409 Conflict (Follower requires exact ct == term)
        let r_future_term = http
            .post(&url)
            .header(CLUSTER_TOKEN_HEADER, token)
            .header(LEADER_TERM_HEADER, (term + 5).to_string())
            .header(LEADER_ID_HEADER, "node-c7-leader")
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_future_term.status(),
            reqwest::StatusCode::CONFLICT,
            "C7: {path} on Follower must reject mismatched future term with 409"
        );

        // Leader A MUST reject another caller's leader_id EVEN WITH a higher term!
        let url_on_leader = format!("{addr_a}{path}");
        let r_leader_fenced = http
            .post(&url_on_leader)
            .header(CLUSTER_TOKEN_HEADER, token)
            .header(LEADER_TERM_HEADER, (term + 10).to_string())
            .header(LEADER_ID_HEADER, "node-rogue-leader")
            .json(body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r_leader_fenced.status(),
            reqwest::StatusCode::CONFLICT,
            "C7: Leader must reject {path} from any other leader_id regardless of term"
        );
    }

    // 2. `/v1/peer/ops/ws` MUST also fail closed when fencing headers are missing or mismatched!
    let ws_url = format!("ws://127.0.0.1:{port_b}/v1/peer/ops/ws");
    let mut missing_ws_req = ws_url.as_str().into_client_request().unwrap();
    missing_ws_req
        .headers_mut()
        .insert(CLUSTER_TOKEN_HEADER, token.parse().unwrap());
    let ws_err = tokio_tungstenite::connect_async(missing_ws_req)
        .await
        .expect_err("C7: /v1/peer/ops/ws without leader fencing headers must be rejected");
    assert!(
        ws_err.to_string().contains("409"),
        "C7: expected 409 Conflict on unfenced /v1/peer/ops/ws, got: {ws_err}"
    );

    // 3. Valid matching (term, leader_id) headers on `/v1/peer/workspace/checkpoint` MUST succeed!
    let ok_cp = http
        .post(format!("{addr_b}/v1/peer/workspace/checkpoint"))
        .header(CLUSTER_TOKEN_HEADER, token)
        .header(LEADER_TERM_HEADER, term.to_string())
        .header(LEADER_ID_HEADER, "node-c7-leader")
        .json(&PeerWorkspaceCheckpointRequest {
            project_id: "p1".into(),
            path: dir_b.to_string_lossy().into_owned(),
            checkpoint_id: "cp-ok".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ok_cp.status(), reqwest::StatusCode::OK);

    // 4. Valid matching (term, leader_id) headers on `/v1/peer/ops/ws` upgrade cleanly!
    let mut ok_ws_req = ws_url.as_str().into_client_request().unwrap();
    ok_ws_req
        .headers_mut()
        .insert(CLUSTER_TOKEN_HEADER, token.parse().unwrap());
    ok_ws_req
        .headers_mut()
        .insert(LEADER_TERM_HEADER, term.to_string().parse().unwrap());
    ok_ws_req
        .headers_mut()
        .insert(LEADER_ID_HEADER, "node-c7-leader".parse().unwrap());
    let (_ws_stream, resp) = tokio_tungstenite::connect_async(ok_ws_req)
        .await
        .expect("C7: fenced /v1/peer/ops/ws with valid leader headers should upgrade");
    assert_eq!(resp.status().as_u16(), 101);

    daemon_b.shutdown().await;
    daemon_a.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn c6_c5_failover_takeover_persists_events_and_rejoins_without_divergence() {
    let dir_a = temp_dir("c6-failover-a");
    let dir_b = temp_dir("c6-failover-b");
    let port_a = free_port();
    let port_b = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = "phase2-c6-secret";

    let daemon_a = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-fa-a",
        port_a,
        vec![addr_b.clone()],
        token,
    ))
    .await
    .expect("start A");
    let client_a = DaemonClient::unix(daemon_a.socket_path.as_ref().unwrap());
    assert!(wait_for_leader(&client_a, Duration::from_secs(5)).await);

    let daemon_b = DaemonServer::start(cluster_cfg(
        dir_b.clone(),
        "node-fa-b",
        port_b,
        vec![addr_a.clone()],
        token,
    ))
    .await
    .expect("start B");
    let client_b = DaemonClient::unix(daemon_b.socket_path.as_ref().unwrap());
    assert!(wait_for_follower_of(&client_b, "node-fa-a", Duration::from_secs(5)).await);

    // Create a project, active work item, and active lease pinned to node A.
    let pid = ProjectId::new("failover-app");
    daemon_a
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "Failover App"))
        .await
        .unwrap();
    let wi = daemon_a
        .runtime
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Build feature", "Do work").with_priority(10),
        )
        .await
        .unwrap();
    let mut act = wi.clone();
    act.status = anvil_projects::WorkItemStatus::Active;
    daemon_a.runtime.registry().store().upsert_work_item(&act).await.unwrap();
    let lease = StackLease::new(
        "lease-fa-1",
        pid.clone(),
        "thr-fa-1",
        WorkerId::new("node-fa-a"),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    daemon_a.runtime.registry().upsert_lease(lease).await.unwrap();
    daemon_a.runtime.flush_project_events().await;

    let head_a = daemon_a.runtime.head_cursor().seq;
    // Wait for B to replicate to lag 0.
    let mut caught_up = false;
    for _ in 0..80 {
        if daemon_b.runtime.head_cursor().seq >= head_a
            && daemon_b
                .runtime
                .registry()
                .list_active_leases(&pid)
                .await
                .unwrap_or_default()
                .len()
                == 1
        {
            caught_up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(caught_up, "follower B must replicate lease & work item to lag 0 before failover");

    // Simulate sudden crash of Leader A (drop without graceful drain so B takes over stale lease).
    drop(daemon_a);

    // Wait for B to promote to Leader and finish takeover reconciliation!
    assert!(
        wait_for_leader(&client_b, Duration::from_secs(6)).await,
        "node B must promote to Leader after node A dies"
    );
    let mut reconciled = false;
    for _ in 0..80 {
        if daemon_b.runtime.is_writable_leader()
            && daemon_b
                .runtime
                .registry()
                .list_active_leases(&pid)
                .await
                .unwrap_or_default()
                .is_empty()
        {
            reconciled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        reconciled,
        "node B must release node A's dead lease during takeover reconciliation"
    );

    // C6: Takeover events MUST be durably recorded in B's daemon_events!
    let b_takeover_events = daemon_b.runtime.store().all_events_after(head_a, 100).unwrap();
    assert!(
        b_takeover_events.iter().any(|e| matches!(
            e.event,
            DaemonEvent::LeaseChanged { ref lease_id, ref state, .. }
            if lease_id == "lease-fa-1" && state == "released"
        )),
        "C6: B's takeover must durably persist LeaseChanged(released) to daemon_events"
    );

    // Restart Node A -> A must rejoin B as Follower, replicate takeover events, and stay Healthy (zero divergence freeze!).
    let daemon_a2 = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-fa-a",
        port_a,
        vec![addr_b.clone()],
        token,
    ))
    .await
    .expect("restart A");
    let client_a2 = DaemonClient::unix(daemon_a2.socket_path.as_ref().unwrap());
    assert!(
        wait_for_follower_of(&client_a2, "node-fa-b", Duration::from_secs(6)).await,
        "restarted node A must follow new leader B"
    );

    let b_head_seq = daemon_b.runtime.head_cursor().seq;
    let mut converged = false;
    for _ in 0..80 {
        if daemon_a2.runtime.head_cursor().seq >= b_head_seq
            && daemon_a2
                .runtime
                .registry()
                .list_active_leases(&pid)
                .await
                .unwrap_or_default()
                .is_empty()
            && daemon_a2.runtime.leadership().cluster_health() == ClusterHealthState::Healthy
        {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged,
        "C6: restarted node A must replicate B's takeover events cleanly without Reconciling divergence; health={:?} a_seq={} b_seq={}",
        daemon_a2.runtime.leadership().cluster_health(),
        daemon_a2.runtime.head_cursor().seq,
        b_head_seq
    );

    daemon_a2.shutdown().await;
    daemon_b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn c8_leader_restart_grace_window_preserves_live_worker_only_peer_lease_and_releases_dead_peer() {
    let dir_leader = temp_dir("c8-leader");
    let dir_worker = temp_dir("c8-worker");
    let port_leader = free_port();
    let port_worker = free_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let _addr_worker = format!("http://127.0.0.1:{port_worker}");
    let token = "phase2-c8-secret";

    // Single-voting-node Leader (static_peers = [], just like prod `ubuntu-wsl` + dynamic `archlinux` worker!).
    let mk_leader_cfg = |grace: Duration| {
        let mut cfg = cluster_cfg(
            dir_leader.clone(),
            "node-c8-leader",
            port_leader,
            Vec::new(),
            token,
        );
        cfg.remote_lease_startup_grace = grace;
        cfg
    };

    let daemon_leader = DaemonServer::start(mk_leader_cfg(Duration::from_secs(4)))
        .await
        .expect("start leader");

    let mut cfg_worker = cluster_cfg(
        dir_worker.clone(),
        "node-c8-worker",
        port_worker,
        vec![addr_leader.clone()],
        token,
    );
    cfg_worker.worker_only = true;
    let daemon_worker = DaemonServer::start(cfg_worker).await.expect("start worker");

    // Register a simulated busy Codex adapter on the `--worker-only` peer!
    let pid = ProjectId::new("c8-app");
    let sim_adapter = Arc::new(SimulatedBusyAdapter::new("node-c8-worker", HarnessKind::Codex));
    sim_adapter.set_busy(pid.clone(), "thr-c8-live");
    daemon_worker
        .runtime
        .workers()
        .register(sim_adapter.clone())
        .await;

    // Wait for dynamic worker-only peer to announce to Leader & persist its endpoint!
    let mut announced = false;
    for _ in 0..80 {
        if daemon_leader
            .runtime
            .leadership()
            .peers_snapshot()
            .iter()
            .any(|p| p.node_id.as_str() == "node-c8-worker" && p.online)
        {
            announced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(announced, "worker-only peer must announce to Leader");
    assert!(
        daemon_leader
            .runtime
            .persisted_peer_endpoints()
            .contains_key("node-c8-worker"),
        "C8: Leader must durably persist dynamically announced peer endpoint"
    );

    // Create project, Active work item, and Active lease owned by `node-c8-worker`.
    daemon_leader
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "C8 App"))
        .await
        .unwrap();
    let wi = daemon_leader
        .runtime
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Remote build", "Run on arch worker").with_priority(10),
        )
        .await
        .unwrap();
    let mut act_wi = wi.clone();
    act_wi.status = anvil_projects::WorkItemStatus::Active;
    act_wi.assigned_machine = Some("node-c8-worker".into());
    daemon_leader
        .runtime
        .registry()
        .store()
        .upsert_work_item(&act_wi)
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-c8-remote",
        pid.clone(),
        "thr-c8-live",
        WorkerId::new("node-c8-worker"),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    daemon_leader
        .runtime
        .registry()
        .upsert_lease(lease)
        .await
        .unwrap();
    daemon_leader.runtime.flush_project_events().await;

    // 1. Restart Leader while `--worker-only` peer stays alive & running!
    daemon_leader.shutdown().await;
    let daemon_leader2 = DaemonServer::start(mk_leader_cfg(Duration::from_secs(4)))
        .await
        .expect("restart leader");

    // Wait for deferred startup remote reconciliation to finish adopting `node-c8-worker`!
    let mut adopted = false;
    for _ in 0..80 {
        if daemon_leader2
            .runtime
            .deferred_startup_remote_owners()
            .await
            .is_empty()
            && daemon_leader2
                .runtime
                .leadership()
                .peers_snapshot()
                .iter()
                .any(|p| p.node_id.as_str() == "node-c8-worker" && p.online)
        {
            adopted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        adopted,
        "C8: Leader restart must reconnect persisted/announcing worker-only peer and complete grace reconciliation"
    );

    let leases_after = daemon_leader2
        .runtime
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap();
    assert_eq!(
        leases_after.len(),
        1,
        "C8: live worker-only peer's open lease MUST be preserved across Leader restart"
    );
    assert_eq!(leases_after[0].lease_id, "lease-c8-remote");
    assert_eq!(leases_after[0].state, LeaseState::Active);
    let wi_after = daemon_leader2
        .runtime
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        wi_after.status,
        anvil_projects::WorkItemStatus::Active,
        "C8: work item owned by surviving live worker-only peer must NOT be re-queued"
    );

    // 2. Now shut down the worker-only peer AND restart Leader with a short grace window (500ms):
    //    once grace elapses with worker genuinely offline, the dead remote lease MUST be released!
    daemon_worker.shutdown().await;
    daemon_leader2.shutdown().await;

    let daemon_leader3 = DaemonServer::start(mk_leader_cfg(Duration::from_millis(500)))
        .await
        .expect("restart leader with dead worker");
    let mut released_after_grace = false;
    for _ in 0..80 {
        if daemon_leader3
            .runtime
            .deferred_startup_remote_owners()
            .await
            .is_empty()
            && !daemon_leader3.runtime.leadership().is_reconciling_takeover()
            && daemon_leader3
                .runtime
                .registry()
                .list_active_leases(&pid)
                .await
                .unwrap_or_default()
                .is_empty()
        {
            released_after_grace = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        released_after_grace,
        "C8: genuinely offline remote worker lease must be released once startup grace elapses"
    );
    let wi_requeued = daemon_leader3
        .runtime
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wi_requeued.status, anvil_projects::WorkItemStatus::Queued);

    daemon_leader3.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_worker);
}

#[tokio::test]
async fn h6_idempotency_replicates_across_failover_and_m1_revocation_blocks_on_new_leader() {
    let dir_a = temp_dir("h6-failover-a");
    let dir_b = temp_dir("h6-failover-b");
    let port_a = free_port();
    let port_b = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = "phase2-h6-secret";

    let daemon_a = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-h6-a",
        port_a,
        vec![addr_b.clone()],
        token,
    ))
    .await
    .expect("start A");
    let client_a = DaemonClient::unix(daemon_a.socket_path.as_ref().unwrap());
    assert!(wait_for_leader(&client_a, Duration::from_secs(5)).await);

    let daemon_b = DaemonServer::start(cluster_cfg(
        dir_b.clone(),
        "node-h6-b",
        port_b,
        vec![addr_a.clone()],
        token,
    ))
    .await
    .expect("start B");
    let client_b = DaemonClient::unix(daemon_b.socket_path.as_ref().unwrap());
    assert!(wait_for_follower_of(&client_b, "node-h6-a", Duration::from_secs(5)).await);

    // Pair a device on Leader A and mirror its credentials on Follower B so we prove
    // cluster-wide `DeviceRevoked` replication invalidates it on Follower B across failover.
    let pair = daemon_a
        .runtime
        .store()
        .create_pairing_code("ipad".into(), ClientSurface::Mobile, 300, None)
        .unwrap();
    let claimed = daemon_a
        .runtime
        .store()
        .claim_pairing_code(&pair.code, None, None)
        .unwrap();
    daemon_b
        .runtime
        .store()
        .upsert_paired_device_for_replication(&claimed.device, &claimed.token)
        .unwrap();
    assert!(
        daemon_b
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .is_some(),
        "follower B should initially accept the paired device before revocation"
    );

    // Register project + execute idempotent EnqueueWork on Leader A.
    let pid = ProjectId::new("idem-failover-app");
    daemon_a
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "Idem Failover App"))
        .await
        .unwrap();
    daemon_a.runtime.flush_project_events().await;

    let admin = AuthScope::full_admin();
    let enqueue_frame = ClientRequestFrame {
        request_id: "r-h6-enqueue".into(),
        idempotency_key: Some("enqueue-work-key-77".into()),
        request: ClientRequest::EnqueueWork {
            project_id: pid.to_string(),
            title: "Idempotent failover item".into(),
            prompt: "Must enqueue once across failover".into(),
            priority: 8,
        },
    };
    let created = daemon_a
        .runtime
        .execute_request_with_scopes(enqueue_frame.clone(), &admin, None)
        .await;
    assert!(matches!(created, DaemonWireFrame::Response { ok: true, .. }));

    // Revoke the paired device on Leader A.
    let rev = daemon_a
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "r-m1-rev".into(),
                idempotency_key: None,
                request: ClientRequest::RevokeDevice {
                    device_id: claimed.device.device_id.clone(),
                },
            },
            &admin,
            None,
        )
        .await;
    assert!(matches!(rev, DaemonWireFrame::Response { ok: true, .. }));

    // Wait for Follower B to replicate both IdempotencyRecorded and DeviceRevoked!
    let target_seq = daemon_a.runtime.head_cursor().seq;
    let mut synced = false;
    for _ in 0..80 {
        if daemon_b.runtime.head_cursor().seq >= target_seq {
            synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(synced, "follower B must replicate up to seq {target_seq}");

    // Fail over to B!
    daemon_a.shutdown().await;
    assert!(
        wait_for_leader(&client_b, Duration::from_secs(6)).await,
        "node B must promote to Leader"
    );

    // Replay the exact same EnqueueWork idempotency key on new Leader B -> must return cached Ok
    // response and NOT create a duplicate work item!
    let replayed = daemon_b
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "r-h6-replay".into(),
                ..enqueue_frame
            },
            &admin,
            None,
        )
        .await;
    assert!(
        matches!(replayed, DaemonWireFrame::Response { ok: true, ref request_id, .. } if request_id == "r-h6-replay"),
        "H6: post-failover retry with replicated idempotency key must succeed with cached response; got {replayed:?}"
    );
    assert_eq!(
        daemon_b
            .runtime
            .registry()
            .store()
            .list_work_items(&pid)
            .await
            .unwrap()
            .len(),
        1,
        "H6: post-failover idempotent replay must not create a duplicate work item"
    );

    // Revoked device bearer token MUST be rejected by new Leader B!
    assert!(
        daemon_b
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .is_none(),
        "M1: revoked device token must remain rejected after failover to new Leader B"
    );

    // Verify via HTTP RPC with bearer token -> 401 Unauthorized!
    let http = reqwest::Client::new();
    let rpc_resp = http
        .post(format!("{addr_b}/v1/rpc"))
        .header("authorization", format!("Bearer {}", claimed.token))
        .json(&ClientRequestFrame {
            request_id: "r-rev-check".into(),
            idempotency_key: None,
            request: ClientRequest::ListProjects,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rpc_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    daemon_b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}
