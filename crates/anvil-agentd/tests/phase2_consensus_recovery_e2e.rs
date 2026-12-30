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

#[tokio::test]
async fn phase_b_c1_m1_non_voting_stale_heartbeat_fencing_and_ops_ws_cancel_on_leader_change() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let tok = format!("tok-phaseb-c1-m1-{}", Uuid::new_v4().simple());
    let dir_worker = temp_dir("phaseb-c1-m1-worker");
    let port_worker = free_port();
    let addr_worker = format!("http://127.0.0.1:{port_worker}");

    let mut cfg = cluster_cfg(
        dir_worker.clone(),
        "node-worker-c1",
        port_worker,
        vec!["http://127.0.0.1:49991".into()],
        &tok,
    );
    cfg.worker_only = true;
    let daemon = DaemonServer::start(cfg).await.unwrap();

    // 1. Sync non-voting worker to Leader A at term 5 via `/v1/peer/heartbeat`.
    let http = reqwest::Client::new();
    let mk_hb = |term: u64, lid: &str, addr: &str| anvil_protocol::PeerHeartbeatRequest {
        term,
        leader_id: anvil_protocol::NodeId::new(lid),
        leader_label: lid.into(),
        leader_addr: addr.into(),
        head_cursor: anvil_protocol::EventCursor::new(term, 1),
        known_peers: Vec::new(),
        leader_harnesses: Vec::new(),
        mesh_provider: None,
        leader_platform: anvil_protocol::NodePlatform::default(),
        state_epoch: 0,
        quorum_size: 1,
        lease_duration_ms: 4_000,
        leader_build: None,
        staged_releases: Vec::new(),
        auto_update_enabled: None,
    };

    let hb_a: anvil_protocol::PeerHeartbeatResponse = http
        .post(format!("{addr_worker}/v1/peer/heartbeat"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .json(&mk_hb(5, "node-leader-a", "http://127.0.0.1:49991"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hb_a.accepted);
    assert_eq!(daemon.runtime.leadership().current_term(), 5);

    // 2. C1: Stale Leader B sends lower-term (term 3) heartbeat -> MUST BE REJECTED!
    let hb_stale: anvil_protocol::PeerHeartbeatResponse = http
        .post(format!("{addr_worker}/v1/peer/heartbeat"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .json(&mk_hb(3, "node-leader-stale", "http://127.0.0.1:49992"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !hb_stale.accepted,
        "C1: non-voting worker must reject lower-term heartbeat"
    );
    assert_eq!(daemon.runtime.leadership().current_term(), 5);

    // 3. M1: `TakeDeltaSinceLastCheck` is mutating and fenced! Stale Leader B rejected with 409,
    //    current Leader A at term 5 passes fencing (200 OK).
    let delta_req = PeerWorkerRpcRequest::TakeDeltaSinceLastCheck {
        harness: HarnessKind::Codex,
        project_id: ProjectId::new("proj-m1"),
    };
    assert!(
        delta_req.is_mutating_exec(),
        "M1: TakeDeltaSinceLastCheck must be classified as mutating exec"
    );
    let stale_delta_resp = http
        .post(format!("{addr_worker}/v1/peer/worker/rpc"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .header(LEADER_TERM_HEADER, "3")
        .header(LEADER_ID_HEADER, "node-leader-stale")
        .json(&delta_req)
        .send()
        .await
        .unwrap();
    assert_eq!(
        stale_delta_resp.status(),
        reqwest::StatusCode::CONFLICT,
        "M1/C1: stale leader must be fenced on TakeDeltaSinceLastCheck"
    );
    let ok_delta_resp = http
        .post(format!("{addr_worker}/v1/peer/worker/rpc"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .header(LEADER_TERM_HEADER, "5")
        .header(LEADER_ID_HEADER, "node-leader-a")
        .json(&delta_req)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_delta_resp.status(), reqwest::StatusCode::OK);

    // 4. M1: `/v1/peer/ops/ws` re-verifies fencing on `Start` after upgrade!
    let ws_url = format!("ws://127.0.0.1:{port_worker}/v1/peer/ops/ws");
    let mut ws_req = ws_url.as_str().into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert(CLUSTER_TOKEN_HEADER, tok.parse().unwrap());
    ws_req
        .headers_mut()
        .insert(LEADER_TERM_HEADER, "5".parse().unwrap());
    ws_req
        .headers_mut()
        .insert(LEADER_ID_HEADER, "node-leader-a".parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("upgrade ops ws with valid leader term 5");

    // Advance worker to Leader C at term 6 AFTER upgrade but BEFORE `Start` frame arrives!
    let hb_c: anvil_protocol::PeerHeartbeatResponse = http
        .post(format!("{addr_worker}/v1/peer/heartbeat"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .json(&mk_hb(6, "node-leader-c", "http://127.0.0.1:49993"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hb_c.accepted);

    let start_frame = anvil_protocol::PeerOpsWsClientFrame::Start {
        request: anvil_protocol::OpsCodeExecRequest {
            exec_id: "ops-m1-stale-start".into(),
            language: anvil_protocol::OpsCodeLanguage::Bash,
            code: "echo should-not-run".into(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(5),
            target_node: Some("node-worker-c1".into()),
            principal: anvil_protocol::OpsCallerPrincipal::default(),
        },
    };
    ws_stream
        .send(WsMsg::Text(serde_json::to_string(&start_frame).unwrap().into()))
        .await
        .unwrap();
    let first_msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .expect("ops ws error frame timeout")
        .expect("ws frame")
        .expect("ws ok");
    let txt = first_msg.into_text().unwrap();
    let parsed: anvil_protocol::PeerOpsWsServerFrame = serde_json::from_str(&txt).unwrap();
    assert!(
        matches!(parsed, anvil_protocol::PeerOpsWsServerFrame::Error { ref message, .. } if message.contains("fenced")),
        "M1: ops ws must reject Start after leader/term changed post-upgrade, got {parsed:?}"
    );

    // 5. M1: An already-running `/v1/peer/ops/ws` script is cancelled immediately on leader/term change!
    let mut ws_req2 = ws_url.as_str().into_client_request().unwrap();
    ws_req2
        .headers_mut()
        .insert(CLUSTER_TOKEN_HEADER, tok.parse().unwrap());
    ws_req2
        .headers_mut()
        .insert(LEADER_TERM_HEADER, "6".parse().unwrap());
    ws_req2
        .headers_mut()
        .insert(LEADER_ID_HEADER, "node-leader-c".parse().unwrap());
    let (mut ws_stream2, _) = tokio_tungstenite::connect_async(ws_req2)
        .await
        .expect("upgrade ops ws with leader C term 6");
    let long_start = anvil_protocol::PeerOpsWsClientFrame::Start {
        request: anvil_protocol::OpsCodeExecRequest {
            exec_id: "ops-m1-running-cancel".into(),
            language: anvil_protocol::OpsCodeLanguage::Bash,
            code: "sleep 30".into(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(30),
            target_node: Some("node-worker-c1".into()),
            principal: anvil_protocol::OpsCallerPrincipal::default(),
        },
    };
    ws_stream2
        .send(WsMsg::Text(serde_json::to_string(&long_start).unwrap().into()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Leader D takes over at term 7 while `sleep 30` is running!
    let hb_d: anvil_protocol::PeerHeartbeatResponse = http
        .post(format!("{addr_worker}/v1/peer/heartbeat"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .json(&mk_hb(7, "node-leader-d", "http://127.0.0.1:49994"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hb_d.accepted);

    let mut saw_fenced_cancel = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), ws_stream2.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) => {
                if let Ok(anvil_protocol::PeerOpsWsServerFrame::Error { message, .. }) =
                    serde_json::from_str(&txt)
                    && message.contains("cancelled running remote ops script")
                {
                    saw_fenced_cancel = true;
                    break;
                }
            }
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) => break,
            _ => {}
        }
    }
    assert!(
        saw_fenced_cancel,
        "M1: running /v1/peer/ops/ws script must be cancelled upon leader/term change"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_worker);
}

#[tokio::test]
async fn phase_b_h2_same_node_dual_leader_term_bump_skips_destructive_reconcile() {
    let tok = format!("tok-phaseb-h2-bump-{}", Uuid::new_v4().simple());
    let dir_a = temp_dir("phaseb-h2-leader");
    let port_a = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");

    let cfg_a = cluster_cfg(dir_a.clone(), "node-h2-leader", port_a, Vec::new(), &tok);
    let daemon_a = DaemonServer::start(cfg_a).await.unwrap();
    assert!(daemon_a.runtime.leadership().is_leader());

    // Seed a project + active lease with NO live worker process — if destructive takeover
    // reconciliation ran on a same-node dual-leader term bump, this active lease would be released!
    let pid = ProjectId::new("h2-bump-proj");
    daemon_a
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "H2 Bump Proj"))
        .await
        .unwrap();
    let wi = daemon_a
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("In-flight task", "Keep active"))
        .await
        .unwrap();
    daemon_a
        .runtime
        .registry()
        .sync_work_status(&pid, &wi.id, anvil_projects::WorkItemStatus::Active, None)
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-h2-keep",
        pid.clone(),
        "thr-h2-keep",
        WorkerId::local(),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    daemon_a
        .runtime
        .registry()
        .upsert_lease(lease)
        .await
        .unwrap();
    daemon_a.runtime.flush_project_events().await;

    let before_term = daemon_a.runtime.leadership().current_term();
    let my_seq = daemon_a.runtime.head_cursor().seq;
    assert!(my_seq > 0);

    // Stale partitioned peer claims leadership at `before_term + 1` with strictly older cursor `(0, 0)`!
    // In 2-node Availability mode, node-h2-leader MUST stay Leader and bump its term to `before_term + 2`
    // WITHOUT triggering destructive takeover reconciliation that would release `lease-h2-keep`.
    let http = reqwest::Client::new();
    let hb_resp: anvil_protocol::PeerHeartbeatResponse = http
        .post(format!("{addr_a}/v1/peer/heartbeat"))
        .header(CLUSTER_TOKEN_HEADER, &tok)
        .json(&anvil_protocol::PeerHeartbeatRequest {
            term: before_term + 1,
            leader_id: anvil_protocol::NodeId::new("node-stale-partitioned"),
            leader_label: "stale-peer".into(),
            leader_addr: "http://127.0.0.1:49995".into(),
            head_cursor: anvil_protocol::EventCursor::new(0, 0),
            known_peers: Vec::new(),
            leader_harnesses: Vec::new(),
            mesh_provider: None,
            leader_platform: anvil_protocol::NodePlatform::default(),
            state_epoch: 0,
            quorum_size: 1,
            lease_duration_ms: 4_000,
            leader_build: None,
            staged_releases: Vec::new(),
            auto_update_enabled: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(!hb_resp.accepted);
    assert!(daemon_a.runtime.leadership().is_leader());
    assert_eq!(daemon_a.runtime.leadership().current_term(), before_term + 2);

    let active_leases = daemon_a
        .runtime
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap();
    assert_eq!(
        active_leases.len(),
        1,
        "H2: same-node dual-leader term bump must NOT destructively release active leases"
    );
    assert_eq!(active_leases[0].lease_id, "lease-h2-keep");

    daemon_a.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
}

#[tokio::test]
async fn m11_peer_worker_rpc_unifies_worker_drain_gate_and_exempts_cooperative_steer() {
    let dir_a = temp_dir("m11-drain-worker");
    let port_a = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let tok = "phase-c-m11-token";

    let daemon_a = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-m11-worker",
        port_a,
        Vec::new(),
        tok,
    ))
    .await
    .expect("start daemon");

    let term = daemon_a.runtime.leadership().current_term();
    let leader_id = daemon_a.runtime.identity().node_id.to_string();
    let http = reqwest::Client::new();

    // Arm the local WorkerRegistry self-update drain gate (`workers().enter_draining_for_update()`),
    // WITHOUT setting `updater().draining` — unified M11 check MUST block new Prompt dispatches!
    let drain_guard = daemon_a.runtime.workers().enter_draining_for_update();

    let prompt_req = anvil_agentd::remote_worker::PeerWorkerRpcRequest::Dispatch {
        project_id: ProjectId::new("m11-proj"),
        harness: HarnessKind::Codex,
        mode: anvil_workers::DispatchMode::Prompt,
        message: "start new work".into(),
    };
    let resp_prompt = http
        .post(format!("{addr_a}/v1/peer/worker/rpc"))
        .header(CLUSTER_TOKEN_HEADER, tok)
        .header(LEADER_TERM_HEADER, term.to_string())
        .header(LEADER_ID_HEADER, &leader_id)
        .json(&prompt_req)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp_prompt.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE,
        "M11: peer_worker_rpc must block Prompt dispatch when WorkerRegistry is draining"
    );

    // Cooperative `DispatchMode::Steer` stopping-point notices MUST be exempted (never 503!).
    let steer_req = anvil_agentd::remote_worker::PeerWorkerRpcRequest::Dispatch {
        project_id: ProjectId::new("m11-proj"),
        harness: HarnessKind::Codex,
        mode: anvil_workers::DispatchMode::Steer,
        message: "Please reach a clean stopping point for update".into(),
    };
    let resp_steer = http
        .post(format!("{addr_a}/v1/peer/worker/rpc"))
        .header(CLUSTER_TOKEN_HEADER, tok)
        .header(LEADER_TERM_HEADER, term.to_string())
        .header(LEADER_ID_HEADER, &leader_id)
        .json(&steer_req)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp_steer.status(),
        reqwest::StatusCode::OK,
        "M11: cooperative DispatchMode::Steer must NOT be blocked by drain gate"
    );

    drop(drain_guard);
    daemon_a.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
}

#[tokio::test]
async fn wi68_t08_disconnected_busy_remote_worker_during_pause_all_fences_lease_until_confirmed() {
    let dir_leader = temp_dir("t08-leader");
    let dir_worker = temp_dir("t08-worker");
    let port_leader = free_port();
    let port_worker = free_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let token = "phase2-wi68-t08-secret";

    let mut cfg_leader = cluster_cfg(
        dir_leader.clone(),
        "node-t08-leader",
        port_leader,
        Vec::new(),
        token,
    );
    cfg_leader.remote_lease_startup_grace = Duration::from_secs(4);
    let daemon_leader = DaemonServer::start(cfg_leader)
        .await
        .expect("start leader");

    let mut cfg_worker = cluster_cfg(
        dir_worker.clone(),
        "node-t08-worker",
        port_worker,
        vec![addr_leader.clone()],
        token,
    );
    cfg_worker.worker_only = true;
    let daemon_worker = DaemonServer::start(cfg_worker.clone())
        .await
        .expect("start remote worker");

    let pid = ProjectId::new("t08-remote-app");
    let sim_adapter = Arc::new(SimulatedBusyAdapter::new("node-t08-worker", HarnessKind::Codex));
    sim_adapter.set_busy(pid.clone(), "thr-t08-remote");
    daemon_worker
        .runtime
        .workers()
        .register(sim_adapter.clone())
        .await;

    // Wait for remote worker to announce online & register its remote adapters on Leader.
    let mut connected = false;
    for _ in 0..80 {
        if daemon_leader
            .runtime
            .leadership()
            .peers_snapshot()
            .iter()
            .any(|p| p.node_id.as_str() == "node-t08-worker" && p.online)
            && daemon_leader
                .runtime
                .workers()
                .has_adapter(&WorkerId::new("node-t08-worker"), HarnessKind::Codex)
                .await
        {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(connected, "T08: remote worker must connect and register Codex adapter on leader");

    // Seed project, Active work item, and Active ReadWrite lease owned by `node-t08-worker`.
    daemon_leader
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "T08 Remote App"))
        .await
        .unwrap();
    let wi = daemon_leader
        .runtime
        .registry()
        .enqueue(
            &pid,
            NewWorkItem::new("Remote build task", "Must not be double-dispatched").with_priority(10),
        )
        .await
        .unwrap();
    let mut act_wi = wi.clone();
    act_wi.status = anvil_projects::WorkItemStatus::Active;
    act_wi.assigned_machine = Some("node-t08-worker".into());
    daemon_leader
        .runtime
        .registry()
        .store()
        .upsert_work_item(&act_wi)
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-t08-remote",
        pid.clone(),
        "thr-t08-remote",
        WorkerId::new("node-t08-worker"),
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

    // 1. Disconnect the busy remote worker abruptly (leader cannot reach it to confirm stop)!
    drop(daemon_worker);

    // 2. Invoke Pause All with abort_active=true on Leader.
    let pause_res = daemon_leader
        .runtime
        .pause_all(
            Some("T08 disconnected worker pause".into()),
            Some("operator".into()),
            true,
        )
        .await
        .expect("pause_all should complete while fencing unconfirmed remote lease");

    assert!(
        pause_res.active_builders_abort_attempted == 1,
        "T08: Pause All must report attempted cancellation"
    );
    assert_eq!(
        pause_res.active_builders_abort_confirmed, 0,
        "T08: disconnected remote worker MUST NOT be counted as confirmed cancelled"
    );
    assert_eq!(pause_res.active_builders_aborted, 0);
    assert_eq!(
        pause_res.leases_fenced, 1,
        "T08: unconfirmed remote lease MUST be retained as Fenced"
    );
    assert_eq!(
        pause_res.leases_released, 0,
        "T08: unconfirmed remote lease MUST NOT be released"
    );
    assert_eq!(
        pause_res.work_items_requeued, 0,
        "T08: work item MUST NOT be requeued while remote worker termination is unconfirmed"
    );
    assert!(
        pause_res.termination_errors.len() == 1,
        "T08: Pause All must surface explicit termination error"
    );

    let active_leases = daemon_leader
        .runtime
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap();
    assert_eq!(active_leases.len(), 1);
    assert_eq!(active_leases[0].lease_id, "lease-t08-remote");
    assert_eq!(active_leases[0].state, LeaseState::Fenced);

    let wi_still_active = daemon_leader
        .runtime
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        wi_still_active.status,
        anvil_projects::WorkItemStatus::Active,
        "T08: work item must remain Active under fenced lease"
    );

    // History retention must never prune an unconfirmed owner, even past the cutoff.
    daemon_leader.runtime.registry().store()
        .prune_closed_leases(chrono::Utc::now() + chrono::Duration::days(1), 1)
        .await.unwrap();
    assert_eq!(daemon_leader.runtime.registry().list_active_leases(&pid).await.unwrap(), active_leases);


    // 3. Reassignment / duplicate ReadWrite lease claiming `wi.id` MUST be rejected!
    let reassignment_lease = StackLease::new(
        "lease-t08-reassign",
        pid.clone(),
        "thr-t08-local",
        WorkerId::new("node-t08-leader"),
        HarnessKind::Codex,
        2,
        vec![wi.id.clone()],
    );
    assert!(
        daemon_leader
            .runtime
            .registry()
            .upsert_lease(reassignment_lease)
            .await
            .is_err(),
        "T08: work cannot be reassigned to another worker while fenced lease is open"
    );

    // A delayed startup acknowledgement, generic release, or read-only reassignment must
    // not be able to clear the same fence.
    let reg = daemon_leader.runtime.registry();
    assert!(reg.sync_work_status(&pid, &wi.id, anvil_projects::WorkItemStatus::Queued, None)
        .await.is_err(), "a brokered status update cannot requeue a fenced claim");
    let mut stale = active_leases[0].clone();
    for state in [LeaseState::Active, LeaseState::Released] {
        stale.state = state;
        assert!(reg.upsert_lease(stale.clone()).await.is_err());
    }
    stale.state = LeaseState::Active;
    stale.lease_id = "lease-t08-read-only".into();
    stale.worker_id = WorkerId::local();
    stale.access = anvil_projects::LeaseAccess::ReadOnly;
    assert!(reg.upsert_lease(stale).await.is_err());

    // 4. Reconnect remote worker (restarted cleanly with NO running process on `t08-remote-app`),
    //    wait for peer mesh to mark it online AND for worker2 to follow leader (so leader fencing
    //    accepts the ShutdownProject RPC), then re-run Pause All to confirm termination!
    let daemon_worker2 = DaemonServer::start(cfg_worker)
        .await
        .expect("restart remote worker cleanly");
    let client_worker2 = DaemonClient::unix(daemon_worker2.socket_path.as_ref().unwrap());
    assert!(
        wait_for_follower_of(&client_worker2, "node-t08-leader", Duration::from_secs(6)).await,
        "T08: restarted remote worker must follow leader before fenced cleanup RPC"
    );

    let mut reconnected = false;
    for _ in 0..80 {
        if daemon_leader
            .runtime
            .leadership()
            .peers_snapshot()
            .iter()
            .any(|p| p.node_id.as_str() == "node-t08-worker" && p.online)
        {
            reconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reconnected, "T08: restarted remote worker must reconnect to leader");

    let pause_confirmed = daemon_leader
        .runtime
        .pause_all(
            Some("T08 confirm after reconnect".into()),
            Some("operator".into()),
            true,
        )
        .await
        .expect("retry pause_all after reconnect");
    assert!(
        pause_confirmed.active_builders_abort_confirmed >= 1,
        "T08: reconnected worker must now positively confirm termination; res={pause_confirmed:?}"
    );
    assert_eq!(pause_confirmed.leases_fenced, 0);
    assert_eq!(pause_confirmed.leases_released, 1);
    assert_eq!(pause_confirmed.work_items_requeued, 1);
    assert!(
        daemon_leader
            .runtime
            .registry()
            .list_active_leases(&pid)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        daemon_leader
            .runtime
            .registry()
            .get_work_item(&pid, &wi.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        anvil_projects::WorkItemStatus::Queued,
        "T08: work item may be requeued ONLY after termination is confirmed and lease durably released"
    );

    daemon_worker2.shutdown().await;
    daemon_leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_worker);
}

#[tokio::test]
async fn wi68_m2_peer_http_drain_blocks_specialist_consult_thread_agy_steer_and_ops_ws() {
    let dir_a = temp_dir("m2-peer-http");
    let port_a = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let tok = "wi68-m2-peer-token";

    let daemon_a = DaemonServer::start(cluster_cfg(
        dir_a.clone(),
        "node-m2-peer",
        port_a,
        Vec::new(),
        tok,
    ))
    .await
    .expect("start daemon");

    let term = daemon_a.runtime.leadership().current_term();
    let leader_id = daemon_a.runtime.identity().node_id.to_string();
    let http = reqwest::Client::new();

    let drain_guard = daemon_a.runtime.workers().enter_draining_for_update();

    let blocked_rpcs = vec![
        PeerWorkerRpcRequest::ConsultSideThread {
            harness: HarnessKind::Codex,
            binding: WorkspaceBinding::local(dir_a.to_string_lossy().to_string()),
            model: "gpt-5".into(),
            question: "check".into(),
        },
        PeerWorkerRpcRequest::RunEphemeralSpecialist {
            harness: HarnessKind::Codex,
            binding: WorkspaceBinding::local(dir_a.to_string_lossy().to_string()),
            spec: anvil_workers::EphemeralHarnessRunSpec {
                model: "gpt-5".into(),
                prompt: "audit".into(),
                allow_web_research: false,
                allow_browseros: false,
                allow_shell: false,
                timeout_secs: 30,
            },
        },
        PeerWorkerRpcRequest::EnsureManagedThread {
            harness: HarnessKind::Codex,
            project_id: ProjectId::new("m2-peer-proj"),
            binding: WorkspaceBinding::local(dir_a.to_string_lossy().to_string()),
            model: "gpt-5".into(),
            launch_scope: None,
        },
        PeerWorkerRpcRequest::Dispatch {
            harness: HarnessKind::Agy,
            project_id: ProjectId::new("m2-peer-proj"),
            mode: DispatchMode::Steer,
            message: "agy steer queues turn so must be blocked during drain".into(),
        },
    ];

    for rpc in blocked_rpcs {
        let resp = http
            .post(format!("{addr_a}/v1/peer/worker/rpc"))
            .header(CLUSTER_TOKEN_HEADER, tok)
            .header(LEADER_TERM_HEADER, term.to_string())
            .header(LEADER_ID_HEADER, &leader_id)
            .json(&rpc)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "M2: peer_worker_rpc must return 503 during drain for {rpc:?}"
        );
    }

    // `/v1/peer/ops/ws` MUST also reject new remote ops WebSocket upgrades with 503 during drain!
    let mut ws_req = format!("ws://127.0.0.1:{port_a}/v1/peer/ops/ws")
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert(CLUSTER_TOKEN_HEADER, tok.parse().unwrap());
    ws_req
        .headers_mut()
        .insert(LEADER_TERM_HEADER, term.to_string().parse().unwrap());
    ws_req
        .headers_mut()
        .insert(LEADER_ID_HEADER, leader_id.parse().unwrap());
    match tokio_tungstenite::connect_async(ws_req).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(
                resp.status(),
                reqwest::StatusCode::SERVICE_UNAVAILABLE,
                "M2: /v1/peer/ops/ws must reject with 503 during self-update drain"
            );
        }
        other => panic!("M2: expected HTTP 503 rejection on /v1/peer/ops/ws during drain, got {other:?}"),
    }

    drop(drain_guard);
    daemon_a.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
}

/// Use distinct databases for the two nodes. A shared DB would hide missing replication.
async fn spec_card_failover(snapshot: bool, postgres: Option<&str>) {
    use anvil_runtime::{
        AnvilRuntime, AnvilRuntimeConfig, list_open_product_spec_change_cards,
        resolve_product_spec_change, stage_product_spec_changes,
    };
    use serde_json::json;
    let dir = temp_dir("spec-cards");
    let mut configs = Vec::new();
    let mut schemas = Vec::new();
    let mut client = None;
    if let Some(url) = postgres {
        let (c, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move { conn.await.unwrap() });
        client = Some(c);
    }
    for node in ["leader", "follower"] {
        let database_url = if let (Some(url), Some(c)) = (postgres, client.as_ref()) {
            let schema = format!("spec_{}", Uuid::new_v4().simple());
            c.batch_execute(&format!("CREATE SCHEMA {schema}"))
                .await
                .unwrap();
            let dsn = if url.starts_with("postgres://") || url.starts_with("postgresql://") {
                let sep = if url.contains('?') { '&' } else { '?' };
                format!("{url}{sep}options=-csearch_path%3D{schema}")
            } else {
                format!("{url} options='-csearch_path={schema}'")
            };
            schemas.push(schema);
            Some(dsn)
        } else {
            None
        };
        configs.push(AnvilRuntimeConfig {
            data_dir: Some(dir.join(node)),
            node_id: Some(format!("card-{node}")),
            database_url,
            static_peers: if node == "follower" {
                vec!["http://127.0.0.1:1".into()]
            } else {
                vec![]
            },
            enable_live_llm: false,
            ..Default::default()
        });
    }
    let leader = AnvilRuntime::start(configs[0].clone()).await.unwrap();
    let follower = AnvilRuntime::start(configs[1].clone()).await.unwrap();
    let pid = ProjectId::new("card-app");
    leader
        .registry()
        .register_project(Project::new(pid.clone(), "Card App"))
        .await
        .unwrap();
    leader.flush_project_events().await;
    if !snapshot {
        // Establish the follower's baseline before the proposals exist.
        follower
            .apply_snapshot_with_options(leader.export_snapshot().await.unwrap(), true)
            .await
            .unwrap();
    }
    let since = leader.head_cursor().seq;
    let changes = ["Alpha", "Beta", "Gamma"]
        .into_iter()
        .map(|name| {
            serde_json::from_value(json!({
                "title": name, "mode": "append_section", "section_heading": "## Changes",
                "proposed_markdown": format!("- Decision {name}"),
            }))
            .unwrap()
        })
        .collect();
    let staged = stage_product_spec_changes(&leader, "operator", &pid, changes)
        .await
        .unwrap();
    assert_eq!(staged.len(), 3);
    if snapshot {
        let snap = leader.export_snapshot().await.unwrap();
        assert_eq!(snap.question_prompts_json.len(), 3);
        follower
            .apply_snapshot_with_options(snap, true)
            .await
            .unwrap();
    } else {
        let events = leader.store().all_events_after(since, 100).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(&e.event, DaemonEvent::QuestionPromptUpdated { .. }))
                .count(),
            3
        );
        for event in events {
            follower.apply_replicated_event(event).await.unwrap();
        }
    }
    assert_eq!(
        list_open_product_spec_change_cards(&follower, pid.as_str())
            .unwrap()
            .len(),
        3
    );
    assert!(
        follower
            .store()
            .get_meta("product_spec:pending_amendments_json")
            .unwrap()
            .is_none()
    );
    leader.shutdown().await;
    drop(leader);
    let vote = follower
        .leadership()
        .begin_election(follower.head_cursor())
        .unwrap();
    follower
        .leadership()
        .complete_election(vote.term, 1, 0, vote.term)
        .unwrap();
    let decide = |i: usize| {
        serde_json::from_value(json!({
            "project_id": pid.as_str(), "prompt_id": staged[i].0.prompt_id, "action": "approve"
        }))
        .unwrap()
    };
    let approved = resolve_product_spec_change(&follower, decide(0), true)
        .await
        .unwrap();
    assert!(approved.applied && approved.spec.content.contains("Decision Alpha"));
    assert_eq!(approved.pending_changes.len(), 2);
    follower.shutdown().await;
    drop(follower);

    configs[1].static_peers.clear();
    let restarted = AnvilRuntime::start(configs[1].clone()).await.unwrap();
    assert_eq!(
        list_open_product_spec_change_cards(&restarted, pid.as_str())
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        resolve_product_spec_change(&restarted, decide(0), true).await,
        Err(anvil_runtime::RuntimeError::Conflict(_))
    ));
    for i in 1..3 {
        let result = resolve_product_spec_change(&restarted, decide(i), true)
            .await
            .unwrap();
        assert_eq!(result.pending_changes.len(), 2 - i);
        assert_eq!(result.spec.content.matches("Decision ").count(), i + 1);
        assert_eq!(result.spec.content.matches("Decision Alpha").count(), 1);
    }
    restarted.shutdown().await;
    drop(restarted);
    if let Some(c) = client {
        for schema in schemas {
            c.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
                .await
                .unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wi69_t05_t21_sqlite_spec_incremental_and_snapshot_failover() {
    for snapshot in [false, true] {
        spec_card_failover(snapshot, None).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wi69_t21_postgres_spec_incremental_and_snapshot_failover() {
    // Opt in explicitly with a test database. Never use the daemon's configured URL.
    let Ok(url) = std::env::var("ANVIL_TEST_PRODUCT_SPEC_POSTGRES_URL") else {
        eprintln!("set ANVIL_TEST_PRODUCT_SPEC_POSTGRES_URL to exercise isolated Postgres schemas");
        return;
    };
    for snapshot in [false, true] {
        spec_card_failover(snapshot, Some(&url)).await;
    }
}

#[tokio::test]
async fn wi90_snapshot_and_restart_probe_http_errors_stop_before_next_endpoint() {
    use anvil_runtime::{AnvilRuntime, AnvilRuntimeConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            log.lock().unwrap().push(
                String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap()
                    .to_string(),
            );
            sock.write_all(
                b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        }
    });
    let rt = AnvilRuntime::start(AnvilRuntimeConfig {
        static_peers: vec![addr.clone()],
        enable_live_llm: false,
        ..Default::default()
    })
    .await
    .unwrap();
    let updater =
        anvil_agentd::peer_update::PeerUpdateManager::new(rt.clone(), None, None, None, true);
    let d = Duration::from_secs(1);
    let mesh = anvil_agentd::PeerMeshManager::new(rt.clone(), updater, None, d, d, d, d);
    assert!(mesh.replicate_once_from_leader(&addr).await.is_err());
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(requests.lock().unwrap()[0].contains("/snapshot"));
    let mut snap = rt.export_snapshot().await.unwrap();
    snap.seq = 1;
    snap.term = 1;
    snap.events.push(anvil_protocol::DaemonEventEnvelope {
        cursor: anvil_protocol::EventCursor::new(1, 1),
        origin_node: anvil_protocol::NodeId::new("leader"),
        timestamp: Utc::now(),
        topic: anvil_protocol::SubscriptionTopic::Cluster,
        destination: None,
        event: DaemonEvent::DeviceRevoked {
            device_id: "revoked".into(),
        },
    });
    rt.apply_snapshot(snap).await.unwrap();
    assert!(mesh.replicate_once_from_leader(&addr).await.is_err());
    assert!(requests.lock().unwrap()[1].contains("/events"));
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("/snapshot"))
            .count(),
        1
    );
    assert_eq!(rt.head_cursor().seq, 1);
    let leader = anvil_protocol::NodeId::new("leader");
    rt.leadership().adopt_discovered_leader_from_vote(
        &anvil_protocol::PeerVoteResponse {
            term: 2,
            vote_granted: false,
            voter_id: leader.clone(),
            voter_label: "leader".into(),
            current_leader_id: Some(leader.clone()),
            current_leader_addr: Some(addr.clone()),
            voter_non_voting: false,
        },
        &addr,
    );
    rt.attach_peer_ops(Arc::new(mesh));
    rt.flag_partition_divergence(1, 1, leader, 2, 0, "test".into())
        .await
        .unwrap();
    assert!(
        rt.reconcile_cluster(anvil_protocol::ReconciliationStrategy::AdoptLeader)
            .await
            .is_err()
    );
    assert!(rt.leadership().pending_reconciliation().is_some());
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("/snapshot"))
            .count(),
        2
    );
    server.abort();
    rt.shutdown().await;
}

#[tokio::test]
async fn wi90_worker_terminal_replay_and_local_demotion() {
    use futures_util::StreamExt;
    let dir = temp_dir("wi90-relay");
    let port = free_port();
    let node = DaemonServer::start(cluster_cfg(
        dir.clone(),
        "relay",
        port,
        vec![],
        "relay-test",
    ))
    .await
    .unwrap();
    let adapter = Arc::new(SimulatedBusyAdapter::new("local", HarnessKind::Codex));
    node.runtime.workers().register(adapter.clone()).await;
    let pid = ProjectId::new("wi90-relay");
    let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", blackhole.local_addr().unwrap());
    node.mesh
        .ensure_remote_peer_workers_registered("blocked", "remote", &url, &["codex".into()], None)
        .await;
    node.runtime
        .registry()
        .register_project(Project::new(pid.clone(), "active"))
        .await
        .unwrap();
    node.runtime
        .registry()
        .upsert_lease(StackLease::new(
            "active",
            pid.clone(),
            "remote",
            WorkerId::new("blocked"),
            HarnessKind::Codex,
            1,
            vec![],
        ))
        .await
        .unwrap();
    adapter.set_busy(pid.clone(), "tid");
    tokio::time::timeout(
        Duration::from_secs(1),
        node.runtime.suspend_conflicting_execution(),
    )
    .await
    .unwrap();
    assert!(adapter.busy_projects.lock().unwrap().is_empty());
    for terminal in [
        CanonicalThreadEvent::AgentSettled {
            project_id: pid.clone(),
            thread_id: "tid".into(),
            aborted: true,
            last_assistant_text: None,
        },
        CanonicalThreadEvent::Error {
            project_id: pid.clone(),
            thread_id: "tid".into(),
            message: "failed".into(),
        },
    ] {
        let mut local = node.runtime.workers().subscribe_local();
        adapter.events_tx.send(terminal.clone()).unwrap();
        local.recv().await.unwrap();
        let mut req = format!("ws://127.0.0.1:{port}/v1/peer/worker/ws")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert(CLUSTER_TOKEN_HEADER, "relay-test".parse().unwrap());
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(json["event"], serde_json::to_value(terminal).unwrap());
    }
    node.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
