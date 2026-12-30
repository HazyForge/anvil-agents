//! End-to-end integration test for Anvil Sandbox Node Mode (`--sandbox` / `--sandbox-root`).
//!
//! Spins up a live Leader daemon and an attached isolated Sandbox Node daemon over loopback HTTP
//! and verifies every isolation invariant:
//! 1. Sandbox joins via `POST /v1/peer/announce` without bumping Leader term, taking leadership,
//!    or altering voting quorum counts.
//! 2. Sandbox does NOT replicate Leader's production projects/events into its local SQLite DB.
//! 3. Broadcast `execute_ops_code(target_node="all")` skips Sandbox peers.
//! 4. Explicit `execute_ops_code(target_node="<sandbox-label>")` executes strictly inside
//!    `sandbox_root` with `ANVIL_SANDBOX=1` and rejects escaping `cwd`.
//! 5. Peer filesystem RPCs (`/v1/peer/fs/tree`) reject host paths outside `sandbox_root` with
//!    HTTP 403 Forbidden while permitting paths inside `sandbox_root`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anvil_agentd::{DaemonConfig, DaemonServer};
use anvil_projects::Project;
use anvil_protocol::{
    FailoverPolicy, MeshProviderKind, OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage,
    PeerFsTreeRequest,
};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-sandbox-e2e-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_port() -> u16 {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn base_cfg(
    data_dir: PathBuf,
    node_id: &str,
    label: &str,
    port: u16,
    peers: Vec<String>,
    token: &str,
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
        node_label: Some(label.to_string()),
        mesh_provider: MeshProviderKind::Static,
        mesh_tag_or_group: None,
        peers,
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(token.to_string()),
        admin_token: Some(token.to_string()),
        allow_unauthenticated_loopback: true,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(400),
        replication_interval: Duration::from_millis(80),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

#[tokio::test]
async fn sandbox_node_attaches_non_voting_skips_replication_and_jails_ops_and_fs() {
    let root = temp_dir("cluster");
    let leader_dir = root.join("leader");
    let sandbox_dir = root.join("sandbox-data");
    let sandbox_root = root.join("sandbox-jail");
    std::fs::create_dir_all(&leader_dir).unwrap();
    std::fs::create_dir_all(&sandbox_dir).unwrap();
    std::fs::create_dir_all(sandbox_root.join("allowed-repo")).unwrap();
    std::fs::write(sandbox_root.join("allowed-repo/README.md"), "hello sandbox").unwrap();

    let port_leader = free_port();
    let port_sandbox = free_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let addr_sandbox = format!("http://127.0.0.1:{port_sandbox}");
    let token = format!("sbx-tok-{}", Uuid::new_v4().simple());

    // 1. Start Leader first (single-node voting cluster).
    let leader_cfg = base_cfg(
        leader_dir,
        "node-leader",
        "main-leader",
        port_leader,
        Vec::new(),
        &token,
    );
    let leader = DaemonServer::start(leader_cfg).await.expect("start leader");
    assert!(leader.runtime.leadership().is_leader());
    let initial_term = leader.runtime.leadership().role().term();

    // Seed a production project on the Leader so we can verify Sandbox never replicates it.
    let prod_proj = Project::new("prod-secret-app", "Prod Secret App");
    leader
        .runtime
        .registry()
        .store()
        .upsert_project(&prod_proj)
        .await
        .expect("seed prod project on leader");

    // 2. Start Sandbox Node pointing to Leader with `--sandbox --sandbox-root <sandbox_root>`.
    let mut sbx_cfg = base_cfg(
        sandbox_dir,
        "node-sandbox",
        "lab-sandbox",
        port_sandbox,
        vec![addr_leader.clone()],
        &token,
    );
    sbx_cfg.sandbox = true;
    sbx_cfg.sandbox_root = Some(sandbox_root.clone());
    let sandbox = DaemonServer::start(sbx_cfg).await.expect("start sandbox");
    assert!(sandbox.runtime.is_sandbox());
    assert!(!sandbox.runtime.leadership().is_leader());

    // 3. Wait for Sandbox to announce to Leader and appear online.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut saw_sandbox_online = false;
    while tokio::time::Instant::now() < deadline {
        let cluster = leader.runtime.cluster_status().await;
        if let Some(peer) = cluster.peers.iter().find(|p| p.node_id.as_str() == "node-sandbox")
            && peer.online
        {
            assert_eq!(peer.role, "sandbox");
            assert!(peer.platform.is_sandbox());
            assert_eq!(
                peer.platform.sandbox_root.as_deref(),
                Some(std::fs::canonicalize(&sandbox_root).unwrap().to_string_lossy().as_ref())
            );
            saw_sandbox_online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        saw_sandbox_online,
        "Leader should observe lab-sandbox online via /v1/peer/announce"
    );

    // 4. Verify Leader term, leadership, and voting counts were completely undisturbed!
    let cluster = leader.runtime.cluster_status().await;
    assert!(leader.runtime.leadership().is_leader());
    assert_eq!(cluster.term, initial_term);
    assert_eq!(cluster.total_voting_nodes, 1);
    assert_eq!(cluster.quorum_size, 1);
    assert!(!sandbox.runtime.leadership().is_leader());

    // 5. Verify Sandbox did NOT replicate Leader's production project into its local store.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let sbx_projects = sandbox
        .runtime
        .registry()
        .store()
        .list_projects()
        .await
        .expect("list sandbox local projects");
    assert!(
        sbx_projects.is_empty(),
        "Sandbox must not replicate Leader production projects, found: {:?}",
        sbx_projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>()
    );

    // 6. Broadcast `target_node = "all"` executes ONLY on Leader and skips Sandbox!
    let all_res = leader
        .runtime
        .execute_ops_code(OpsCodeExecRequest {
            exec_id: "ops-all-skip-sbx".into(),
            language: OpsCodeLanguage::Sh,
            code: "echo hello-from-node".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(10),
            target_node: Some("all".into()),
            principal: OpsCallerPrincipal::default(),
        })
        .await;
    assert!(all_res.all_ok);
    assert_eq!(all_res.results.len(), 1, "expected only Leader in `all`, got {:?}", all_res.results);
    assert_eq!(all_res.results[0].node_id.as_str(), "node-leader");

    // 7. Explicit `target_node = "lab-sandbox"` executes inside `sandbox_root` with ANVIL_SANDBOX=1!
    let explicit_ok = leader
        .runtime
        .execute_ops_code(OpsCodeExecRequest {
            exec_id: "ops-explicit-sbx".into(),
            language: OpsCodeLanguage::Sh,
            code: "printf '%s|%s' \"$ANVIL_SANDBOX\" \"$(pwd)\"".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(10),
            target_node: Some("lab-sandbox".into()),
            principal: OpsCallerPrincipal::default(),
        })
        .await;
    assert!(explicit_ok.all_ok, "explicit sandbox ops failed: {:?}", explicit_ok.results);
    assert_eq!(explicit_ok.results.len(), 1);
    assert_eq!(explicit_ok.results[0].node_id.as_str(), "node-sandbox");
    let canon_root = std::fs::canonicalize(&sandbox_root).unwrap();
    assert_eq!(
        explicit_ok.results[0].stdout.trim(),
        format!("1|{}", canon_root.display())
    );

    // 8. Explicit `target_node = "lab-sandbox"` with escaping cwd `/etc` is REJECTED!
    let explicit_bad = leader
        .runtime
        .execute_ops_code(OpsCodeExecRequest {
            exec_id: "ops-explicit-sbx-escape".into(),
            language: OpsCodeLanguage::Sh,
            code: "pwd".into(),
            args: vec![],
            cwd: Some("/etc".into()),
            timeout_secs: Some(10),
            target_node: Some("lab-sandbox".into()),
            principal: OpsCallerPrincipal::default(),
        })
        .await;
    assert!(!explicit_bad.all_ok);
    assert!(
        explicit_bad.results[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("sandbox path boundary violation"),
        "expected sandbox path boundary violation error, got {:?}",
        explicit_bad.results[0].error
    );

    // 9. Direct `/v1/peer/fs/tree` rejects host path `/etc` with 403 and allows `<sandbox_root>/allowed-repo`.
    let http = reqwest::Client::new();
    let denied = http
        .post(format!("{addr_sandbox}/v1/peer/fs/tree"))
        .header("x-anvil-cluster-token", &token)
        .json(&PeerFsTreeRequest {
            path: "/etc".into(),
            worktree_path: None,
            include_worktrees: false,
        })
        .send()
        .await
        .expect("send fs/tree /etc");
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);

    let allowed = http
        .post(format!("{addr_sandbox}/v1/peer/fs/tree"))
        .header("x-anvil-cluster-token", &token)
        .json(&PeerFsTreeRequest {
            path: sandbox_root.join("allowed-repo").to_string_lossy().to_string(),
            worktree_path: None,
            include_worktrees: false,
        })
        .send()
        .await
        .expect("send fs/tree allowed");
    assert_eq!(allowed.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = allowed.json().await.expect("parse fs/tree response");
    assert_eq!(body.get("ok").and_then(|v| v.as_bool()), Some(true));

    sandbox.shutdown().await;
    leader.runtime.remove_peer("node-sandbox").await.unwrap();
    assert!(
        !leader
            .runtime
            .persisted_peer_endpoints()
            .contains_key("node-sandbox")
    );
    assert!(
        !leader
            .runtime
            .workers()
            .has_adapter(
                &anvil_projects::WorkerId::new("node-sandbox"),
                anvil_projects::HarnessKind::Master
            )
            .await
    );
    assert!(
        !leader
            .runtime
            .leadership()
            .peers_snapshot()
            .iter()
            .any(|p| p.node_id.as_str() == "node-sandbox")
    );
    leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn worker_only_node_attaches_non_voting_runs_all_ops_forwards_reads_and_reconnects_after_leader_restart() {
    use anvil_agentd::client::DaemonClient;
    use anvil_protocol::{
        QuestionOptionDto, QuestionPromptDto, QuestionPromptSource, QuestionPromptStatus,
        StructuredQuestionDto,
    };

    let root = temp_dir("worker-only");
    let leader_dir = root.join("leader");
    let worker_dir = root.join("worker");
    std::fs::create_dir_all(&leader_dir).unwrap();
    std::fs::create_dir_all(&worker_dir).unwrap();

    let port_leader = free_port();
    let port_worker = free_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let addr_worker = format!("http://127.0.0.1:{port_worker}");
    let token = format!("wrk-tok-{}", Uuid::new_v4().simple());

    // 1. Start single-node voting Leader (no static voting peers).
    let leader_cfg = base_cfg(
        leader_dir.clone(),
        "node-leader",
        "ubuntu-wsl",
        port_leader,
        Vec::new(),
        &token,
    );
    let leader = DaemonServer::start(leader_cfg).await.expect("start leader");
    assert!(leader.runtime.leadership().is_leader());
    let initial_term = leader.runtime.leadership().role().term();

    // Seed a project and an open question prompt on Leader so we can verify worker-only:
    // (a) does NOT replicate Leader's SQLite DBs locally, AND
    // (b) transparently forwards cluster-state reads (ListProjects, ListQuestionPrompts) to Leader!
    let prod_proj = Project::new("wishlist-prod", "Wishlist Prod");
    leader
        .runtime
        .registry()
        .store()
        .upsert_project(&prod_proj)
        .await
        .expect("seed project on leader");
    let now = chrono::Utc::now();
    let prompt = QuestionPromptDto {
        prompt_id: "qprompt-worker-fwd-1".into(),
        source: QuestionPromptSource::AnvilAgent,
        title: "Confirm worker read forwarding".into(),
        summary: Some("Testing transparent read forwarding from --worker-only peer".into()),
        project_id: Some("wishlist-prod".into()),
        harness: None,
        worker_id: None,
        thread_id: None,
        destination: Some("main".into()),
        topic_key: None,
        fingerprint: None,
        superseded_by: None,
        questions: vec![StructuredQuestionDto {
            id: "q1".into(),
            header: Some("Decision".into()),
            question: "Should worker-only forward reads?".into(),
            multi_select: false,
            allow_other: true,
            is_secret: false,
            options: vec![QuestionOptionDto {
                label: "Yes".into(),
                description: Some("Always read live Leader state".into()),
                recommended: true,
            }],
        }],
        status: QuestionPromptStatus::Pending,
        answers: Vec::new(),
        resolved_by: None,
        created_at: now,
        resolved_at: None,
        origin_voice_call_id: None,
        origin_voice_excerpt: None,
        product_spec_change: None,
    };
    leader
        .runtime
        .store()
        .upsert_question_prompt(&prompt, None)
        .expect("seed question prompt on leader");

    // 2. Start persistent `--worker-only` peer pointing at Leader.
    let mut worker_cfg = base_cfg(
        worker_dir,
        "node-arch",
        "archlinux",
        port_worker,
        vec![addr_leader.clone()],
        &token,
    );
    worker_cfg.worker_only = true;
    let worker = DaemonServer::start(worker_cfg).await.expect("start worker");
    assert!(worker.runtime.is_worker_only());
    assert!(worker.runtime.is_non_voting());
    assert!(!worker.runtime.is_sandbox());
    assert!(!worker.runtime.leadership().is_leader());

    // 3. Wait for worker to announce and receive Leader heartbeat.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut attached = false;
    while tokio::time::Instant::now() < deadline {
        let cluster = leader.runtime.cluster_status().await;
        if let Some(peer) = cluster.peers.iter().find(|p| p.node_id.as_str() == "node-arch")
            && peer.online
            && worker.runtime.leadership().leader_addr().is_some()
        {
            assert_eq!(peer.role, "worker");
            assert!(peer.platform.is_worker_only());
            assert!(peer.platform.is_non_voting());
            assert!(!peer.platform.is_sandbox());
            attached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(attached, "Leader must observe archlinux worker online via /v1/peer/announce");

    // Verify Leader term, leadership, and 1-node voting quorum are completely undisturbed.
    let cluster = leader.runtime.cluster_status().await;
    assert!(leader.runtime.leadership().is_leader());
    assert_eq!(cluster.term, initial_term);
    assert_eq!(cluster.total_voting_nodes, 1);
    assert_eq!(cluster.quorum_size, 1);

    // 4. Worker must NOT replicate Leader's projects into its local SQLite DB.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let local_worker_projects = worker
        .runtime
        .registry()
        .store()
        .list_projects()
        .await
        .expect("list local worker projects");
    assert!(
        local_worker_projects.is_empty(),
        "worker-only node must not replicate Leader SQLite DBs locally"
    );

    // 5. Broadcast `target_node = "all"` executes on BOTH Leader AND worker-only (full citizen, NOT sandbox).
    let all_res = leader
        .runtime
        .execute_ops_code(OpsCodeExecRequest {
            exec_id: "ops-all-includes-worker".into(),
            language: OpsCodeLanguage::Sh,
            code: "printf 'sbx=%s' \"${ANVIL_SANDBOX:-0}\"".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(10),
            target_node: Some("all".into()),
            principal: OpsCallerPrincipal::default(),
        })
        .await;
    assert!(all_res.all_ok, "ops all failed: {:?}", all_res.results);
    assert_eq!(
        all_res.results.len(),
        2,
        "expected both Leader and worker-only in `all`, got {:?}",
        all_res.results
    );
    let arch_ops = all_res
        .results
        .iter()
        .find(|r| r.node_id.as_str() == "node-arch")
        .expect("archlinux worker should participate in target_node=all");
    assert_eq!(arch_ops.stdout.trim(), "sbx=0");

    // 6. Client hitting worker-only directly receives live Leader projects & questions via forwarding!
    let worker_client = DaemonClient::remote(addr_worker.clone(), Some(token.clone()));
    let forwarded_projects = worker_client
        .list_projects()
        .await
        .expect("list_projects forwarded from worker-only to leader");
    assert!(
        forwarded_projects.iter().any(|p| p.project_id == "wishlist-prod"),
        "expected Leader's wishlist-prod project via worker forwarding, got {:?}",
        forwarded_projects.iter().map(|p| &p.project_id).collect::<Vec<_>>()
    );
    let forwarded_prompts = worker_client
        .list_question_prompts(Some("main".into()), false)
        .await
        .expect("list_question_prompts forwarded from worker-only to leader");
    assert!(
        forwarded_prompts
            .iter()
            .any(|q| q.prompt_id == "qprompt-worker-fwd-1"),
        "expected Leader's open question prompt via worker forwarding"
    );

    // 7. Shut down Leader: worker-only MUST NOT elect itself, and MUST automatically re-announce
    //    when Leader restarts!
    leader.shutdown().await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(
        !worker.runtime.leadership().is_leader(),
        "worker-only node must never self-elect when Leader goes down"
    );

    let restarted_leader = DaemonServer::start(base_cfg(
        leader_dir,
        "node-leader",
        "ubuntu-wsl",
        port_leader,
        Vec::new(),
        &token,
    ))
    .await
    .expect("restart leader");
    assert!(restarted_leader.runtime.leadership().is_leader());

    let reconnect_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut reconnected = false;
    while tokio::time::Instant::now() < reconnect_deadline {
        let cluster = restarted_leader.runtime.cluster_status().await;
        if let Some(peer) = cluster.peers.iter().find(|p| p.node_id.as_str() == "node-arch")
            && peer.online
            && peer.role == "worker"
        {
            reconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        reconnected,
        "worker-only node must automatically re-announce after Leader restarts"
    );

    worker.shutdown().await;
    restarted_leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn diverged_follower_with_durable_mutation_beyond_64_events_flags_reconciliation_persists_and_forwards_reads() {
    use anvil_agentd::client::DaemonClient;
    use anvil_protocol::{ClusterHealthState, DaemonEvent, NodeId, NodeRole};
    use anvil_runtime::DaemonStore;

    let root = temp_dir("diverge-64");
    let dir_a = root.join("node-a");
    let dir_b = root.join("node-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let port_a = free_port();
    let port_b = free_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = format!("div-tok-{}", Uuid::new_v4().simple());

    // 1. Start node-a first with node-b as its peer so it wins leadership and heartbeats node-b immediately on join.
    let node_a = DaemonServer::start(base_cfg(
        dir_a.clone(),
        "node-a",
        "ubuntu-wsl",
        port_a,
        vec![addr_b.clone()],
        &token,
    ))
    .await
    .expect("start node-a");
    let init_leader_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < init_leader_deadline {
        if node_a.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(node_a.runtime.leadership().is_leader());
    let base_term = node_a.runtime.leadership().role().term();
    let shared_proj = Project::new("shared-app", "Shared App");
    node_a
        .runtime
        .registry()
        .store()
        .upsert_project(&shared_proj)
        .await
        .expect("seed shared project");
    node_a
        .runtime
        .store()
        .append_event(
            base_term,
            &NodeId::new("node-a"),
            DaemonEvent::ProfilesCatalogChanged,
        )
        .expect("append baseline durable event on node-a");
    assert!(node_a.runtime.head_cursor().seq > 0);

    // 2. Start node-b as a voting follower of node-a and wait until it completes initial snapshot sync.
    let node_b = DaemonServer::start(base_cfg(
        dir_b.clone(),
        "node-b",
        "archlinux",
        port_b,
        vec![addr_a.clone()],
        &token,
    ))
    .await
    .expect("start node-b");
    let sync_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < sync_deadline {
        let projs = node_b
            .runtime
            .registry()
            .store()
            .list_projects()
            .await
            .unwrap_or_default();
        if projs.iter().any(|p| p.id.as_str() == "shared-app")
            && node_b.runtime.head_cursor().seq >= node_a.runtime.head_cursor().seq
            && node_b.runtime.head_cursor().seq > 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let base_term = node_a.runtime.leadership().role().term();
    assert!(
        node_b.runtime.head_cursor().seq > 0,
        "node-b must sync baseline log (a_role={:?}, a_head={:?}, b_role={:?}, b_head={:?}, b_rec={:?}, a_peers={:?})",
        node_a.runtime.leadership().role(),
        node_a.runtime.head_cursor(),
        node_b.runtime.leadership().role(),
        node_b.runtime.head_cursor(),
        node_b.runtime.leadership().pending_reconciliation(),
        node_a.runtime.cluster_status().await.peers,
    );

    // 3. Shut down BOTH nodes to deterministically construct split-brain divergence:
    //    - node-b gets 70 ephemeral events + 1 durable mutation (#71) + 1 trailing ephemeral (#72)
    //      in term `base_term + 1` (reproducing BOTH the >64-row cap bug AND the trailing-ephemeral bug!).
    //    - node-a advances to term `base_term + 2` (so `head_b.term < leader_a.term`) and adds `leader-only-app`.
    node_b.shutdown().await;
    node_a.shutdown().await;

    {
        let store_b = DaemonStore::open(dir_b.join("daemon.db")).expect("open node-b daemon.db");
        let nid_b = NodeId::new("node-b");
        let div_term = base_term + 1;
        store_b.save_election_state(div_term, Some(&nid_b)).unwrap();
        let make_ephemeral = || DaemonEvent::LeadershipChanged {
            term: div_term,
            role: NodeRole::Leader {
                term: div_term,
                elected_at: chrono::Utc::now(),
            },
            leader_id: Some(nid_b.clone()),
            leader_addr: Some(addr_b.clone()),
        };
        for _ in 0..70 {
            store_b.append_event(div_term, &nid_b, make_ephemeral()).unwrap();
        }
        store_b
            .append_event(
                div_term,
                &nid_b,
                DaemonEvent::PendingReplyResolved {
                    message_id: "msg-diverged-durable-71".into(),
                    destination: "main".into(),
                    resolved_by_seq: 71,
                },
            )
            .unwrap();
        store_b.append_event(div_term, &nid_b, make_ephemeral()).unwrap();
    }

    {
        let store_a = DaemonStore::open(dir_a.join("daemon.db")).expect("open node-a daemon.db");
        let nid_a = NodeId::new("node-a");
        let higher_term = base_term + 2;
        store_a.save_election_state(higher_term, Some(&nid_a)).unwrap();
        for _ in 0..5 {
            store_a
                .append_event(higher_term, &nid_a, DaemonEvent::ProfilesCatalogChanged)
                .unwrap();
        }
    }

    // 4. Restart node-a (single-node Leader at `base_term + 2`) with a new project `leader-only-app`,
    //    then restart node-b pointing at node-a!
    let node_a = DaemonServer::start(base_cfg(
        dir_a.clone(),
        "node-a",
        "ubuntu-wsl",
        port_a,
        vec![addr_b.clone()],
        &token,
    ))
    .await
    .expect("restart node-a");
    // Let node-a win leadership immediately while node-b is still stopped.
    let leader_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < leader_deadline {
        if node_a.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(node_a.runtime.leadership().is_leader(), "node-a must hold leadership at higher term");
    let leader_only_proj = Project::new("leader-only-app", "Leader Only App");
    node_a
        .runtime
        .registry()
        .store()
        .upsert_project(&leader_only_proj)
        .await
        .expect("seed leader-only-app");

    let node_b = DaemonServer::start(base_cfg(
        dir_b.clone(),
        "node-b",
        "archlinux",
        port_b,
        vec![addr_a.clone()],
        &token,
    ))
    .await
    .expect("restart node-b");

    // Wait for node-b to detect divergence and enter Reconciling (NEVER silently auto-wiping!).
    let rec_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut flagged = false;
    while tokio::time::Instant::now() < rec_deadline {
        if node_b.runtime.leadership().pending_reconciliation().is_some()
            && node_b.runtime.leadership().cluster_health() == ClusterHealthState::Reconciling
        {
            flagged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        flagged,
        "diverged follower with durable mutation past 64 events + trailing ephemeral must flag pending_reconciliation instead of silently auto-wiping"
    );

    // 5. Verify pending_reconciliation is durably persisted to node-b's daemon.db.
    assert!(
        node_b
            .runtime
            .store()
            .load_pending_reconciliation()
            .expect("read persisted pending_reconciliation")
            .is_some(),
        "pending_reconciliation must be persisted in daemon.db"
    );

    // 6. Verify cluster-state reads against reconciling node-b transparently forward to live Leader!
    let client_b = DaemonClient::remote(addr_b.clone(), Some(token.clone()));
    let projects_via_b = client_b
        .list_projects()
        .await
        .expect("reconciling follower must forward ListProjects to Leader");
    assert!(
        projects_via_b.iter().any(|p| p.project_id == "leader-only-app"),
        "expected Leader's leader-only-app via reconciling follower read forwarding, got {:?}",
        projects_via_b.iter().map(|p| &p.project_id).collect::<Vec<_>>()
    );

    // 7. Shut down BOTH nodes and restart ONLY node-b: persisted pending_reconciliation must survive
    //    restart and prevent node-b from electing itself while diverged!
    node_b.shutdown().await;
    node_a.shutdown().await;

    let node_b_restarted = DaemonServer::start(base_cfg(
        dir_b,
        "node-b",
        "archlinux",
        port_b,
        vec![addr_a],
        &token,
    ))
    .await
    .expect("restart node-b while leader offline");
    assert!(
        node_b_restarted
            .runtime
            .leadership()
            .pending_reconciliation()
            .is_some(),
        "persisted pending_reconciliation must be restored on restart"
    );
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(
        !node_b_restarted.runtime.leadership().is_leader(),
        "reconciling node must NOT self-elect across restarts while diverged"
    );

    node_b_restarted.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
