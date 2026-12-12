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

#[tokio::test]
async fn uds_message_passing_topic_filtering_and_gapless_cursor_replay() {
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

    // Allow follower replication loop to pull latest events.
    for _ in 0..30 {
        let projs = survivor_daemon.runtime.list_project_overviews().await.unwrap();
        let tl = survivor_daemon
            .runtime
            .store()
            .chat_timeline("local_chat", None, None, 20)
            .unwrap();
        if projs.len() >= 2 && !tl.entries.is_empty() {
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
    let ios_decision = anvil_projects::resolve_node_placement(
        &gctx.nodes,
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
        &gctx.nodes,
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
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch follower");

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

    let mut replicated = false;
    for _ in 0..60 {
        let projs = arch_client.list_projects().await.unwrap_or_default();
        if projs.iter().any(|p| p.project_id == "dns-fallback-app") {
            replicated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(replicated, "follower must replicate registered project via reachable fallback URL");

    // ResetRuntime on Leader must propagate cleanly to Follower (fresh start)!
    let _ = wsl_client
        .call(ClientRequest::ResetRuntime, None)
        .await
        .expect("leader reset_runtime");
    let mut follower_reset = false;
    for _ in 0..60 {
        let projs = arch_client.list_projects().await.unwrap_or_default();
        if projs.is_empty() {
            follower_reset = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(follower_reset, "follower must reset to empty fresh slate after leader ResetRuntime");

    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn ops_code_streams_across_leader_and_peer_with_follower_relay_and_authorizer() {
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
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    // Wait for peering & leader election.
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
    assert!(ready, "cluster must elect wsl leader and connect archlinux follower");

    // Give the follower ops chunk relay WS a moment to connect to the leader.
    tokio::time::sleep(Duration::from_millis(450)).await;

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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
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

    tokio::time::sleep(Duration::from_millis(450)).await;
    let cancel_msg = wsl_client
        .cancel_ops_code(&cancel_exec_id)
        .await
        .expect("cancel ops code rpc");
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
    assert!(daemon_wsl.runtime.leadership().is_leader());
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    // Wait for peering.
    let mut ready = false;
    for _ in 0..80 {
        let cluster = daemon_wsl.runtime.cluster_status().await;
        if cluster
            .peers
            .iter()
            .any(|p| p.label == "archlinux" && p.online)
            && daemon_arch.runtime.leadership().leader_addr().is_some()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(ready, "archlinux peer must connect online");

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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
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
        None,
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
        None,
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
        None,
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
        None,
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
