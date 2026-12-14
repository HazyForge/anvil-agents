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
    leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
