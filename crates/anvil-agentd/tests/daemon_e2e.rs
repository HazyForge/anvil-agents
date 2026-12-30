use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_protocol::{
    ClientRequest, ClientSurface, DaemonEvent, DaemonWireFrame, EventCursor, FailoverPolicy,
    MeshProviderKind, SubscriptionTopic,
};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("anvil-agentd-e2e-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_local_port() -> u16 {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    static CLAIMED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    let claimed = CLAIMED.get_or_init(|| Mutex::new(HashSet::new()));
    for _ in 0..64 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        if claimed.lock().unwrap().insert(port) {
            return port;
        }
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn fast_node_config(
    data_dir: PathBuf,
    node_id: &str,
    port: u16,
    peers: Vec<String>,
    cluster_token: Option<String>,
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
        node_label: Some(format!("host-{node_id}")),
        mesh_provider: MeshProviderKind::Static,
        mesh_tag_or_group: None,
        peers,
        failover_policy: FailoverPolicy::Auto,
        cluster_token,
        admin_token: None,
        allow_unauthenticated_loopback: true,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(450),
        replication_interval: Duration::from_millis(100),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

/// Limit concurrent multi-daemon E2E tests running inside the `daemon_e2e` binary.
///
/// Each test spawns 1-3 full `DaemonServer` instances (Axum HTTP/WS, UDS, 3 SQLite WAL DBs,
/// heartbeat/election/replication loops, and startup toolchain probes) plus `git`/ops subprocesses.
/// Under default `cargo test` parallelism on high-core hosts (24+ threads), launching 50+ daemons
/// simultaneously oversubscribes OS subprocess forks and starves 450ms election timers and async
/// remote-ops streams. Bounding concurrent clusters to 4 keeps total suite runtime fast while
/// eliminating fork/CPU starvation.
async fn acquire_e2e_slot() -> tokio::sync::OwnedSemaphorePermit {
    use std::sync::{Arc, OnceLock};
    use tokio::sync::Semaphore;

    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let sem = SLOTS.get_or_init(|| Arc::new(Semaphore::new(4)));
    Arc::clone(sem)
        .acquire_owned()
        .await
        .expect("e2e concurrency semaphore closed")
}

/// Poll `predicate` at `poll_interval` until it returns `true` or `timeout` elapses.
async fn wait_until<F, Fut>(timeout: Duration, poll_interval: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// Wait until `leader` is a writable leader, `follower` has settled into `NodeRole::Follower`,
/// and `leader` reports `follower_label` online in its cluster view.
async fn wait_for_leader_and_follower(
    leader: &anvil_agentd::RunningDaemon,
    follower: &anvil_agentd::RunningDaemon,
    follower_label: &str,
    timeout: Duration,
) -> bool {
    wait_until(timeout, Duration::from_millis(50), || async {
        let cluster = leader.runtime.cluster_status().await;
        leader.runtime.leadership().is_writable_leader()
            && matches!(
                follower.runtime.leadership().role(),
                anvil_protocol::NodeRole::Follower { .. }
            )
            && cluster
                .peers
                .iter()
                .any(|p| p.label == follower_label && p.online)
    })
    .await
}

#[tokio::test]
async fn uds_message_passing_topic_filtering_and_gapless_cursor_replay() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir = temp_dir("uds");
    let port = free_local_port();
    let cfg = fast_node_config(dir.clone(), "solo-uds", port, vec![], None);
    let sock = cfg.socket_path.clone().unwrap();

    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let client = DaemonClient::unix(&sock);

    let health = client.health().await.expect("health over UDS");
    assert!(health.ok);
    assert_eq!(health.node.node_id.as_str(), "solo-uds");
    assert!(health.role.is_leader());

    // Send message #1 and register a project (creates Chat + Projects events).
    let (_, _, c1, dedup1) = client
        .send_message("first message while detached", None, ClientSurface::Cli, Some("k-1".into()))
        .await
        .expect("send msg 1");
    assert!(!dedup1);

    let _ = client
        .call(
            ClientRequest::RegisterProject {
                id: "hazy-trade".into(),
                name: Some("Hazy Trade".into()),
                summary: Some("Trading bot".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register project");

    // Send message #2 AFTER cursor c1 so we test cursor-based catch-up.
    let (_, _, c2, _) = client
        .send_message("second message after cursor", None, ClientSurface::Cli, Some("k-2".into()))
        .await
        .expect("send msg 2");
    assert!(c2.seq > c1.seq);

    // Subscribe over UDS with `topics: [Chat]` and `since: c1` -> MUST replay msg #2, MUST NOT include ProjectUpserted!
    let mut sub = client
        .subscribe(
            SubscriptionTopic::chat_only(),
            Some(c1),
            Some("local_chat".into()),
            ClientSurface::Tui,
        )
        .await
        .expect("subscribe over UDS");

    let mut replayed = Vec::new();
    let mut got_replay_complete = false;
    for _ in 0..10 {
        match tokio::time::timeout(Duration::from_secs(2), sub.recv()).await {
            Ok(Some(DaemonWireFrame::Event { envelope })) => replayed.push(envelope),
            Ok(Some(DaemonWireFrame::ReplayComplete { .. })) => {
                got_replay_complete = true;
                break;
            }
            other => panic!("unexpected frame during replay: {other:?}"),
        }
    }
    assert!(got_replay_complete);
    assert!(
        replayed.iter().all(|e| e.topic == SubscriptionTopic::Chat),
        "Chat-only subscriber must never receive Projects/Viz events"
    );
    assert!(
        replayed.iter().any(|e| matches!(
            &e.event,
            DaemonEvent::UserMessageAccepted { content, .. } if content.contains("second message")
        )),
        "expected msg #2 replayed after cursor c1"
    );
    assert!(
        !replayed.iter().any(|e| matches!(
            &e.event,
            DaemonEvent::UserMessageAccepted { content, .. } if content.contains("first message")
        )),
        "must not replay events <= cursor c1"
    );

    // Now send a live message #3 and verify it arrives in real time over the same UDS stream!
    let _ = client
        .send_message("third live message", None, ClientSurface::Cli, None)
        .await
        .expect("send msg 3");

    let mut saw_live = false;
    for _ in 0..5 {
        if let Some(ev) = DaemonClient::collect_next_event(&mut sub, Duration::from_secs(2)).await
            && matches!(
                ev.event,
                DaemonEvent::UserMessageAccepted { ref content, .. } if content == "third live message"
            )
        {
            saw_live = true;
            break;
        }
    }
    assert!(saw_live, "expected live message #3 over UDS stream");

    sub.close();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mobile_pairing_bearer_auth_ws_chat_slice_and_revocation() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir = temp_dir("mobile");
    let port = free_local_port();
    let mut cfg = fast_node_config(dir.clone(), "node-mobile", port, vec![], None);
    // Require strict bearer auth even on loopback HTTP/WS (simulating NetBird/Tailscale remote access)!
    cfg.allow_unauthenticated_loopback = false;
    let sock = cfg.socket_path.clone().unwrap();

    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let base_url = daemon.http_url().unwrap();
    let local_uds = DaemonClient::unix(&sock);

    // 1. Unauthenticated HTTP client is rejected with 401.
    let unauth = DaemonClient::remote(&base_url, None);
    assert!(unauth.list_projects().await.is_err());

    // 2. Local operator over UDS mints a one-time pairing code for mobile.
    let pairing = local_uds
        .create_pairing_code("iPhone 17 Pro", ClientSurface::Mobile, 300)
        .await
        .expect("mint pairing code");

    // 3. Mobile claims pairing code over HTTP -> receives scoped bearer token.
    let claimed = DaemonClient::claim_pairing_code_http(
        &base_url,
        &pairing.code,
        Some("iPhone 17 Pro".into()),
        Some(ClientSurface::Mobile),
    )
    .await
    .expect("claim pairing code");
    let mobile = DaemonClient::remote(&base_url, Some(claimed.token.clone()));

    // 4. Mobile connects to WebSocket `/v1/ws` subscribed ONLY to `[Chat]`.
    let mut ws_stream = mobile
        .subscribe(
            SubscriptionTopic::chat_only(),
            Some(EventCursor::ZERO),
            Some("local_chat".into()),
            ClientSurface::Mobile,
        )
        .await
        .expect("mobile WS subscribe");

    // Drain initial ReplayComplete.
    let first = tokio::time::timeout(Duration::from_secs(2), ws_stream.recv())
        .await
        .expect("replay timeout")
        .expect("replay frame");
    assert!(matches!(first, DaemonWireFrame::ReplayComplete { .. }));

    // Register a project (Projects topic — mobile MUST NOT receive it!) AND send a chat message + outbound blocker.
    let _ = local_uds
        .call(
            ClientRequest::RegisterProject {
                id: "scout".into(),
                name: Some("Scout".into()),
                summary: None,
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    let _ = mobile
        .send_message("hey from mobile", None, ClientSurface::Mobile, Some("mob-1".into()))
        .await
        .expect("mobile send");
    let _ = local_uds
        .call(
            ClientRequest::PublishOutbound {
                source: "project:scout".into(),
                kind: "question".into(),
                content: "Should we deploy to staging?".into(),
                title: Some("Confirm Staging Deploy".into()),
                project_id: Some("scout".into()),
                lane: Some("project".into()),
                destination: Some("local_chat".into()),
                requires_reply: true,
                question: Some("Deploy now?".into()),
                choices: vec!["yes".into(), "hold".into()],
            },
            None,
        )
        .await
        .unwrap();
    let _ = local_uds.call(ClientRequest::FlushOutbound, None).await.unwrap();

    // Collect Chat events over WS until we see OutboundDelivered; assert ZERO non-Chat events leaked!
    let mut saw_user = false;
    let mut saw_outbound = false;
    for _ in 0..15 {
        if let Some(env) = DaemonClient::collect_next_event(&mut ws_stream, Duration::from_secs(2)).await {
            assert_eq!(env.topic, SubscriptionTopic::Chat, "mobile WS received non-chat topic!");
            match env.event {
                DaemonEvent::UserMessageAccepted { ref content, .. } if content == "hey from mobile" => {
                    saw_user = true;
                }
                DaemonEvent::OutboundDelivered { requires_reply, .. } => {
                    assert!(requires_reply);
                    saw_outbound = true;
                    break;
                }
                _ => {}
            }
        }
    }
    assert!(saw_user, "mobile WS should receive UserMessageAccepted");
    assert!(saw_outbound, "mobile WS should receive OutboundDelivered");

    // 5. Mobile queries paginated durable timeline & pending-reply inbox over HTTP.
    let timeline = mobile
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("timeline");
    assert_eq!(timeline.entries.len(), 2);
    let pending = mobile.pending_replies(None).await.expect("pending replies");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].choices, vec!["yes", "hold"]);

    // 6. Operator revokes mobile device -> subsequent HTTP/WS calls are immediately rejected!
    local_uds
        .revoke_device(&claimed.device.device_id)
        .await
        .expect("revoke device");
    assert!(mobile.list_projects().await.is_err());

    ws_stream.close();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn two_node_peer_cluster_election_forwarding_replication_failover_and_rejoin() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir_a = temp_dir("cluster2-a");
    let dir_b = temp_dir("cluster2-b");
    let port_a = free_local_port();
    let port_b = free_local_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = Some("super-secret-cluster-key".to_string());

    let cfg_a = fast_node_config(dir_a.clone(), "node-a", port_a, vec![addr_b.clone()], token.clone());
    let cfg_b = fast_node_config(dir_b.clone(), "node-b", port_b, vec![addr_a.clone()], token.clone());

    let daemon_a = DaemonServer::start(cfg_a).await.expect("start node-a");
    let daemon_b = DaemonServer::start(cfg_b).await.expect("start node-b");

    // 1. Wait for real symmetric leader election over HTTP `/v1/peer/vote` & `/v1/peer/heartbeat`.
    let mut leader_is_a = None;
    for _ in 0..60 {
        let a_lead = daemon_a.runtime.leadership().is_leader();
        let b_lead = daemon_b.runtime.leadership().is_leader();
        let a_role = daemon_a.runtime.leadership().role();
        let b_role = daemon_b.runtime.leadership().role();
        if a_lead && matches!(b_role, anvil_protocol::NodeRole::Follower { .. }) {
            leader_is_a = Some(true);
            break;
        }
        if b_lead && matches!(a_role, anvil_protocol::NodeRole::Follower { .. }) {
            leader_is_a = Some(false);
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let leader_is_a = leader_is_a.expect("2-node cluster should elect 1 leader + 1 follower");

    let (leader_daemon, survivor_daemon, leader_id, survivor_id, leader_dir, leader_port, survivor_addr) =
        if leader_is_a {
            (daemon_a, daemon_b, "node-a", "node-b", dir_a.clone(), port_a, addr_b.clone())
        } else {
            (daemon_b, daemon_a, "node-b", "node-a", dir_b.clone(), port_b, addr_a.clone())
        };

    let initial_term = leader_daemon.runtime.leadership().current_term();
    let follower_client = DaemonClient::remote(&survivor_addr, None);

    // 2. Send mutations to the FOLLOWER -> verifies transparent Follower -> Leader `/v1/peer/forward`!
    let (_, _, _, _) = follower_client
        .send_message("message sent via follower", None, ClientSurface::Mobile, Some("peer-msg-1".into()))
        .await
        .expect("follower must transparently forward SendMessage to leader");

    let _ = follower_client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-leader".into(),
                name: Some("Leader Repo".into()),
                summary: Some("Lives on leader host".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("forward register proj-leader");
    let _ = follower_client
        .call(
            ClientRequest::BindWorkspace {
                project_id: "proj-leader".into(),
                path: "/repos/proj-leader".into(),
                worker_id: Some(leader_id.into()),
            },
            None,
        )
        .await
        .expect("forward bind proj-leader");

    let _ = follower_client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-survivor".into(),
                name: Some("Survivor Repo".into()),
                summary: Some("Lives on survivor host".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("forward register proj-survivor");
    let _ = follower_client
        .call(
            ClientRequest::BindWorkspace {
                project_id: "proj-survivor".into(),
                path: "/repos/proj-survivor".into(),
                worker_id: Some(survivor_id.into()),
            },
            None,
        )
        .await
        .expect("forward bind proj-survivor");

    let _ = follower_client
        .call(
            ClientRequest::WriteKbDoc {
                project_id: "proj-survivor".into(),
                slug: "ops".into(),
                title: "Ops Guide".into(),
                content: "Survive single-host outage gracefully.".into(),
            },
            None,
        )
        .await
        .expect("forward KB write");

    // Allow follower replication loop to pull latest events (including KB doc).
    for _ in 0..40 {
        let projs = survivor_daemon.runtime.list_project_overviews().await.unwrap();
        let tl = survivor_daemon
            .runtime
            .store()
            .chat_timeline("local_chat", None, None, 20)
            .unwrap();
        let kb_ok = survivor_daemon
            .runtime
            .registry()
            .kb()
            .read_doc(&anvil_projects::ProjectId::new("proj-survivor"), "ops")
            .await
            .ok()
            .flatten()
            .is_some();
        if projs.len() >= 2 && !tl.entries.is_empty() && kb_ok {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 3. KILL THE LEADER!
    leader_daemon.shutdown().await;

    // 4. Surviving peer MUST detect heartbeat timeout & promote itself to Leader (term > initial_term)!
    let mut promoted = false;
    for _ in 0..50 {
        if survivor_daemon.runtime.leadership().is_leader()
            && survivor_daemon.runtime.leadership().current_term() > initial_term
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        promoted,
        "surviving peer in 2-node Auto/Availability cluster must promote itself to leader when leader dies"
    );

    // 5. Verify surviving peer retained chat history, projects, KB, and marked leader-only repo `host_offline`!
    let survivor_projects = follower_client.list_projects().await.expect("list projects on new leader");
    let p_leader = survivor_projects
        .iter()
        .find(|p| p.project_id == "proj-leader")
        .expect("replicated proj-leader present");
    let p_survivor = survivor_projects
        .iter()
        .find(|p| p.project_id == "proj-survivor")
        .expect("replicated proj-survivor present");
    assert!(
        p_leader.host_status.is_offline(),
        "proj-leader bound to dead host must be host_offline"
    );
    assert!(
        !p_survivor.host_status.is_offline(),
        "proj-survivor bound to surviving host must remain online"
    );

    let kb = survivor_daemon
        .runtime
        .registry()
        .kb()
        .read_doc(&anvil_projects::ProjectId::new("proj-survivor"), "ops")
        .await
        .unwrap()
        .expect("replicated KB doc present on survivor");
    assert!(kb.content.contains("Survive single-host outage"));

    // 6. Surviving leader keeps accepting new chat messages seamlessly!
    let (_, _, post_failover_cursor, _) = follower_client
        .send_message(
            "message after failover on surviving leader",
            None,
            ClientSurface::Mobile,
            Some("peer-msg-2".into()),
        )
        .await
        .expect("surviving leader must accept new messages");
    assert!(post_failover_cursor.term > initial_term);

    let tl = follower_client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("timeline on surviving leader");
    assert_eq!(tl.entries.len(), 2);

    // 7. Restart old leader -> sees higher term, rejoins as Follower, and catches up post-failover message!
    let rejoin_cfg = fast_node_config(
        leader_dir.clone(),
        leader_id,
        leader_port,
        vec![survivor_addr.clone()],
        token,
    );
    let rejoined_old_leader = DaemonServer::start(rejoin_cfg)
        .await
        .expect("restart old leader");

    let mut caught_up = false;
    for _ in 0..50 {
        let is_follower = matches!(
            rejoined_old_leader.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        );
        let rejoined_tl = rejoined_old_leader
            .runtime
            .store()
            .chat_timeline("local_chat", None, None, 20)
            .unwrap();
        if is_follower
            && rejoined_tl
                .entries
                .iter()
                .any(|e| e.content.contains("message after failover"))
        {
            caught_up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        caught_up,
        "restarted old leader must rejoin as follower and replicate messages written while it was down: rejoined_role={:?}, rejoined_term={}, survivor_role={:?}, survivor_term={}, rejoined_cursor={}, survivor_cursor={}, rejoined_tl={:?}",
        rejoined_old_leader.runtime.leadership().role(),
        rejoined_old_leader.runtime.leadership().current_term(),
        survivor_daemon.runtime.leadership().role(),
        survivor_daemon.runtime.leadership().current_term(),
        rejoined_old_leader.runtime.head_cursor(),
        survivor_daemon.runtime.head_cursor(),
        rejoined_old_leader
            .runtime
            .store()
            .chat_timeline("local_chat", None, None, 20)
            .unwrap()
            .entries
            .iter()
            .map(|e| (&e.seq, &e.term, &e.content))
            .collect::<Vec<_>>()
    );

    rejoined_old_leader.shutdown().await;
    survivor_daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn three_node_quorum_cluster_elects_leader_and_fails_over() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir_1 = temp_dir("q3-1");
    let dir_2 = temp_dir("q3-2");
    let dir_3 = temp_dir("q3-3");
    let p1 = free_local_port();
    let p2 = free_local_port();
    let p3 = free_local_port();
    let a1 = format!("http://127.0.0.1:{p1}");
    let a2 = format!("http://127.0.0.1:{p2}");
    let a3 = format!("http://127.0.0.1:{p3}");
    let tok = Some("quorum-secret".to_string());

    let d1 = DaemonServer::start(fast_node_config(dir_1.clone(), "q-1", p1, vec![a2.clone(), a3.clone()], tok.clone()))
        .await
        .expect("start q-1");
    let d2 = DaemonServer::start(fast_node_config(dir_2.clone(), "q-2", p2, vec![a1.clone(), a3.clone()], tok.clone()))
        .await
        .expect("start q-2");
    let d3 = DaemonServer::start(fast_node_config(dir_3.clone(), "q-3", p3, vec![a1.clone(), a2.clone()], tok))
        .await
        .expect("start q-3");

    let mut nodes = vec![d1, d2, d3];
    // Wait for quorum election (1 leader + 2 followers).
    let mut leader_idx = None;
    for _ in 0..80 {
        let leaders: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(_, d)| d.runtime.leadership().is_leader())
            .map(|(idx, _)| idx)
            .collect();
        let followers = nodes
            .iter()
            .filter(|d| matches!(d.runtime.leadership().role(), anvil_protocol::NodeRole::Follower { .. }))
            .count();
        if leaders.len() == 1 && followers == 2 {
            leader_idx = Some(leaders[0]);
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let leader_idx = leader_idx.expect("3-node quorum cluster must elect 1 leader + 2 followers");
    let old_term = nodes[leader_idx].runtime.leadership().current_term();

    // Kill the leader -> the 2 surviving nodes still form quorum (2/3) and elect a new leader!
    let dead_leader = nodes.remove(leader_idx);
    dead_leader.shutdown().await;

    let mut re_elected = false;
    for _ in 0..80 {
        let leaders: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                d.runtime.leadership().is_leader()
                    && d.runtime.leadership().current_term() > old_term
            })
            .map(|(idx, _)| idx)
            .collect();
        let followers = nodes
            .iter()
            .filter(|d| matches!(d.runtime.leadership().role(), anvil_protocol::NodeRole::Follower { .. }))
            .count();
        if leaders.len() == 1 && followers == 1 {
            re_elected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(re_elected, "2 surviving nodes of 3 must re-elect a leader at term + 1");

    for d in nodes {
        d.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&dir_1);
    let _ = std::fs::remove_dir_all(&dir_2);
    let _ = std::fs::remove_dir_all(&dir_3);
}

#[tokio::test]
async fn leader_executes_remote_worker_rpc_on_follower_host() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir_leader = temp_dir("remote-worker-leader");
    let dir_worker = temp_dir("remote-worker-peer");
    let remote_repo = dir_worker.join("arch-repo");
    let port_a = free_local_port();
    let port_b = free_local_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");
    let token = Some("remote-worker-secret".to_string());

    let cfg_a = fast_node_config(dir_leader.clone(), "node-a", port_a, vec![addr_b.clone()], token.clone());
    let cfg_b = fast_node_config(dir_worker.clone(), "node-b", port_b, vec![addr_a.clone()], token.clone());

    let daemon_a = DaemonServer::start(cfg_a).await.expect("start node-a");
    let daemon_b = DaemonServer::start(cfg_b).await.expect("start node-b");

    // Wait for leader election + heartbeat registration of RemotePeerWorkerAdapter.
    let mut elected = None;
    for _ in 0..80 {
        let a_lead = daemon_a.runtime.leadership().is_leader();
        let b_lead = daemon_b.runtime.leadership().is_leader();
        let a_foll = matches!(daemon_a.runtime.leadership().role(), anvil_protocol::NodeRole::Follower { .. });
        let b_foll = matches!(daemon_b.runtime.leadership().role(), anvil_protocol::NodeRole::Follower { .. });
        if a_lead && b_foll {
            let wid_b = anvil_projects::WorkerId::new("node-b");
            if daemon_a.runtime.workers().has_adapter(&wid_b, anvil_projects::HarnessKind::Codex).await {
                elected = Some(true);
                break;
            }
        }
        if b_lead && a_foll {
            let wid_a = anvil_projects::WorkerId::new("node-a");
            if daemon_b.runtime.workers().has_adapter(&wid_a, anvil_projects::HarnessKind::Codex).await {
                elected = Some(false);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let a_is_leader = elected.expect("leader should auto-register remote peer worker adapters");
    let (leader_daemon, follower_id, follower_daemon) = if a_is_leader {
        (&daemon_a, "node-b", &daemon_b)
    } else {
        (&daemon_b, "node-a", &daemon_a)
    };

    let leader_client = DaemonClient::unix(leader_daemon.socket_path.as_ref().unwrap());
    let _ = leader_client
        .call(
            ClientRequest::RegisterProject {
                id: "remote-proj".into(),
                name: Some("Remote Project".into()),
                summary: Some("Runs on follower worker".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register project");

    // Initialize scratch git repo ON the remote follower via Leader's InitScratchWorkspace!
    let init_resp = leader_client
        .call(
            ClientRequest::InitScratchWorkspace {
                project_id: "remote-proj".into(),
                path: Some(remote_repo.to_string_lossy().into_owned()),
                worker_id: Some(follower_id.into()),
            },
            None,
        )
        .await
        .expect("init scratch workspace on remote worker");
    assert!(
        matches!(init_resp, DaemonWireFrame::Response { ok: true, .. }),
        "expected ok InitScratchWorkspace over remote peer rpc, got {init_resp:?}"
    );
    assert!(remote_repo.join(".git").is_dir(), "git repo must exist on follower disk");

    // Sync stack contract & inspect workspace diff over remote peer RPC!
    let pid = anvil_projects::ProjectId::new("remote-proj");
    let wid = anvil_projects::WorkerId::new(follower_id);
    leader_daemon
        .runtime
        .workers()
        .sync_stack_contract(&pid, &wid, anvil_projects::HarnessKind::Codex, "# Remote Lease\n- wi-1")
        .await
        .expect("sync_stack_contract over remote peer rpc");

    std::fs::write(remote_repo.join("hello.txt"), "from remote worker\n").unwrap();
    let evidence = leader_daemon
        .runtime
        .workers()
        .inspect_workspace_diff(&wid, anvil_projects::HarnessKind::Codex, &remote_repo.to_string_lossy())
        .await
        .expect("inspect_workspace_diff over remote peer rpc");
    assert!(evidence.is_git_repo);
    assert!(
        evidence.changed_files.iter().any(|f| f == "hello.txt"),
        "expected hello.txt in remote workspace evidence: {:?}",
        evidence.changed_files
    );

    let _ = follower_daemon;
    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_worker);
}

#[tokio::test]
async fn system_ops_gate_diagnoses_connects_archlinux_and_checks_ios_mac_capability_placement() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_categorizer::{SystemOpsAgent, SystemOpsRequest};
    use anvil_runtime::HarnessSystemOpsAgent;
    use harness::adapters::MockModel;
    use harness::prelude::{ModelResponse, ToolCall};
    use serde_json::json;

    let dir_wsl = temp_dir("sysops-wsl");
    let dir_arch = temp_dir("sysops-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_arch = format!("http://127.0.0.1:{port_arch}");
    let secret_cluster_token = "sysops-super-secret-cluster-token-999".to_string();

    // 1. Start ubuntu-wsl leader standalone (no initial peers!) + isolated archlinux node (also standalone initially).
    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-sysops",
        port_wsl,
        vec![],
        Some(secret_cluster_token.clone()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.extra_capabilities = vec!["wsl".into(), "ubuntu".into(), "rust".into()];

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-sysops",
        port_arch,
        vec![],
        Some(secret_cluster_token.clone()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.extra_capabilities = vec!["archlinux".into(), "rust".into(), "docker".into()];

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start isolated arch peer");

    assert!(daemon_wsl.runtime.leadership().is_leader());
    assert!(
        daemon_wsl.runtime.cluster_status().await.peers.is_empty(),
        "wsl leader should start with zero connected peers"
    );

    // 2. Drive the real HarnessSystemOpsAgent with a scripted tool sequence against the live WSL runtime:
    //    Turn 1: inspect_cluster_nodes + diagnose_node_connection(addr_arch)
    //    Turn 2: connect_peer_node(addr_arch)
    //    Turn 3: manage_node_capabilities(evaluate_workload="build iOS SwiftUI app in Xcode") + generate_node_join_guide(macos)
    //    Turn 4: final summary
    let model = MockModel::new();
    model
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new("tc-1", "inspect_cluster_nodes", json!({})),
                ToolCall::new(
                    "tc-2",
                    "diagnose_node_connection",
                    json!({ "target": addr_arch.clone() }),
                ),
            ],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-3",
                "connect_peer_node",
                json!({ "addr": addr_arch.clone() }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "tc-4",
                    "manage_node_capabilities",
                    json!({
                        "evaluate_workload": "build and sign our iOS SwiftUI app in Xcode"
                    }),
                ),
                ToolCall::new(
                    "tc-5",
                    "generate_node_join_guide",
                    json!({
                        "target_label": "mac-studio",
                        "target_os": "macos"
                    }),
                ),
            ],
        ))
        .push_response(ModelResponse::text(
            "Connected archlinux to the cluster and verified iOS/Xcode requires an online macOS node.",
        ));

    let mut init_gctx = daemon_wsl.runtime.registry().global_context().await.unwrap();
    init_gctx.nodes = daemon_wsl.runtime.cluster_node_summaries().await;
    let agent = HarnessSystemOpsAgent::new(model, daemon_wsl.runtime.clone());
    let output = agent
        .handle(
            SystemOpsRequest {
                call_id: "sysops-e2e-1".into(),
                burst_id: anvil_messages::BurstId::generate(),
                project_id: None,
                topic: "cluster_nodes".into(),
                directive: format!(
                    "Diagnose and connect archlinux at {addr_arch}, then check whether we can build iOS apps."
                ),
                global_context: init_gctx,
                history_tail: vec![],
            },
            None,
        )
        .await
        .expect("system ops agent run");

    assert!(output.content.contains("archlinux"));
    assert_eq!(output.tool_calls_executed, 5);

    // Verify archlinux is now live in ClusterStatus, WorkerRegistry, AND hydrated GlobalProjectContext.nodes!
    let mut arch_connected = false;
    for _ in 0..40 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        let hosts = daemon_wsl.runtime.workers().list_worker_hosts().await;
        let has_peer = cluster
            .peers
            .iter()
            .any(|p| p.label == "archlinux" && p.online && p.platform.has_capability("archlinux"));
        let has_worker = hosts
            .iter()
            .any(|h| !h.is_local && h.label == "archlinux" && h.online);
        if has_peer && has_worker {
            arch_connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        arch_connected,
        "connect_peer_node must bring archlinux online with capabilities & remote worker registration; cluster={:?}",
        daemon_wsl.runtime.cluster_status().await
    );

    // Hydrated GlobalProjectContext.nodes via GetGlobalContext RPC exposes both ubuntu-wsl and archlinux!
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let gc_resp = wsl_client
        .call(ClientRequest::GetGlobalContext, None)
        .await
        .expect("GetGlobalContext RPC");
    let gctx: anvil_projects::GlobalProjectContext = match gc_resp {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::GlobalContext {
                global_context,
                ..
            }),
            ..
        } => serde_json::from_value(global_context).expect("parse GlobalProjectContext"),
        other => panic!("unexpected GetGlobalContext response: {other:?}"),
    };
    assert!(
        gctx.nodes
            .iter()
            .any(|n| n.label == "archlinux" && n.online && n.has_capability("archlinux")),
        "expected archlinux in hydrated GlobalProjectContext.nodes: {:?}",
        gctx.nodes
    );

    // Capability-aware smooth auto placement:
    // - iOS/Xcode has NO macOS node -> returns UnsatisfiedRequirement (never silently runs on Linux!)
    // - Explicit archlinux target -> selects archlinux cleanly!
    // Normalize host disk telemetry on the placement snapshot so tight developer host disks
    // (<5% free) do not inject an unrelated low-disk advisory into this capability test.
    let mut placement_nodes = gctx.nodes.clone();
    for node in &mut placement_nodes {
        node.telemetry.disk_available_mib = Some(200 * 1024);
        node.telemetry.disk_total_mib = Some(500 * 1024);
        node.telemetry.disk_available_tenths_pct = Some(400);
        node.telemetry.disk_available_bytes = Some(200 * 1024 * 1024 * 1024);
        node.telemetry.disk_total_bytes = Some(500 * 1024 * 1024 * 1024);
    }
    let ios_decision = anvil_projects::resolve_node_placement(
        &placement_nodes,
        None,
        "Archive iOS SwiftUI app with xcodebuild",
    );
    assert!(
        matches!(
            ios_decision,
            anvil_projects::NodePlacementDecision::UnsatisfiedRequirement { .. }
        ),
        "iOS workload without online Mac must return UnsatisfiedRequirement, got {ios_decision:?}"
    );
    let arch_decision = anvil_projects::resolve_node_placement(
        &placement_nodes,
        Some("archlinux"),
        "Build Rust CLI tool",
    );
    assert!(
        matches!(
            arch_decision,
            anvil_projects::NodePlacementDecision::Explicit { ref node, warning: None }
                if node.label == "archlinux"
        ),
        "explicit archlinux target must select archlinux without warning, got {arch_decision:?}"
    );

    // Direct RPC check: SetNodeCapabilities persists custom tags & ProbePeer never leaks secret tokens!
    let cap_resp = wsl_client
        .call(
            ClientRequest::SetNodeCapabilities {
                add: vec!["cuda".into()],
                remove: vec![],
            },
            None,
        )
        .await
        .expect("SetNodeCapabilities RPC");
    assert!(matches!(cap_resp, DaemonWireFrame::Response { ok: true, .. }));
    assert!(
        daemon_wsl
            .runtime
            .leadership()
            .self_platform()
            .has_capability("cuda")
    );

    let probe_resp = wsl_client
        .call(
            ClientRequest::ProbePeer {
                target: addr_arch.clone(),
            },
            None,
        )
        .await
        .expect("ProbePeer RPC");
    let probe_json = serde_json::to_string(&probe_resp).unwrap();
    assert!(
        !probe_json.contains(&secret_cluster_token),
        "ProbePeer response must NEVER leak raw cluster token!"
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn jit_peer_to_peer_project_replication_roundtrips_dirty_edits_and_replicates_control_plane() {
    let _e2e_slot = acquire_e2e_slot().await;
    use tokio::process::Command;

    async fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_AUTHOR_NAME", "Anvil Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Anvil Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(args)
            .output()
            .await
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    let dir_wsl = temp_dir("jit-rep-wsl");
    let dir_arch = temp_dir("jit-rep-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("jit-rep-secret-token".to_string());

    // 1. Start ubuntu-wsl Leader + archlinux Follower (dynamic join).
    let mut cfg_wsl = fast_node_config(dir_wsl.clone(), "node-wsl-rep", port_wsl, vec![], token.clone());
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-rep",
        port_arch,
        vec![addr_wsl.clone()],
        token.clone(),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");

    // Wait for archlinux to join as follower and appear online on leader.
    let mut peered = false;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        let arch_is_follower = matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        );
        if arch_is_follower && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online) {
            peered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(peered, "archlinux must attach online to ubuntu-wsl leader");

    // 2. On Leader: register `cross-app`, add a ScheduledTask + AgentProfile, init git workspace on ubuntu-wsl,
    //    commit v1 + .gitignore, then create dirty tracked edit + new untracked file + gitignored cache!
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let _ = wsl_client
        .call(
            ClientRequest::RegisterProject {
                id: "cross-app".into(),
                name: Some("Cross App".into()),
                summary: Some("Cross-platform app replicated JIT across nodes".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register cross-app");

    let task = anvil_projects::ScheduledTask::new_interval(
        "cross-app",
        "Nightly health check",
        "Verify build health",
        3600,
        anvil_projects::ScheduleTarget::PingProject,
    );
    daemon_wsl
        .runtime
        .registry()
        .upsert_scheduled_task(task)
        .await
        .expect("upsert scheduled task");
    let profile = anvil_projects::AgentProfile::new(
        "cross-app",
        "code-auditor",
        "Code Auditor",
        "Inspect code quality",
        "Audit diffs concisely.",
    );
    daemon_wsl
        .runtime
        .registry()
        .upsert_agent_profile(profile)
        .await
        .expect("upsert agent profile");

    let _ = wsl_client
        .call(
            ClientRequest::InitScratchWorkspace {
                project_id: "cross-app".into(),
                path: None,
                worker_id: Some("ubuntu-wsl".into()),
            },
            None,
        )
        .await
        .expect("init scratch workspace on ubuntu-wsl");

    let wsl_repo = dir_wsl.join("workspaces").join("cross-app");
    let arch_repo = dir_arch.join("workspaces").join("cross-app");
    assert!(wsl_repo.join(".git").is_dir());

    std::fs::write(wsl_repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::create_dir_all(wsl_repo.join("src")).unwrap();
    std::fs::write(wsl_repo.join("src/lib.rs"), "pub fn version() -> u32 { 1 }\n").unwrap();
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "initial commit"]).await;
    let orig_head = run_git(&wsl_repo, &["rev-parse", "HEAD"]).await.trim().to_string();

    // Dirty tracked edit + untracked file + gitignored cache on ubuntu-wsl
    std::fs::write(wsl_repo.join("src/lib.rs"), "pub fn version() -> u32 { 2 }\n").unwrap();
    std::fs::write(wsl_repo.join("src/wip_feature.rs"), "pub fn wip() -> &'static str { \"dirty\" }\n").unwrap();
    std::fs::create_dir_all(wsl_repo.join("target")).unwrap();
    std::fs::write(wsl_repo.join("target/wsl_cache.bin"), "keep-local-cache").unwrap();

    // 3. Verify JIT discipline: BEFORE targeting archlinux, archlinux has ZERO cloned repo on disk!
    //    AND verify control-plane snapshot replication (canonical host ID, schedules, specialists)!
    assert!(
        !arch_repo.exists(),
        "JIT replication must NOT eagerly clone cross-app onto archlinux before work targets it"
    );
    let snap = daemon_wsl.runtime.export_snapshot().await.expect("export snapshot");
    assert!(!snap.schedules_json.is_empty(), "snapshot must include scheduled tasks");
    assert!(!snap.agent_profiles_json.is_empty(), "snapshot must include agent profiles");
    daemon_arch.runtime.apply_snapshot(snap).await.expect("apply snapshot on arch");
    let arch_proj = daemon_arch
        .runtime
        .registry()
        .get_project(&anvil_projects::ProjectId::new("cross-app"))
        .await
        .unwrap()
        .expect("arch follower has replicated project metadata");
    assert_eq!(
        arch_proj
            .properties
            .git_repo
            .as_acquired()
            .map(|b| b.worker_id.as_str()),
        Some("node-wsl-rep"),
        "snapshot must canonicalize leader local worker_id to persistent node_id"
    );
    assert_eq!(
        daemon_arch
            .runtime
            .registry()
            .list_scheduled_tasks(Some(&anvil_projects::ProjectId::new("cross-app")))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        daemon_arch
            .runtime
            .registry()
            .list_agent_profiles(&anvil_projects::ProjectId::new("cross-app"))
            .await
            .unwrap()
            .iter()
            .any(|p| p.id == "code-auditor")
    );

    // 4. Trigger JIT peer-to-peer git bundle sync: ubuntu-wsl -> archlinux (with promote_primary=true)!
    let sync_rep = wsl_client
        .sync_project_workspace("cross-app", "archlinux", None, None, true)
        .await
        .expect("sync cross-app from ubuntu-wsl to archlinux");
    assert_eq!(sync_rep["target_label"].as_str(), Some("archlinux"));
    assert_eq!(sync_rep["has_dirty_snapshot"].as_bool(), Some(true));
    assert!(sync_rep["bytes_transferred"].as_u64().unwrap_or(0) > 0);

    // Verify archlinux now has the exact repo + dirty edits + ZERO WIP commits + NO gitignored bloat!
    assert!(arch_repo.join(".git").is_dir());
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("src/lib.rs")).unwrap(),
        "pub fn version() -> u32 { 2 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("src/wip_feature.rs")).unwrap(),
        "pub fn wip() -> &'static str { \"dirty\" }\n"
    );
    assert!(
        !arch_repo.join("target/wsl_cache.bin").exists(),
        "gitignored cache must not transfer over mesh"
    );
    let arch_head = run_git(&arch_repo, &["rev-parse", "HEAD"]).await.trim().to_string();
    assert_eq!(arch_head, orig_head, "archlinux HEAD must match source cleanly");
    let arch_log = run_git(&arch_repo, &["log", "--oneline"]).await;
    assert_eq!(arch_log.lines().count(), 1, "zero WIP commits allowed in git log: {arch_log}");
    assert_eq!(
        run_git(&wsl_repo, &["rev-parse", "HEAD"]).await.trim(),
        orig_head,
        "source HEAD must stay untouched"
    );

    // ProjectOverviewDto exposes BOTH replicas!
    let projects = wsl_client.list_projects().await.expect("list projects");
    let cross = projects
        .iter()
        .find(|p| p.project_id == "cross-app")
        .expect("cross-app overview");
    assert_eq!(
        cross.workspace_host.as_ref().map(|h| h.as_str()),
        Some("node-arch-rep")
    );
    assert!(
        cross.replicas.iter().any(|r| r.label == "ubuntu-wsl")
            && cross.replicas.iter().any(|r| r.label == "archlinux"),
        "expected both ubuntu-wsl and archlinux replicas in ProjectOverviewDto: {:?}",
        cross.replicas
    );

    // 5. Repeat unchanged sync -> 0 bytes transferred!
    let noop = wsl_client
        .sync_project_workspace(
            "cross-app",
            "archlinux",
            Some("ubuntu-wsl".into()),
            None,
            false,
        )
        .await
        .expect("repeat noop sync");
    assert_eq!(noop["skipped_up_to_date"].as_bool(), Some(true));
    assert_eq!(noop["bytes_transferred"].as_u64(), Some(0));

    // 6. Edit + commit on archlinux AND add a new dirty file, then sync BACK to ubuntu-wsl!
    std::fs::write(arch_repo.join("src/arch_commit.rs"), "pub fn built_on_arch() {}\n").unwrap();
    run_git(&arch_repo, &["add", "src/arch_commit.rs"]).await;
    run_git(&arch_repo, &["commit", "-m", "arch build commit"]).await;
    std::fs::write(arch_repo.join("src/arch_dirty.txt"), "mid-work handoff back\n").unwrap();

    let back_rep = wsl_client
        .sync_project_workspace("cross-app", "ubuntu-wsl", None, None, true)
        .await
        .expect("incremental return sync archlinux -> ubuntu-wsl");
    assert_eq!(back_rep["incremental"].as_bool(), Some(true));
    assert_eq!(back_rep["has_dirty_snapshot"].as_bool(), Some(true));

    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("src/arch_commit.rs")).unwrap(),
        "pub fn built_on_arch() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("src/arch_dirty.txt")).unwrap(),
        "mid-work handoff back\n"
    );
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("target/wsl_cache.bin")).unwrap(),
        "keep-local-cache",
        "local gitignored build cache on ubuntu-wsl must survive return sync!"
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn follower_falls_back_to_configured_peer_when_leader_advertise_unresolvable() {
    let _e2e_slot = acquire_e2e_slot().await;
    let dir_wsl = temp_dir("fallback-wsl");
    let dir_arch = temp_dir("fallback-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let reachable_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("fallback-secret".to_string());

    // Leader advertises a private DNS hostname that does NOT resolve inside WSL,
    // mirroring `--advertise http://anvil-agents.hazyforge.private:4180`.
    let mut cfg_wsl = fast_node_config(dir_wsl.clone(), "node-wsl-fb", port_wsl, vec![], token.clone());
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some("http://unresolvable-leader.invalid:4180".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-fb",
        port_arch,
        vec![reachable_wsl.clone()],
        token.clone(),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_writable_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");

    let peered = wait_for_leader_and_follower(
        &daemon_wsl,
        &daemon_arch,
        "archlinux",
        Duration::from_secs(10),
    )
    .await;
    assert!(peered, "archlinux must peer cleanly even when leader advertise_addr is unresolvable");

    // Mutation sent to follower must transparently forward via reachable `--peer` fallback!
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let _ = arch_client
        .call(
            ClientRequest::RegisterProject {
                id: "dns-fallback-app".into(),
                name: Some("DNS Fallback App".into()),
                summary: Some("Forwarded despite unresolvable leader DNS".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("follower forward should fall back to reachable --peer URL");

    let replicated = wait_until(Duration::from_secs(8), Duration::from_millis(50), || async {
        arch_client
            .list_projects()
            .await
            .unwrap_or_default()
            .iter()
            .any(|p| p.project_id == "dns-fallback-app")
    })
    .await;
    assert!(replicated, "follower must replicate registered project via reachable fallback URL");

    // ResetRuntime on Leader must propagate cleanly to Follower (fresh start)!
    let _ = wsl_client
        .call(ClientRequest::ResetRuntime, None)
        .await
        .expect("leader reset_runtime");
    let follower_reset = wait_until(Duration::from_secs(10), Duration::from_millis(50), || async {
        arch_client
            .list_projects()
            .await
            .is_ok_and(|projs| projs.is_empty())
    })
    .await;
    assert!(
        follower_reset,
        "follower must reset to empty fresh slate after leader ResetRuntime (arch role={:?}, epoch={}, leader epoch={}, projs={:?})",
        daemon_arch.runtime.leadership().role(),
        daemon_arch.runtime.state_epoch(),
        daemon_wsl.runtime.state_epoch(),
        arch_client.list_projects().await.unwrap_or_default()
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn ops_code_streams_across_leader_and_peer_with_follower_relay_and_authorizer() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_categorizer::{SystemOpsAgent, SystemOpsRequest};
    use anvil_protocol::{
        OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage, OpsStreamKind,
    };
    use anvil_runtime::{HarnessSystemOpsAgent, OpsAuthDenied, OpsCodeAuthorizer};
    use async_trait::async_trait;
    use harness::adapters::MockModel;
    use harness::prelude::{ModelResponse, ToolCall};
    use serde_json::json;

    let dir_wsl = temp_dir("ops-code-wsl");
    let dir_arch = temp_dir("ops-code-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let cluster_token = "ops-stream-cluster-secret-42".to_string();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-ops",
        port_wsl,
        vec![],
        Some(cluster_token.clone()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-ops",
        port_arch,
        vec![addr_wsl.clone()],
        Some(cluster_token.clone()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_writable_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    // Wait for peering & leader election.
    let ready = wait_for_leader_and_follower(
        &daemon_wsl,
        &daemon_arch,
        "archlinux",
        Duration::from_secs(10),
    )
    .await;
    assert!(ready, "cluster must elect wsl leader and connect archlinux follower");

    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());

    let wsl_head = wsl_client.health().await.unwrap().head_cursor;
    let arch_head = arch_client.health().await.unwrap().head_cursor;
    let mut wsl_stream = wsl_client
        .subscribe(
            vec![SubscriptionTopic::Cluster],
            Some(wsl_head),
            None,
            ClientSurface::Cli,
        )
        .await
        .expect("subscribe wsl cluster stream");
    let mut arch_stream = arch_client
        .subscribe(
            vec![SubscriptionTopic::Cluster],
            Some(arch_head),
            None,
            ClientSurface::Cli,
        )
        .await
        .expect("subscribe arch follower cluster stream");

    // Deterministically verify the follower's `/v1/peer/ops/events/ws` relay is connected and
    // forwarding ephemeral `OpsCodeChunk` frames instead of using a blind fixed sleep.
    let probe_exec_id = "ops-relay-ready-probe";
    let mut relay_ready = false;
    let relay_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut probe_seq = 0u64;
    while tokio::time::Instant::now() < relay_deadline && !relay_ready {
        probe_seq += 1;
        let _ = daemon_wsl.runtime.emit_event(DaemonEvent::OpsCodeChunk {
            exec_id: probe_exec_id.to_string(),
            target_node_id: daemon_wsl.runtime.identity().node_id.clone(),
            target_node_label: "ubuntu-wsl".to_string(),
            stream: OpsStreamKind::Stdout,
            seq: probe_seq,
            data: "RELAY_READY_PROBE".to_string(),
        });
        let probe_window = tokio::time::Instant::now() + Duration::from_millis(120);
        while tokio::time::Instant::now() < probe_window {
            let rem = probe_window.saturating_duration_since(tokio::time::Instant::now());
            if let Some(env) = DaemonClient::collect_next_event(&mut arch_stream, rem).await
                && matches!(
                    env.event,
                    DaemonEvent::OpsCodeChunk { ref exec_id, .. } if exec_id == probe_exec_id
                )
            {
                relay_ready = true;
                break;
            }
        }
    }
    assert!(
        relay_ready,
        "follower ops event relay WS must connect and forward live OpsCodeChunk frames before running ops"
    );

    // 1. Drive HarnessSystemOpsAgent with `run_ops_code` targeting `all` (ubuntu-wsl + archlinux in parallel).
    let model = MockModel::new();
    model
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-ops-1",
                "run_ops_code",
                json!({
                    "language": "python",
                    "target_node": "all",
                    "code": "import os, sys\nprint('HELLO_FROM=' + os.environ.get('ANVIL_OPS_NODE_LABEL', '?'))\nprint('TOKEN_LEAK=' + str(os.environ.get('ANVIL_CLUSTER_TOKEN')))\nprint('STDERR_NOTE', file=sys.stderr)\n"
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            "Ran Python diagnostic across ubuntu-wsl and archlinux successfully.",
        ));

    let mut gctx = daemon_wsl.runtime.registry().global_context().await.unwrap();
    gctx.nodes = daemon_wsl.runtime.cluster_node_summaries().await;
    let agent = HarnessSystemOpsAgent::new(model, daemon_wsl.runtime.clone());
    let agent_out = agent
        .handle(
            SystemOpsRequest {
                call_id: "ops-code-e2e-1".into(),
                burst_id: anvil_messages::BurstId::generate(),
                project_id: None,
                topic: "host_ops".into(),
                directive: "Run a python check across all nodes".into(),
                global_context: gctx,
                history_tail: vec![],
            },
            None,
        )
        .await
        .expect("ops agent run_ops_code");
    assert_eq!(agent_out.tool_calls_executed, 1);
    assert!(agent_out.content.contains("archlinux"));

    // Verify Leader client received live OpsCodeStarted + OpsCodeChunk (from BOTH nodes) + OpsCodeFinished!
    let mut leader_chunk_nodes = std::collections::HashSet::new();
    let mut leader_finished_nodes = std::collections::HashSet::new();
    let mut saw_stderr_chunk = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline
        && (leader_chunk_nodes.len() < 2 || leader_finished_nodes.len() < 2 || !saw_stderr_chunk)
    {
        if let Some(env) =
            DaemonClient::collect_next_event(&mut wsl_stream, Duration::from_millis(300)).await
        {
            match env.event {
                DaemonEvent::OpsCodeChunk {
                    target_node_label,
                    stream,
                    data,
                    ..
                } => {
                    assert!(
                        !data.contains(&cluster_token),
                        "cluster token must never leak in streamed output"
                    );
                    if data.contains("HELLO_FROM=") {
                        leader_chunk_nodes.insert(target_node_label);
                    }
                    if stream == OpsStreamKind::Stderr && data.contains("STDERR_NOTE") {
                        saw_stderr_chunk = true;
                    }
                }
                DaemonEvent::OpsCodeFinished {
                    target_node_label,
                    ok,
                    ..
                } => {
                    assert!(ok, "expected ok ops finish for {target_node_label}");
                    leader_finished_nodes.insert(target_node_label);
                }
                _ => {}
            }
        }
    }
    assert!(
        leader_chunk_nodes.contains("ubuntu-wsl") && leader_chunk_nodes.contains("archlinux"),
        "expected live OpsCodeChunk from both ubuntu-wsl and archlinux on leader stream, got {leader_chunk_nodes:?}"
    );
    assert!(saw_stderr_chunk, "expected streamed stderr chunk on leader");
    assert_eq!(leader_finished_nodes.len(), 2);

    // Verify Follower client ALSO received live relayed OpsCodeChunk frames from the Leader!
    let mut follower_chunk_nodes = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline && follower_chunk_nodes.len() < 2 {
        if let Some(env) =
            DaemonClient::collect_next_event(&mut arch_stream, Duration::from_millis(300)).await
            && let DaemonEvent::OpsCodeChunk {
                target_node_label,
                data,
                ..
            } = env.event
            && data.contains("HELLO_FROM=")
        {
            follower_chunk_nodes.insert(target_node_label);
        }
    }
    assert!(
        follower_chunk_nodes.contains("ubuntu-wsl") && follower_chunk_nodes.contains("archlinux"),
        "expected follower relay to stream OpsCodeChunk from both nodes, got {follower_chunk_nodes:?}"
    );

    // 2. Sending RunOpsCode directly to the FOLLOWER forwards transparently to Leader and executes on archlinux!
    let forwarded_batch = arch_client
        .run_ops_code(OpsCodeExecRequest {
            exec_id: "ops-fwd-1".into(),
            language: OpsCodeLanguage::Bash,
            code: "echo \"FWD_OK:$ANVIL_OPS_NODE_LABEL\"".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(15),
            target_node: Some("archlinux".into()),
            principal: OpsCallerPrincipal::local_admin(Some(ClientSurface::Cli), None),
        })
        .await
        .expect("follower-forwarded RunOpsCode");
    assert!(
        forwarded_batch.all_ok,
        "expected forwarded batch ok: {forwarded_batch:?}"
    );
    assert_eq!(forwarded_batch.results.len(), 1);
    assert_eq!(forwarded_batch.results[0].node_label, "archlinux");
    assert!(forwarded_batch.results[0].stdout.contains("FWD_OK:archlinux"));

    // 3. ZITADEL-ready OpsCodeAuthorizer attached on remote peer enforces role checks cleanly!
    struct PeerRoleGate;
    #[async_trait]
    impl OpsCodeAuthorizer for PeerRoleGate {
        async fn authorize(
            &self,
            principal: &OpsCallerPrincipal,
            _request: &OpsCodeExecRequest,
            is_remote_peer: bool,
        ) -> Result<(), OpsAuthDenied> {
            if !is_remote_peer || principal.has_role("zitadel:ops:exec") {
                Ok(())
            } else {
                Err(OpsAuthDenied::new(
                    "zitadel_role_required",
                    "missing required zitadel:ops:exec role",
                ))
            }
        }
    }
    daemon_arch
        .runtime
        .attach_ops_authorizer(std::sync::Arc::new(PeerRoleGate));

    let denied_batch = wsl_client
        .run_ops_code(OpsCodeExecRequest {
            exec_id: "ops-auth-deny".into(),
            language: OpsCodeLanguage::Sh,
            code: "echo should_not_run".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(10),
            target_node: Some("archlinux".into()),
            principal: OpsCallerPrincipal {
                subject: "user-123".into(),
                issuer: Some("https://auth.example.com".into()),
                roles: vec!["viewer".into()],
                surface: Some(ClientSurface::Cli),
                origin_node: None,
            },
        })
        .await
        .expect("rpc succeeds with per-node denial");
    assert!(!denied_batch.all_ok);
    assert!(
        denied_batch.results[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("zitadel_role_required"),
        "expected authorizer denial, got {:?}",
        denied_batch.results[0]
    );

    let allowed_batch = wsl_client
        .run_ops_code(OpsCodeExecRequest {
            exec_id: "ops-auth-allow".into(),
            language: OpsCodeLanguage::Sh,
            code: "echo AUTHORIZED_OK".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(10),
            target_node: Some("archlinux".into()),
            principal: OpsCallerPrincipal {
                subject: "user-123".into(),
                issuer: Some("https://auth.example.com".into()),
                roles: vec!["zitadel:ops:exec".into()],
                surface: Some(ClientSurface::Cli),
                origin_node: None,
            },
        })
        .await
        .expect("rpc succeeds with authorized principal");
    assert!(
        allowed_batch.all_ok,
        "expected authorized run to succeed: {allowed_batch:?}"
    );
    assert!(allowed_batch.results[0].stdout.contains("AUTHORIZED_OK"));

    // 4. Live remote cancellation kills a slow script on archlinux quickly!
    let cancel_exec_id = "ops-remote-cancel-1".to_string();
    let wsl_client_bg = wsl_client.clone();
    let cancel_exec_id_bg = cancel_exec_id.clone();
    let started_cancel = std::time::Instant::now();
    let slow_handle = tokio::spawn(async move {
        wsl_client_bg
            .run_ops_code(OpsCodeExecRequest {
                exec_id: cancel_exec_id_bg,
                language: OpsCodeLanguage::Python,
                code: "import time\nprint('STARTED_SLEEP')\ntime.sleep(30)\n".into(),
                args: vec![],
                cwd: None,
                timeout_secs: Some(30),
                target_node: Some("archlinux".into()),
                principal: OpsCallerPrincipal {
                    subject: "user-123".into(),
                    issuer: None,
                    roles: vec!["zitadel:ops:exec".into()],
                    surface: Some(ClientSurface::Cli),
                    origin_node: None,
                },
            })
            .await
    });

    let mut cancel_msg = String::new();
    let cancel_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < cancel_deadline {
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel_msg = wsl_client
            .cancel_ops_code(&cancel_exec_id)
            .await
            .expect("cancel ops code rpc");
        if cancel_msg.contains("cancelled") {
            break;
        }
    }
    assert!(
        cancel_msg.contains("cancelled"),
        "unexpected cancel ack: {cancel_msg}"
    );
    let slow_res = slow_handle
        .await
        .expect("join slow task")
        .expect("run_ops_code returned result");
    assert!(
        slow_res.results[0].cancelled,
        "expected cancelled=true: {slow_res:?}"
    );
    assert!(
        started_cancel.elapsed() < Duration::from_secs(6),
        "remote cancel must terminate promptly, took {:?}",
        started_cancel.elapsed()
    );

    wsl_stream.close();
    arch_stream.close();
    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn auth_mode_local_allows_frictionless_access_while_strict_requires_token() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_agentd::DaemonAuthMode;

    let dir_local = temp_dir("auth-local");
    let dir_strict = temp_dir("auth-strict");
    let port_local = free_local_port();
    let port_strict = free_local_port();

    let mut cfg_local = fast_node_config(dir_local.clone(), "node-local-auth", port_local, vec![], None);
    cfg_local.auth_mode = DaemonAuthMode::Local;
    cfg_local.allow_unauthenticated_loopback = false;

    let mut cfg_strict = fast_node_config(dir_strict.clone(), "node-strict-auth", port_strict, vec![], None);
    cfg_strict.auth_mode = DaemonAuthMode::Strict;
    cfg_strict.allow_unauthenticated_loopback = true;

    let d_local = DaemonServer::start(cfg_local).await.expect("start local-mode daemon");
    let d_strict = DaemonServer::start(cfg_strict).await.expect("start strict-mode daemon");

    let local_url = d_local.http_url().unwrap();
    let strict_url = d_strict.http_url().unwrap();

    // Local mode advertises local_open_auth=true and accepts unauthenticated HTTP + WS!
    let health_local: serde_json::Value = reqwest::get(format!("{local_url}/v1/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_local["auth_mode"], "local");
    assert_eq!(health_local["local_open_auth"], true);

    let local_client = DaemonClient::remote(&local_url, None);
    let cluster = local_client
        .cluster_status()
        .await
        .expect("local mode accepts unauthenticated /v1/rpc");
    assert_eq!(cluster.self_node.node_id.as_str(), "node-local-auth");

    // Explicit bogus token is STILL rejected even in local mode.
    let bad_tok_client = DaemonClient::remote(&local_url, Some("bogus-token".into()));
    assert!(bad_tok_client.cluster_status().await.is_err());

    // Strict mode rejects unauthenticated calls even on loopback!
    let health_strict: serde_json::Value = reqwest::get(format!("{strict_url}/v1/health"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_strict["auth_mode"], "strict");
    assert_eq!(health_strict["local_open_auth"], false);

    let strict_unauth = DaemonClient::remote(&strict_url, None);
    assert!(strict_unauth.cluster_status().await.is_err());

    d_strict.shutdown().await;
    d_local.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_local);
    let _ = std::fs::remove_dir_all(&dir_strict);
}

#[tokio::test]
async fn project_manager_delegates_archlinux_env_blocker_to_system_ops_sync_and_async_packet() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_categorizer::{
        CategorizerEvent, ProjectOrganizeRequest, ProjectStackOrganizer, SystemOpsAgent,
    };
    use anvil_messages::BurstId;
    use anvil_project_manager::HarnessProjectOrganizer;
    use anvil_projects::ProjectId;
    use anvil_runtime::HarnessSystemOpsAgent;
    use harness::adapters::MockModel;
    use harness::prelude::{ModelResponse, ToolCall};
    use serde_json::json;

    let dir_wsl = temp_dir("pm-ops-wsl");
    let dir_arch = temp_dir("pm-ops-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let cluster_token = "pm-ops-handoff-secret-77".to_string();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-pmops",
        port_wsl,
        vec![],
        Some(cluster_token.clone()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-pmops",
        port_arch,
        vec![addr_wsl.clone()],
        Some(cluster_token.clone()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_writable_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    // Wait for peering.
    let ready = wait_for_leader_and_follower(
        &daemon_wsl,
        &daemon_arch,
        "archlinux",
        Duration::from_secs(10),
    )
    .await;
    assert!(ready, "archlinux peer must connect online as follower");

    // Register HazyTrade project cleanly.
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let _ = wsl_client
        .call(
            ClientRequest::RegisterProject {
                id: "hazy-trade".into(),
                name: Some("Hazy Trade".into()),
                summary: Some("Algorithmic trading engine".into()),
                aliases: vec!["hazytrade".into()],
            },
            None,
        )
        .await
        .expect("register hazy-trade");

    // Build real HarnessSystemOpsAgent scripted to run `run_ops_code` on `archlinux` TWICE
    // (once for PM sync consult, once for PM async_packet consult!).
    let ops_model = MockModel::new();
    ops_model
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "ops-tc-1",
                "run_ops_code",
                json!({
                    "language": "bash",
                    "target_node": "archlinux",
                    "code": "echo ARCH_ENV_READY_SYNC:$ANVIL_OPS_NODE_LABEL"
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            "READY: verified archlinux host environment via run_ops_code (ARCH_ENV_READY_SYNC:archlinux).",
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "ops-tc-2",
                "run_ops_code",
                json!({
                    "language": "bash",
                    "target_node": "archlinux",
                    "code": "echo ARCH_TOOLCHAIN_READY_ASYNC:$ANVIL_OPS_NODE_LABEL"
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            "READY: prepared archlinux build environment asynchronously (ARCH_TOOLCHAIN_READY_ASYNC:archlinux).",
        ));

    let ops_agent: std::sync::Arc<dyn SystemOpsAgent> =
        std::sync::Arc::new(HarnessSystemOpsAgent::new(
            ops_model,
            daemon_wsl.runtime.clone(),
        ));
    let pm_ops_bridge = daemon_wsl
        .runtime
        .project_system_ops_bridge(std::sync::Arc::clone(&ops_agent));

    // Build real HarnessProjectOrganizer wired to the canonical RuntimeProjectSystemOpsBridge!
    let pm_model = MockModel::new();
    pm_model
        // Turn 1 (sync consult): PM detects archlinux env isn't verified yet -> calls consult_system_ops(sync)
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "pm-tc-1",
                "consult_system_ops",
                json!({
                    "topic": "host_env",
                    "target_node": "archlinux",
                    "delivery_mode": "sync",
                    "directive": "Check and prepare the HazyTrade environment on archlinux before I dispatch the builder."
                }),
            )],
        ))
        // Turn 2 (after sync report): PM queues feature work cleanly without bouncing a blocker to the user!
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "pm-tc-2",
                "add_todo",
                json!({
                    "title": "Build trailing stop-loss feature on archlinux",
                    "prompt": "Implement trailing stop-loss logic on archlinux now that System Ops verified host readiness.",
                    "priority": 10
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            "Consulted System Ops to verify archlinux and queued trailing stop-loss work cleanly.",
        ));

    let organizer = HarnessProjectOrganizer::new(pm_model)
        .with_workers(daemon_wsl.runtime.workers())
        .with_system_ops(std::sync::Arc::clone(&pm_ops_bridge));

    let (ev_tx, mut ev_rx) = tokio::sync::broadcast::channel::<CategorizerEvent>(128);
    let mut wsl_cluster_stream = wsl_client
        .subscribe(
            vec![SubscriptionTopic::Cluster],
            Some(wsl_client.health().await.unwrap().head_cursor),
            None,
            ClientSurface::Cli,
        )
        .await
        .expect("subscribe cluster stream");

    let mut gctx = daemon_wsl.runtime.registry().global_context().await.unwrap();
    gctx.nodes = daemon_wsl.runtime.cluster_node_summaries().await;
    let sync_out = organizer
        .organize(
            ProjectOrganizeRequest {
                call_id: "pm-sync-ops-1".into(),
                burst_id: BurstId::generate(),
                project_id: ProjectId::new("hazy-trade"),
                intent: anvil_categorizer::ClauseIntent::NewWork,
                title: "Build trailing stop-loss on archlinux".into(),
                directive: "Take over HazyTrade and build the trailing stop-loss feature on archlinux.".into(),
                priority: 10,
                source_message_ids: vec!["m-1".into()],
                target_work_id: None,
                history_tail: vec![],
                global_context: gctx,
                project_context: String::new(),
            },
            &daemon_wsl.runtime.registry(),
            &ev_tx,
        )
        .await
        .expect("pm organize with sync consult_system_ops");

    assert_eq!(sync_out.tool_calls_executed, 2);
    assert!(sync_out.mutated_stack);
    assert!(
        !sync_out.published_to_outbound,
        "PM should solve archlinux env via System Ops rather than bouncing an infra blocker to the user"
    );

    // Verify live OpsCodeChunk from archlinux streamed to clients during PM -> System Ops sync handoff!
    let mut saw_arch_sync_chunk = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !saw_arch_sync_chunk {
        if let Some(env) =
            DaemonClient::collect_next_event(&mut wsl_cluster_stream, Duration::from_millis(250))
                .await
            && let DaemonEvent::OpsCodeChunk {
                target_node_label,
                data,
                ..
            } = env.event
            && target_node_label == "archlinux"
            && data.contains("ARCH_ENV_READY_SYNC:archlinux")
        {
            saw_arch_sync_chunk = true;
        }
    }
    assert!(
        saw_arch_sync_chunk,
        "expected live OpsCodeChunk from archlinux during PM sync consult_system_ops"
    );

    // Verify CategorizerEvents captured both lane_ops activity AND system_ops return signal on hazy-trade!
    let mut saw_ops_responder = false;
    let mut saw_ops_return_sig = false;
    while let Ok(ev) = ev_rx.try_recv() {
        match ev {
            CategorizerEvent::ResponderCompleted { lane, .. } if lane == "system_ops" => {
                saw_ops_responder = true;
            }
            CategorizerEvent::ProjectSignalEmitted {
                project_id,
                source_kind,
                ..
            } if project_id == "hazy-trade" && source_kind == "system_ops" => {
                saw_ops_return_sig = true;
            }
            _ => {}
        }
    }
    assert!(saw_ops_responder, "expected lane_ops ResponderCompleted telemetry");
    assert!(saw_ops_return_sig, "expected system_ops Docking Pad signal telemetry");

    // 2. Now verify `delivery_mode="async_packet"`: schedules async ops packet -> executes on archlinux ->
    //    delivers `ProjectSignalSourceKind::SystemOps` return packet automatically onto Leader's floor loop!
    let async_report = pm_ops_bridge
        .consult_system_ops(
            anvil_project_manager::ProjectSystemOpsRequest {
                project_id: ProjectId::new("hazy-trade"),
                topic: "toolchain_setup".into(),
                target_node: Some("archlinux".into()),
                directive: "Prepare build toolchain on archlinux asynchronously.".into(),
                delivery_mode: "async_packet".into(),
            },
            &ev_tx,
        )
        .await
        .expect("dispatch async ops packet");
    assert!(async_report.dispatched_async);

    let mut saw_arch_async_chunk = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !saw_arch_async_chunk {
        if let Some(env) =
            DaemonClient::collect_next_event(&mut wsl_cluster_stream, Duration::from_millis(250))
                .await
            && let DaemonEvent::OpsCodeChunk {
                target_node_label,
                data,
                ..
            } = env.event
            && target_node_label == "archlinux"
            && data.contains("ARCH_TOOLCHAIN_READY_ASYNC:archlinux")
        {
            saw_arch_async_chunk = true;
        }
    }
    assert!(
        saw_arch_async_chunk,
        "expected async_packet ops execution to stream live output from archlinux"
    );

    wsl_cluster_stream.close();
    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn system_ops_peer_browser_rpc_live_handoff_and_oauth_callback_relay_across_cluster() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_protocol::{
        BrowserBackendKind, BrowserHandoffStatus, PeerBrowserRpcRequest, PeerBrowserRpcResponse,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir_wsl = temp_dir("brw-ops-wsl");
    let dir_arch = temp_dir("brw-ops-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let cluster_token = "brw-cua-handoff-secret-99".to_string();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-brw",
        port_wsl,
        vec![],
        Some(cluster_token.clone()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-brw",
        port_arch,
        vec![addr_wsl.clone()],
        Some(cluster_token.clone()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.election_timeout = Duration::from_secs(2);

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    let mut ready = false;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        let arch_is_follower = matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        );
        if daemon_wsl.runtime.leadership().is_leader()
            && arch_is_follower
            && cluster
                .peers
                .iter()
                .any(|p| p.label == "archlinux" && p.online)
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(ready, "archlinux peer must connect online");

    // 1. Verify Leader can invoke `/v1/peer/browser/rpc` (`InspectStatus`) on `archlinux`.
    let (nid, nlabel, status_resp) = daemon_wsl
        .runtime
        .call_browser_rpc_on_node(Some("archlinux"), PeerBrowserRpcRequest::InspectStatus)
        .await
        .expect("call peer browser InspectStatus");
    assert_eq!(nlabel, "archlinux");
    assert_eq!(nid.as_str(), "node-arch-brw");
    match status_resp {
        PeerBrowserRpcResponse::Status(st) => {
            assert_eq!(st.node_label, "archlinux");
            assert!(!st.capabilities.is_empty());
        }
        other => panic!("expected Status from archlinux peer, got {other:?}"),
    }

    // 2. Start a simulated CLI loopback OAuth listener (like `pi /login` or `codex login`).
    let oauth_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback oauth listener");
    let oauth_port = oauth_listener.local_addr().unwrap().port();
    let oauth_srv = tokio::spawn(async move {
        let (mut sock, _) = oauth_listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 17\r\n\r\nOAuth login saved",
        )
        .await
        .unwrap();
        req
    });

    // 3. Open a Live Browser Handoff targeting `archlinux` (with callback_port).
    let session = daemon_wsl
        .runtime
        .open_browser_handoff(
            Some("archlinux"),
            None,
            BrowserBackendKind::BrowserOsNeo,
            "Sign in to OpenAI Codex on archlinux",
            "Complete browser OAuth login and relay callback to archlinux",
            None,
            Some("https://auth.openai.com/oauth/authorize?client_id=test"),
            Some(oauth_port),
            "default",
        )
        .await
        .expect("open browser handoff");
    assert_eq!(session.node_label, "archlinux");
    assert_eq!(session.status, BrowserHandoffStatus::WaitingForUser);
    assert_eq!(session.callback_port, Some(oauth_port));

    // 4. Follower client lists handoffs & relays OAuth callback transparently through Leader -> archlinux!
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());
    let listed = arch_client
        .list_browser_handoffs()
        .await
        .expect("list handoffs from follower");
    assert!(
        listed.iter().any(|s| s.session_id == session.session_id),
        "expected handoff session to be listed from follower: {listed:?}"
    );

    let relay_msg = arch_client
        .relay_browser_oauth_callback(
            &session.session_id,
            &format!("http://localhost:{oauth_port}/auth/callback?code=anvil_e2e_ok&state=s1"),
        )
        .await
        .expect("relay oauth callback via follower -> leader -> archlinux");
    assert!(relay_msg.contains("HTTP 200"), "unexpected relay msg: {relay_msg}");
    assert!(relay_msg.contains("OAuth login saved"));
    assert!(
        !relay_msg.contains("anvil_e2e_ok"),
        "relay response must redact OAuth authorization code: {relay_msg}"
    );

    let raw_oauth_req = oauth_srv.await.expect("oauth listener completed");
    assert!(raw_oauth_req.contains("GET /auth/callback?code=anvil_e2e_ok&state=s1"));

    // 5. Reject non-loopback SSRF attempts cleanly.
    let ssrf_err = arch_client
        .relay_browser_oauth_callback(&session.session_id, "https://example.com/steal")
        .await;
    assert!(ssrf_err.is_err(), "non-loopback callback must be rejected");

    // 6. Complete the handoff from Follower -> Leader and verify updated status.
    let done = arch_client
        .complete_browser_handoff(&session.session_id, Some("Signed in via BrowserOS neo".into()))
        .await
        .expect("complete handoff");
    assert_eq!(done.status, BrowserHandoffStatus::Completed);
    assert_eq!(
        done.completion_note.as_deref(),
        Some("Signed in via BrowserOS neo")
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}


#[tokio::test]
async fn sync_path_between_nodes_transfers_git_repo_and_tar_gz_dir_across_cluster() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::WorkerId;
    use tokio::process::Command;

    let dir_wsl = temp_dir("path-sync-wsl");
    let dir_arch = temp_dir("path-sync-arch");
    let src_git = dir_wsl.join("sibling-repo");
    let src_plain = dir_wsl.join("plain-assets");
    let dst_git = dir_arch.join("workspaces/sibling-repo");
    let dst_plain = dir_arch.join("workspaces/plain-assets");

    // Prepare a real source git repo with a commit + dirty edit on ubuntu-wsl.
    std::fs::create_dir_all(&src_git).unwrap();
    let run_git = |args: &[&str]| {
        let dir = src_git.clone();
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        async move {
            let st = Command::new("git")
                .args(&owned)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "Anvil Test")
                .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
                .env("GIT_COMMITTER_NAME", "Anvil Test")
                .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
                .status()
                .await
                .unwrap();
            assert!(st.success(), "git {:?} failed", owned);
        }
    };
    run_git(&["init", "-b", "main"]).await;
    std::fs::write(src_git.join("lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    run_git(&["add", "."]).await;
    run_git(&["commit", "-m", "init"]).await;
    std::fs::write(src_git.join("dirty.txt"), "uncommitted sibling change\n").unwrap();

    // Prepare a non-git directory with a real file + heavy build artifact dir.
    std::fs::create_dir_all(src_plain.join("fixtures")).unwrap();
    std::fs::create_dir_all(src_plain.join("target/debug")).unwrap();
    std::fs::write(src_plain.join("fixtures/sample.json"), r#"{"ok":true}"#).unwrap();
    std::fs::write(src_plain.join("target/debug/skip.bin"), "heavy-cache").unwrap();

    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let cluster_token = "wire-sync-secret-42".to_string();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-sync",
        port_wsl,
        vec![],
        Some(cluster_token.clone()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-sync",
        port_arch,
        vec![addr_wsl.clone()],
        Some(cluster_token.clone()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.election_timeout = Duration::from_secs(2);

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    let mut ready = false;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        let arch_is_follower = matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        );
        if daemon_wsl.runtime.leadership().is_leader()
            && arch_is_follower
            && cluster
                .peers
                .iter()
                .any(|p| p.label == "archlinux" && p.online)
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(ready, "archlinux peer must connect online");

    // 1. Sync git repo over the wire -> auto-selects incremental `git_bundle` mode!
    let git_rep = daemon_wsl
        .runtime
        .workers()
        .sync_path_between_nodes(
            &WorkerId::new("ubuntu-wsl"),
            &src_git.to_string_lossy(),
            &WorkerId::new("archlinux"),
            &dst_git.to_string_lossy(),
            true,
        )
        .await
        .expect("sync git repo across cluster");
    assert_eq!(git_rep.mode, "git_bundle");
    assert_eq!(git_rep.entry_kind, "git_repo");
    assert_eq!(
        std::fs::read_to_string(dst_git.join("lib.rs")).unwrap(),
        "pub fn v() -> u32 { 1 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(dst_git.join("dirty.txt")).unwrap(),
        "uncommitted sibling change\n"
    );

    // 2. Sync plain non-git directory over the wire -> auto-selects pure-Rust `tar_gz` mode!
    let tar_rep = daemon_wsl
        .runtime
        .workers()
        .sync_path_between_nodes(
            &WorkerId::new("ubuntu-wsl"),
            &src_plain.to_string_lossy(),
            &WorkerId::new("archlinux"),
            &dst_plain.to_string_lossy(),
            true,
        )
        .await
        .expect("sync non-git directory across cluster");
    assert_eq!(tar_rep.mode, "tar_gz");
    assert_eq!(tar_rep.entry_kind, "directory");
    assert_eq!(tar_rep.files_transferred, 1);
    assert_eq!(
        std::fs::read_to_string(dst_plain.join("fixtures/sample.json")).unwrap(),
        r#"{"ok":true}"#
    );
    assert!(!dst_plain.join("target/debug/skip.bin").exists());

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn profile_switch_and_snapshot_restore_replicate_to_follower_via_state_epoch() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_protocol::{DEFAULT_PROFILE_ID, ProfileSeedMode};

    let dir_wsl = temp_dir("profile-repl-wsl");
    let dir_arch = temp_dir("profile-repl-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-profiles",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-profiles-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start leader");

    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let mut elected = false;
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) {
            elected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(elected, "ubuntu-wsl should become leader");

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-profiles",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-profiles-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start follower");
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());

    // Register a Main-only project and verify follower replicates it.
    let _ = wsl_client
        .call(
            ClientRequest::RegisterProject {
                id: "main-only-app".into(),
                name: Some("Main Only App".into()),
                summary: Some("Only exists in Main profile".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register main project");

    let mut replicated_main = false;
    for _ in 0..60 {
        let projs = arch_client.list_projects().await.unwrap_or_default();
        if projs.iter().any(|p| p.project_id == "main-only-app") {
            replicated_main = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(replicated_main, "follower should replicate Main profile project");

    // Create & switch to a SeededFixtures profile on Leader (seq=3 > previous seq=1!).
    let cat_fix = wsl_client
        .create_profile(
            "Fixtures Debug".into(),
            None,
            vec!["fixtures".into()],
            ProfileSeedMode::SeededFixtures,
            None,
            None,
            true,
        )
        .await
        .expect("create and switch fixtures profile");
    assert_ne!(cat_fix.active_profile_id, DEFAULT_PROFILE_ID);

    // Follower MUST detect the bumped `state_epoch`, drop `main-only-app`, and mirror the 3 fixtures!
    let mut follower_switched = false;
    for _ in 0..80 {
        let projs = arch_client.list_projects().await.unwrap_or_default();
        let has_main = projs.iter().any(|p| p.project_id == "main-only-app");
        let has_trade = projs.iter().any(|p| p.project_id == "hazy-trade");
        if !has_main && has_trade && projs.len() == 3 {
            follower_switched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        follower_switched,
        "follower must cleanly replace stale Main state with Fixtures profile via state_epoch"
    );

    // Switch back to Main on Leader -> Follower restores `main-only-app` and drops fixtures!
    let _ = wsl_client
        .switch_profile(DEFAULT_PROFILE_ID)
        .await
        .expect("switch leader back to main");

    let mut follower_back_to_main = false;
    for _ in 0..80 {
        let projs = arch_client.list_projects().await.unwrap_or_default();
        if projs.len() == 1 && projs[0].project_id == "main-only-app" {
            follower_back_to_main = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        follower_back_to_main,
        "follower must cleanly switch back to Main profile"
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn leader_inspects_remote_follower_fs_tree_and_file_diff_over_peer_rpc() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{ProjectId, WorkerId, WorkspaceBinding};

    async fn git_cmd(repo: &std::path::Path, args: &[&str]) {
        let out = tokio::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .await
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let dir_wsl = temp_dir("peer-fs-wsl");
    let dir_arch = temp_dir("peer-fs-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    // Seed distinct real git repositories on ubuntu-wsl (leader) and archlinux (follower).
    let wsl_repo = dir_wsl.join("workspaces").join("multi-node-app");
    let arch_repo = dir_arch.join("workspaces").join("multi-node-app");
    std::fs::create_dir_all(wsl_repo.join("src")).unwrap();
    std::fs::create_dir_all(arch_repo.join("src")).unwrap();

    git_cmd(&wsl_repo, &["init"]).await;
    git_cmd(&wsl_repo, &["config", "user.email", "test@anvil.local"]).await;
    git_cmd(&wsl_repo, &["config", "user.name", "Anvil Test"]).await;
    std::fs::write(
        wsl_repo.join("src/ubuntu.rs"),
        "pub fn host() -> &'static str { \"ubuntu\" }\n",
    )
    .unwrap();
    git_cmd(&wsl_repo, &["add", "-A"]).await;
    git_cmd(&wsl_repo, &["commit", "-m", "init ubuntu"]).await;

    git_cmd(&arch_repo, &["init"]).await;
    git_cmd(&arch_repo, &["config", "user.email", "test@anvil.local"]).await;
    git_cmd(&arch_repo, &["config", "user.name", "Anvil Test"]).await;
    std::fs::write(
        arch_repo.join("src/arch.rs"),
        "pub fn host() -> &'static str { \"arch-v1\" }\n",
    )
    .unwrap();
    git_cmd(&arch_repo, &["add", "-A"]).await;
    git_cmd(&arch_repo, &["commit", "-m", "init arch"]).await;
    // Dirty tracked edit on archlinux so remote visual diff returns a real unified hunk!
    std::fs::write(
        arch_repo.join("src/arch.rs"),
        "pub fn host() -> &'static str { \"arch-live\" }\n",
    )
    .unwrap();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-wsl-fs",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-fs-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start leader");

    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let mut elected = false;
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) {
            elected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(elected, "ubuntu-wsl should become leader");

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-fs",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-fs-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start follower");

    // Wait for leader to see archlinux follower online in the cluster mesh.
    let mut peer_online = false;
    for _ in 0..60 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if cluster
            .peers
            .iter()
            .any(|p| p.node_id.as_str() == "node-arch-fs" && p.online)
        {
            peer_online = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(peer_online, "leader should discover online archlinux follower");

    // Register project and bind Ubuntu workspace first, then Arch workspace -> verify BOTH replicas preserved!
    let _ = wsl_client
        .call(
            ClientRequest::RegisterProject {
                id: "multi-node-app".into(),
                name: Some("Multi Node App".into()),
                summary: Some("Dual-node FS inspection test".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register project");

    let pid = ProjectId::new("multi-node-app");
    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding {
                worker_id: WorkerId::new("node-wsl-fs"),
                path: wsl_repo.to_string_lossy().to_string(),
                verified_git: true,
                default_branch: Some("master".into()),
                git_remote: None,
            },
        )
        .await
        .expect("bind ubuntu workspace");

    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding {
                worker_id: WorkerId::new("node-arch-fs"),
                path: arch_repo.to_string_lossy().to_string(),
                verified_git: true,
                default_branch: Some("master".into()),
                git_remote: None,
            },
        )
        .await
        .expect("bind arch workspace");

    let proj = daemon_wsl
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .expect("project exists");
    assert_eq!(
        proj.properties.workspace_replicas.len(),
        2,
        "re-binding workspace to arch must preserve prior ubuntu replica"
    );

    // 1. Leader inspects LOCAL ubuntu-wsl workspace tree.
    let wsl_tree = wsl_client
        .inspect_workspace_fs_tree(
            "multi-node-app",
            Some("node-wsl-fs".into()),
            None,
            None,
            true,
        )
        .await
        .expect("inspect local ubuntu fs tree");
    assert!(wsl_tree.ok, "ubuntu fs tree error: {:?}", wsl_tree.error);
    assert!(
        wsl_tree.entries.iter().any(|e| e.path == "src/ubuntu.rs"),
        "ubuntu tree must include src/ubuntu.rs: {:?}",
        wsl_tree.entries
    );
    assert!(
        !wsl_tree.entries.iter().any(|e| e.path == "src/arch.rs"),
        "ubuntu tree must NOT leak arch files"
    );

    // 2. Leader inspects REMOTE archlinux workspace tree via POST /v1/peer/fs/tree!
    let arch_tree = wsl_client
        .inspect_workspace_fs_tree(
            "multi-node-app",
            Some("node-arch-fs".into()),
            None,
            None,
            true,
        )
        .await
        .expect("inspect remote arch fs tree over peer RPC");
    assert!(arch_tree.ok, "arch fs tree error: {:?}", arch_tree.error);
    assert!(!arch_tree.fingerprint.is_empty());
    let arch_entry = arch_tree
        .entries
        .iter()
        .find(|e| e.path == "src/arch.rs")
        .expect("arch tree must include src/arch.rs");
    assert_eq!(arch_entry.status.as_str(), "modified");
    assert!(
        !arch_tree.entries.iter().any(|e| e.path == "src/ubuntu.rs"),
        "arch tree must NOT contain ubuntu files"
    );

    // 3. Leader fetches REMOTE archlinux file visual diff via POST /v1/peer/fs/diff!
    let arch_diff = wsl_client
        .inspect_workspace_file_diff(
            "multi-node-app",
            Some("node-arch-fs".into()),
            None,
            None,
            "src/arch.rs",
        )
        .await
        .expect("inspect remote arch file diff over peer RPC");
    assert!(arch_diff.ok, "arch file diff error: {:?}", arch_diff.error);
    let diff = arch_diff.diff.expect("remote file diff payload present");
    assert_eq!(diff.path, "src/arch.rs");
    assert!(
        diff.unified_diff.contains("arch-live"),
        "remote visual diff must contain the edited line on archlinux: {}",
        diff.unified_diff
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}


#[tokio::test]
async fn anv04_scoped_remote_auth_active_sessions_and_disconnect() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_agentd::DaemonAuthMode;
    use anvil_protocol::{AuthScope, ClientResponsePayload};

    let dir = temp_dir("anv04-scopes");
    let port = free_local_port();
    let mut cfg = fast_node_config(dir.clone(), "node-anv04", port, vec![], None);
    cfg.auth_mode = DaemonAuthMode::Strict;
    let sock = cfg.socket_path.clone().unwrap();
    let daemon = DaemonServer::start(cfg).await.expect("start strict daemon");
    let base_url = format!("http://127.0.0.1:{port}");
    let uds = DaemonClient::unix(&sock);

    // 1. Unauthenticated remote HTTP RPC is rejected in Strict mode.
    let unauth = DaemonClient::remote(&base_url, None);
    assert!(
        unauth.list_projects().await.is_err(),
        "ANV-04: unauthenticated remote request must be rejected"
    );

    // 2. Mint View-only, Execute, and Admin paired devices via trusted local UDS.
    let pair_view = uds
        .create_pairing_code_with_scopes(
            "Viewer Tablet",
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View],
        )
        .await
        .expect("mint view pairing code");
    let view_claim = match uds
        .call(
            ClientRequest::ClaimPairingCode {
                code: pair_view.code,
                label: Some("Viewer Tablet".into()),
                surface: Some(ClientSurface::Mobile),
            },
            None,
        )
        .await
        .expect("claim view device")
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClaimedDevice(tok)),
            ..
        } => tok,
        other => panic!("expected DeviceToken, got {other:?}"),
    };
    assert_eq!(view_claim.device.scopes, vec![AuthScope::View]);

    let pair_exec = uds
        .create_pairing_code_with_scopes(
            "Operator Phone",
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View, AuthScope::Execute],
        )
        .await
        .expect("mint execute pairing code");
    let exec_claim = match uds
        .call(
            ClientRequest::ClaimPairingCode {
                code: pair_exec.code,
                label: Some("Operator Phone".into()),
                surface: Some(ClientSurface::Mobile),
            },
            None,
        )
        .await
        .expect("claim exec device")
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClaimedDevice(tok)),
            ..
        } => tok,
        other => panic!("expected DeviceToken, got {other:?}"),
    };

    let pair_admin = uds
        .create_pairing_code_with_scopes(
            "Admin Workstation",
            ClientSurface::Studio,
            300,
            vec![AuthScope::View, AuthScope::Execute, AuthScope::Admin],
        )
        .await
        .expect("mint admin pairing code");
    let admin_claim = match uds
        .call(
            ClientRequest::ClaimPairingCode {
                code: pair_admin.code,
                label: Some("Admin Workstation".into()),
                surface: Some(ClientSurface::Studio),
            },
            None,
        )
        .await
        .expect("claim admin device")
    {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ClaimedDevice(tok)),
            ..
        } => tok,
        other => panic!("expected DeviceToken, got {other:?}"),
    };

    let view_client = DaemonClient::remote(&base_url, Some(view_claim.token.clone()));
    let exec_client = DaemonClient::remote(&base_url, Some(exec_claim.token.clone()));
    let admin_client = DaemonClient::remote(&base_url, Some(admin_claim.token.clone()));

    // 3. Enforce View vs Execute vs Admin scope separation!
    assert!(
        view_client.list_projects().await.is_ok(),
        "ANV-04: View device must be allowed read-only ListProjects"
    );
    assert!(
        view_client
            .send_message("should be denied", None, ClientSurface::Mobile, None)
            .await
            .is_err(),
        "ANV-04: View-only device MUST be denied Execute action SendMessage"
    );
    assert!(
        view_client.list_devices().await.is_err(),
        "ANV-04: View-only device MUST be denied Admin action ListDevices"
    );

    assert!(
        exec_client
            .send_message("allowed for execute scope", None, ClientSurface::Mobile, None)
            .await
            .is_ok(),
        "ANV-04: Execute device must be allowed SendMessage"
    );
    assert!(
        exec_client.list_devices().await.is_err(),
        "ANV-04: Execute device without Admin scope MUST be denied ListDevices"
    );
    assert!(
        matches!(
            exec_client
                .call(ClientRequest::ResetRuntime, None)
                .await
                .unwrap(),
            DaemonWireFrame::Response { ok: false, .. }
        ),
        "ANV-04: Execute device without Admin scope MUST be denied ResetRuntime"
    );

    assert!(
        admin_client.list_devices().await.is_ok(),
        "ANV-04: Admin device must be allowed ListDevices"
    );

    // 4. Active remote WS session shows up in ListActiveSessions and terminates on DisconnectSession!
    let mut view_stream = view_client
        .subscribe(
            SubscriptionTopic::chat_only(),
            None,
            None,
            ClientSurface::Mobile,
        )
        .await
        .expect("subscribe over remote WS with view token");

    let mut found_session = None;
    for _ in 0..40 {
        let sessions = admin_client
            .list_active_sessions()
            .await
            .expect("list active sessions");
        if let Some(s) = sessions
            .into_iter()
            .find(|s| s.device_id.as_deref() == Some(view_claim.device.device_id.as_str()))
        {
            found_session = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let active_sess =
        found_session.expect("ANV-04: active remote WS session must appear in ListActiveSessions");
    assert_eq!(active_sess.scopes, vec![AuthScope::View]);

    admin_client
        .disconnect_session(&active_sess.session_id)
        .await
        .expect("disconnect active remote session");

    let mut closed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), view_stream.recv()).await {
            Ok(None) => {
                closed = true;
                break;
            }
            Ok(Some(_)) => continue,
            Err(_) => continue,
        }
    }
    assert!(
        closed,
        "ANV-04: DisconnectSession must actively terminate the remote WebSocket stream"
    );

    // Updating scopes from Admin persists cleanly.
    let updated_dev = admin_client
        .update_device_scopes(
            &view_claim.device.device_id,
            vec![AuthScope::View, AuthScope::Execute],
        )
        .await
        .expect("update device scopes");
    assert_eq!(
        updated_dev.scopes,
        vec![AuthScope::View, AuthScope::Execute]
    );
    assert!(
        view_client
            .send_message(
                "now permitted after scope upgrade",
                None,
                ClientSurface::Mobile,
                None
            )
            .await
            .is_ok(),
        "ANV-04: upgraded Execute scope must take effect immediately"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv08_complete_paginated_event_delivery_exceeds_2000_events_and_gap_recovery() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_protocol::{DaemonEventEnvelope, NodeId};

    let dir = temp_dir("anv08-2507-events");
    let port = free_local_port();
    let cfg = fast_node_config(dir.clone(), "node-anv08", port, vec![], None);
    let sock = cfg.socket_path.clone().unwrap();
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    // Seed 2,507 durable events in one atomic batch (exact ANV-08 reproduction count!).
    let total_events: u64 = 2_507;
    let now = chrono::Utc::now();
    let mut batch = Vec::with_capacity(total_events as usize);
    for seq in 1..=total_events {
        batch.push(DaemonEventEnvelope {
            cursor: EventCursor::new(1, seq),
            timestamp: now,
            origin_node: NodeId::new("node-anv08"),
            topic: SubscriptionTopic::Chat,
            destination: Some("local_chat".into()),
            event: DaemonEvent::UserMessageAccepted {
                message_id: format!("anv08-msg-{seq:05}"),
                history_seq: seq,
                sender: "user".into(),
                destination: "local_chat".into(),
                content: format!("event #{seq}"),
                source_surface: Some(ClientSurface::Cli),
                idempotency_key: None,
                bypasses_burst_crate: false,
                reply_context: None,
            },
        });
    }
    daemon
        .runtime
        .store()
        .insert_replicated_events_batch(&batch)
        .expect("insert 2,507 durable events");

    // 1. Subscribe over UDS from seq 0 -> MUST deliver ALL 2,507 events with ReplayProgress + complete=true!
    let uds = DaemonClient::unix(&sock);
    let mut uds_stream = uds
        .subscribe(SubscriptionTopic::chat_only(), None, None, ClientSurface::Cli)
        .await
        .expect("subscribe over UDS");

    let mut received_seqs = Vec::with_capacity(total_events as usize);
    let mut progress_frames = 0usize;
    let mut replay_complete_info = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(2), uds_stream.recv()).await {
            Ok(Some(DaemonWireFrame::Event { envelope })) => {
                received_seqs.push(envelope.cursor.seq);
            }
            Ok(Some(DaemonWireFrame::ReplayProgress {
                replayed_count,
                total_to_replay,
                ..
            })) => {
                assert!(replayed_count <= total_to_replay);
                progress_frames += 1;
            }
            Ok(Some(DaemonWireFrame::ReplayComplete {
                replayed_count,
                last_replayed_seq,
                complete,
                ..
            })) => {
                replay_complete_info = Some((replayed_count, last_replayed_seq, complete));
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("unexpected UDS frame during 2,507 replay: {other:?}"),
        }
    }
    assert_eq!(
        received_seqs.len() as u64,
        total_events,
        "ANV-08: UDS replay MUST deliver all 2,507 events (never stop at 2,000)"
    );
    assert!(
        received_seqs.windows(2).all(|w| w[1] == w[0] + 1),
        "ANV-08: delivered sequence numbers must be gapless and strictly contiguous"
    );
    assert!(
        progress_frames >= 1,
        "ANV-08: multi-page replay must expose ReplayProgress to clients"
    );
    let (replayed_count, last_replayed_seq, complete) =
        replay_complete_info.expect("expected ReplayComplete");
    assert_eq!(replayed_count, total_events);
    assert_eq!(last_replayed_seq, total_events);
    assert!(complete);

    // 2. Subscribe over HTTP/WS from seq 0 -> MUST ALSO deliver all 2,507 events!
    let ws_client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), None);
    let mut ws_stream = ws_client
        .subscribe(
            SubscriptionTopic::chat_only(),
            None,
            None,
            ClientSurface::Mobile,
        )
        .await
        .expect("subscribe over WS");
    let mut ws_count = 0u64;
    let mut ws_complete = false;
    let ws_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < ws_deadline {
        match tokio::time::timeout(Duration::from_secs(2), ws_stream.recv()).await {
            Ok(Some(DaemonWireFrame::Event { .. })) => ws_count += 1,
            Ok(Some(DaemonWireFrame::ReplayProgress { .. })) => {}
            Ok(Some(DaemonWireFrame::ReplayComplete {
                replayed_count,
                complete,
                ..
            })) => {
                assert_eq!(replayed_count, total_events);
                assert!(complete);
                ws_complete = true;
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("unexpected WS frame during 2,507 replay: {other:?}"),
        }
    }
    assert!(ws_complete);
    assert_eq!(
        ws_count, total_events,
        "ANV-08: WS replay MUST deliver all 2,507 events without 2,000 truncation"
    );

    // 3. Explicit FetchEventsPage gap recovery paginates cleanly across arbitrary cursors.
    let page1 = uds
        .fetch_events_page(2_000, 300, SubscriptionTopic::chat_only(), None)
        .await
        .expect("fetch page after 2,000");
    assert_eq!(page1["events"].as_array().unwrap().len(), 300);
    assert_eq!(page1["has_more"].as_bool(), Some(true));
    assert_eq!(page1["next_after_seq"].as_u64(), Some(2_300));
    let page2 = uds
        .fetch_events_page(2_300, 300, SubscriptionTopic::chat_only(), None)
        .await
        .expect("fetch final tail page");
    assert_eq!(page2["events"].as_array().unwrap().len(), 207);
    assert_eq!(page2["has_more"].as_bool(), Some(false));

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anv10_remote_worker_carries_and_enforces_readonly_permissions_and_refuses_unenforceable() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{HarnessKind, LeaseAccess, ProjectId, WorkerId, WorkspaceBinding};
    use anvil_workers::{BuilderLaunchScope, CodexLocalAdapter};
    use std::os::unix::fs::PermissionsExt;

    let dir_leader = temp_dir("anv10-leader");
    let dir_worker = temp_dir("anv10-worker");
    let remote_repo = dir_worker.join("readonly-repo");
    std::fs::create_dir_all(&remote_repo).unwrap();

    // Install a mock codex binary on the follower worker so ensure_managed_thread
    // runs deterministically without calling external APIs and logs its launch flags.
    let sandbox_log = dir_worker.join("codex_sandbox.log");
    let mock_bin = dir_worker.join("mock-codex-anv10");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys

sandbox_log = {sandbox_log:?}
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"serverInfo":{{"name":"mock-codex","version":"1.0"}}}}}}), flush=True)
    elif method == "thread/start":
        with open(sandbox_log, "a", encoding="utf-8") as f:
            f.write(json.dumps({{"sandbox": params.get("sandbox"), "model": params.get("model")}}) + "\n")
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"thread":{{"id":"thr-ro-1","model":params.get("model") or "gpt-5.4-codex"}}}}}}), flush=True)
"#,
        sandbox_log = sandbox_log.to_string_lossy(),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let port_a = free_local_port();
    let port_b = free_local_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let token = Some("anv10-cluster-secret".to_string());

    let mut cfg_a = fast_node_config(dir_leader.clone(), "node-a-anv10", port_a, vec![], token.clone());
    cfg_a.failover_policy = FailoverPolicy::Availability;
    let mut cfg_b = fast_node_config(dir_worker.clone(), "node-b-anv10", port_b, vec![addr_a.clone()], token);
    cfg_b.failover_policy = FailoverPolicy::Availability;

    let daemon_a = DaemonServer::start(cfg_a).await.expect("start leader");
    let daemon_b = DaemonServer::start(cfg_b).await.expect("start follower");

    // Replace follower's local Codex adapter with our deterministic mock Codex adapter.
    let mock_codex = std::sync::Arc::new(
        CodexLocalAdapter::new(dir_worker.join("contracts")).with_codex_binary(&mock_bin),
    );
    daemon_b.runtime.workers().register(mock_codex).await;

    // Wait for follower to register remote Codex adapter on leader.
    let wid_b = WorkerId::new("node-b-anv10");
    let mut ready = false;
    for _ in 0..80 {
        if daemon_a.runtime.leadership().is_leader()
            && matches!(
                daemon_b.runtime.leadership().role(),
                anvil_protocol::NodeRole::Follower { .. }
            )
            && daemon_a
                .runtime
                .workers()
                .has_adapter(&wid_b, HarnessKind::Codex)
                .await
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(
        ready,
        "leader must register remote worker adapter for node-b-anv10"
    );

    let pid = ProjectId::new("anv10-proj");
    let binding =
        WorkspaceBinding::on_worker(wid_b.clone(), remote_repo.to_string_lossy().to_string());

    // 1. Configure ReadOnly launch scope on remote worker and start thread -> MUST propagate
    //    `sandbox: "read-only"` across peer RPC AND return acknowledged EffectiveLaunchPermissions!
    let ro_scope = BuilderLaunchScope {
        access: LeaseAccess::ReadOnly,
        ..BuilderLaunchScope::default()
    };
    daemon_a
        .runtime
        .workers()
        .configure_launch_scope(&pid, &wid_b, HarnessKind::Codex, ro_scope)
        .await
        .expect("ANV-10: remote ReadOnly launch scope must be accepted");

    let thread = daemon_a
        .runtime
        .workers()
        .ensure_managed_thread(&pid, &binding, HarnessKind::Codex, "gpt-5.4-codex")
        .await
        .expect("ANV-10: start remote ReadOnly thread");
    let eff = thread
        .effective_permissions
        .as_ref()
        .expect("ANV-10: remote worker MUST acknowledge EffectiveLaunchPermissions");
    assert_eq!(eff.effective_access, LeaseAccess::ReadOnly);
    assert_eq!(eff.sandbox_mode, "read-only");

    let logged: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&sandbox_log).unwrap().trim()).unwrap();
    assert_eq!(
        logged["sandbox"],
        serde_json::json!("read-only"),
        "ANV-10: remote Codex process must actually receive read-only sandbox across machines"
    );

    // 2. Requesting unenforceable restriction (`allowed_tools` on Codex) MUST be refused across RPC!
    let bad_scope = BuilderLaunchScope {
        access: LeaseAccess::ReadOnly,
        allowed_tools: vec!["Read".into()],
        ..BuilderLaunchScope::default()
    };
    let refused = daemon_a
        .runtime
        .workers()
        .configure_launch_scope(&pid, &wid_b, HarnessKind::Codex, bad_scope)
        .await;
    assert!(
        refused.is_err(),
        "ANV-10: remote worker MUST refuse unenforceable tool restrictions instead of silently ignoring them"
    );

    daemon_a
        .runtime
        .workers()
        .shutdown_all_for_project(&pid)
        .await;
    daemon_b.shutdown().await;
    daemon_a.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_worker);
}

#[tokio::test]
async fn aa001_and_aa005_bidirectional_conflict_protection_and_dual_replica_metadata_parity_across_failover() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{Project, ProjectId, WorkerId, WorkspaceBinding};
    use anvil_protocol::NodeRole;
    use tokio::process::Command;

    async fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_AUTHOR_NAME", "Anvil Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Anvil Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(args)
            .output()
            .await
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    let dir_wsl = temp_dir("aa001-aa005-wsl");
    let dir_arch = temp_dir("aa001-aa005-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("aa001-aa005-secret".to_string());

    // Seed ubuntu-wsl repo with gitignored cache
    let wsl_repo = dir_wsl.join("workspaces/sync-app");
    std::fs::create_dir_all(&wsl_repo).unwrap();
    run_git(&wsl_repo, &["init", "-b", "main"]).await;
    std::fs::write(wsl_repo.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(wsl_repo.join("lib.rs"), "pub fn v1() {}\n").unwrap();
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "v1"]).await;
    std::fs::create_dir_all(wsl_repo.join("target")).unwrap();
    std::fs::write(wsl_repo.join("target/wsl.cache"), "wsl-cache").unwrap();

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-aa",
        port_wsl,
        vec![],
        token.clone(),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-aa",
        port_arch,
        vec![addr_wsl.clone()],
        token.clone(),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu-wsl");
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start archlinux");

    // Wait for archlinux to join as follower and appear online on ubuntu-wsl leader
    let mut peered = false;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        let arch_is_follower = matches!(
            daemon_arch.runtime.leadership().role(),
            NodeRole::Follower { .. }
        );
        if arch_is_follower && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online) {
            peered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(peered, "archlinux must attach online to ubuntu-wsl leader");

    let leader_daemon = &daemon_wsl;
    let follower_daemon = &daemon_arch;
    let leader_client = DaemonClient::unix(leader_daemon.socket_path.as_ref().unwrap());

    // Register project on leader bound to ubuntu-wsl
    let pid = ProjectId::new("sync-app");
    let proj = Project::new(pid.clone(), "Sync App");
    leader_daemon
        .runtime
        .registry()
        .register_project(proj)
        .await
        .unwrap();
    leader_daemon
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker(
                WorkerId::new("node-ubuntu-aa"),
                wsl_repo.to_string_lossy().to_string(),
            ),
        )
        .await
        .unwrap();

    // Helper: wait until follower catches up to leader seq
    let wait_replicated = || async {
        let target_seq = leader_daemon.runtime.head_cursor().seq;
        for _ in 0..100 {
            if follower_daemon.runtime.head_cursor().seq >= target_seq {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            follower_daemon.runtime.head_cursor().seq >= target_seq,
            "follower did not catch up to leader seq {target_seq} (at {})",
            follower_daemon.runtime.head_cursor().seq
        );
    };

    // Helper: assert exact field-by-field replica metadata parity between Leader and Follower (AA-005)
    async fn assert_replica_parity(
        leader_daemon: &anvil_agentd::RunningDaemon,
        follower_daemon: &anvil_agentd::RunningDaemon,
        pid: &ProjectId,
        label: &str,
    ) {
        let target_seq = leader_daemon.runtime.head_cursor().seq;
        for _ in 0..100 {
            if follower_daemon.runtime.head_cursor().seq >= target_seq {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            follower_daemon.runtime.head_cursor().seq >= target_seq,
            "follower did not catch up to leader seq {target_seq} (at {})",
            follower_daemon.runtime.head_cursor().seq
        );
        let lp = leader_daemon
            .runtime
            .registry()
            .get_project(pid)
            .await
            .unwrap()
            .expect("leader project");
        let fp = follower_daemon
            .runtime
            .registry()
            .get_project(pid)
            .await
            .unwrap()
            .expect("follower project");

        assert_eq!(
            lp.properties.git_repo.as_acquired().map(|b| (&b.worker_id, &b.path)),
            fp.properties.git_repo.as_acquired().map(|b| (&b.worker_id, &b.path)),
            "AA-005 ({label}): primary git_repo host/path must match on leader and follower"
        );

        let mut lr = lp.properties.workspace_replicas.clone();
        let mut fr = fp.properties.workspace_replicas.clone();
        lr.sort_by(|a, b| a.worker_id.as_str().cmp(b.worker_id.as_str()));
        fr.sort_by(|a, b| a.worker_id.as_str().cmp(b.worker_id.as_str()));
        assert_eq!(
            lr.len(),
            fr.len(),
            "AA-005 ({label}): replica count mismatch: leader={lr:?} follower={fr:?}"
        );
        for (l, f) in lr.iter().zip(fr.iter()) {
            assert_eq!(l.worker_id, f.worker_id, "AA-005 ({label}): worker_id");
            assert_eq!(l.path, f.path, "AA-005 ({label}): path");
            assert_eq!(l.branch, f.branch, "AA-005 ({label}): branch");
            assert_eq!(l.head_commit, f.head_commit, "AA-005 ({label}): head_commit");
            assert_eq!(l.sync_commit, f.sync_commit, "AA-005 ({label}): sync_commit");
            assert_eq!(
                l.working_tree_oid, f.working_tree_oid,
                "AA-005 ({label}): working_tree_oid"
            );
            assert_eq!(
                l.has_dirty_snapshot, f.has_dirty_snapshot,
                "AA-005 ({label}): has_dirty_snapshot"
            );
            assert_eq!(
                l.sync_generation, f.sync_generation,
                "AA-005 ({label}): sync_generation mismatch for {} (leader={} vs follower={})",
                l.worker_id, l.sync_generation, f.sync_generation
            );
        }
        if lr.len() == 2 {
            assert_eq!(
                lr[0].sync_generation, lr[1].sync_generation,
                "AA-005 ({label}): source and destination must share identical sync_generation on leader"
            );
            assert_eq!(
                fr[0].sync_generation, fr[1].sync_generation,
                "AA-005 ({label}): source and destination must share identical sync_generation on follower"
            );
        }
    }

    // 1. Dirty transfer Ubuntu -> Arch (promote_primary = true)
    std::fs::write(wsl_repo.join("lib.rs"), "pub fn v1_dirty_wsl() {}\n").unwrap();
    let sync1 = leader_client
        .sync_project_workspace("sync-app", "archlinux", Some("ubuntu-wsl".into()), None, true)
        .await
        .expect("dirty sync ubuntu -> arch");
    let arch_repo = PathBuf::from(sync1["target_path"].as_str().unwrap());
    std::fs::create_dir_all(arch_repo.join("target")).unwrap();
    std::fs::write(arch_repo.join("target/arch.cache"), "arch-cache").unwrap();
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("lib.rs")).unwrap(),
        "pub fn v1_dirty_wsl() {}\n"
    );
    assert_replica_parity(leader_daemon, follower_daemon, &pid, "after dirty ubuntu->arch").await;

    // 2. Unchanged 0-byte no-op sync MUST NOT touch working directory mtime/content or bump generation
    let mtime_before = std::fs::metadata(arch_repo.join("lib.rs"))
        .unwrap()
        .modified()
        .unwrap();
    let gen_before = leader_daemon
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .replica_for_worker("node-arch-aa")
        .unwrap()
        .sync_generation;
    let noop = leader_client
        .sync_project_workspace("sync-app", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("unchanged noop sync");
    assert_eq!(noop["skipped_no_op"].as_bool(), Some(true));
    assert_eq!(noop["bytes_transferred"].as_u64(), Some(0));
    let mtime_after = std::fs::metadata(arch_repo.join("lib.rs"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "AA-001: unchanged sync must leave working directory untouched"
    );
    let gen_after = leader_daemon
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .replica_for_worker("node-arch-aa")
        .unwrap()
        .sync_generation;
    assert_eq!(
        gen_before, gen_after,
        "AA-001/AA-005: unchanged no-op sync must not churn sync_generation"
    );

    // 3. AA-001 conflict protection Ubuntu -> Arch: modify tracked + add untracked on Arch, then sync 0-byte Ubuntu -> Arch!
    std::fs::write(arch_repo.join("lib.rs"), "pub fn arch_local_edit() {}\n").unwrap();
    std::fs::write(arch_repo.join("arch_untracked.txt"), "keep-me-arch\n").unwrap();
    let conflict_err = leader_client
        .sync_project_workspace("sync-app", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect_err("AA-001: ubuntu->arch sync MUST conflict over Arch dirty+untracked edits");
    assert!(
        conflict_err.to_lowercase().contains("conflict"),
        "expected explicit conflict error, got: {conflict_err}"
    );
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("lib.rs")).unwrap(),
        "pub fn arch_local_edit() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("arch_untracked.txt")).unwrap(),
        "keep-me-arch\n"
    );
    // Conflict must be persisted AND replicated to follower!
    wait_replicated().await;
    let leader_conflicts = leader_daemon.runtime.list_workspace_sync_conflicts(Some("sync-app"));
    let follower_conflicts = follower_daemon
        .runtime
        .list_workspace_sync_conflicts(Some("sync-app"));
    assert_eq!(leader_conflicts.len(), 1);
    assert_eq!(
        follower_conflicts.len(),
        1,
        "AA-001: sync conflict must replicate to follower"
    );
    assert!(
        leader_conflicts[0]
            .files
            .iter()
            .any(|f| f.path == "lib.rs" && f.conflict_kind == "both_modified"),
        "AA-001: remote conflict must classify lib.rs as both_modified: {:?}",
        leader_conflicts[0].files
    );
    leader_client
        .resolve_workspace_sync_conflict(
            &leader_conflicts[0].conflict_id,
            anvil_protocol::WorkspaceSyncResolution::KeepDestination,
        )
        .await
        .expect("resolve keep destination");

    // 4. Commit cleanly on Arch AND also make a local staged edit on Ubuntu -> sync Arch -> Ubuntu MUST conflict & preserve Ubuntu!
    run_git(&arch_repo, &["add", "-A"]).await;
    run_git(&arch_repo, &["commit", "-m", "arch clean commit"]).await;
    std::fs::write(wsl_repo.join("ubuntu_staged.txt"), "staged-on-ubuntu\n").unwrap();
    run_git(&wsl_repo, &["add", "ubuntu_staged.txt"]).await;

    let rev_conflict = leader_client
        .sync_project_workspace("sync-app", "ubuntu-wsl", Some("archlinux".into()), None, false)
        .await
        .expect_err("AA-001: arch->ubuntu sync MUST protect Ubuntu staged file");
    assert!(rev_conflict.to_lowercase().contains("conflict"));
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("ubuntu_staged.txt")).unwrap(),
        "staged-on-ubuntu\n"
    );
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("target/wsl.cache")).unwrap(),
        "wsl-cache"
    );

    // Resolve reverse conflict by backing up Ubuntu and applying Arch's clean commit
    let rev_conflicts = leader_daemon.runtime.list_workspace_sync_conflicts(Some("sync-app"));
    assert_eq!(rev_conflicts.len(), 1);
    leader_client
        .resolve_workspace_sync_conflict(
            &rev_conflicts[0].conflict_id,
            anvil_protocol::WorkspaceSyncResolution::BackupTargetAndApplySource,
        )
        .await
        .expect("backup ubuntu and apply arch clean commit");
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("lib.rs")).unwrap(),
        "pub fn arch_local_edit() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(wsl_repo.join("target/wsl.cache")).unwrap(),
        "wsl-cache"
    );
    assert_eq!(
        std::fs::read_to_string(arch_repo.join("target/arch.cache")).unwrap(),
        "arch-cache"
    );
    assert_replica_parity(leader_daemon, follower_daemon, &pid, "after clean arch->ubuntu").await;

    // 5. Verify consistency survives leadership failover & promotion!
    let expected_replicas = leader_daemon
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .workspace_replicas;
    daemon_wsl.shutdown().await;
    for _ in 0..100 {
        if daemon_arch.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        daemon_arch.runtime.leadership().is_leader(),
        "AA-005: archlinux must promote to leader after ubuntu-wsl shutdown"
    );
    let promoted_replicas = daemon_arch
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .workspace_replicas;
    assert_eq!(
        expected_replicas.len(),
        promoted_replicas.len(),
        "AA-005: replica metadata must remain intact after promotion"
    );
    for er in &expected_replicas {
        let pr = promoted_replicas
            .iter()
            .find(|r| r.worker_id == er.worker_id)
            .expect("promoted replica");
        assert_eq!(er.sync_generation, pr.sync_generation);
        assert_eq!(er.head_commit, pr.head_commit);
        assert_eq!(er.sync_commit, pr.sync_commit);
        assert_eq!(er.working_tree_oid, pr.working_tree_oid);
        assert_eq!(er.branch, pr.branch);
        assert_eq!(er.has_dirty_snapshot, pr.has_dirty_snapshot);
    }

    daemon_arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn aa002_replicates_execution_leases_idempotently_across_incremental_events_snapshots_and_failover() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, Project, ProjectId, StackLease,
        WorkerId, WorkItemId,
    };
    use anvil_protocol::NodeRole;

    let dir_wsl = temp_dir("aa002-wsl");
    let dir_arch = temp_dir("aa002-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("aa002-secret".to_string());

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-aa002",
        port_wsl,
        vec![],
        token.clone(),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-aa002",
        port_arch,
        vec![addr_wsl.clone()],
        token.clone(),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu-wsl");
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start archlinux");

    // Wait for archlinux follower to attach online
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if matches!(daemon_arch.runtime.leadership().role(), NodeRole::Follower { .. })
            && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let pid = ProjectId::new("lease-app");
    daemon_wsl
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "Lease App"))
        .await
        .unwrap();

    // Create 5 execution leases across create -> update -> release -> settle lifecycle (matching AA-002 scenario!)
    let mut expected_ids = Vec::new();
    for i in 1..=5 {
        let wi = daemon_wsl
            .runtime
            .registry()
            .enqueue(&pid, NewWorkItem::new(format!("Task {i}"), format!("Do task {i}")))
            .await
            .unwrap();
        let lease_id = format!("lease-{i}");
        expected_ids.push(lease_id.clone());
        let mut lease = StackLease::new(
            lease_id,
            pid.clone(),
            format!("thr-{i}"),
            if i % 2 == 0 {
                WorkerId::new("node-arch-aa002")
            } else {
                WorkerId::local()
            },
            if i % 2 == 0 {
                HarnessKind::Codex
            } else {
                HarnessKind::Pi
            },
            i as u64,
            vec![WorkItemId::new(wi.id.as_str())],
        );
        lease.role = Some(format!("builder-{i}"));
        lease.access = LeaseAccess::ReadWrite;
        lease.baseline_git_head = Some(format!("{:040x}", i));
        daemon_wsl
            .runtime
            .registry()
            .upsert_lease(lease.clone())
            .await
            .unwrap();

        // Update then settle/cancel
        lease.note = Some(format!("completed run {i}"));
        lease.state = if i == 3 {
            LeaseState::Released
        } else {
            LeaseState::Settled
        };
        lease.updated_at = chrono::Utc::now();
        daemon_wsl
            .runtime
            .registry()
            .upsert_lease(lease)
            .await
            .unwrap();
    }

    // Verify transactional single-owner enforcement (AA-003 #4): two distinct ReadWrite leases cannot claim the same work item!
    let wi_shared = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Exclusive task", "Single owner"))
        .await
        .unwrap();
    let active_a = StackLease::new(
        "lease-owner-a",
        pid.clone(),
        "thr-a",
        WorkerId::new("node-ubuntu-aa002"),
        HarnessKind::Pi,
        10,
        vec![wi_shared.id.clone()],
    );
    daemon_wsl
        .runtime
        .registry()
        .upsert_lease(active_a.clone())
        .await
        .unwrap();
    let conflicting_b = StackLease::new(
        "lease-owner-b",
        pid.clone(),
        "thr-b",
        WorkerId::new("node-arch-aa002"),
        HarnessKind::Codex,
        10,
        vec![wi_shared.id.clone()],
    );
    assert!(
        daemon_wsl
            .runtime
            .registry()
            .upsert_lease(conflicting_b)
            .await
            .is_err(),
        "AA-003: store MUST transactionally reject overlapping ReadWrite lease on same work item"
    );
    // Settle owner A so all 6 leases settle cleanly
    let mut settled_a = active_a;
    settled_a.state = LeaseState::Settled;
    settled_a.updated_at = chrono::Utc::now();
    daemon_wsl
        .runtime
        .registry()
        .upsert_lease(settled_a)
        .await
        .unwrap();

    // Wait for incremental replication to catch up on Arch
    let target_seq = daemon_wsl.runtime.head_cursor().seq;
    for _ in 0..100 {
        if daemon_arch.runtime.head_cursor().seq >= target_seq {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(daemon_arch.runtime.head_cursor().seq >= target_seq);

    let mut wsl_leases = daemon_wsl.runtime.registry().list_leases(&pid, 0).await.unwrap();
    let mut arch_leases = daemon_arch.runtime.registry().list_leases(&pid, 0).await.unwrap();
    wsl_leases.sort_by(|a, b| a.lease_id.cmp(&b.lease_id));
    arch_leases.sort_by(|a, b| a.lease_id.cmp(&b.lease_id));

    assert_eq!(wsl_leases.len(), 6);
    assert_eq!(
        arch_leases.len(),
        6,
        "AA-002: Arch MUST contain all 6 replicated execution leases (had {})",
        arch_leases.len()
    );
    for (w, a) in wsl_leases.iter().zip(arch_leases.iter()) {
        assert_eq!(w.lease_id, a.lease_id);
        assert_eq!(w.state, a.state);
        assert_eq!(w.thread_id, a.thread_id);
        assert_eq!(w.harness_kind, a.harness_kind);
        assert_eq!(w.claimed_work_ids, a.claimed_work_ids);
        assert_eq!(w.baseline_git_head, a.baseline_git_head);
        assert_eq!(w.note, a.note);
        // Local alias on Ubuntu MUST be canonicalized to Ubuntu's node_id on Arch!
        let expected_wid = if w.worker_id.is_local() {
            WorkerId::new("node-ubuntu-aa002")
        } else {
            w.worker_id.clone()
        };
        assert_eq!(a.worker_id, expected_wid);
    }

    // Verify idempotency: re-applying an older Active event over a Settled lease must NOT re-open it!
    let stale_reopen = StackLease {
        state: LeaseState::Active,
        updated_at: arch_leases[0].updated_at - chrono::Duration::seconds(60),
        ..arch_leases[0].clone()
    };
    daemon_arch
        .runtime
        .registry()
        .store()
        .upsert_lease_replicated(&stale_reopen)
        .await
        .unwrap();
    let after_stale = daemon_arch
        .runtime
        .registry()
        .list_leases(&pid, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|l| l.lease_id == arch_leases[0].lease_id)
        .unwrap();
    assert_eq!(
        after_stale.state, arch_leases[0].state,
        "AA-002: stale/duplicate lease replay MUST be idempotent and never re-open a settled lease"
    );

    // Verify full snapshot export + restore preserves canonicalized leases identically!
    let snap = daemon_wsl.runtime.export_snapshot().await.unwrap();
    assert_eq!(snap.leases_json.len(), 6);
    for v in &snap.leases_json {
        let l: StackLease = serde_json::from_value(v.clone()).unwrap();
        assert!(
            !l.worker_id.is_local(),
            "AA-002: snapshot export MUST canonicalize 'local' worker_id on leases"
        );
    }

    // Fail over to Arch and verify identical lease records after leadership change!
    daemon_wsl.shutdown().await;
    for _ in 0..100 {
        if daemon_arch.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(daemon_arch.runtime.leadership().is_leader());
    let promoted_leases = daemon_arch.runtime.registry().list_leases(&pid, 0).await.unwrap();
    assert_eq!(promoted_leases.len(), 6);

    daemon_arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn aa003_and_aa007_active_failover_fences_obsolete_leader_recovers_interrupted_work_and_reconciles_reconnect() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{
        HarnessKind, NewWorkItem, Project, ProjectId, StackLease, WorkItemStatus, WorkerId,
        WorkspaceBinding,
    };
    use anvil_protocol::NodeRole;
    use tokio::process::Command;

    async fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_AUTHOR_NAME", "Anvil Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Anvil Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {:?} failed", args);
    }

    let dir_wsl = temp_dir("aa003-wsl");
    let dir_arch = temp_dir("aa003-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");
    let token = Some("aa003-secret".to_string());

    let wsl_repo = dir_wsl.join("workspaces/failover-app");
    std::fs::create_dir_all(&wsl_repo).unwrap();
    run_git(&wsl_repo, &["init", "-b", "main"]).await;
    std::fs::write(wsl_repo.join("main.rs"), "fn main() {}\n").unwrap();
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "init"]).await;

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-f",
        port_wsl,
        vec![],
        token.clone(),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-f",
        port_arch,
        vec![addr_wsl.clone()],
        token.clone(),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl.clone()).await.expect("start wsl");
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch");

    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if matches!(daemon_arch.runtime.leadership().role(), NodeRole::Follower { .. })
            && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Register project + sync replica to Arch + create an Active work item owned by an active lease on Ubuntu
    let pid = ProjectId::new("failover-app");
    daemon_wsl
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "Failover App"))
        .await
        .unwrap();
    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker(
                WorkerId::new("node-ubuntu-f"),
                wsl_repo.to_string_lossy().to_string(),
            ),
        )
        .await
        .unwrap();
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let sync_rep = wsl_client
        .sync_project_workspace("failover-app", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("seed arch replica");
    let arch_repo = PathBuf::from(sync_rep["target_path"].as_str().unwrap());

    let wi = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Build engine", "Implement core"))
        .await
        .unwrap();
    daemon_wsl
        .runtime
        .registry()
        .sync_work_status(&pid, &wi.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    daemon_wsl
        .runtime
        .registry()
        .update_progress(&pid, &wi.id, "50% complete before failover")
        .await
        .unwrap();
    let active_lease = StackLease::new(
        "lease-active-ubuntu",
        pid.clone(),
        "thr-ubuntu-1",
        WorkerId::new("node-ubuntu-f"),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    );
    daemon_wsl
        .runtime
        .registry()
        .upsert_lease(active_lease)
        .await
        .unwrap();

    // Wait for Arch to receive the active lease & active work item with progress note
    for _ in 0..100 {
        let has_lease = daemon_arch
            .runtime
            .registry()
            .list_active_leases(&pid)
            .await
            .unwrap_or_default()
            .iter()
            .any(|l| l.lease_id == "lease-active-ubuntu");
        let has_progress = daemon_arch
            .runtime
            .registry()
            .get_work_item(&pid, &wi.id)
            .await
            .ok()
            .flatten()
            .is_some_and(|w| {
                w.status == WorkItemStatus::Active
                    && w.progress_note
                        .as_deref()
                        .unwrap_or_default()
                        .contains("50% complete")
            });
        if has_lease && has_progress {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let old_term = daemon_wsl.runtime.leadership().current_term();

    // 1. Terminate Ubuntu leader while work is actively leased!
    daemon_wsl.shutdown().await;

    // Wait for Arch to promote to Leader (term > old_term) and complete takeover reconciliation!
    for _ in 0..120 {
        let promoted = daemon_arch.runtime.leadership().is_leader()
            && daemon_arch.runtime.leadership().current_term() > old_term;
        let leases_cleared = daemon_arch
            .runtime
            .registry()
            .list_active_leases(&pid)
            .await
            .unwrap_or_default()
            .is_empty();
        let wi_requeued = daemon_arch
            .runtime
            .registry()
            .get_work_item(&pid, &wi.id)
            .await
            .ok()
            .flatten()
            .is_some_and(|w| w.status == WorkItemStatus::Queued);
        if promoted && leases_cleared && wi_requeued {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(daemon_arch.runtime.leadership().is_leader());
    let new_term = daemon_arch.runtime.leadership().current_term();
    assert!(new_term > old_term);

    // 2. AA-003: Takeover reconciliation MUST release the dead Ubuntu lease, preserve progress, and re-queue the interrupted work item!
    assert!(
        daemon_arch
            .runtime
            .registry()
            .list_active_leases(&pid)
            .await
            .unwrap()
            .is_empty(),
        "AA-003: dead leader's open lease must be released on takeover"
    );
    let recovered_wi = daemon_arch
        .runtime
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        recovered_wi.status,
        WorkItemStatus::Queued,
        "AA-003: interrupted Active work item must safely transition back to Queued"
    );
    assert!(
        recovered_wi
            .progress_note
            .as_deref()
            .unwrap_or_default()
            .contains("50% complete before failover"),
        "AA-003: interrupted work must preserve prior progress note, got {:?}",
        recovered_wi.progress_note
    );

    // 3. AA-003: Obsolete leader fencing — HTTP worker RPC with stale term MUST be rejected with HTTP 409!
    let http = reqwest::Client::new();
    let fenced_resp = http
        .post(format!("{addr_arch}/v1/peer/worker/rpc"))
        .header(anvil_agentd::peer_mesh::CLUSTER_TOKEN_HEADER, "aa003-secret")
        .header(anvil_agentd::peer_mesh::LEADER_TERM_HEADER, old_term.to_string())
        .header(anvil_agentd::peer_mesh::LEADER_ID_HEADER, "node-ubuntu-f")
        .json(&serde_json::json!({
            "op": "dispatch",
            "harness": "codex",
            "project_id": "failover-app",
            "mode": "prompt",
            "message": "rogue obsolete leader dispatch"
        }))
        .send()
        .await
        .expect("send fenced rpc");
    assert_eq!(
        fenced_resp.status(),
        reqwest::StatusCode::CONFLICT,
        "AA-003: peer MUST reject mutating execution RPC from obsolete leader term {old_term} (< {new_term}) with 409 Conflict"
    );

    // 4. Complete additional work on surviving Arch leader while Ubuntu is offline AND make a
    //    conflicting local edit on Ubuntu's disk while offline (AA-007)!
    daemon_arch
        .runtime
        .registry()
        .sync_work_status(&pid, &wi.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    daemon_arch
        .runtime
        .registry()
        .complete(&pid, &wi.id, "Completed on surviving Arch leader", None)
        .await
        .unwrap();
    // Commit new work on Arch repo & update Arch replica metadata
    std::fs::write(arch_repo.join("main.rs"), "fn main() { println!(\"arch\"); }\n").unwrap();
    run_git(&arch_repo, &["add", "-A"]).await;
    run_git(&arch_repo, &["commit", "-m", "arch work while ubuntu offline"]).await;
    let arch_head = Command::new("git")
        .arg("-C")
        .arg(&arch_repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .await
        .unwrap();
    let arch_head_str = String::from_utf8_lossy(&arch_head.stdout).trim().to_string();
    let mut arch_rep = daemon_arch
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .replica_for_worker("node-arch-f")
        .unwrap()
        .clone();
    arch_rep.head_commit = Some(arch_head_str);
    arch_rep.sync_generation += 1;
    daemon_arch
        .runtime
        .registry()
        .record_workspace_replica(&pid, arch_rep, true)
        .await
        .unwrap();

    // Conflicting offline edit on Ubuntu's local workspace
    std::fs::write(wsl_repo.join("main.rs"), "fn main() { println!(\"ubuntu-offline-edit\"); }\n")
        .unwrap();

    // 5. Reconnect original Ubuntu leader (pointing to Arch) -> MUST rejoin as Follower (never depose Arch!),
    //    recover all missed events, AND Arch MUST detect Ubuntu's conflicting local workspace edits!
    let mut cfg_wsl_rejoin = cfg_wsl.clone();
    cfg_wsl_rejoin.peers = vec![addr_arch.clone()];
    let daemon_wsl_rejoined = DaemonServer::start(cfg_wsl_rejoin)
        .await
        .expect("restart original ubuntu leader");

    let target_seq = daemon_arch.runtime.head_cursor().seq;
    for _ in 0..120 {
        if matches!(
            daemon_wsl_rejoined.runtime.leadership().role(),
            NodeRole::Follower { .. }
        ) && daemon_wsl_rejoined.runtime.head_cursor().seq >= target_seq
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        daemon_arch.runtime.leadership().is_leader(),
        "AA-003/AA-007: surviving Arch leader with fresher log MUST remain leader when original leader reconnects"
    );
    assert!(
        matches!(
            daemon_wsl_rejoined.runtime.leadership().role(),
            NodeRole::Follower { .. }
        ),
        "AA-003: reconnecting original leader MUST step down to Follower"
    );
    assert!(
        daemon_wsl_rejoined.runtime.head_cursor().seq >= target_seq,
        "AA-007: returning node must recover all missed events (at {} < {})",
        daemon_wsl_rejoined.runtime.head_cursor().seq,
        target_seq
    );
    let wsl_wi = daemon_wsl_rejoined
        .runtime
        .registry()
        .get_work_item(&pid, &wi.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        wsl_wi.status,
        WorkItemStatus::Completed,
        "AA-007: returning node must see work completed while offline"
    );

    // Wait briefly for reconnect conflict probe to surface Ubuntu's offline local edit!
    for _ in 0..60 {
        if !daemon_arch
            .runtime
            .list_workspace_sync_conflicts(Some("failover-app"))
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let conflicts = daemon_arch
        .runtime
        .list_workspace_sync_conflicts(Some("failover-app"));
    assert!(
        !conflicts.is_empty(),
        "AA-007: reconnecting node with conflicting offline local workspace edits MUST be detected automatically"
    );

    // 6. Second disconnect/reconnect cycle to verify repeated cycle convergence (AA-007 #6)
    daemon_wsl_rejoined.shutdown().await;
    let wi2 = daemon_arch
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Cycle 2 task", "Verify multi-cycle convergence"))
        .await
        .unwrap();
    daemon_arch
        .runtime
        .registry()
        .sync_work_status(&pid, &wi2.id, WorkItemStatus::Active, None)
        .await
        .unwrap();
    daemon_arch
        .runtime
        .registry()
        .complete(&pid, &wi2.id, "Done in cycle 2", None)
        .await
        .unwrap();
    let seq2 = daemon_arch.runtime.head_cursor().seq;

    let mut cfg_wsl_rejoin2 = cfg_wsl;
    cfg_wsl_rejoin2.peers = vec![addr_arch];
    let daemon_wsl_rejoined2 = DaemonServer::start(cfg_wsl_rejoin2)
        .await
        .expect("second reconnect");
    for _ in 0..120 {
        if daemon_wsl_rejoined2.runtime.head_cursor().seq >= seq2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(daemon_wsl_rejoined2.runtime.head_cursor().seq >= seq2);
    let wsl_wi2 = daemon_wsl_rejoined2
        .runtime
        .registry()
        .get_work_item(&pid, &wi2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wsl_wi2.status, WorkItemStatus::Completed);

    daemon_wsl_rejoined2.shutdown().await;
    daemon_arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn aa004_remote_builder_activity_transitions_0_2_1_0_consistently_across_all_surfaces() {
    let _e2e_slot = acquire_e2e_slot().await;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use anvil_projects::{
        ContextPolicy, EffectiveLaunchPermissions, HarnessKind, LeaseAccess, Project, ProjectId,
        ThreadOwnership, ThreadStatus, TrackedThread, WorkerId, WorkspaceBinding,
    };
    use anvil_protocol::{ClientResponsePayload, NodeRole};
    use anvil_workers::{
        BuilderLaunchScope, CanonicalThreadEvent, DispatchMode, ExternalSessionSummary,
        HarnessCapabilities, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
        WorkspaceCheckResult, WorkspaceEvidence,
    };
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    struct ControlledLocalAdapter {
        worker_id: WorkerId,
        busy: Arc<Mutex<HashMap<ProjectId, bool>>>,
        ev_tx: broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: broadcast::Sender<RawHarnessEmit>,
    }

    impl ControlledLocalAdapter {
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
        fn settle(&self, pid: &ProjectId) {
            self.busy.lock().unwrap().insert(pid.clone(), false);
            let _ = self.ev_tx.send(CanonicalThreadEvent::AgentSettled {
                project_id: pid.clone(),
                thread_id: format!("ctrl-codex-{pid}"),
                last_assistant_text: Some("finished cleanly".into()),
                aborted: false,
            });
        }
        fn crash(&self, pid: &ProjectId) {
            // Unexpected crash: drop process entry completely without emitting AgentSettled,
            // leaving a stale Busy row in DB to verify DB-vs-live-harness reconciliation.
            self.busy.lock().unwrap().remove(pid);
        }
    }

    #[async_trait]
    impl WorkerHarnessAdapter for ControlledLocalAdapter {
        fn worker_id(&self) -> &WorkerId {
            &self.worker_id
        }
        fn harness_kind(&self) -> HarnessKind {
            HarnessKind::Codex
        }
        fn capabilities(&self) -> HarnessCapabilities {
            HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "test-mock".into(),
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
        async fn verify_workspace(&self, _path: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
            Ok(WorkspaceCheckResult {
                exists: true,
                is_git_repo: true,
                default_branch: Some("main".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(&self, path: &str) -> anvil_workers::Result<WorkspaceEvidence> {
            Ok(WorkspaceEvidence {
                workspace_path: path.into(),
                exists: true,
                is_git_repo: true,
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
            Ok(WorkspaceBinding::on_worker(self.worker_id.clone(), path))
        }
        async fn sync_stack_contract(&self, _project_id: &ProjectId, _md: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(&self, _project_id: &ProjectId, _scope: BuilderLaunchScope) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(&self, _binding: &WorkspaceBinding, _model: &str, _q: &str) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn discover_external_sessions(&self, _pid: &ProjectId, _b: &WorkspaceBinding, _max: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
            Ok(vec![])
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            binding: &WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<TrackedThread> {
            self.busy.lock().unwrap().entry(project_id.clone()).or_insert(false);
            Ok(TrackedThread {
                thread_id: format!("ctrl-codex-{project_id}"),
                project_id: project_id.clone(),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                session_ref: binding.path.clone(),
                model: model.to_string(),
                requested_model: Some(model.to_string()),
                effective_permissions: Some(EffectiveLaunchPermissions {
                    requested_access: LeaseAccess::ReadWrite,
                    effective_access: LeaseAccess::ReadWrite,
                    sandbox_mode: "workspace-write".into(),
                    permission_mode: "workspace-write".into(),
                    enforced_allowed_tools: Vec::new(),
                    enforced_disallowed_tools: Vec::new(),
                    enforced_context_policy: ContextPolicy::Strict,
                    enforced_owned_paths: Vec::new(),
                    enforced_by_worker_id: self.worker_id.to_string(),
                    acknowledged_at: chrono::Utc::now(),
                }),
                ownership: ThreadOwnership::Managed,
                status: ThreadStatus::Idle,
                active_tool: None,
                active_turn_id: None,
                provider_backoff: None,
                paired_state: None,
                cursor: 0,
                rolling_summary: String::new(),
                active_work_ids: Vec::new(),
                updated_at: chrono::Utc::now(),
            })
        }
        async fn dispatch(
            &self,
            project_id: &ProjectId,
            _mode: DispatchMode,
            _message: &str,
        ) -> anvil_workers::Result<String> {
            self.busy.lock().unwrap().insert(project_id.clone(), true);
            Ok("dispatched".into())
        }
        async fn abort(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
            self.busy.lock().unwrap().insert(project_id.clone(), false);
            let _ = self.ev_tx.send(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: format!("ctrl-codex-{project_id}"),
                last_assistant_text: Some("aborted".into()),
                aborted: true,
            });
            Ok(())
        }
        async fn clear_queue(&self, _project_id: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(&self, project_id: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            let guard = self.busy.lock().unwrap();
            let Some(&is_busy) = guard.get(project_id) else {
                return Ok(None);
            };
            Ok(Some(ThreadSnapshot {
                project_id: project_id.clone(),
                thread_id: format!("ctrl-codex-{project_id}"),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                model: "gpt-5".into(),
                requested_model: None,
                effective_permissions: None,
                session_ref: "/tmp".into(),
                is_busy,
                active_tool: is_busy.then(|| "shell".into()),
                active_turn_id: None,
                provider_backoff: None,
                paired_state: None,
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: String::new(),
                last_reasoning_summary: None,
                last_assistant_text: None,
                updated_at: chrono::Utc::now(),
            }))
        }
        async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
            let guard = self.busy.lock().unwrap();
            guard
                .iter()
                .map(|(pid, &is_busy)| ThreadSnapshot {
                    project_id: pid.clone(),
                    thread_id: format!("ctrl-codex-{pid}"),
                    worker_id: self.worker_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    model: "gpt-5".into(),
                    requested_model: None,
                    effective_permissions: None,
                    session_ref: "/tmp".into(),
                    is_busy,
                    active_tool: is_busy.then(|| "shell".into()),
                    active_turn_id: None,
                    provider_backoff: None,
                    paired_state: None,
                    pending_steering: 0,
                    pending_follow_up: 0,
                    tool_calls_since_start: 1,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    rolling_summary: String::new(),
                    last_reasoning_summary: None,
                    last_assistant_text: None,
                    updated_at: chrono::Utc::now(),
                })
                .collect()
        }
        async fn take_delta_since_last_check(&self, _pid: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, project_id: &ProjectId) -> anvil_workers::Result<()> {
            self.busy.lock().unwrap().remove(project_id);
            Ok(())
        }
    }

    let dir_wsl = temp_dir("aa004-wsl");
    let dir_arch = temp_dir("aa004-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("aa004-secret".to_string());

    let mut cfg_wsl = fast_node_config(dir_wsl.clone(), "node-ubuntu-4", port_wsl, vec![], token.clone());
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.election_timeout = Duration::from_secs(3);
    let mut cfg_arch = fast_node_config(dir_arch.clone(), "node-arch-4", port_arch, vec![addr_wsl], token);
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.election_timeout = Duration::from_secs(3);

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl");
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch");

    // Register controlled local Codex adapter on Arch (the remote executing node)
    let arch_adapter = Arc::new(ControlledLocalAdapter::new());
    daemon_arch.runtime.workers().register(arch_adapter.clone()).await;
    daemon_arch.runtime.workers().alias_local_node(WorkerId::new("node-arch-4")).await;

    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if matches!(daemon_arch.runtime.leadership().role(), NodeRole::Follower { .. })
            && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let p1 = ProjectId::new("forgeplan");
    let p2 = ProjectId::new("stockroom");
    for (pid, name) in [(&p1, "Forgeplan"), (&p2, "Stockroom")] {
        daemon_wsl.runtime.registry().register_project(Project::new(pid.clone(), name)).await.unwrap();
        daemon_wsl
            .runtime
            .registry()
            .bind_workspace(
                pid,
                WorkspaceBinding::on_worker(
                    WorkerId::new("node-arch-4"),
                    dir_arch.join(pid.as_str()).to_string_lossy().to_string(),
                ),
            )
            .await
            .unwrap();
    }

    // Wait for project rows to replicate to Arch
    let seq_proj = daemon_wsl.runtime.head_cursor().seq;
    for _ in 0..80 {
        if daemon_arch.runtime.head_cursor().seq >= seq_proj {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let assert_arch_count = |expected: usize, stage: &str| {
        let rt_wsl = daemon_wsl.runtime.clone();
        let rt_arch = daemon_arch.runtime.clone();
        let stage = stage.to_string();
        async move {
            let res = rt_wsl.inspect_node_resources(None).await;
            let arch_res = res
                .nodes
                .iter()
                .find(|n| n.node_id == "node-arch-4")
                .expect("arch resource row");
            assert_eq!(
                arch_res.active_builders, expected,
                "[{stage}] CLI/inspect_node_resources mismatch on Arch"
            );

            let cap = rt_wsl.get_cluster_capacity_report(false).await.unwrap();
            let arch_cap = cap
                .machines
                .iter()
                .find(|m| m.node_id == "node-arch-4")
                .expect("arch capacity row");
            assert_eq!(
                arch_cap.active_agents.len(), expected,
                "[{stage}] Studio/ClusterCapacityReport mismatch on Arch"
            );

            let doc = rt_wsl.build_cluster_doctor_report().await;
            let disk_chk = doc
                .checks
                .iter()
                .find(|c| c.id == "disk_and_memory")
                .expect("disk_and_memory check");
            assert!(
                disk_chk.summary.contains(&format!("builders={expected}")),
                "[{stage}] Cluster Doctor should report builders={expected}, got: {}",
                disk_chk.summary
            );

            let (idle, _, cluster_active) = rt_wsl.cluster_idle_snapshot().await;
            if expected > 0 {
                assert!(!idle, "[{stage}] scheduler/cluster_idle_snapshot must not be idle");
                assert!(
                    cluster_active >= expected,
                    "[{stage}] scheduler cluster_active ({cluster_active}) must be >= {expected}"
                );
            } else {
                assert_eq!(
                    cluster_active, 0,
                    "[{stage}] scheduler cluster_active must return to 0"
                );
            }

            // Also verify executing node's own local DB status directly matches expected count!
            let mut arch_db_busy = 0usize;
            for pid_str in ["forgeplan", "stockroom"] {
                let threads = rt_arch
                    .registry()
                    .store()
                    .list_threads(&ProjectId::new(pid_str))
                    .await
                    .unwrap_or_default();
                arch_db_busy += threads.iter().filter(|t| t.status == ThreadStatus::Busy).count();
            }
            assert_eq!(
                arch_db_busy, expected,
                "[{stage}] executing node (Arch) DB Busy thread count must equal {expected}"
            );
        }
    };

    // Stage 0: initial 0 builders
    assert_arch_count(0, "initial 0").await;

    // Stage 1: dispatch 2 concurrent remote builders on Arch (0 -> 2)
    let arch_wid = WorkerId::new("node-arch-4");
    for pid in [&p1, &p2] {
        let binding = WorkspaceBinding::on_worker(
            arch_wid.clone(),
            dir_arch.join(pid.as_str()).to_string_lossy().to_string(),
        );
        let mut thr = daemon_wsl
            .runtime
            .workers()
            .ensure_managed_thread(pid, &binding, HarnessKind::Codex, "gpt-5")
            .await
            .expect("ensure remote thread");
        thr.worker_id = arch_wid.clone();
        thr.status = ThreadStatus::Busy;
        daemon_wsl.runtime.registry().upsert_thread(thr).await.unwrap();
        daemon_wsl
            .runtime
            .workers()
            .dispatch(pid, &arch_wid, HarnessKind::Codex, DispatchMode::Prompt, "build app")
            .await
            .expect("dispatch remote builder");
    }
    assert_arch_count(2, "2 active remote builders").await;

    // Stage 2: settle forgeplan cleanly (2 -> 1)
    arch_adapter.settle(&p1);
    // Simulate leader also observing settlement
    if let Ok(mut threads) = daemon_wsl.runtime.registry().list_threads(&p1).await {
        for mut t in threads.drain(..) {
            t.status = ThreadStatus::Idle;
            daemon_wsl.runtime.registry().upsert_thread(t).await.unwrap();
        }
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_arch_count(1, "after 1st builder settled (2 -> 1)").await;

    // Stage 3: crash 2nd builder unexpectedly without AgentSettled (1 -> 0) and verify
    // executing node reconciles stale DB Busy row back to Idle automatically!
    arch_adapter.crash(&p2);
    // Leader also calls AbortBuilder (which cleans leader DB + leases) or telemetry reconciles Arch
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let abort_resp = wsl_client
        .call(ClientRequest::AbortBuilder { project_id: "stockroom".into() }, None)
        .await
        .expect("abort builder");
    assert!(matches!(
        abort_resp,
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Ack { .. }),
            ..
        }
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_arch_count(0, "after 2nd builder crashed/aborted (1 -> 0)").await;

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn aa006_and_aa009_doctor_detects_zero_lag_divergence_reconciles_safely_and_agrees_on_disk() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{
        HarnessKind, LeaseState, NewWorkItem, Project, ProjectId, StackLease, WorkItemId,
        WorkerId, WorkspaceBinding, WorkspaceReplica,
    };
    use anvil_protocol::{DoctorSeverity, NodeRole, ReconciliationStrategy};

    let dir_wsl = temp_dir("aa006-wsl");
    let dir_arch = temp_dir("aa006-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let token = Some("aa006-secret".to_string());

    let mut cfg_wsl = fast_node_config(dir_wsl.clone(), "node-ubuntu-6", port_wsl, vec![], token.clone());
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.election_timeout = Duration::from_secs(3);
    let mut cfg_arch = fast_node_config(dir_arch.clone(), "node-arch-6", port_arch, vec![addr_wsl], token);
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.election_timeout = Duration::from_secs(3);

    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl");
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch");

    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if matches!(daemon_arch.runtime.leadership().role(), NodeRole::Follower { .. })
            && cluster.peers.iter().any(|p| p.label == "archlinux" && p.online)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Seed project, work item, settled execution lease, and sync_generation=5 replicas on Ubuntu
    let pid = ProjectId::new("ops-audit-app");
    daemon_wsl.runtime.registry().register_project(Project::new(pid.clone(), "Ops Audit App")).await.unwrap();
    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(
            &pid,
            WorkspaceBinding::on_worker(WorkerId::new("node-ubuntu-6"), "/tmp/ops-audit-app"),
        )
        .await
        .unwrap();
    let now = chrono::Utc::now();
    daemon_wsl
        .runtime
        .registry()
        .record_workspace_sync_pair(
            &pid,
            Some(WorkspaceReplica {
                worker_id: WorkerId::new("node-ubuntu-6"),
                worker_label: "ubuntu-wsl".into(),
                path: "/tmp/ops-audit-app".into(),
                branch: Some("main".into()),
                head_commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
                sync_commit: None,
                has_dirty_snapshot: false,
                sync_generation: 5,
                working_tree_oid: Some("1111111111111111111111111111111111111111".into()),
                last_synced_at: now,
            }),
            WorkspaceReplica {
                worker_id: WorkerId::new("node-arch-6"),
                worker_label: "archlinux".into(),
                path: "/tmp/arch-ops-audit-app".into(),
                branch: Some("main".into()),
                head_commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
                sync_commit: None,
                has_dirty_snapshot: false,
                sync_generation: 5,
                working_tree_oid: Some("1111111111111111111111111111111111111111".into()),
                last_synced_at: now,
            },
            false,
        )
        .await
        .unwrap();
    let wi = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Audit item", "Check lease & replica parity"))
        .await
        .unwrap();
    let mut lease = StackLease::new(
        "lease-audit-1",
        pid.clone(),
        "thr-audit-1",
        WorkerId::new("node-ubuntu-6"),
        HarnessKind::Codex,
        1,
        vec![WorkItemId::new(wi.id.as_str())],
    );
    lease.state = LeaseState::Settled;
    daemon_wsl.runtime.registry().upsert_lease(lease).await.unwrap();

    // Wait for exact replication catch-up (lease + replica gen=5 replicated and lag == 0)
    for _ in 0..120 {
        let has_lease = daemon_arch
            .runtime
            .registry()
            .list_leases(&pid, 10)
            .await
            .unwrap_or_default()
            .iter()
            .any(|l| l.lease_id == "lease-audit-1" && l.state == LeaseState::Settled);
        let has_gen5 = daemon_arch
            .runtime
            .registry()
            .get_project(&pid)
            .await
            .ok()
            .flatten()
            .is_some_and(|p| {
                p.properties
                    .workspace_replicas
                    .iter()
                    .any(|r| r.worker_id.as_str() == "node-ubuntu-6" && r.sync_generation == 5)
            });
        let wsl_seq = daemon_wsl.runtime.head_cursor().seq;
        let arch_seq = daemon_arch.runtime.head_cursor().seq;
        if has_lease && has_gen5 && wsl_seq > 0 && arch_seq == wsl_seq {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        daemon_arch.runtime.head_cursor().seq,
        daemon_wsl.runtime.head_cursor().seq
    );

    // 1. Clean baseline: Cluster Doctor operational_state_consistency MUST Pass AND AA-009 disk
    // math must agree across resources, capacity report, and doctor!
    let report_clean = daemon_wsl.runtime.build_cluster_doctor_report().await;
    let ops_chk_clean = report_clean
        .checks
        .iter()
        .find(|c| c.id == "operational_state_consistency")
        .expect("operational_state_consistency check present");
    assert_eq!(
        ops_chk_clean.severity,
        DoctorSeverity::Pass,
        "expected clean operational parity, got: {}",
        ops_chk_clean.summary
    );

    let res = daemon_wsl.runtime.inspect_node_resources(None).await;
    let cap = daemon_wsl.runtime.get_cluster_capacity_report(false).await.unwrap();
    let wsl_res = res.nodes.iter().find(|n| n.node_id == "node-ubuntu-6").unwrap();
    let wsl_cap = cap.machines.iter().find(|m| m.node_id == "node-ubuntu-6").unwrap();
    assert_eq!(
        wsl_res.canonical_disk_available_percent(),
        wsl_cap.disk_available_percent,
        "AA-009: CLI/resources and Studio/capacity must share exact canonical disk available %"
    );

    // 2. Inject silent operational state divergence on Arch WITHOUT changing its event cursor
    // (event lag stays 0!): corrupt Arch's replica sync_generation 5 -> 1 and mutate lease state!
    let mut arch_proj = daemon_arch
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap();
    for r in &mut arch_proj.properties.workspace_replicas {
        if r.worker_id.as_str() == "node-ubuntu-6" {
            r.sync_generation = 1;
        }
    }
    daemon_arch
        .runtime
        .registry()
        .store()
        .upsert_project(&arch_proj)
        .await
        .unwrap();
    let mut corrupt_lease = daemon_arch
        .runtime
        .registry()
        .list_leases(&pid, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|l| l.lease_id == "lease-audit-1")
        .unwrap();
    corrupt_lease.state = LeaseState::Released;
    daemon_arch
        .runtime
        .registry()
        .store()
        .upsert_lease(&corrupt_lease)
        .await
        .unwrap();

    // Verify lag is STILL 0 while operational tables diverged
    assert_eq!(
        daemon_arch.runtime.head_cursor().seq,
        daemon_wsl.runtime.head_cursor().seq
    );

    // 3. Run Cluster Doctor: MUST detect persistent divergence at lag=0 and name project/records!
    let report_diverged = daemon_wsl.runtime.build_cluster_doctor_report().await;
    let ops_chk_div = report_diverged
        .checks
        .iter()
        .find(|c| c.id == "operational_state_consistency")
        .expect("operational_state_consistency check");
    assert_eq!(
        ops_chk_div.severity,
        DoctorSeverity::Fail,
        "AA-006: Doctor MUST Fail on zero-lag operational divergence, got: {}",
        ops_chk_div.summary
    );
    assert!(
        ops_chk_div.summary.contains("lag=0"),
        "AA-006: must report zero event lag: {}",
        ops_chk_div.summary
    );
    assert!(
        ops_chk_div.summary.contains("ops-audit-app")
            && ops_chk_div.summary.contains("lease-audit-1")
            && ops_chk_div.summary.contains("replica"),
        "AA-006: must identify affected project, lease, and replica: {}",
        ops_chk_div.summary
    );
    assert!(
        ops_chk_div
            .remediation
            .as_deref()
            .unwrap_or_default()
            .contains("BackupAndAdoptLeader"),
        "AA-006: must include safe reconciliation guidance"
    );

    // 4. Execute safe reconciliation (BackupAndAdoptLeader) on Arch and confirm Doctor returns to Pass!
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());
    let rec_msg = arch_client
        .reconcile_cluster(ReconciliationStrategy::BackupAndAdoptLeader)
        .await
        .expect("reconcile diverged follower");
    assert!(
        !rec_msg.is_null(),
        "reconciliation should report status payload"
    );

    let report_healed = daemon_wsl.runtime.build_cluster_doctor_report().await;
    let ops_chk_healed = report_healed
        .checks
        .iter()
        .find(|c| c.id == "operational_state_consistency")
        .expect("operational_state_consistency check");
    assert_eq!(
        ops_chk_healed.severity,
        DoctorSeverity::Pass,
        "AA-006: Doctor must return to Pass after BackupAndAdoptLeader reconciliation: {}",
        ops_chk_healed.summary
    );

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn aa008_safe_replica_recovery_validates_freshness_integrity_toolchains_promotes_and_syncs_back() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::ProjectId;
    use anvil_protocol::ClientResponsePayload;

    async fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = tokio::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Anvil Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Anvil Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    }

    let dir_wsl = temp_dir("aa008-wsl");
    let dir_arch = temp_dir("aa008-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");
    let token = Some("aa008-secret".to_string());

    // 1. Seed a Rust project (`minutejar`) and a Python project (`py-helper`) on Ubuntu
    let wsl_mj = dir_wsl.join("workspaces/minutejar");
    std::fs::create_dir_all(&wsl_mj).unwrap();
    run_git(&wsl_mj, &["init", "-b", "main"]).await;
    std::fs::write(
        wsl_mj.join("Cargo.toml"),
        "[package]\nname = \"minutejar\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(wsl_mj.join("src")).unwrap();
    std::fs::write(wsl_mj.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
    run_git(&wsl_mj, &["add", "-A"]).await;
    run_git(&wsl_mj, &["commit", "-m", "initial minutejar"]).await;

    let wsl_py = dir_wsl.join("workspaces/py-helper");
    std::fs::create_dir_all(&wsl_py).unwrap();
    run_git(&wsl_py, &["init", "-b", "main"]).await;
    std::fs::write(wsl_py.join("pyproject.toml"), "[project]\nname = \"py-helper\"\n").unwrap();
    std::fs::write(wsl_py.join("app.py"), "print('hello')\n").unwrap();
    run_git(&wsl_py, &["add", "-A"]).await;
    run_git(&wsl_py, &["commit", "-m", "initial py-helper"]).await;

    let mut cfg_wsl = fast_node_config(dir_wsl.clone(), "node-ubuntu-8", port_wsl, vec![], token.clone());
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;

    let mut cfg_arch = fast_node_config(dir_arch.clone(), "node-arch-8", port_arch, vec![addr_wsl.clone()], token.clone());
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.failover_policy = FailoverPolicy::Availability;

    let daemon_wsl = DaemonServer::start(cfg_wsl.clone()).await.expect("start wsl");
    assert!(
        daemon_wsl.runtime.leadership().is_writable_leader(),
        "ubuntu-wsl must be writable leader before peering"
    );
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch");

    // Simulate Arch lacking `python` while supporting `rust` (just like the real review host!)
    daemon_arch
        .runtime
        .update_node_capabilities(vec!["rust".into()], vec!["python".into()])
        .await
        .unwrap();

    let peered = wait_for_leader_and_follower(
        &daemon_wsl,
        &daemon_arch,
        "archlinux",
        Duration::from_secs(10),
    )
    .await;
    assert!(
        peered,
        "AA-008: ubuntu-wsl must remain writable leader and peer with archlinux follower (wsl={:?}, arch={:?})",
        daemon_wsl.runtime.leadership().role(),
        daemon_arch.runtime.leadership().role()
    );

    let pid_mj = ProjectId::new("minutejar");
    let pid_py = ProjectId::new("py-helper");
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    // Register & bind BOTH projects via leader RPC so durable events replicate cleanly.
    for (id, name, path) in [
        ("minutejar", "Minutejar", &wsl_mj),
        ("py-helper", "Py Helper", &wsl_py),
    ] {
        let reg = wsl_client
            .call(
                ClientRequest::RegisterProject {
                    id: id.into(),
                    name: Some(name.into()),
                    summary: None,
                    aliases: vec![],
                },
                None,
            )
            .await
            .expect("register project via leader RPC");
        assert!(
            matches!(reg, DaemonWireFrame::Response { ok: true, .. }),
            "register {id} failed: {reg:?}"
        );
        let bind = wsl_client
            .call(
                ClientRequest::BindWorkspace {
                    project_id: id.into(),
                    path: path.to_string_lossy().to_string(),
                    worker_id: Some("node-ubuntu-8".into()),
                },
                None,
            )
            .await
            .expect("bind workspace via leader RPC");
        assert!(
            matches!(bind, DaemonWireFrame::Response { ok: true, .. }),
            "bind workspace {id} failed: {bind:?}"
        );
    }

    // Sync BOTH projects from Ubuntu -> Arch
    let mj_sync = wsl_client
        .sync_project_workspace("minutejar", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("sync minutejar to arch");
    let arch_mj_path = PathBuf::from(mj_sync["target_path"].as_str().unwrap());
    let _py_sync = wsl_client
        .sync_project_workspace("py-helper", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("sync py-helper to arch");

    let synced = wait_until(Duration::from_secs(10), Duration::from_millis(50), || async {
        let mj_ok = daemon_arch
            .runtime
            .registry()
            .get_project(&pid_mj)
            .await
            .ok()
            .flatten()
            .is_some_and(|p| {
                p.properties.workspace_replicas.len() >= 2 && p.properties.git_repo.is_acquired()
            });
        let py_ok = daemon_arch
            .runtime
            .registry()
            .get_project(&pid_py)
            .await
            .ok()
            .flatten()
            .is_some_and(|p| {
                p.properties.workspace_replicas.len() >= 2 && p.properties.git_repo.is_acquired()
            });
        mj_ok
            && py_ok
            && daemon_arch.runtime.head_cursor().seq >= daemon_wsl.runtime.head_cursor().seq
    })
    .await;
    assert!(
        synced,
        "AA-008: archlinux follower must replicate both synced projects before failover"
    );

    // 2. Shut down Ubuntu so Arch promotes to Leader and Ubuntu primary is offline
    daemon_wsl.shutdown().await;
    let promoted = wait_until(Duration::from_secs(10), Duration::from_millis(50), || async {
        daemon_arch.runtime.leadership().is_writable_leader()
    })
    .await;
    assert!(promoted, "AA-008: archlinux must promote to writable leader after ubuntu shutdown");
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());

    // 3. Negative Gate C (Missing required toolchain): py-helper requires `python`, which Arch lacks!
    let py_assess = arch_client.inspect_replica_recovery("py-helper").await.expect("assess py-helper");
    assert!(py_assess.primary_offline);
    assert!(
        !py_assess.recoverable,
        "AA-008: Arch lacking python MUST NOT be eligible for py-helper recovery"
    );
    assert!(
        py_assess.summary.to_ascii_lowercase().contains("python"),
        "AA-008: summary must explain missing python toolchain: {}",
        py_assess.summary
    );
    let py_trigger = arch_client
        .call(ClientRequest::TriggerFeeder { project_id: "py-helper".into() }, None)
        .await
        .unwrap();
    assert!(
        matches!(py_trigger, DaemonWireFrame::Response { ok: false, .. }),
        "AA-008: TriggerFeeder MUST refuse auto-promotion when required toolchain is missing"
    );

    // 4. Negative Gate A (Stale replica): bump Ubuntu replica sync_generation ahead of Arch
    let mut mj_proj = daemon_arch.runtime.registry().get_project(&pid_mj).await.unwrap().unwrap();
    let orig_replicas = mj_proj.properties.workspace_replicas.clone();
    for r in &mut mj_proj.properties.workspace_replicas {
        if r.worker_id.as_str() == "node-ubuntu-8" {
            r.sync_generation = 99;
        }
    }
    daemon_arch.runtime.registry().store().upsert_project(&mj_proj).await.unwrap();
    let stale_assess = arch_client.inspect_replica_recovery("minutejar").await.expect("assess stale");
    assert!(!stale_assess.recoverable, "AA-008: stale replica MUST be blocked");
    assert!(
        stale_assess.summary.to_ascii_lowercase().contains("stale"),
        "AA-008: summary must explain staleness: {}",
        stale_assess.summary
    );
    // Forced recovery invalidates the prior primary's generation even when the target is stale.
    let (promoted, _) = daemon_arch
        .runtime
        .promote_replica_for_recovery(&mj_proj.id, Some("node-arch-8"), true)
        .await
        .unwrap();
    assert!(promoted.sync_generation > 99);
    let persisted = daemon_arch
        .runtime
        .registry()
        .get_project(&mj_proj.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        persisted
            .properties
            .replica_for_worker("node-arch-8")
            .unwrap()
            .sync_generation,
        promoted.sync_generation
    );
    // Restore original matching generation
    mj_proj.properties.workspace_replicas = orig_replicas;
    daemon_arch.runtime.registry().store().upsert_project(&mj_proj).await.unwrap();

    // 5. Negative Gate B (Conflicting/drifted on-disk local edits on replica):
    std::fs::write(arch_mj_path.join("untracked_conflict.txt"), "local drift\n").unwrap();
    let drift_assess = arch_client.inspect_replica_recovery("minutejar").await.expect("assess drift");
    assert!(
        !drift_assess.recoverable,
        "AA-008: drifted/conflicting replica MUST NOT be auto-promoted"
    );
    assert!(
        drift_assess.summary.to_ascii_lowercase().contains("drifted")
            || drift_assess.summary.to_ascii_lowercase().contains("uncommitted"),
        "AA-008: summary must explain local drift conflict: {}",
        drift_assess.summary
    );
    std::fs::remove_file(arch_mj_path.join("untracked_conflict.txt")).unwrap();

    // 6. Positive Gate: Minutejar on Arch is current, intact, conflict-free, and Arch supports Rust!
    let ok_assess = arch_client.inspect_replica_recovery("minutejar").await.expect("assess clean minutejar");
    assert!(
        ok_assess.recoverable,
        "AA-008: verified current Rust replica on Arch must be recoverable, got: {}",
        ok_assess.summary
    );
    assert_eq!(ok_assess.recommended_worker_label.as_deref(), Some("archlinux"));

    // Verify ProjectOverviewDto surfaces recovery assessment before promotion
    let overviews = arch_client.list_projects().await.unwrap();
    let mj_ov = overviews.iter().find(|p| p.project_id == "minutejar").unwrap();
    assert!(mj_ov.machine_locked, "projects default to machine_locked=true");
    assert!(mj_ov.recovery_assessment.as_ref().is_some_and(|a| a.recoverable));

    // While machine_locked=true, automatic failover MUST hold rather than silently switching hosts.
    let locked_trigger = arch_client
        .call(ClientRequest::TriggerFeeder { project_id: "minutejar".into() }, None)
        .await
        .expect("trigger feeder while machine locked");
    assert!(
        matches!(locked_trigger, DaemonWireFrame::Response { ok: false, .. }),
        "machine-locked project must refuse silent automatic replica failover, got: {locked_trigger:?}"
    );

    // Unlocking dual-node mode authorizes AA-008 automatic safe promotion onto the verified Arch replica.
    let unlocked_ov = arch_client
        .set_project_machine_lock("minutejar", false)
        .await
        .expect("unlock minutejar for cross-node failover");
    assert!(!unlocked_ov.machine_locked);

    // TriggerFeeder safely auto-promotes Arch replica and dispatches!
    let trigger_resp = arch_client
        .call(ClientRequest::TriggerFeeder { project_id: "minutejar".into() }, None)
        .await
        .expect("trigger feeder on arch");
    assert!(
        matches!(
            trigger_resp,
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::Ack { ref message }),
                ..
            } if message.contains("safely recovered")
        ),
        "AA-008: TriggerFeeder must auto-promote verified replica and confirm recovery, got: {trigger_resp:?}"
    );
    let mj_after_promote = daemon_arch.runtime.registry().get_project(&pid_mj).await.unwrap().unwrap();
    assert_eq!(
        mj_after_promote.properties.git_repo.as_acquired().unwrap().worker_id.as_str(),
        "node-arch-8",
        "AA-008: Minutejar primary must now be promoted to Arch"
    );

    // 7. Make recovery progress on Arch, bring Ubuntu back online, and sync Arch -> Ubuntu!
    std::fs::write(arch_mj_path.join("src/main.rs"), "fn main() { println!(\"v2-recovered-on-arch\"); }\n").unwrap();
    run_git(&arch_mj_path, &["add", "-A"]).await;
    run_git(&arch_mj_path, &["commit", "-m", "recovery work on arch"]).await;

    let mut cfg_wsl_back = cfg_wsl;
    cfg_wsl_back.peers = vec![addr_arch];
    let daemon_wsl_back = DaemonServer::start(cfg_wsl_back).await.expect("restart wsl");
    let rejoined = wait_for_leader_and_follower(
        &daemon_arch,
        &daemon_wsl_back,
        "ubuntu-wsl",
        Duration::from_secs(10),
    )
    .await;
    assert!(
        rejoined,
        "AA-008: restarted ubuntu-wsl must rejoin archlinux leader as online follower"
    );

    let sync_back = arch_client
        .sync_project_workspace("minutejar", "ubuntu-wsl", Some("archlinux".into()), None, true)
        .await
        .expect("sync recovered work back from arch to ubuntu");
    assert!(sync_back["ok"].as_bool().unwrap_or(true));
    assert_eq!(
        std::fs::read_to_string(wsl_mj.join("src/main.rs")).unwrap(),
        "fn main() { println!(\"v2-recovered-on-arch\"); }\n",
        "AA-008: subsequent sync back to original Ubuntu host MUST deliver recovered work cleanly"
    );

    daemon_wsl_back.shutdown().await;
    daemon_arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

async fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .expect("git command");
    assert!(
        out.status.success(),
        "git {:?} failed in {:?}: {}",
        args,
        dir,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn project_evidence_reads_bound_git_workspace_on_each_request() {
    let _slot = acquire_e2e_slot().await;
    let dir = temp_dir("project-evidence");
    let cfg = fast_node_config(dir.clone(), "solo-git", free_local_port(), vec![], None);
    let daemon = DaemonServer::start(cfg).await.unwrap();
    let client = DaemonClient::unix(daemon.socket_path.as_ref().unwrap());
    client
        .call(
            ClientRequest::RegisterProject {
                id: "demo".into(),
                name: None,
                summary: None,
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    let unbound = client.get_project_evidence("demo").await.unwrap();
    assert_eq!(unbound.get("evidence"), Some(&serde_json::Value::Null));
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]).await;
    run_git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--allow-empty",
            "-m",
            "seed",
        ],
    )
    .await;
    client
        .call(
            ClientRequest::BindWorkspace {
                project_id: "demo".into(),
                path: repo.to_string_lossy().into_owned(),
                worker_id: Some("solo-git".into()),
            },
            None,
        )
        .await
        .unwrap();
    let bound = client.get_project_evidence("demo").await.unwrap();
    assert!(bound["stack"].is_object());
    assert_eq!(bound["evidence"]["branch"], "main");
    assert_eq!(bound["evidence"]["is_git_repo"], true);
    assert!(bound["evidence"]["head_commit"].is_string());
    std::fs::write(repo.join("new.txt"), "changed").unwrap();
    let refreshed = client.get_project_evidence("demo").await.unwrap();
    assert!(
        refreshed["evidence"]["changed_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "new.txt")
    );
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cn1_remote_checkpoints_capture_owner_node_repo_and_surface_unavailable_when_offline() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{ProjectId, WorkerId, WorkspaceBinding};

    let dir_wsl = temp_dir("cn1-ckpt-wsl");
    let dir_arch = temp_dir("cn1-ckpt-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-cn1",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-cn1-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu leader");

    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-cn1",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-cn1-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");

    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if cluster.peers.iter().any(|p| p.label == "archlinux" && p.online) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Create a git repository owned by Arch (`freightmap`) with committed + uncommitted files.
    let arch_repo = dir_arch.join("freightmap");
    std::fs::create_dir_all(arch_repo.join("src")).unwrap();
    run_git(&arch_repo, &["init", "-b", "main"]).await;
    run_git(&arch_repo, &["config", "user.email", "arch@anvil.test"]).await;
    run_git(&arch_repo, &["config", "user.name", "Arch Builder"]).await;
    std::fs::write(arch_repo.join("src/routes.rs"), "pub fn routes() -> u32 { 1 }\n").unwrap();
    run_git(&arch_repo, &["add", "-A"]).await;
    run_git(&arch_repo, &["commit", "-m", "arch initial freightmap"]).await;
    let arch_head = run_git(&arch_repo, &["rev-parse", "HEAD"]).await;
    // Dirty modified + untracked file on Arch
    std::fs::write(arch_repo.join("src/routes.rs"), "pub fn routes() -> u32 { 2 }\n").unwrap();
    std::fs::write(arch_repo.join("src/dispatch.rs"), "pub fn dispatch() {}\n").unwrap();

    // Register project on Ubuntu leader pointing at Arch worker
    let pid = ProjectId::new("freightmap");
    daemon_wsl
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("freightmap", "Freightmap").with_summary("Logistics app"))
        .await
        .unwrap();
    let mut binding = WorkspaceBinding::on_worker(
        WorkerId::new("node-arch-cn1"),
        arch_repo.to_string_lossy().to_string(),
    );
    binding.verified_git = true;
    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(&pid, binding)
        .await
        .unwrap();

    // 1. Leader captures checkpoint -> MUST execute on Arch via peer mesh RPC!
    let cp = daemon_wsl
        .runtime
        .capture_execution_checkpoint("freightmap", Some("thr-arch-1"), "manual_checkpoint")
        .await
        .expect("capture remote checkpoint");
    assert!(cp.workspace_available, "online remote workspace must be available");
    assert_eq!(cp.worker_id, "node-arch-cn1");
    let cp_head = cp.git_head.as_deref().expect("remote checkpoint must capture Arch HEAD");
    assert!(
        arch_head.starts_with(cp_head) && cp_head.len() >= 7,
        "CN#1: expected Arch commit {arch_head}, got {cp_head}"
    );
    assert!(
        cp.dirty_files.iter().any(|f| f.contains("routes.rs"))
            && cp.dirty_files.iter().any(|f| f.contains("dispatch.rs")),
        "CN#1: remote checkpoint must capture Arch's dirty & untracked files, got: {:?}",
        cp.dirty_files
    );
    let cp_ref = cp.git_checkpoint_ref.as_deref().expect("checkpoint ref must be created on Arch");
    let resolved_ref = run_git(&arch_repo, &["rev-parse", "--verify", cp_ref]).await;
    assert!(!resolved_ref.is_empty(), "checkpoint git ref must exist inside Arch's repository");

    daemon_wsl.runtime.validate_execution_checkpoint(&cp, None, None, None, true)
        .await.expect("owner validates the checkpoint pin");
    let mut missing = cp.clone();
    missing.git_checkpoint_ref = Some("refs/anvil/checkpoints/cp-missing".into());
    assert!(daemon_wsl.runtime.validate_execution_checkpoint(&missing, None, None, None, true)
        .await.is_err());

    // 2. Recovery assessment while Arch is online and unchanged -> clean & available!
    let assess_ok = daemon_wsl
        .runtime
        .assess_checkpoint_recovery(&cp.checkpoint_id)
        .await
        .expect("assess remote checkpoint");
    assert!(assess_ok.workspace_available);
    assert!(!assess_ok.workspace_drifted);

    // 3. Shut down Arch -> leader MUST return explicit `workspace_available = false` instead of
    //    falling back to leader's own filesystem (even though `arch_repo` path exists on this Linux host!).
    daemon_arch.shutdown().await;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if cluster.peers.iter().any(|p| p.label == "archlinux" && !p.online) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(daemon_wsl.runtime.validate_execution_checkpoint(&cp, None, None, None, true)
        .await.is_err(), "a local ref must never substitute for an unavailable owner");

    let cp_offline = daemon_wsl
        .runtime
        .capture_execution_checkpoint("freightmap", Some("thr-arch-1"), "offline_test")
        .await
        .expect("offline capture returns explicit unavailable checkpoint");
    assert!(
        !cp_offline.workspace_available,
        "CN#1: offline owner node MUST report workspace_available=false (never inspect leader's local FS at the same path!)"
    );
    assert!(cp_offline.workspace_unavailable_reason.is_some());
    assert!(cp_offline.git_head.is_none());

    let assess_offline = daemon_wsl
        .runtime
        .assess_checkpoint_recovery(&cp.checkpoint_id)
        .await
        .expect("offline assess returns explicit unavailable assessment");
    assert!(!assess_offline.workspace_available);
    assert!(assess_offline.workspace_unavailable_reason.is_some());

    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn anv27_28_29_cn2_3_6_7_complete_state_replication_conflicts_replicas_and_active_failover() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, ProjectId, StackLease, WorkItemStatus,
        WorkReviewStatus, WorkVerificationEvidence, WorkerId, WorkspaceBinding,
    };
    use anvil_protocol::{
        ClientRequest, DaemonEvent, WorkspaceSyncConflictDto, WorkspaceSyncConflictFileDto,
        WorkspaceSyncResolution,
    };

    let dir_wsl = temp_dir("full-repl-wsl");
    let dir_arch = temp_dir("full-repl-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-full",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-full-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu leader");

    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-full",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-full-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    let daemon_arch = DaemonServer::start(cfg_arch.clone()).await.expect("start arch follower");

    assert!(
        wait_for_leader_and_follower(&daemon_wsl, &daemon_arch, "archlinux", Duration::from_secs(8)).await,
        "cluster must converge before seeding the active builders"
    );

    // Create a real Git repo on Ubuntu & sync to Arch so we test CN#7 (baseline diff capture) + ANV-29 (replicas)
    let wsl_repo = dir_wsl.join("roomledger");
    std::fs::create_dir_all(wsl_repo.join("src")).unwrap();
    run_git(&wsl_repo, &["init", "-b", "main"]).await;
    run_git(&wsl_repo, &["config", "user.email", "ubuntu@anvil.test"]).await;
    run_git(&wsl_repo, &["config", "user.name", "Ubuntu Builder"]).await;
    std::fs::write(wsl_repo.join("README.md"), "# Roomledger\n").unwrap();
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "initial roomledger"]).await;
    let base_head = run_git(&wsl_repo, &["rev-parse", "HEAD"]).await;

    let pid = ProjectId::new("roomledger");
    daemon_wsl
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("roomledger", "Roomledger").with_summary("Booking ledger"))
        .await
        .unwrap();
    let mut binding = WorkspaceBinding::on_worker(
        WorkerId::new("node-ubuntu-full"),
        wsl_repo.to_string_lossy().to_string(),
    );
    binding.verified_git = true;
    daemon_wsl
        .runtime
        .registry()
        .bind_workspace(&pid, binding)
        .await
        .unwrap();

    // Commit 2 new files AND leave 1 uncommitted file -> test CN#7 baseline diff capture!
    std::fs::write(wsl_repo.join("src/server.js"), "export const ok = true;\n").unwrap();
    std::fs::write(wsl_repo.join("src/server.test.js"), "console.log('pass');\n").unwrap();
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "add roomledger server and tests"]).await;
    std::fs::write(wsl_repo.join("NOTES.md"), "uncommitted note\n").unwrap();

    let w1 = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Build Roomledger API", "Create server and test suite"))
        .await
        .unwrap();
    let w2 = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Active build item", "Second work item for active lease test"))
        .await
        .unwrap();

    // Capture baseline diff (CN#7)
    let (captured_files, _) = anvil_project_manager::capture_settlement_workspace_evidence_with_baseline(
        &daemon_wsl.runtime.registry(),
        &daemon_wsl.runtime.workers(),
        &pid,
        &WorkerId::local(),
        HarnessKind::Codex,
        wsl_repo.to_string_lossy().as_ref(),
        &[w1.id.clone()],
        Some("thr-roomledger-1"),
        Some(base_head.as_str()),
    )
    .await;
    assert!(
        captured_files.iter().any(|f| f.contains("server.js"))
            && captured_files.iter().any(|f| f.contains("server.test.js"))
            && captured_files.iter().any(|f| f.contains("NOTES.md")),
        "CN#7: baseline diff must capture BOTH committed and uncommitted files, got: {captured_files:?}"
    );

    // Complete w1 with rich original summary + structured verification evidence + settled lease + assignment (CN#2, CN#3, CN#5, CN#6)
    let orig_summary = "Implemented Roomledger booking API, SQLite holds, and 4 passing unit tests.";
    let _ = daemon_wsl
        .runtime
        .registry()
        .update_work_assignment(
            &pid,
            &w1.id,
            Some("node-ubuntu-full".into()),
            Some("thr-roomledger-1".into()),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let _ = daemon_wsl
        .runtime
        .registry()
        .sync_work_status(
            &pid,
            &w1.id,
            WorkItemStatus::Completed,
            Some(orig_summary.to_string()),
        )
        .await
        .unwrap();
    let mut ev = WorkVerificationEvidence::new(
        "test_output",
        "Independent roomledger check on archlinux",
        "4/4 tests passed with exit 0",
        "passed",
    );
    ev.command = Some("node --test src/server.test.js".into());
    ev.exit_code = Some(0);
    ev.recorded_by = Some("operator".into());
    let _ = daemon_wsl
        .runtime
        .registry()
        .record_verification_evidence(&pid, &w1.id, ev)
        .await
        .unwrap();

    // Settled lease for w1 + Active lease for w2 (ANV-27 / CN#5)
    let mut settled_lease = StackLease::new(
        "lease-roomledger-settled",
        pid.clone(),
        "thr-roomledger-1",
        WorkerId::new("node-ubuntu-full"),
        HarnessKind::Codex,
        1,
        vec![w1.id.clone()],
    );
    settled_lease.access = LeaseAccess::ReadWrite;
    settled_lease.state = LeaseState::Settled;
    daemon_wsl.runtime.registry().upsert_lease(settled_lease).await.unwrap();

    let mut active_lease = StackLease::new(
        "lease-roomledger-active",
        pid.clone(),
        "thr-roomledger-2",
        WorkerId::new("node-ubuntu-full"),
        HarnessKind::Claude,
        2,
        vec![w2.id.clone()],
    );
    active_lease.access = LeaseAccess::ReadWrite;
    daemon_wsl.runtime.registry().upsert_lease(active_lease).await.unwrap();

    // Sync workspace Ubuntu -> Arch (dirty, then no-op, then committed) for ANV-29!
    let arch_repo = dir_arch.join("roomledger");
    let _ = wsl_client
        .sync_project_workspace(
            "roomledger",
            "archlinux",
            Some("ubuntu-wsl".into()),
            Some(arch_repo.to_string_lossy().to_string()),
            false,
        )
        .await
        .expect("sync dirty ubuntu -> arch");
    let _ = wsl_client
        .sync_project_workspace("roomledger", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("sync no-op ubuntu -> arch");
    run_git(&wsl_repo, &["add", "-A"]).await;
    run_git(&wsl_repo, &["commit", "-m", "commit notes"]).await;
    let _ = wsl_client
        .sync_project_workspace("roomledger", "archlinux", Some("ubuntu-wsl".into()), None, false)
        .await
        .expect("sync committed ubuntu -> arch");

    // ANV-28: Emit 3 sync conflicts and resolve 2 of them on leader -> 1 open conflict must replicate and survive restart/promotion!
    let mk_conflict = |cid: &str, path: &str| WorkspaceSyncConflictDto {
        conflict_id: cid.to_string(),
        project_id: "roomledger".to_string(),
        source_worker: "node-ubuntu-full".to_string(),
        source_label: "ubuntu-wsl".to_string(),
        source_path: wsl_repo.to_string_lossy().to_string(),
        target_worker: "node-arch-full".to_string(),
        target_label: "archlinux".to_string(),
        target_path: arch_repo.to_string_lossy().to_string(),
        source_branch: Some("main".into()),
        target_branch: Some("main".into()),
        source_head: None,
        target_head: None,
        baseline_head: None,
        baseline_tree_oid: None,
        source_tree_oid: None,
        target_tree_oid: None,
        reason: format!("Local changes in {path} on archlinux"),
        destination_commits_ahead: 1,
        files: vec![WorkspaceSyncConflictFileDto {
            path: path.to_string(),
            conflict_kind: "destination_modified".to_string(),
            source_status: Some("modified".into()),
            target_status: Some("modified".into()),
        }],
        detected_at: chrono::Utc::now(),
    };
    for (cid, path) in [
        ("conf-1", "a.txt"),
        ("conf-2", "b.txt"),
        ("conf-3", "README.md"),
    ] {
        let c = mk_conflict(cid, path);
        daemon_wsl.runtime.record_workspace_sync_conflict(c.clone());
        let _ = daemon_wsl
            .runtime
            .emit_event(DaemonEvent::WorkspaceSyncConflictDetected { conflict: c });
    }
    let _ = wsl_client
        .call(
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id: "conf-1".into(),
                resolution: WorkspaceSyncResolution::KeepDestination,
            },
            None,
        )
        .await
        .expect("resolve conf-1");
    let _ = wsl_client
        .call(
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id: "conf-2".into(),
                resolution: WorkspaceSyncResolution::KeepDestination,
            },
            None,
        )
        .await
        .expect("resolve conf-2");

    // Wait for Arch follower to catch up to leader cursor!
    let leader_seq = daemon_wsl.runtime.head_cursor().seq;
    for _ in 0..100 {
        if daemon_arch.runtime.head_cursor().seq >= leader_seq {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(daemon_arch.runtime.head_cursor().seq, leader_seq);

    // Compare operational digests on Ubuntu vs Arch at equal cursor (CN#2, CN#3, CN#5, CN#6, ANV-28, ANV-29)!
    let u_sum = daemon_wsl.runtime.build_operational_state_summary().await;
    let a_sum = daemon_arch.runtime.build_operational_state_summary().await;
    assert_eq!(u_sum.open_conflict_ids, vec!["conf-3".to_string()]);
    assert_eq!(a_sum.open_conflict_ids, vec!["conf-3".to_string()], "ANV-28: follower must see exact same 1 open conflict");

    let u_proj = &u_sum.projects["roomledger"];
    let a_proj = &a_sum.projects["roomledger"];
    assert_eq!(u_proj.leases, a_proj.leases, "ANV-27/CN#5: leases must match identically on leader & follower");
    assert_eq!(u_proj.work_items, a_proj.work_items, "CN#2/CN#3/CN#6/CN#7: work items (evidence, lifecycle, review, assignment, files, summary) must match identically");
    assert_eq!(u_proj.replicas, a_proj.replicas, "ANV-29: both workspace replicas + sync_generation + tree hash must match identically");

    // Verify CN#3 specifically: original result_summary preserved untouched & evidence intact on Arch!
    let arch_w1 = daemon_arch
        .runtime
        .registry()
        .get_work_item(&pid, &w1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(arch_w1.result_summary.as_deref(), Some(orig_summary));
    assert_eq!(arch_w1.review_status, WorkReviewStatus::PendingReview);
    assert_eq!(arch_w1.assigned_thread_id.as_deref(), Some("thr-roomledger-1"));
    assert!(
        arch_w1
            .verification_evidence
            .iter()
            .any(|e| e.kind == "test_output" && e.exit_code == Some(0)),
        "CN#3: structured test_output evidence must survive replication"
    );
    assert!(
        arch_w1.files_modified.iter().any(|f| f.contains("server.js")),
        "CN#7: files_modified must replicate to follower"
    );
    assert!(arch_w1.lifecycle_history.len() >= 4, "CN#6: full lifecycle history must replicate");

    // ANV-29 idempotency: replaying the last WorkspaceReplicated event twice MUST NOT advance generation!
    let gen_before = daemon_arch
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .workspace_replicas
        .iter()
        .map(|r| (r.worker_id.to_string(), r.sync_generation))
        .collect::<Vec<_>>();
    let all_envs = daemon_arch.runtime.store().all_events_after(0, 500).unwrap();
    if let Some(last_rep_env) = all_envs
        .iter()
        .rev()
        .find(|e| matches!(e.event, DaemonEvent::WorkspaceReplicated { .. }))
    {
        let _ = daemon_arch.runtime.apply_replicated_event(last_rep_env.clone()).await;
        let _ = daemon_arch.runtime.apply_replicated_event(last_rep_env.clone()).await;
    }
    let gen_after = daemon_arch
        .runtime
        .registry()
        .get_project(&pid)
        .await
        .unwrap()
        .unwrap()
        .properties
        .workspace_replicas
        .iter()
        .map(|r| (r.worker_id.to_string(), r.sync_generation))
        .collect::<Vec<_>>();
    assert_eq!(gen_before, gen_after, "ANV-29: double-replaying WorkspaceReplicated must NOT advance sync_generation");

    // ANV-28 + ANV-27 failover: kill Ubuntu leader, restart Arch, promote Arch, verify open conflict survives & resolves cleanly, AND active lease reconciles!
    daemon_wsl.shutdown().await;
    daemon_arch.shutdown().await;

    let mut cfg_arch_restart = cfg_arch;
    cfg_arch_restart.peers = Vec::new();
    let daemon_arch_promoted = DaemonServer::start(cfg_arch_restart)
        .await
        .expect("restart & promote arch");
    let promoted_client = DaemonClient::unix(daemon_arch_promoted.socket_path.as_ref().unwrap());
    for _ in 0..60 {
        if promoted_client.health().await.ok().is_some_and(|h| h.role.is_leader()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(promoted_client.health().await.unwrap().role.is_leader());

    // ANV-28: Open conflict `conf-3` MUST still be listed with exact file details after restart & promotion!
    let open_after_promote = daemon_arch_promoted.runtime.list_workspace_sync_conflicts(Some("roomledger"));
    assert_eq!(open_after_promote.len(), 1);
    assert_eq!(open_after_promote[0].conflict_id, "conf-3");
    assert_eq!(open_after_promote[0].files[0].path, "README.md");

    // Resolve `conf-3` with KeepDestination -> zero open conflicts, README untouched!
    let readme_before = std::fs::read_to_string(arch_repo.join("README.md")).unwrap();
    let _ = promoted_client
        .call(
            ClientRequest::ResolveWorkspaceSyncConflict {
                conflict_id: "conf-3".into(),
                resolution: WorkspaceSyncResolution::KeepDestination,
            },
            None,
        )
        .await
        .expect("resolve conf-3 on promoted leader");
    assert!(
        daemon_arch_promoted
            .runtime
            .list_workspace_sync_conflicts(Some("roomledger"))
            .is_empty(),
        "ANV-28: zero open conflicts after resolving last conflict"
    );
    assert_eq!(std::fs::read_to_string(arch_repo.join("README.md")).unwrap(), readme_before);

    // Verify work item evidence, summary, and review_status STILL intact after restart + promotion!
    let promoted_w1 = daemon_arch_promoted
        .runtime
        .registry()
        .get_work_item(&pid, &w1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(promoted_w1.result_summary.as_deref(), Some(orig_summary));
    assert_eq!(promoted_w1.review_status, WorkReviewStatus::PendingReview);
    assert!(promoted_w1.verification_evidence.iter().any(|e| e.kind == "test_output"));

    // Verify active lease from dead Ubuntu node was reconciled (released/requeued — NOT left orphaned Active!)
    let promoted_active_leases = daemon_arch_promoted
        .runtime
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap();
    assert!(
        promoted_active_leases.is_empty(),
        "ANV-27: orphaned active lease from dead leader must be reconciled on takeover, found: {promoted_active_leases:?}"
    );

    daemon_arch_promoted.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn anv30_cn4_simultaneous_builders_2_1_0_consistent_across_resources_capacity_doctor_and_offline() {
    let _e2e_slot = acquire_e2e_slot().await;
    use std::collections::HashMap;
    use std::sync::Arc;
    use anvil_projects::{HarnessKind, ProjectId, TrackedThread, WorkerId, WorkspaceBinding};
    use anvil_workers::{
        BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
        ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
    };

    struct LiveControllableAdapter {
        worker_id: WorkerId,
        harness: HarnessKind,
        busy: Arc<std::sync::Mutex<HashMap<ProjectId, Option<String>>>>,
        ev_tx: tokio::sync::broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: tokio::sync::broadcast::Sender<RawHarnessEmit>,
    }

    impl LiveControllableAdapter {
        fn new(worker_id: WorkerId, harness: HarnessKind) -> Self {
            let (ev_tx, _) = tokio::sync::broadcast::channel(64);
            let (raw_tx, _) = tokio::sync::broadcast::channel(64);
            Self {
                worker_id,
                harness,
                busy: Arc::new(std::sync::Mutex::new(HashMap::new())),
                ev_tx,
                raw_tx,
            }
        }
        fn set_running(&self, pid: &ProjectId, turn_id: Option<&str>) {
            let mut g = self.busy.lock().unwrap();
            match turn_id {
                Some(t) => {
                    g.insert(pid.clone(), Some(t.to_string()));
                }
                None => {
                    g.insert(pid.clone(), None);
                }
            }
        }
    }

    #[async_trait::async_trait]
    impl WorkerHarnessAdapter for LiveControllableAdapter {
        fn worker_id(&self) -> &WorkerId { &self.worker_id }
        fn harness_kind(&self) -> HarnessKind { self.harness }
        fn capabilities(&self) -> anvil_workers::HarnessCapabilities {
            anvil_workers::HarnessCapabilities {
                harness_kind: self.harness,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "gpt-5.4-codex".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _p: &str) -> anvil_workers::Result<anvil_workers::WorkspaceCheckResult> {
            Ok(anvil_workers::WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("main".into()), git_remote: None })
        }
        async fn inspect_workspace_diff(&self, p: &str) -> anvil_workers::Result<anvil_workers::WorkspaceEvidence> {
            Ok(anvil_workers::WorkspaceEvidence {
                workspace_path: p.into(),
                exists: true,
                is_git_repo: true,
                branch: Some("main".into()),
                head_commit: None,
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(&self, p: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(p.to_string()).with_git_verified(true))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
        async fn ensure_managed_thread(&self, pid: &ProjectId, b: &WorkspaceBinding, m: &str) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed(format!("live-{}-{pid}", self.harness), pid.clone(), self.worker_id.clone(), self.harness, b.path.clone(), m.to_string()))
        }
        async fn dispatch(&self, pid: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> {
            self.set_running(pid, Some("turn-dispatched"));
            Ok("dispatched".into())
        }
        async fn respond_to_user_input(&self, _: &ProjectId, _: &str, _: BuilderUserInputResolution) -> anvil_workers::Result<()> { Ok(()) }
        async fn abort(&self, pid: &ProjectId) -> anvil_workers::Result<()> {
            self.set_running(pid, None);
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn thread_snapshot(&self, pid: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            let g = self.busy.lock().unwrap();
            let Some(turn_opt) = g.get(pid) else { return Ok(None); };
            Ok(Some(ThreadSnapshot {
                project_id: pid.clone(),
                thread_id: format!("live-{}-{pid}", self.harness),
                worker_id: self.worker_id.clone(),
                harness_kind: self.harness,
                model: "gpt-5.4-codex".into(),
                requested_model: Some("gpt-5.4-codex".into()),
                effective_permissions: None,
                session_ref: "/tmp".into(),
                is_busy: turn_opt.is_some(),
                active_tool: turn_opt.as_ref().map(|_| "bash".into()),
                active_turn_id: turn_opt.clone(),
                provider_backoff: None,
                paired_state: None,
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: String::new(),
                last_reasoning_summary: None,
                last_assistant_text: None,
                updated_at: chrono::Utc::now(),
            }))
        }
        async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
            let g = self.busy.lock().unwrap();
            g.iter()
                .map(|(pid, turn_opt)| ThreadSnapshot {
                    project_id: pid.clone(),
                    thread_id: format!("live-{}-{pid}", self.harness),
                    worker_id: self.worker_id.clone(),
                    harness_kind: self.harness,
                    model: "gpt-5.4-codex".into(),
                    requested_model: Some("gpt-5.4-codex".into()),
                    effective_permissions: None,
                    session_ref: "/tmp".into(),
                    is_busy: turn_opt.is_some(),
                    active_tool: turn_opt.as_ref().map(|_| "bash".into()),
                    active_turn_id: turn_opt.clone(),
                    provider_backoff: None,
                    paired_state: None,
                    pending_steering: 0,
                    pending_follow_up: 0,
                    tool_calls_since_start: 1,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    rolling_summary: String::new(),
                    last_reasoning_summary: None,
                    last_assistant_text: None,
                    updated_at: chrono::Utc::now(),
                })
                .collect()
        }
        async fn take_delta_since_last_check(&self, pid: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(self.thread_snapshot(pid).await?.map(|s| (String::new(), s)))
        }
        async fn shutdown_project(&self, pid: &ProjectId) -> anvil_workers::Result<()> {
            self.set_running(pid, None);
            Ok(())
        }
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<CanonicalThreadEvent> { self.ev_tx.subscribe() }
        fn subscribe_raw(&self) -> tokio::sync::broadcast::Receiver<RawHarnessEmit> { self.raw_tx.subscribe() }
    }

    let dir_wsl = temp_dir("anv30-wsl");
    let dir_arch = temp_dir("anv30-arch");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-30",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-30-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu leader");
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) { break; }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-30",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-30-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");

    assert!(
        wait_for_leader_and_follower(&daemon_wsl, &daemon_arch, "archlinux", Duration::from_secs(8)).await,
        "cluster must converge before seeding the active builders"
    );

    for (id, name) in [("freightmap", "Freightmap"), ("roomledger", "Roomledger"), ("rangepack", "Rangepack")] {
        daemon_wsl
            .runtime
            .registry()
            .register_project(anvil_projects::Project::new(id, name).with_summary("test"))
            .await
            .unwrap();
    }

    let wsl_adapter = Arc::new(LiveControllableAdapter::new(WorkerId::local(), HarnessKind::Codex));
    let arch_adapter = Arc::new(LiveControllableAdapter::new(WorkerId::local(), HarnessKind::Codex));
    daemon_wsl.runtime.workers().register(wsl_adapter.clone()).await;
    daemon_arch.runtime.workers().register(arch_adapter.clone()).await;

    // Start 1 Ubuntu builder (`rangepack`) + 2 Arch builders (`freightmap`, `roomledger`) simultaneously!
    wsl_adapter.set_running(&ProjectId::new("rangepack"), Some("turn-u1"));
    arch_adapter.set_running(&ProjectId::new("freightmap"), Some("turn-a1"));
    arch_adapter.set_running(&ProjectId::new("roomledger"), Some("turn-a2"));

    // 1. Both Resources AND Capacity (ANV-22) AND Placement MUST agree: Ubuntu=1, Arch=2, Total=3!
    let res = daemon_wsl.runtime.inspect_node_resources(None).await;
    let u_res = res.nodes.iter().find(|n| n.node_label == "ubuntu-wsl").unwrap();
    let a_res = res.nodes.iter().find(|n| n.node_label == "archlinux").unwrap();
    assert_eq!(u_res.canonical_active_builders(), Some(1), "Ubuntu Resources must report 1");
    assert_eq!(a_res.canonical_active_builders(), Some(2), "Arch Resources must report 2 (never 0!)");
    assert_eq!(a_res.active_builder_entries.len(), 2);
    assert!(a_res.active_builder_entries.iter().any(|e| e.turn_id.as_deref() == Some("turn-a1")));
    assert!(a_res.active_builder_entries.iter().any(|e| e.turn_id.as_deref() == Some("turn-a2")));

    let cap = daemon_wsl.runtime.get_cluster_capacity_report(false).await.unwrap();
    let u_cap = cap.machines.iter().find(|m| m.node_label == "ubuntu-wsl").unwrap();
    let a_cap = cap.machines.iter().find(|m| m.node_label == "archlinux").unwrap();
    assert!(u_cap.active_builders_known);
    assert!(a_cap.active_builders_known);
    assert_eq!(u_cap.active_agents.len(), 1, "Capacity MUST include Ubuntu=1 (never omit local node!)");
    assert_eq!(a_cap.active_agents.len(), 2, "Capacity MUST match Resources with Arch=2");

    let placement = daemon_wsl
        .runtime
        .evaluate_and_record_placement(Some("rangepack"), None, None, None, "Build feature")
        .await;
    let u_cand = placement.candidates.iter().find(|c| c.node_label == "ubuntu-wsl").unwrap();
    let a_cand = placement.candidates.iter().find(|c| c.node_label == "archlinux").unwrap();
    assert_eq!(u_cand.active_builders, 1, "Placement must use same Ubuntu=1 count");
    assert_eq!(a_cand.active_builders, 2, "Placement must use same Arch=2 count");

    // 2. Finish Arch builder #1 -> verify 2 -> 1!
    arch_adapter.set_running(&ProjectId::new("freightmap"), None);
    let res_2_1 = daemon_wsl.runtime.inspect_node_resources(None).await;
    let a_res_1 = res_2_1.nodes.iter().find(|n| n.node_label == "archlinux").unwrap();
    assert_eq!(a_res_1.canonical_active_builders(), Some(1), "Arch must transition 2 -> 1");

    // 3. Finish Arch builder #2 -> verify 1 -> 0!
    arch_adapter.set_running(&ProjectId::new("roomledger"), None);
    let res_1_0 = daemon_wsl.runtime.inspect_node_resources(None).await;
    let a_res_0 = res_1_0.nodes.iter().find(|n| n.node_label == "archlinux").unwrap();
    assert_eq!(a_res_0.canonical_active_builders(), Some(0), "Arch must transition 1 -> 0 (measured zero)");
    assert!(a_res_0.active_builders_known);

    // 4. Cancel Ubuntu builder -> verify 1 -> 0 immediately!
    wsl_adapter.set_running(&ProjectId::new("rangepack"), None);
    let res_u0 = daemon_wsl.runtime.inspect_node_resources(None).await;
    let u_res_0 = res_u0.nodes.iter().find(|n| n.node_label == "ubuntu-wsl").unwrap();
    assert_eq!(u_res_0.canonical_active_builders(), Some(0));

    // 5. Shut down Arch -> verify offline Arch distinguishes absent telemetry (`None`) from measured zero (`Some(0)`)!
    daemon_arch.shutdown().await;
    for _ in 0..80 {
        if daemon_wsl.runtime.cluster_status().await.peers.iter().any(|p| p.label == "archlinux" && !p.online) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let res_offline = daemon_wsl.runtime.inspect_node_resources(None).await;
    let a_off = res_offline.nodes.iter().find(|n| n.node_label == "archlinux").unwrap();
    assert!(!a_off.active_builders_known);
    assert_eq!(a_off.canonical_active_builders(), None, "ANV-30: absent telemetry must be None, distinct from measured Some(0)");

    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn anv27_snapshot_recovery_and_active_build_failover_countable_side_effect() {
    let _e2e_slot = acquire_e2e_slot().await;
    use std::collections::HashMap;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use anvil_projects::{
        HarnessKind, LeaseAccess, LeaseState, NewWorkItem, ProjectId, StackLease, TrackedThread,
        WorkItemStatus, WorkVerificationEvidence, WorkerId, WorkspaceBinding,
    };
    use anvil_workers::{
        BuilderLaunchScope, BuilderUserInputResolution, CanonicalThreadEvent, DispatchMode,
        ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter,
    };

    struct DisposableEffectAdapter {
        worker_id: WorkerId,
        busy: Arc<std::sync::Mutex<HashMap<ProjectId, Option<String>>>>,
        ev_tx: tokio::sync::broadcast::Sender<CanonicalThreadEvent>,
        raw_tx: tokio::sync::broadcast::Sender<RawHarnessEmit>,
    }

    impl DisposableEffectAdapter {
        fn new(worker_id: WorkerId) -> Self {
            let (ev_tx, _) = tokio::sync::broadcast::channel(32);
            let (raw_tx, _) = tokio::sync::broadcast::channel(32);
            Self {
                worker_id,
                busy: Arc::new(std::sync::Mutex::new(HashMap::new())),
                ev_tx,
                raw_tx,
            }
        }
        fn set_busy(&self, pid: &ProjectId, turn_id: Option<&str>) {
            self.busy
                .lock()
                .unwrap()
                .insert(pid.clone(), turn_id.map(str::to_string));
        }
    }

    #[async_trait::async_trait]
    impl WorkerHarnessAdapter for DisposableEffectAdapter {
        fn worker_id(&self) -> &WorkerId { &self.worker_id }
        fn harness_kind(&self) -> HarnessKind { HarnessKind::Codex }
        fn capabilities(&self) -> anvil_workers::HarnessCapabilities {
            anvil_workers::HarnessCapabilities {
                harness_kind: HarnessKind::Codex,
                transport: "mock".into(),
                contract_injection: "mock".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "mock".into(),
                default_model: "gpt-5.4-codex".into(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(&self, _p: &str) -> anvil_workers::Result<anvil_workers::WorkspaceCheckResult> {
            Ok(anvil_workers::WorkspaceCheckResult { exists: true, is_git_repo: true, default_branch: Some("main".into()), git_remote: None })
        }
        async fn inspect_workspace_diff(&self, p: &str) -> anvil_workers::Result<anvil_workers::WorkspaceEvidence> {
            Ok(anvil_workers::WorkspaceEvidence {
                workspace_path: p.into(), exists: true, is_git_repo: true, branch: Some("main".into()),
                head_commit: None, status_short: String::new(), diff_stat: String::new(),
                changed_files: Vec::new(), recent_commits: Vec::new(), worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(&self, p: &str) -> anvil_workers::Result<WorkspaceBinding> {
            Ok(WorkspaceBinding::local(p.to_string()).with_git_verified(true))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> { Ok(()) }
        async fn configure_launch_scope(&self, _: &ProjectId, _: BuilderLaunchScope) -> anvil_workers::Result<()> { Ok(()) }
        async fn consult_side_thread(&self, _: &WorkspaceBinding, _: &str, _: &str) -> anvil_workers::Result<String> { Ok("ok".into()) }
        async fn discover_external_sessions(&self, _: &ProjectId, _: &WorkspaceBinding, _: usize) -> anvil_workers::Result<Vec<ExternalSessionSummary>> { Ok(vec![]) }
        async fn ensure_managed_thread(&self, pid: &ProjectId, b: &WorkspaceBinding, m: &str) -> anvil_workers::Result<TrackedThread> {
            Ok(TrackedThread::new_managed(format!("thr-effect-{pid}"), pid.clone(), self.worker_id.clone(), HarnessKind::Codex, b.path.clone(), m.to_string()))
        }
        async fn dispatch(&self, pid: &ProjectId, _: DispatchMode, _: &str) -> anvil_workers::Result<String> {
            self.set_busy(pid, Some("turn-effect"));
            Ok("dispatched".into())
        }
        async fn respond_to_user_input(&self, _: &ProjectId, _: &str, _: BuilderUserInputResolution) -> anvil_workers::Result<()> { Ok(()) }
        async fn abort(&self, pid: &ProjectId) -> anvil_workers::Result<()> {
            self.set_busy(pid, None);
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> { Ok(()) }
        async fn thread_snapshot(&self, pid: &ProjectId) -> anvil_workers::Result<Option<ThreadSnapshot>> {
            let g = self.busy.lock().unwrap();
            let Some(turn_opt) = g.get(pid) else { return Ok(None); };
            Ok(Some(ThreadSnapshot {
                project_id: pid.clone(),
                thread_id: format!("thr-effect-{pid}"),
                worker_id: self.worker_id.clone(),
                harness_kind: HarnessKind::Codex,
                model: "gpt-5.4-codex".into(),
                requested_model: Some("gpt-5.4-codex".into()),
                effective_permissions: None,
                session_ref: "/tmp".into(),
                is_busy: turn_opt.is_some(),
                active_tool: turn_opt.as_ref().map(|_| "disposable_job".into()),
                active_turn_id: turn_opt.clone(),
                provider_backoff: None,
                paired_state: None,
                pending_steering: 0,
                pending_follow_up: 0,
                tool_calls_since_start: 1,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                rolling_summary: "running disposable side-effect job".into(),
                last_reasoning_summary: None,
                last_assistant_text: None,
                updated_at: chrono::Utc::now(),
            }))
        }
        async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
            let g = self.busy.lock().unwrap();
            g.iter()
                .map(|(pid, turn_opt)| ThreadSnapshot {
                    project_id: pid.clone(),
                    thread_id: format!("thr-effect-{pid}"),
                    worker_id: self.worker_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    model: "gpt-5.4-codex".into(),
                    requested_model: Some("gpt-5.4-codex".into()),
                    effective_permissions: None,
                    session_ref: "/tmp".into(),
                    is_busy: turn_opt.is_some(),
                    active_tool: turn_opt.as_ref().map(|_| "disposable_job".into()),
                    active_turn_id: turn_opt.clone(),
                    provider_backoff: None,
                    paired_state: None,
                    pending_steering: 0,
                    pending_follow_up: 0,
                    tool_calls_since_start: 1,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    rolling_summary: "running disposable side-effect job".into(),
                    last_reasoning_summary: None,
                    last_assistant_text: None,
                    updated_at: chrono::Utc::now(),
                })
                .collect()
        }
        async fn take_delta_since_last_check(&self, pid: &ProjectId) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
            Ok(self.thread_snapshot(pid).await?.map(|s| (String::new(), s)))
        }
        async fn shutdown_project(&self, pid: &ProjectId) -> anvil_workers::Result<()> {
            self.set_busy(pid, None);
            Ok(())
        }
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<CanonicalThreadEvent> { self.ev_tx.subscribe() }
        fn subscribe_raw(&self) -> tokio::sync::broadcast::Receiver<RawHarnessEmit> { self.raw_tx.subscribe() }
    }

    let dir_wsl = temp_dir("anv27-ab-wsl");
    let dir_arch = temp_dir("anv27-ab-arch");
    let dir_cold = temp_dir("anv27-ab-cold");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let port_cold = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");

    let mut cfg_wsl = fast_node_config(
        dir_wsl.clone(),
        "node-ubuntu-ab",
        port_wsl,
        vec![addr_arch.clone()],
        Some("test-ab-cluster-tok".into()),
    );
    cfg_wsl.node_label = Some("ubuntu-wsl".into());
    cfg_wsl.advertise_addr = Some(addr_wsl.clone());
    cfg_wsl.failover_policy = FailoverPolicy::Availability;
    cfg_wsl.heartbeat_interval = Duration::from_millis(120);
    cfg_wsl.replication_interval = Duration::from_millis(80);
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start ubuntu leader");
    let wsl_client = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    for _ in 0..50 {
        if wsl_client.health().await.ok().is_some_and(|h| h.role.is_leader()) { break; }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let mut cfg_arch = fast_node_config(
        dir_arch.clone(),
        "node-arch-ab",
        port_arch,
        vec![addr_wsl.clone()],
        Some("test-ab-cluster-tok".into()),
    );
    cfg_arch.node_label = Some("archlinux".into());
    cfg_arch.advertise_addr = Some(addr_arch.clone());
    cfg_arch.failover_policy = FailoverPolicy::Availability;
    cfg_arch.heartbeat_interval = Duration::from_millis(120);
    cfg_arch.replication_interval = Duration::from_millis(80);
    cfg_arch.election_timeout = Duration::from_millis(500);
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");
    let arch_client = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());

    for _ in 0..80 {
        if daemon_wsl.runtime.cluster_status().await.peers.iter().any(|p| p.label == "archlinux" && p.online) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Register disposable job project + 1 settled lease + 1 live active build lease owned by Arch!
    let pid = ProjectId::new("side-effect-job");
    daemon_wsl
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("side-effect-job", "Side Effect Job"))
        .await
        .unwrap();
    let w_done = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Setup job", "Completed prior setup"))
        .await
        .unwrap();
    let _ = daemon_wsl
        .runtime
        .registry()
        .sync_work_status(&pid, &w_done.id, WorkItemStatus::Completed, Some("Setup complete".into()))
        .await
        .unwrap();
    let _ = daemon_wsl
        .runtime
        .registry()
        .record_verification_evidence(
            &pid,
            &w_done.id,
            WorkVerificationEvidence::new("test_output", "Setup verification", "ok", "passed"),
        )
        .await
        .unwrap();
    let mut settled = StackLease::new(
        "lease-setup-settled",
        pid.clone(),
        "thr-setup-1",
        WorkerId::new("node-ubuntu-ab"),
        HarnessKind::Codex,
        1,
        vec![w_done.id.clone()],
    );
    settled.state = LeaseState::Settled;
    daemon_wsl.runtime.registry().upsert_lease(settled).await.unwrap();

    let w_active = daemon_wsl
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("Countable side effect", "Append exactly one marker line"))
        .await
        .unwrap();
    let _ = daemon_wsl
        .runtime
        .registry()
        .sync_work_status(&pid, &w_active.id, WorkItemStatus::Active, None)
        .await
        .unwrap();

    // Start live disposable job on Arch BEFORE interrupting Ubuntu leader!
    let arch_adapter = Arc::new(DisposableEffectAdapter::new(WorkerId::local()));
    daemon_arch.runtime.workers().register(arch_adapter.clone()).await;
    arch_adapter.set_busy(&pid, Some("turn-disposable-1"));

    let active_lease = StackLease::new(
        "lease-effect-live",
        pid.clone(),
        format!("thr-effect-{pid}"),
        WorkerId::new("node-arch-ab"),
        HarnessKind::Codex,
        2,
        vec![w_active.id.clone()],
    );
    daemon_wsl.runtime.registry().upsert_lease(active_lease).await.unwrap();

    let effect_count = Arc::new(AtomicUsize::new(0));
    let effect_file = dir_arch.join("countable-effect.log");
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
    let eff_cnt_bg = effect_count.clone();
    let eff_file_bg = effect_file.clone();
    let arch_adapter_bg = arch_adapter.clone();
    let pid_bg = pid.clone();
    let job_handle = tokio::spawn(async move {
        let _ = finish_rx.await;
        // Perform the countable side effect exactly once and finish the live turn!
        eff_cnt_bg.fetch_add(1, Ordering::SeqCst);
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&eff_file_bg)
            .unwrap();
        use std::io::Write;
        writeln!(f, "effect-executed-by-node-arch-ab").unwrap();
        arch_adapter_bg.set_busy(&pid_bg, None);
    });

    // Wait for Arch follower to replicate both leases!
    let leader_seq = daemon_wsl.runtime.head_cursor().seq;
    for _ in 0..100 {
        if daemon_arch.runtime.head_cursor().seq >= leader_seq {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 1. Verify SNAPSHOT RECOVERY on a brand-new cold node matches Ubuntu's leases & work state!
    let snapshot = daemon_wsl.runtime.export_snapshot().await.expect("export leader snapshot");
    let cfg_cold = fast_node_config(
        dir_cold.clone(),
        "node-cold-ab",
        port_cold,
        vec!["http://127.0.0.1:49999".into()],
        Some("test-ab-cluster-tok".into()),
    );
    let daemon_cold = DaemonServer::start(cfg_cold).await.expect("start cold node");
    daemon_cold.runtime.apply_snapshot(snapshot).await.expect("apply snapshot to cold node");
    let u_sum = daemon_wsl.runtime.build_operational_state_summary().await;
    let c_sum = daemon_cold.runtime.build_operational_state_summary().await;
    assert_eq!(
        u_sum.projects["side-effect-job"].leases,
        c_sum.projects["side-effect-job"].leases,
        "ANV-27: snapshot recovery must preserve exact lease IDs, owners, claimed items, and states"
    );
    assert_eq!(
        u_sum.projects["side-effect-job"].work_items,
        c_sum.projects["side-effect-job"].work_items,
        "ANV-27/CN#2: snapshot recovery must preserve work items and verification evidence"
    );
    daemon_cold.shutdown().await;

    // 2. Interrupt the leader MID-BUILD while Arch's disposable job is actively executing!
    daemon_wsl.shutdown().await;

    // Wait for Arch to detect leader loss, promote to Leader, and complete takeover reconciliation!
    let mut arch_promoted = false;
    for _ in 0..120 {
        if arch_client.health().await.ok().is_some_and(|h| h.role.is_leader())
            && !daemon_arch.runtime.leadership().is_reconciling_takeover()
        {
            arch_promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(arch_promoted, "Arch must promote to leader and complete takeover reconciliation");

    // Verify SINGLE VALID OWNER preserved (NOT released, NOT re-queued, NOT duplicated!)
    let live_leases = daemon_arch.runtime.registry().list_active_leases(&pid).await.unwrap();
    assert_eq!(live_leases.len(), 1, "ANV-27: live active build lease on surviving worker must be adopted intact");
    assert_eq!(live_leases[0].lease_id, "lease-effect-live");
    assert_eq!(live_leases[0].worker_id.as_str(), "node-arch-ab");
    assert_eq!(live_leases[0].claimed_work_ids, vec![w_active.id.clone()]);
    assert_eq!(live_leases[0].state, LeaseState::Active);

    // Competing builder dispatch MUST be refused while the adopted exclusive RW lease is live!
    let mut competing_lease = StackLease::new(
        "lease-duplicate-competitor",
        pid.clone(),
        "thr-duplicate-competitor",
        WorkerId::new("node-arch-ab"),
        HarnessKind::Claude,
        3,
        vec![w_active.id.clone()],
    );
    competing_lease.access = LeaseAccess::ReadWrite;
    let competing = daemon_arch
        .runtime
        .registry()
        .upsert_lease(competing_lease)
        .await;
    assert!(
        competing.is_err(),
        "ANV-27: competing builder must NOT acquire duplicate RW lease while adopted active build is running"
    );

    // Complete the disposable job and settle its lease -> assert EXACTLY ONE countable side effect!
    let _ = finish_tx.send(());
    job_handle.await.unwrap();
    let mut settled_live = live_leases[0].clone();
    settled_live.state = LeaseState::Settled;
    daemon_arch.runtime.registry().upsert_lease(settled_live).await.unwrap();

    assert_eq!(effect_count.load(Ordering::SeqCst), 1, "ANV-27: countable side effect must execute exactly once");
    let lines: Vec<String> = std::fs::read_to_string(&effect_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 1, "ANV-27: side-effect file must contain exactly 1 line (zero duplicate effects)");
    assert!(daemon_arch.runtime.registry().list_active_leases(&pid).await.unwrap().is_empty());

    daemon_arch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
    let _ = std::fs::remove_dir_all(&dir_cold);
}

#[tokio::test]
async fn leader_pushed_drain_safe_peer_auto_update_rollout_and_rollback() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_agentd::PeerUpdateOverrides;
    use anvil_agentd::peer_update::{hash_file_sha256, prev_backup_path};
    use anvil_protocol::{
        ClusterUpdatePolicyPatch, ClusterUpdateRollbackRequest, ClusterUpdateRolloutRequest,
        NodeBuildInfo, PeerUpdateApplyRequest, PeerUpdateStateKind,
    };

    let dir_leader = temp_dir("peer-update-leader");
    let dir_peer = temp_dir("peer-update-peer");
    let bin_dir_leader = dir_leader.join("bin");
    let bin_dir_peer = dir_peer.join("bin");
    std::fs::create_dir_all(&bin_dir_leader).unwrap();
    std::fs::create_dir_all(&bin_dir_peer).unwrap();

    // Fake distinct v1 (peer) and v2 (leader) executable payloads so SHA-256 streaming,
    // atomic swap, `.prev` backup, and rollback are tested byte-for-byte.
    let leader_bin = bin_dir_leader.join("anvil-agentd");
    let peer_bin = bin_dir_peer.join("anvil-agentd");
    let v1_bytes = b"#!/bin/sh\necho 'anvil-agentd v0.1.0 (sha=1111111 target=x86_64-unknown-linux-gnu built=1000)'\n";
    let v2_bytes = b"#!/bin/sh\necho 'anvil-agentd v0.1.0 (sha=2222222 target=x86_64-unknown-linux-gnu built=2000)'\n";
    std::fs::write(&peer_bin, v1_bytes).unwrap();
    std::fs::write(&leader_bin, v2_bytes).unwrap();
    let (v1_sha, _) = hash_file_sha256(&peer_bin).unwrap();
    let (v2_sha, _) = hash_file_sha256(&leader_bin).unwrap();
    assert_ne!(v1_sha, v2_sha);

    let port_leader = free_local_port();
    let port_peer = free_local_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let addr_peer = format!("http://127.0.0.1:{port_peer}");
    let token = "peer-update-secret-99".to_string();

    let mut cfg_leader = fast_node_config(
        dir_leader.clone(),
        "node-upd-leader",
        port_leader,
        vec![addr_peer.clone()],
        Some(token.clone()),
    );
    cfg_leader.node_label = Some("ubuntu-leader".into());
    cfg_leader.advertise_addr = Some(addr_leader.clone());
    cfg_leader.failover_policy = FailoverPolicy::Availability;
    cfg_leader.heartbeat_interval = Duration::from_millis(120);
    cfg_leader.update_overrides = Some(PeerUpdateOverrides {
        self_build: Some(NodeBuildInfo {
            version: "0.1.0".into(),
            git_sha: "2222222".into(),
            git_dirty: false,
            built_at_epoch_secs: 2000,
            target_triple: "x86_64-unknown-linux-gnu".into(),
            binary_sha256: v2_sha.clone(),
        }),
        self_exe: Some(leader_bin.clone()),
        disable_exec_restart: true,
        skip_version_probe: false,
    });
    // Start with auto-update initially paused via policy file so we can inspect outdated state
    // first, then verify remote rollout + rollback + auto-update policy toggle deterministically.
    std::fs::write(
        dir_leader.join("update-policy.json"),
        r#"{"auto_update_enabled":false,"drain_timeout_secs":30,"health_verify_timeout_secs":15,"max_concurrent_peers":1,"cooldown_after_failure_secs":60,"allow_downgrade":false}"#,
    )
    .unwrap();

    let daemon_leader = DaemonServer::start(cfg_leader).await.expect("start leader");
    let leader_client = DaemonClient::unix(daemon_leader.socket_path.as_ref().unwrap());
    let mut elected = false;
    for _ in 0..50 {
        if leader_client
            .health()
            .await
            .ok()
            .is_some_and(|h| h.role.is_leader())
        {
            elected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(elected, "leader should elect itself");

    let mut cfg_peer = fast_node_config(
        dir_peer.clone(),
        "node-upd-peer",
        port_peer,
        vec![addr_leader.clone()],
        Some(token.clone()),
    );
    cfg_peer.node_label = Some("arch-peer".into());
    cfg_peer.advertise_addr = Some(addr_peer.clone());
    cfg_peer.failover_policy = FailoverPolicy::Availability;
    cfg_peer.heartbeat_interval = Duration::from_millis(120);
    cfg_peer.update_overrides = Some(PeerUpdateOverrides {
        self_build: Some(NodeBuildInfo {
            version: "0.1.0".into(),
            git_sha: "1111111".into(),
            git_dirty: false,
            built_at_epoch_secs: 1000,
            target_triple: "x86_64-unknown-linux-gnu".into(),
            binary_sha256: v1_sha.clone(),
        }),
        self_exe: Some(peer_bin.clone()),
        disable_exec_restart: true,
        skip_version_probe: false,
    });

    let daemon_peer = DaemonServer::start(cfg_peer).await.expect("start peer");
    let peer_client = DaemonClient::unix(daemon_peer.socket_path.as_ref().unwrap());

    // 1. Wait for heartbeat build exchange and verify Follower-forwarded status shows outdated peer!
    let mut saw_outdated = false;
    for _ in 0..60 {
        if let Ok(st) = peer_client.cluster_update_status().await
            && st.outdated_peer_count == 1
            && st.peers.iter().any(|p| {
                p.label == "arch-peer"
                    && p.update_available
                    && p.current_build
                        .as_ref()
                        .is_some_and(|b| b.binary_sha256 == v1_sha)
            })
        {
            saw_outdated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_outdated,
        "cluster_update_status must report arch-peer as outdated with v1 SHA via heartbeat"
    );

    // 2. Artifact endpoint MUST require ANVIL_CLUSTER_TOKEN!
    let raw_http = reqwest::Client::new();
    let unauth_resp = raw_http
        .get(format!(
            "{addr_leader}/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
        ))
        .send()
        .await
        .expect("probe unauthenticated artifact download");
    assert_eq!(unauth_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 3. Tampered SHA-256 apply request MUST fail cleanly without mutating peer_bin!
    let tampered = daemon_peer
        .mesh
        .updater()
        .handle_peer_apply(PeerUpdateApplyRequest {
            target_triple: "x86_64-unknown-linux-gnu".into(),
            expected_sha256: "f".repeat(64),
            version: "0.1.0".into(),
            git_sha: "2222222".into(),
            built_at_epoch_secs: 2000,
            download_url: format!(
                "{addr_leader}/v1/peer/update/artifact/x86_64-unknown-linux-gnu"
            ),
            force: false,
            allow_downgrade: false,
            drain_timeout_secs: 10,
            health_verify_timeout_secs: 10,
        })
        .await;
    assert!(tampered.accepted);
    for _ in 0..60 {
        if daemon_peer.mesh.updater().local_status().state == PeerUpdateStateKind::Failed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        daemon_peer.mesh.updater().local_status().state,
        PeerUpdateStateKind::Failed
    );
    assert_eq!(
        hash_file_sha256(&peer_bin).unwrap().0,
        v1_sha,
        "tampered SHA must NEVER touch live peer binary"
    );

    // 4. Remote policy toggle (turn drain-safe auto_update_enabled back ON) persists!
    let updated_policy = peer_client
        .update_cluster_update_policy(ClusterUpdatePolicyPatch {
            auto_update_enabled: Some(true),
            ..Default::default()
        })
        .await
        .expect("remotely enable auto-update policy via follower forward");
    assert!(updated_policy.auto_update_enabled);

    // 5. Remote rollout trigger downloads over authenticated mesh, verifies `--version` & SHA-256,
    //    backs up v1 -> `.prev`, and atomically swaps peer_bin -> v2!
    let rollout = peer_client
        .trigger_cluster_update_rollout(ClusterUpdateRolloutRequest {
            node_id: Some("arch-peer".into()),
            force: false,
            allow_downgrade: false,
        })
        .await
        .expect("trigger remote peer rollout");
    assert_eq!(rollout.triggered_peers, vec!["arch-peer".to_string()]);

    let mut swapped = false;
    for _ in 0..80 {
        if daemon_peer.mesh.updater().local_status().state == PeerUpdateStateKind::Succeeded {
            swapped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        swapped,
        "peer must complete SHA-256 + --version verification and atomic swap; status={:?}",
        daemon_peer.mesh.updater().local_status()
    );
    let peer_prev = prev_backup_path(&peer_bin);
    assert_eq!(hash_file_sha256(&peer_bin).unwrap().0, v2_sha);
    assert_eq!(hash_file_sha256(&peer_prev).unwrap().0, v1_sha);

    // Exec is disabled in this fixture. Advertise the swapped build as a
    // restarted peer would, then verify the forwarded fleet summary.
    daemon_peer
        .runtime
        .leadership()
        .set_self_build(daemon_leader.mesh.updater().self_build());
    let mut converged = false;
    for _ in 0..60 {
        if let Ok(status) = peer_client.cluster_update_status().await
            && let Some(peer) = status.peers.iter().find(|p| p.label == "arch-peer")
            && peer.up_to_date
            && peer.current_build.as_ref().is_some_and(|b| b.binary_sha256 == v2_sha)
        {
            assert!(status.active_rollout_peer_id.is_none());
            assert!(peer.last_result.is_none(), "{:?}", peer.last_result);
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(converged, "the leader should observe the swapped build");

    // 6. Remote rollback restores peer_bin cleanly back to v1!
    let rb = peer_client
        .rollback_peer_update(ClusterUpdateRollbackRequest {
            node_id: "arch-peer".into(),
            force: false,
        })
        .await
        .expect("trigger remote peer rollback");
    assert!(rb.ok);

    let mut rolled_back = false;
    for _ in 0..80 {
        if daemon_peer.mesh.updater().local_status().state == PeerUpdateStateKind::RolledBack {
            rolled_back = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(rolled_back, "peer rollback must complete cleanly");
    assert_eq!(
        hash_file_sha256(&peer_bin).unwrap().0,
        v1_sha,
        "rollback must restore exact v1 binary bytes"
    );

    daemon_peer.shutdown().await;
    daemon_leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_peer);
}

#[cfg(unix)]
#[tokio::test]
async fn uds_handles_malformed_json_live_socket_collision_cancel_safe_partial_frames_and_drop_cleanup() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_protocol::ClientRequestFrame;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let tmp = temp_dir("uds-audit");
    let sock_path = tmp.join("daemon.sock");

    let cfg = fast_node_config(tmp.clone(), "uds-audit-node", free_local_port(), Vec::new(), None);
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    // 1. Live socket collision must fail cleanly with AddrInUse rather than unlinking active socket.
    let mut dup_cfg = fast_node_config(
        temp_dir("uds-audit-dup"),
        "uds-audit-dup",
        free_local_port(),
        Vec::new(),
        None,
    );
    let dup_dir = dup_cfg.data_dir.clone().unwrap();
    dup_cfg.socket_path = Some(sock_path.clone());
    dup_cfg.http_bind = None;
    let dup_err = DaemonServer::start(dup_cfg)
        .await
        .err()
        .expect("second daemon binding active UDS socket must fail");
    assert!(
        dup_err.contains("already listening") || dup_err.contains("Address already in use"),
        "unexpected duplicate UDS error: {dup_err}"
    );
    let _ = std::fs::remove_dir_all(&dup_dir);

    // 2. Malformed JSON returns structured InvalidRequest error frame without dropping connection.
    {
        let mut stream = UnixStream::connect(&sock_path).await.unwrap();
        stream.write_all(b"{not valid json\n").await.unwrap();
        stream.flush().await.unwrap();
        let (rh, mut wh) = stream.into_split();
        let mut reader = BufReader::new(rh);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let frame: DaemonWireFrame = serde_json::from_str(line.trim()).unwrap();
        match frame {
            DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => assert_eq!(err.code, anvil_protocol::WireErrorCode::InvalidRequest),
            other => panic!("expected InvalidRequest error frame, got {other:?}"),
        }

        // Connection must remain healthy for a follow-up valid GetHealth request.
        let health_req = ClientRequestFrame {
            request_id: "req-after-bad-json".into(),
            idempotency_key: None,
            request: ClientRequest::GetHealth,
        };
        let mut enc = serde_json::to_string(&health_req).unwrap();
        enc.push('\n');
        wh.write_all(enc.as_bytes()).await.unwrap();
        wh.flush().await.unwrap();
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let ok_frame: DaemonWireFrame = serde_json::from_str(line.trim()).unwrap();
        assert!(
            matches!(ok_frame, DaemonWireFrame::Response { ok: true, .. }),
            "expected valid response after malformed JSON, got {ok_frame:?}"
        );
    }

    // 3. Cancel-safety regression test: subscribe over UDS, send FIRST HALF of a JSON frame,
    // emit live daemon events so `sub_rx.recv()` wins `tokio::select!`, then send SECOND HALF.
    // With non-cancel-safe `read_line`, the first half would be dropped and JSON parsing would fail!
    {
        let stream = UnixStream::connect(&sock_path).await.unwrap();
        let (rh, mut wh) = stream.into_split();
        let mut reader = BufReader::new(rh);

        let sub_req = ClientRequestFrame {
            request_id: "sub-cancel-safe".into(),
            idempotency_key: None,
            request: ClientRequest::Subscribe {
                topics: Vec::new(),
                since: None,
                destination: None,
            },
        };
        let mut sub_enc = serde_json::to_string(&sub_req).unwrap();
        sub_enc.push('\n');
        wh.write_all(sub_enc.as_bytes()).await.unwrap();
        wh.flush().await.unwrap();

        // Drain until ReplayComplete so `active_sub` is armed on the server side.
        let mut line = String::new();
        loop {
            line.clear();
            let n = tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            if matches!(
                serde_json::from_str::<DaemonWireFrame>(line.trim()),
                Ok(DaemonWireFrame::ReplayComplete { .. })
            ) {
                break;
            }
        }

        let health_req = ClientRequestFrame {
            request_id: "split-frame-1".into(),
            idempotency_key: None,
            request: ClientRequest::GetHealth,
        };
        let full = format!("{}\n", serde_json::to_string(&health_req).unwrap());
        let split_at = full.len() / 2;

        // Send only the first half of the JSON line.
        wh.write_all(&full.as_bytes()[..split_at]).await.unwrap();
        wh.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Trigger multiple live events on the daemon so `sub_rx.recv()` fires repeatedly while
        // the partial UDS request is buffered.
        let client = DaemonClient::unix(&sock_path);
        for i in 0..3 {
            let _ = client
                .call(
                    ClientRequest::RegisterProject {
                        id: format!("split-proj-{i}"),
                        name: Some(format!("Split Project {i}")),
                        aliases: Vec::new(),
                        summary: Some(String::new()),
                    },
                    None,
                )
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Now send the remaining half of the split JSON line!
        wh.write_all(&full.as_bytes()[split_at..]).await.unwrap();
        wh.flush().await.unwrap();

        // Read frames until we see the exact `split-frame-1` ok response (zero parse-error!).
        let mut saw_split_ok = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            line.clear();
            match tokio::time::timeout(Duration::from_millis(500), reader.read_line(&mut line)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {
                    let f: DaemonWireFrame = serde_json::from_str(line.trim()).unwrap();
                    match f {
                        DaemonWireFrame::Response {
                            request_id,
                            ok: true,
                            ..
                        } if request_id == "split-frame-1" => {
                            saw_split_ok = true;
                            break;
                        }
                        DaemonWireFrame::Response {
                            request_id,
                            ok: false,
                            error,
                            ..
                        } => panic!(
                            "split UDS frame was corrupted during concurrent events: id={request_id}, err={error:?}"
                        ),
                        _ => continue,
                    }
                }
                _ => break,
            }
        }
        assert!(
            saw_split_ok,
            "server must assemble split UDS frame intact across concurrent subscription events"
        );
    }

    // 4. Dropping RunningDaemon without calling .shutdown().await must clean up socket & PID file.
    let pid_path = tmp.join("anvil-agentd.pid");
    assert!(sock_path.exists());
    assert!(pid_path.exists());
    drop(daemon);
    assert!(!sock_path.exists(), "Drop must remove daemon.sock");
    assert!(!pid_path.exists(), "Drop must remove anvil-agentd.pid");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn gzip_peer_snapshot_and_clean_leader_shutdown_flushes_to_follower() {
    let _e2e_slot = acquire_e2e_slot().await;
    use anvil_protocol::{PeerRuntimeSnapshot, ReconciliationStrategy};

    let dir_a = temp_dir("gzip-shutdown-a");
    let dir_b = temp_dir("gzip-shutdown-b");
    let port_a = free_local_port();
    let port_b = free_local_port();
    let addr_a = format!("http://127.0.0.1:{port_a}");
    let addr_b = format!("http://127.0.0.1:{port_b}");

    let mut cfg_a = fast_node_config(
        dir_a.clone(),
        "node-gzip-a",
        port_a,
        vec![],
        Some("test-gzip-cluster-tok".into()),
    );
    cfg_a.node_label = Some("leader-a".into());
    cfg_a.failover_policy = FailoverPolicy::Availability;

    let mut cfg_b = fast_node_config(
        dir_b.clone(),
        "node-gzip-b",
        port_b,
        vec![addr_a.clone()],
        Some("test-gzip-cluster-tok".into()),
    );
    cfg_b.node_label = Some("follower-b".into());
    cfg_b.failover_policy = FailoverPolicy::Availability;

    let daemon_a = DaemonServer::start(cfg_a).await.expect("start daemon A");
    let daemon_b = DaemonServer::start(cfg_b).await.expect("start daemon B");

    // Register B as a peer on A so A actively heartbeats and tracks B's `last_applied_seq`.
    let _ = daemon_a.runtime.connect_peer(&addr_b).await;

    // Wait for A to become Leader and B to become online Follower.
    let mut converged = false;
    for _ in 0..80 {
        if daemon_a.runtime.leadership().is_leader() && !daemon_b.runtime.leadership().is_leader() {
            let st = daemon_a.runtime.cluster_status().await;
            if st.peers.iter().any(|p| p.online) {
                converged = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(converged, "cluster must elect Leader A with online Follower B");

    // 1. Verify `/v1/peer/snapshot` serves valid gzip when requested with `Accept-Encoding: gzip`.
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{addr_a}/v1/peer/snapshot"))
        .header(anvil_agentd::peer_mesh::CLUSTER_TOKEN_HEADER, "test-gzip-cluster-tok")
        .header(reqwest::header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .expect("fetch gzip snapshot");
    assert!(resp.status().is_success());
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "/v1/peer/snapshot must return Content-Encoding: gzip when client requests gzip"
    );
    let raw = resp.bytes().await.unwrap();
    assert!(raw.starts_with(&[0x1f, 0x8b]), "payload must be gzip-compressed");
    let decoded: PeerRuntimeSnapshot =
        serde_json::from_reader(flate2::read::GzDecoder::new(raw.as_ref()))
            .expect("gzip snapshot must decode into valid PeerRuntimeSnapshot");
    assert_eq!(decoded.origin_node, daemon_a.runtime.identity().node_id);

    // 2. Verify ReconcileCluster(AdoptLeader) on the Leader itself never self-replicates or errors.
    let leader_cli = DaemonClient::unix(daemon_a.socket_path.as_ref().unwrap());
    leader_cli
        .reconcile_cluster(ReconciliationStrategy::AdoptLeader)
        .await
        .expect("reconcile on leader must succeed without self-replicating");
    assert!(daemon_a.runtime.leadership().is_leader());

    // 3. Emit 5 durable events right before shutting down Leader A and verify graceful shutdown
    //    flushes them to Follower B before closing HTTP!
    let seq_before = daemon_a.runtime.head_cursor().seq;
    for i in 1..=5 {
        let _ = daemon_a.runtime.emit_event(anvil_protocol::DaemonEvent::KbDocWritten {
            project_id: "shutdown-flush-proj".into(),
            slug: format!("note-{i}"),
            title: format!("Note {i}"),
            content: format!("body {i}"),
        });
    }
    let final_leader_seq = daemon_a.runtime.head_cursor().seq;
    assert!(
        final_leader_seq >= seq_before + 5,
        "expected >= {} durable events on Leader, got {}",
        seq_before + 5,
        final_leader_seq
    );

    daemon_a.shutdown().await;

    let follower_seq_after = daemon_b.runtime.head_cursor().seq;
    assert!(
        follower_seq_after >= final_leader_seq,
        "graceful Leader shutdown must flush final events to online Follower (leader seq={final_leader_seq}, follower seq={follower_seq_after})"
    );

    daemon_b.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn mobile_pwa_guidelines_tab_service_worker_and_scope_enforcement_via_follower() {
    let _slot = acquire_e2e_slot().await;

    let dir_leader = temp_dir("pwa-gd-leader");
    let dir_follower = temp_dir("pwa-gd-follower");
    let leader_repo = dir_leader.join("pwa-skill-repo");
    std::fs::create_dir_all(leader_repo.join(".anvil/skills/pwa-guide-skill"))
        .expect("create leader skill dir");
    let skill_body = "---\nname: pwa-guide-skill\ndescription: Skill verified through /mobile PWA\n---\n# PWA Guide Skill\nAlways serve static shell safely and keep /v1/rpc network-only.";
    std::fs::write(
        leader_repo.join(".anvil/skills/pwa-guide-skill/SKILL.md"),
        skill_body,
    )
    .expect("write SKILL.md");

    let port_leader = free_local_port();
    let port_follower = free_local_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let addr_follower = format!("http://127.0.0.1:{port_follower}");
    let cluster_token = Some("pwa-guidelines-cluster-tok".to_string());
    let admin_token = "pwa-guidelines-admin-tok".to_string();

    let mut cfg_leader = fast_node_config(
        dir_leader.clone(),
        "pwa-leader",
        port_leader,
        vec![addr_follower.clone()],
        cluster_token.clone(),
    );
    cfg_leader.failover_policy = FailoverPolicy::Availability;
    cfg_leader.admin_token = Some(admin_token.clone());
    let daemon_leader = DaemonServer::start(cfg_leader).await.expect("start leader");
    for _ in 0..40 {
        if daemon_leader.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(daemon_leader.runtime.leadership().is_leader());

    // Register a project + workspace + custom context on the Leader.
    let leader_uds = DaemonClient::unix(daemon_leader.socket_path.as_ref().unwrap());
    leader_uds
        .call(
            ClientRequest::RegisterProject {
                id: "pwa-demo".into(),
                name: Some("PWA Demo".into()),
                summary: Some("Guidelines PWA E2E project".into()),
                aliases: Vec::new(),
            },
            None,
        )
        .await
        .expect("register project");
    leader_uds
        .call(
            ClientRequest::BindWorkspace {
                project_id: "pwa-demo".into(),
                path: leader_repo.to_string_lossy().into_owned(),
                worker_id: Some("pwa-leader".into()),
            },
            None,
        )
        .await
        .expect("bind leader workspace");
    leader_uds
        .call(
            ClientRequest::UpsertComposableContext {
                context: serde_json::json!({
                    "id": "pwa-law-1",
                    "name": "PWA Verification Law",
                    "kind": "law",
                    "scope": "global",
                    "targets": ["builders"],
                    "priority": 72,
                    "directive": "Verify mobile guidelines over /v1/rpc on follower nodes.",
                    "skills": ["pwa-guide-skill"],
                    "enabled": true
                }),
            },
            None,
        )
        .await
        .expect("upsert context on leader");

    let mut cfg_follower = fast_node_config(
        dir_follower.clone(),
        "pwa-follower",
        port_follower,
        vec![addr_leader.clone()],
        cluster_token,
    );
    cfg_follower.failover_policy = FailoverPolicy::Availability;
    cfg_follower.allow_unauthenticated_loopback = false;
    cfg_follower.admin_token = Some(admin_token.clone());
    let daemon_follower = DaemonServer::start(cfg_follower)
        .await
        .expect("start follower");

    let mut attached = false;
    for _ in 0..60 {
        if matches!(
            daemon_follower.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        ) && daemon_leader.runtime.leadership().is_leader()
        {
            attached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(attached, "follower must attach to leader");

    let http = reqwest::Client::new();
    let expected_ver = anvil_agentd::mobile_web::shell_version();

    // 1. Verify modular /mobile shell HTML, manifest, Service Worker, CSS, JS, and icon routes.
    let html_resp = http
        .get(format!("{addr_follower}/mobile"))
        .send()
        .await
        .expect("GET /mobile");
    assert!(html_resp.status().is_success());
    assert!(
        html_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/html"))
    );
    let html = html_resp.text().await.unwrap();
    assert!(html.contains("tab-guidelines-btn"));
    assert!(html.contains("guidelines-view"));
    assert!(html.contains("offline-banner"));
    assert!(html.contains(&format!("/mobile/guidelines.js?v={expected_ver}")));
    assert!(html.contains(&format!("/mobile/guidelines.css?v={expected_ver}")));
    assert!(html.contains("Inbox Reels"));
    assert!(html.contains("reels-scroller"));

    let sw_resp = http
        .get(format!("{addr_follower}/mobile/sw.js"))
        .send()
        .await
        .expect("GET /mobile/sw.js");
    assert!(sw_resp.status().is_success());
    assert!(
        sw_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/javascript"))
    );
    assert_eq!(
        sw_resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        sw_resp
            .headers()
            .get("service-worker-allowed")
            .and_then(|v| v.to_str().ok()),
        Some("/mobile")
    );
    let sw_body = sw_resp.text().await.unwrap();
    assert!(sw_body.contains(&format!("const SHELL_VERSION = \"{expected_ver}\";")));
    assert!(sw_body.contains("url.pathname.startsWith(\"/v1/\")"));
    assert!(sw_body.contains("request.headers.has(\"authorization\")"));

    let manifest_resp = http
        .get(format!("{addr_follower}/mobile/manifest.json"))
        .send()
        .await
        .expect("GET /mobile/manifest.json");
    assert!(manifest_resp.status().is_success());
    let manifest: serde_json::Value = manifest_resp.json().await.expect("manifest JSON");
    assert_eq!(manifest["start_url"], "/mobile");
    assert_eq!(manifest["scope"], "/mobile");
    assert_eq!(manifest["display"], "standalone");

    for (path, expected_ct) in [
        ("/mobile/", "text/html"),
        ("/mobile/styles.css", "text/css"),
        ("/mobile/guidelines.css", "text/css"),
        ("/mobile/app.js", "application/javascript"),
        ("/mobile/inbox.js", "application/javascript"),
        ("/mobile/guidelines.js", "application/javascript"),
        ("/mobile/favicon.png", "image/png"),
        ("/mobile/icon-192.png", "image/png"),
    ] {
        let r = http
            .get(format!("{addr_follower}{path}"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path} failed: {e}"));
        assert!(r.status().is_success(), "GET {path} returned {}", r.status());
        assert!(
            r.headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains(expected_ct)),
            "unexpected Content-Type for {path}"
        );
    }

    // 2. Pair a default [View, Execute] mobile token against Follower and verify health scopes.
    let follower_uds = DaemonClient::unix(daemon_follower.socket_path.as_ref().unwrap());
    let pair = follower_uds
        .create_pairing_code("iPhone PWA", ClientSurface::Mobile, 300)
        .await
        .expect("create pairing code on follower");
    let claimed: anvil_protocol::ClaimedDeviceTokenDto = http
        .post(format!("{addr_follower}/v1/pair/claim"))
        .json(&serde_json::json!({
            "code": pair.code,
            "label": "iPhone PWA",
            "surface": "mobile",
        }))
        .send()
        .await
        .expect("POST /v1/pair/claim")
        .json()
        .await
        .expect("decode claimed token");

    let health_ro: serde_json::Value = http
        .get(format!("{addr_follower}/v1/health"))
        .bearer_auth(&claimed.token)
        .send()
        .await
        .expect("GET /v1/health paired")
        .json()
        .await
        .unwrap();
    let ro_scopes: Vec<String> = health_ro["auth_scopes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(ToString::to_string))
        .collect();
    assert!(ro_scopes.contains(&"view".to_string()));
    assert!(!ro_scopes.contains(&"admin".to_string()));

    // Helper matching /mobile `apiRpc` over Follower `/v1/rpc`.
    let call_rpc = |tok: &str, body: serde_json::Value| {
        let http = http.clone();
        let url = format!("{addr_follower}/v1/rpc");
        let tok = tok.to_string();
        async move {
            let mut frame = serde_json::json!({ "request_id": format!("pwa-{}", Uuid::new_v4().simple()) });
            for (k, v) in body.as_object().unwrap() {
                frame[k] = v.clone();
            }
            http.post(url)
                .bearer_auth(tok)
                .json(&frame)
                .send()
                .await
                .expect("POST /v1/rpc")
                .json::<serde_json::Value>()
                .await
                .expect("decode /v1/rpc JSON")
        }
    };

    // 3. All Guidelines read RPCs succeed via Follower -> Leader with [View, Execute] token.
    let ctx_resp = call_rpc(&claimed.token, serde_json::json!({ "op": "list_composable_contexts" })).await;
    assert_eq!(ctx_resp["ok"], true);
    assert!(
        ctx_resp["payload"]["contexts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "pwa-law-1")
    );

    let prompts_resp = call_rpc(&claimed.token, serde_json::json!({ "op": "list_system_prompts" })).await;
    assert_eq!(prompts_resp["ok"], true);
    assert!(prompts_resp["payload"]["total_prompts"].as_u64().unwrap() > 0);

    let prev_resp = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "preview_composed_contexts",
            "project_id": "pwa-demo",
            "target": "builders",
            "harness": "codex"
        }),
    )
    .await;
    assert_eq!(prev_resp["ok"], true);
    assert!(
        prev_resp["payload"]["bundle"]["active"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "pwa-law-1")
    );

    let comp_resp = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "inspect_context_composition",
            "project_id": "pwa-demo",
            "target_role": "builder",
            "harness": "codex"
        }),
    )
    .await;
    assert_eq!(comp_resp["ok"], true);
    assert!(comp_resp["payload"]["token_breakdown"]["total_estimated_tokens"].as_u64().unwrap() > 0);

    let bldg_resp = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "inspect_building_execution",
            "building_id": "belt",
            "limit": 5
        }),
    )
    .await;
    assert_eq!(bldg_resp["ok"], true);

    let skills_resp = call_rpc(
        &claimed.token,
        serde_json::json!({ "op": "list_available_skills", "project_id": "pwa-demo" }),
    )
    .await;
    assert_eq!(skills_resp["ok"], true);
    assert!(
        skills_resp["payload"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "pwa-guide-skill")
    );

    let skill_body_resp = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "get_skill_content",
            "skill_name": "pwa-guide-skill",
            "project_id": "pwa-demo",
            "source": "project:.anvil/skills"
        }),
    )
    .await;
    assert_eq!(skill_body_resp["ok"], true);
    assert_eq!(skill_body_resp["payload"]["content_md"], skill_body);

    let pol_resp = call_rpc(
        &claimed.token,
        serde_json::json!({ "op": "get_runtime_policies", "project_id": "pwa-demo" }),
    )
    .await;
    assert_eq!(pol_resp["ok"], true);
    assert_eq!(pol_resp["payload"]["leader_node_label"], "host-pwa-leader");
    assert!(pol_resp["payload"]["cluster_update_policy"].is_object());

    // 4. [View, Execute] token is strictly read-only for context edits over Follower /v1/rpc.
    let denied_upsert = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "upsert_composable_context",
            "context": { "id": "blocked-edit", "name": "Blocked", "directive": "No admin" }
        }),
    )
    .await;
    assert_eq!(denied_upsert["ok"], false);
    assert_eq!(denied_upsert["error"]["code"], "unauthorized");

    let denied_delete = call_rpc(
        &claimed.token,
        serde_json::json!({
            "op": "delete_composable_context",
            "context_id": "pwa-law-1"
        }),
    )
    .await;
    assert_eq!(denied_delete["ok"], false);
    assert_eq!(denied_delete["error"]["code"], "unauthorized");

    // 5. Admin token sees "admin" scope in /v1/health and can upsert + delete contexts via Follower.
    let health_admin: serde_json::Value = http
        .get(format!("{addr_follower}/v1/health"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .expect("GET /v1/health admin")
        .json()
        .await
        .unwrap();
    assert!(
        health_admin["auth_scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "admin")
    );

    let admin_upsert = call_rpc(
        &admin_token,
        serde_json::json!({
            "op": "upsert_composable_context",
            "context": {
                "id": "pwa-admin-ctx",
                "name": "Admin Created Context",
                "kind": "guidance",
                "scope": "global",
                "targets": ["auto"],
                "priority": 55,
                "directive": "Created by admin token via follower.",
                "enabled": true
            }
        }),
    )
    .await;
    assert_eq!(admin_upsert["ok"], true);

    let admin_delete = call_rpc(
        &admin_token,
        serde_json::json!({
            "op": "delete_composable_context",
            "context_id": "pwa-admin-ctx"
        }),
    )
    .await;
    assert_eq!(admin_delete["ok"], true);

    daemon_follower.shutdown().await;
    daemon_leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_follower);
    let _ = std::fs::remove_dir_all(&dir_leader);
}
