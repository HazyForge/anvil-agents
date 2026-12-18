use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_mobile_core::{
    AnvilMobileClient, MobileChatActivity, MobileChatObserver, MobileChatSnapshot,
    MobileConnectionPhase, MobileDeliveryState, MobileSenderKind,
};
use anvil_protocol::{
    ChatActivityState, ClientRequest, ClientSurface, DaemonEvent, FailoverPolicy, MeshProviderKind,
};
use uuid::Uuid;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-mobile-e2e-{prefix}-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_local_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn node_config(
    data_dir: PathBuf,
    node_id: &str,
    node_label: &str,
    port: u16,
    peers: Vec<String>,
    cluster_token: String,
    strict_auth: bool,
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
        node_label: Some(node_label.to_string()),
        mesh_provider: MeshProviderKind::Static,
        mesh_tag_or_group: None,
        peers,
        failover_policy: FailoverPolicy::Availability,
        cluster_token: Some(cluster_token),
        admin_token: None,
        allow_unauthenticated_loopback: !strict_auth,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(450),
        replication_interval: Duration::from_millis(100),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

struct RecordingObserver {
    snapshots: Arc<Mutex<Vec<MobileChatSnapshot>>>,
}

impl MobileChatObserver for RecordingObserver {
    fn on_state_changed(&self, snapshot: MobileChatSnapshot) {
        self.snapshots.lock().unwrap().push(snapshot);
    }
}

#[tokio::test]
async fn mobile_core_pairs_and_chats_via_archlinux_follower_with_wsl_leader() {
    let dir_wsl = temp_dir("wsl-leader");
    let dir_arch = temp_dir("arch-follower");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");
    let cluster_token = "mobile-e2e-cluster-token".to_string();

    // Start WSL first so it becomes Leader (term 1), then join Arch Linux as Follower.
    let cfg_wsl = node_config(
        dir_wsl.clone(),
        "node-wsl",
        "ubuntu-wsl",
        port_wsl,
        vec![addr_arch.clone()],
        cluster_token.clone(),
        false,
    );
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start wsl leader");

    // Wait until WSL elects itself leader (availability policy with unreachable peer).
    for _ in 0..40 {
        if daemon_wsl.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        daemon_wsl.runtime.leadership().is_leader(),
        "wsl should start as leader"
    );

    let cfg_arch = node_config(
        dir_arch.clone(),
        "node-arch",
        "archlinux",
        port_arch,
        vec![addr_wsl.clone()],
        cluster_token,
        true, // strict bearer token auth on archlinux follower!
    );
    let daemon_arch = DaemonServer::start(cfg_arch)
        .await
        .expect("start arch follower");

    // Wait until Arch Linux receives Leader heartbeats and becomes Follower pointing at ubuntu-wsl.
    let mut arch_is_follower = false;
    for _ in 0..60 {
        if matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        ) && daemon_wsl.runtime.leadership().is_leader()
        {
            arch_is_follower = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        arch_is_follower,
        "archlinux must attach as follower to wsl leader"
    );

    // Verify embedded mobile PWA endpoints are served directly by the archlinux daemon.
    let http = reqwest::Client::new();
    let pwa_html = http
        .get(format!("{addr_arch}/mobile"))
        .send()
        .await
        .expect("GET /mobile");
    assert!(pwa_html.status().is_success());
    assert!(
        pwa_html.text().await.unwrap().contains("Anvil Agents"),
        "/mobile must serve Anvil Agents PWA"
    );
    let pwa_manifest = http
        .get(format!("{addr_arch}/mobile/manifest.json"))
        .send()
        .await
        .expect("GET /mobile/manifest.json");
    assert!(pwa_manifest.status().is_success());

    // 1. Mint one-time pairing code over trusted local UDS on Arch Linux follower.
    let arch_uds = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());
    let pairing = arch_uds
        .create_pairing_code("iPhone 17 Pro", ClientSurface::Mobile, 300)
        .await
        .expect("mint pairing code on archlinux");

    // 2. Pair and connect AnvilMobileClient directly against Arch Linux follower.
    // Note: AnvilMobileClient owns its own Tokio runtime, so run blocking UniFFI entrypoints on spawn_blocking.
    let client = AnvilMobileClient::new(None);
    let snapshots = Arc::new(Mutex::new(Vec::<MobileChatSnapshot>::new()));
    client.set_observer(Box::new(RecordingObserver {
        snapshots: Arc::clone(&snapshots),
    }));

    let c_pair = Arc::clone(&client);
    let arch_url = addr_arch.clone();
    let code = pairing.code.clone();
    let creds = tokio::task::spawn_blocking(move || {
        c_pair.pair_with_code(arch_url, code, "iPhone 17 Pro".into())
    })
    .await
    .unwrap()
    .expect("pair mobile core with archlinux follower");
    assert!(creds.bearer_token.starts_with("anv_"));

    client
        .connect(
            creds.base_url.clone(),
            creds.bearer_token.clone(),
            Some(creds.device_label.clone()),
        )
        .expect("connect to archlinux follower");

    // Wait for Connected phase and verify Follower -> Leader topology resolution!
    let mut connected_snap = None;
    for _ in 0..60 {
        let snap = client.current_snapshot();
        if snap.connection_phase == MobileConnectionPhase::Connected && snap.cluster.is_some() {
            connected_snap = Some(snap);
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let connected_snap = connected_snap.expect("mobile client must reach Connected phase");
    let cluster = connected_snap.cluster.expect("cluster summary populated");
    assert_eq!(cluster.node_label, "archlinux");
    assert_eq!(cluster.role, "follower");
    assert_eq!(cluster.leader_label.as_deref(), Some("ubuntu-wsl"));

    // 3. Send user message via Arch Linux follower -> forwarded to WSL leader -> echoed back cleanly.
    client.send_message("check hazy-trade from iphone".into());

    let mut sent_ok = false;
    for _ in 0..60 {
        let snap = client.current_snapshot();
        if snap.messages.len() == 1
            && snap.messages[0].content == "check hazy-trade from iphone"
            && snap.messages[0].delivery_state == MobileDeliveryState::Sent
            && snap.messages[0].seq > 0
        {
            sent_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        sent_ok,
        "optimistic message must forward to WSL leader and reconcile as Sent without duplicates: {:?}",
        client.current_snapshot().messages
    );

    // 4. Emit live ChatActivityChanged on WSL Leader -> replicated to Arch Follower -> seen by phone!
    daemon_wsl
        .runtime
        .emit_event(DaemonEvent::ChatActivityChanged {
            destination: "local_chat".into(),
            project_id: Some("hazy-trade".into()),
            activity: ChatActivityState::Thinking {
                summary: "Inspecting order fills".into(),
            },
        })
        .expect("emit thinking activity on leader");

    let mut saw_thinking = false;
    for _ in 0..50 {
        if client.current_snapshot().activity
            == (MobileChatActivity::Thinking {
                summary: "Inspecting order fills".into(),
            })
        {
            saw_thinking = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_thinking,
        "follower must mirror Leader ChatActivityChanged to connected mobile clients: {:?}",
        client.current_snapshot().activity
    );

    // 5. Publish outbound question with choices on WSL Leader -> arrives on phone with PendingReply & clears activity.
    let wsl_uds = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let _ = wsl_uds
        .call(
            ClientRequest::PublishOutbound {
                source: "project:hazy-trade".into(),
                kind: "question".into(),
                content: "Ready to deploy latest fill monitor?".into(),
                title: Some("Deploy Confirmation".into()),
                project_id: Some("hazy-trade".into()),
                lane: Some("project".into()),
                destination: Some("local_chat".into()),
                requires_reply: true,
                question: Some("Deploy fill monitor now?".into()),
                choices: vec!["yes".into(), "hold".into()],
            },
            None,
        )
        .await
        .expect("publish outbound on wsl leader");
    let _ = wsl_uds
        .call(ClientRequest::FlushOutbound, None)
        .await
        .expect("flush outbound on wsl leader");

    let mut pending_id = None;
    for _ in 0..60 {
        let snap = client.current_snapshot();
        let has_assistant = snap.messages.iter().any(|m| {
            m.sender_kind == MobileSenderKind::Assistant
                && m.content.contains("Ready to deploy")
        });
        if has_assistant && !snap.pending_replies.is_empty() {
            assert_eq!(snap.activity, MobileChatActivity::Idle);
            assert_eq!(snap.pending_replies[0].choices, vec!["yes", "hold"]);
            pending_id = Some(snap.pending_replies[0].message_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let pending_id = pending_id.expect("outbound reply and pending choices must reach mobile client");

    // 6. User taps "yes" choice chip -> sends reply + resolves pending item on Leader.
    client.reply_to_pending(pending_id, "yes".into());
    let mut resolved_ok = false;
    for _ in 0..60 {
        let snap = client.current_snapshot();
        let has_yes = snap
            .messages
            .iter()
            .any(|m| m.sender_kind == MobileSenderKind::User && m.content == "yes" && m.seq > 0);
        let leader_pending = wsl_uds.pending_replies(Some("local_chat".into())).await.unwrap();
        if has_yes && snap.pending_replies.is_empty() && leader_pending.is_empty() {
            resolved_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        resolved_ok,
        "reply_to_pending must deliver choice message and resolve pending reply on leader"
    );

    client.disconnect();
    // Drop client on blocking pool so its internal Tokio runtime shuts down outside async context.
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .unwrap();
    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}

#[tokio::test]
async fn dynamic_archlinux_join_target_worker_picker_and_remote_scratch_path() {
    let dir_wsl = temp_dir("dyn-wsl-leader");
    let dir_arch = temp_dir("dyn-arch-worker");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let cluster_token = "dyn-join-token".to_string();

    // 1. Start Ubuntu WSL Leader standalone with ZERO preconfigured peers!
    let cfg_wsl = node_config(
        dir_wsl.clone(),
        "node-wsl-dyn",
        "ubuntu-wsl",
        port_wsl,
        vec![], // dynamic join!
        cluster_token.clone(),
        true,
    );
    let daemon_wsl = DaemonServer::start(cfg_wsl).await.expect("start standalone wsl leader");
    assert!(daemon_wsl.runtime.leadership().is_leader());

    // 2. Arch Linux joins dynamically pointing ONLY at Ubuntu WSL Leader!
    let cfg_arch = node_config(
        dir_arch.clone(),
        "node-arch-dyn",
        "archlinux",
        port_arch,
        vec![addr_wsl.clone()],
        cluster_token,
        false,
    );
    let daemon_arch = DaemonServer::start(cfg_arch).await.expect("start arch peer");

    // Wait for Arch Linux to auto-join as Follower and register as remote worker on WSL Leader!
    let mut joined = false;
    for _ in 0..80 {
        let wsl_leader = daemon_wsl.runtime.leadership().is_leader();
        let arch_follower = matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        );
        let hosts = daemon_wsl.runtime.workers().list_worker_hosts().await;
        let has_arch_worker = hosts.iter().any(|h| !h.is_local && h.label == "archlinux");
        if wsl_leader && arch_follower && has_arch_worker {
            joined = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        joined,
        "archlinux must dynamically join standalone ubuntu-wsl leader and register as remote worker"
    );

    // 3. Pair iPhone against Ubuntu Leader, verify `archlinux` shows up in `available_workers`,
    // select `archlinux`, and verify `target_worker` metadata lands on Leader's HistoryStore.
    let wsl_uds = DaemonClient::unix(daemon_wsl.socket_path.as_ref().unwrap());
    let pairing = wsl_uds
        .create_pairing_code("iPhone", ClientSurface::Mobile, 300)
        .await
        .expect("mint pairing code on wsl leader");

    let client = AnvilMobileClient::new(None);
    let c_pair = Arc::clone(&client);
    let wsl_url = addr_wsl.clone();
    let code = pairing.code.clone();
    let creds = tokio::task::spawn_blocking(move || {
        c_pair.pair_with_code(wsl_url, code, "iPhone".into())
    })
    .await
    .unwrap()
    .expect("pair with wsl leader");

    client
        .connect(
            creds.base_url.clone(),
            creds.bearer_token.clone(),
            Some(creds.device_label.clone()),
        )
        .expect("connect to wsl leader");

    let mut saw_arch_chip = false;
    let mut arch_worker_entry = None;
    for _ in 0..60 {
        let snap = client.current_snapshot();
        if snap.connection_phase == MobileConnectionPhase::Connected {
            if let Some(w) = snap
                .available_workers
                .iter()
                .find(|w| w.label == "archlinux" && w.online)
            {
                saw_arch_chip = true;
                arch_worker_entry = Some(w.clone());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_arch_chip,
        "mobile snapshot must expose online archlinux host in available_workers: {:?}",
        client.current_snapshot().available_workers
    );
    let arch_worker = arch_worker_entry.unwrap();
    assert!(
        !arch_worker.os.is_empty(),
        "archlinux MobileWorkerHost must populate probed OS: {arch_worker:?}"
    );
    assert!(
        !arch_worker.capabilities.is_empty(),
        "archlinux MobileWorkerHost must populate probed capabilities: {arch_worker:?}"
    );
    assert!(
        !arch_worker.platform_badge.is_empty(),
        "archlinux MobileWorkerHost must populate concise platform_badge: {arch_worker:?}"
    );

    client.set_target_worker(Some("archlinux".into()));
    assert_eq!(
        client.current_snapshot().selected_worker.as_deref(),
        Some("archlinux")
    );
    client.send_message("build a rust cli tool in arch-demo".into());

    let mut metadata_ok = false;
    for _ in 0..60 {
        let recent = daemon_wsl.runtime.history().recent(5).await.unwrap();
        if recent.iter().any(|m| {
            m.content == "build a rust cli tool in arch-demo"
                && m.metadata.get("target_worker").and_then(|v| v.as_str()) == Some("archlinux")
        }) {
            metadata_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        metadata_ok,
        "selected target_worker='archlinux' must be preserved on Leader HistoryStore without polluting bubble text"
    );

    // 4. Register project & call InitScratchWorkspace(path=None, worker_id="archlinux"):
    // MUST create the git repo inside Arch Linux's OWN data_dir (NOT WSL's data_dir)!
    let _ = wsl_uds
        .call(
            ClientRequest::RegisterProject {
                id: "arch-demo".into(),
                name: Some("Arch Demo".into()),
                summary: Some("Live remote build test".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .expect("register arch-demo");
    let init_resp = wsl_uds
        .call(
            ClientRequest::InitScratchWorkspace {
                project_id: "arch-demo".into(),
                path: None,
                worker_id: Some("archlinux".into()),
            },
            None,
        )
        .await
        .expect("init remote scratch on archlinux");
    assert!(
        matches!(init_resp, anvil_protocol::DaemonWireFrame::Response { ok: true, .. }),
        "expected ok InitScratchWorkspace on archlinux, got {init_resp:?}"
    );

    let expected_arch_repo = dir_arch.join("workspaces").join("arch-demo");
    let wrong_wsl_repo = dir_wsl.join("workspaces").join("arch-demo");
    assert!(
        expected_arch_repo.join(".git").is_dir(),
        "remote scratch git repo must be created inside Arch Linux's data dir ({})",
        expected_arch_repo.display()
    );
    assert!(
        !wrong_wsl_repo.exists(),
        "remote scratch repo must NOT be created on WSL leader disk"
    );

    client.disconnect();
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .unwrap();
    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_wsl);
    let _ = std::fs::remove_dir_all(&dir_arch);
}


#[tokio::test]
async fn anv09_mobile_profile_switch_isolates_messages_rehydrates_and_preserves_drafts() {
    use anvil_protocol::ProfileSeedMode;

    let dir = temp_dir("anv09-mobile-profiles");
    let port = free_local_port();
    let addr = format!("http://127.0.0.1:{port}");
    let cfg = node_config(
        dir.clone(),
        "node-anv09",
        "ubuntu-wsl",
        port,
        vec![],
        "anv09-secret".into(),
        true,
    );
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let uds = DaemonClient::unix(daemon.socket_path.as_ref().unwrap());

    // 1. Populate `main` profile with 4 messages (exact ANV-09 repro!).
    for i in 1..=4 {
        uds.send_message(
            &format!("Main message {i}"),
            Some("local_chat".into()),
            ClientSurface::Cli,
            Some(format!("main-k-{i}")),
        )
        .await
        .expect("send main msg");
    }

    // 2. Pair and connect AnvilMobileClient -> verify it sees all 4 Main messages.
    let pairing = uds
        .create_pairing_code("MobileSim", ClientSurface::Mobile, 300)
        .await
        .expect("mint pairing");
    let client = AnvilMobileClient::new(None);
    let c_pair = Arc::clone(&client);
    let url = addr.clone();
    let code = pairing.code.clone();
    let creds = tokio::task::spawn_blocking(move || {
        c_pair.pair_with_code(url, code, "MobileSim".into())
    })
    .await
    .unwrap()
    .expect("pair mobile");

    client
        .connect(
            creds.base_url.clone(),
            creds.bearer_token.clone(),
            Some(creds.device_label.clone()),
        )
        .expect("connect mobile");

    let mut saw_main = false;
    for _ in 0..80 {
        let snap = client.current_snapshot();
        if snap.connection_phase == MobileConnectionPhase::Connected
            && snap.messages.len() == 4
            && snap
                .messages
                .iter()
                .all(|m| m.content.starts_with("Main message"))
        {
            saw_main = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_main,
        "ANV-09: mobile client must hydrate all 4 Main messages: {:?}",
        client.current_snapshot().messages
    );

    // Save an unsent draft under Main profile!
    client.set_draft("unsent draft on main".into());
    assert_eq!(client.current_snapshot().draft_text, "unsent draft on main");

    // 3. Create & switch daemon to blank `Profile B`, then send 6 messages in Profile B!
    let cat_b = daemon
        .runtime
        .create_profile(
            "Profile B".into(),
            None,
            vec![],
            ProfileSeedMode::Blank,
            None,
            None,
            true,
        )
        .await
        .expect("switch to profile B");
    let profile_b_id = cat_b.1.active_profile_id.clone();

    for i in 1..=6 {
        uds.send_message(
            &format!("Profile B message {i}"),
            Some("local_chat".into()),
            ClientSurface::Cli,
            Some(format!("prof-b-k-{i}")),
        )
        .await
        .expect("send profile B msg");
    }

    // 4. Verify mobile client automatically rehydrated Profile B with ZERO Main leakage & ZERO skipped messages!
    let mut saw_profile_b_clean = false;
    for _ in 0..100 {
        let snap = client.current_snapshot();
        let contents: Vec<&str> = snap.messages.iter().map(|m| m.content.as_str()).collect();
        if snap.active_profile_id == profile_b_id
            && contents
                == vec![
                    "Profile B message 1",
                    "Profile B message 2",
                    "Profile B message 3",
                    "Profile B message 4",
                    "Profile B message 5",
                    "Profile B message 6",
                ]
        {
            saw_profile_b_clean = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let snap_b = client.current_snapshot();
    assert!(
        saw_profile_b_clean,
        "ANV-09: mobile must discard all 4 Main messages and show ALL 6 Profile B messages in order (got profile={}, msgs={:?})",
        snap_b.active_profile_id,
        snap_b.messages.iter().map(|m| &m.content).collect::<Vec<_>>()
    );
    assert_eq!(
        snap_b.draft_text, "",
        "ANV-09: Profile B must NOT inherit Main's unsent draft"
    );

    // Save a draft under Profile B, then switch back to Main -> Main's draft & 4 Main messages MUST return!
    client.set_draft("unsent draft on profile B".into());
    daemon
        .runtime
        .switch_profile(anvil_protocol::DEFAULT_PROFILE_ID)
        .await
        .expect("switch back to main");

    let mut back_to_main = false;
    for _ in 0..100 {
        let snap = client.current_snapshot();
        let contents: Vec<&str> = snap.messages.iter().map(|m| m.content.as_str()).collect();
        if snap.active_profile_id == anvil_protocol::DEFAULT_PROFILE_ID
            && contents
                == vec![
                    "Main message 1",
                    "Main message 2",
                    "Main message 3",
                    "Main message 4",
                ]
        {
            back_to_main = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let snap_main_again = client.current_snapshot();
    assert!(
        back_to_main,
        "ANV-09: switching back to Main must restore only the 4 Main messages: {:?}",
        snap_main_again
            .messages
            .iter()
            .map(|m| &m.content)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        snap_main_again.draft_text, "unsent draft on main",
        "ANV-09: switching back to Main must restore Main's preserved unsent draft"
    );

    client.disconnect();
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .unwrap();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mobile_core_inbox_reels_push_registration_and_actions_via_follower() {
    use anvil_mobile_core::MobilePushPreferences;
    use anvil_protocol::{
        QuestionOptionDto, QuestionPromptDto, QuestionPromptSource, QuestionPromptStatus,
        StructuredQuestionDto,
    };

    let dir_wsl = temp_dir("reels-leader");
    let dir_arch = temp_dir("reels-follower");
    let port_wsl = free_local_port();
    let port_arch = free_local_port();
    let addr_wsl = format!("http://127.0.0.1:{port_wsl}");
    let addr_arch = format!("http://127.0.0.1:{port_arch}");
    let cluster_token = "reels-push-cluster-token".to_string();

    let daemon_wsl = DaemonServer::start(node_config(
        dir_wsl.clone(),
        "node-wsl-reels",
        "ubuntu-wsl",
        port_wsl,
        vec![addr_arch.clone()],
        cluster_token.clone(),
        false,
    ))
    .await
    .expect("start leader");

    for _ in 0..40 {
        if daemon_wsl.runtime.leadership().is_leader() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(daemon_wsl.runtime.leadership().is_leader());

    let daemon_arch = DaemonServer::start(node_config(
        dir_arch.clone(),
        "node-arch-reels",
        "archlinux",
        port_arch,
        vec![addr_wsl.clone()],
        cluster_token,
        true,
    ))
    .await
    .expect("start follower");

    for _ in 0..60 {
        if matches!(
            daemon_arch.runtime.leadership().role(),
            anvil_protocol::NodeRole::Follower { .. }
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // Verify /mobile PWA serves Reels Inbox + Direct Discuss UI
    let pwa_body = reqwest::Client::new()
        .get(format!("{addr_arch}/mobile"))
        .send()
        .await
        .expect("GET /mobile")
        .text()
        .await
        .unwrap();
    assert!(pwa_body.contains("Inbox Reels"));
    assert!(pwa_body.contains("reels-scroller"));
    assert!(pwa_body.contains("discuss-backdrop"));

    // Pair mobile client against Follower
    let arch_uds = DaemonClient::unix(daemon_arch.socket_path.as_ref().unwrap());
    let pairing = arch_uds
        .create_pairing_code("iPhone Reels", ClientSurface::Mobile, 300)
        .await
        .expect("mint pairing code");

    let client = AnvilMobileClient::new(None);
    let c_pair = Arc::clone(&client);
    let arch_url = addr_arch.clone();
    let code = pairing.code.clone();
    let creds = tokio::task::spawn_blocking(move || {
        c_pair.pair_with_code(arch_url, code, "iPhone Reels".into())
    })
    .await
    .unwrap()
    .expect("pair via follower");

    client
        .connect(
            creds.base_url.clone(),
            creds.bearer_token.clone(),
            Some(creds.device_label.clone()),
        )
        .expect("connect");

    for _ in 0..60 {
        if client.current_snapshot().connection_phase == MobileConnectionPhase::Connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!(
        client.current_snapshot().connection_phase,
        MobileConnectionPhase::Connected
    );

    // 1. Register iOS APNs push token via Follower -> forwarded to Leader SQLite!
    let c_reg = Arc::clone(&client);
    let push_status = tokio::task::spawn_blocking(move || {
        c_reg.register_push_token(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            "sandbox".into(),
            Some("io.hazyforge.anvilchat".into()),
            None,
        )
    })
    .await
    .unwrap()
    .expect("register push token via follower");
    assert!(push_status.registered_on_daemon);
    assert_eq!(push_status.token_suffix.as_deref(), Some("89abcdef"));
    assert_eq!(push_status.apns_environment, "sandbox");
    assert_eq!(push_status.preferences.categories.len(), 5);

    // Update push preferences (add review category, tighten min_severity to normal)
    let c_prefs = Arc::clone(&client);
    let updated_status = tokio::task::spawn_blocking(move || {
        c_prefs.update_push_preferences(MobilePushPreferences {
            enabled: true,
            categories: vec![
                "question_awaiting_answer".into(),
                "blocked_agent".into(),
                "completed_awaiting_inspection".into(),
            ],
            min_severity: "normal".into(),
            include_chat_messages: true,
        })
    })
    .await
    .unwrap()
    .expect("update push preferences");
    assert_eq!(updated_status.preferences.categories.len(), 3);
    assert_eq!(updated_status.preferences.min_severity, "normal");
    assert!(updated_status.preferences.include_chat_messages);

    // 2. Insert a live Question Card on Leader -> verify mobile snapshot hydrates Reels Inbox entry
    // with synthesized QuestionPrompt AND Quota Strategist direct Discuss target!
    let now = chrono::Utc::now();
    let qp = QuestionPromptDto {
        prompt_id: "qp-qs-reels-1".to_string(),
        source: QuestionPromptSource::AnvilAgent,
        title: "Unlock coding tier floor?".to_string(),
        summary: Some("Quota headroom is at 68%.".to_string()),
        project_id: Some("anvil-agents".to_string()),
        harness: Some("quota_strategist".to_string()),
        worker_id: None,
        thread_id: None,
        destination: Some("local_chat".to_string()),
        questions: vec![StructuredQuestionDto {
            id: "q1".to_string(),
            header: Some("Policy".to_string()),
            question: "Should we unlock coding floor for 2h?".to_string(),
            options: vec![
                QuestionOptionDto {
                    label: "Unlock 2h".to_string(),
                    description: Some("Reverts automatically".to_string()),
                    recommended: true,
                },
                QuestionOptionDto {
                    label: "Keep Conserve".to_string(),
                    description: None,
                    recommended: false,
                },
            ],
            multi_select: false,
            allow_other: true,
            is_secret: false,
        }],
        status: QuestionPromptStatus::Pending,
        answers: Vec::new(),
        resolved_by: None,
        created_at: now,
        resolved_at: None,
        topic_key: None,
        fingerprint: Some("fp-reels-q1".to_string()),
        superseded_by: None,
    };
    daemon_wsl
        .runtime
        .store()
        .upsert_question_prompt(&qp, None)
        .expect("store question prompt on leader");
    daemon_wsl
        .runtime
        .emit_event(DaemonEvent::QuestionPromptUpdated {
            destination: "local_chat".to_string(),
            prompt: qp.clone(),
        })
        .expect("emit question prompt event");

    let mut saw_reel_entry = false;
    for _ in 0..80 {
        if let Some(inbox) = client.current_snapshot().execution_inbox
            && let Some(entry) = inbox.entries.iter().find(|e| e.id == "question:qp-qs-reels-1")
        {
            assert_eq!(entry.discuss_target_entity_id, "quota_strategist");
            assert_eq!(entry.discuss_target_label, "Quota Strategist");
            assert!(entry.question_prompt.is_some());
            assert_eq!(
                entry.question_prompt.as_ref().unwrap().questions[0].options.len(),
                2
            );
            saw_reel_entry = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(
        saw_reel_entry,
        "mobile client via follower must hydrate live Execution Inbox Reel card: {:?}",
        client.current_snapshot().execution_inbox
    );

    // 3. Dismiss/Snooze via execute_inbox_action -> clears from Reels!
    let c_act = Arc::clone(&client);
    let toast = tokio::task::spawn_blocking(move || {
        c_act.execute_inbox_action(
            "question:qp-qs-reels-1".into(),
            "dismiss_inbox_entry".into(),
            r#"{"entry_id":"question:qp-qs-reels-1","snooze_secs":7200}"#.into(),
            None,
        )
    })
    .await
    .unwrap()
    .expect("snooze inbox entry");
    assert!(toast.contains("Snoozed"));

    // 4. Unregister push token cleanly
    let c_unreg = Arc::clone(&client);
    tokio::task::spawn_blocking(move || c_unreg.unregister_push_token())
        .await
        .unwrap()
        .expect("unregister push token");
    assert!(
        daemon_wsl
            .runtime
            .store()
            .list_push_devices(false)
            .unwrap()
            .is_empty(),
        "Leader SQLite must have 0 active push devices after unregister"
    );

    client.disconnect();
    tokio::task::spawn_blocking(move || drop(client))
        .await
        .unwrap();
    daemon_arch.shutdown().await;
    daemon_wsl.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_arch);
    let _ = std::fs::remove_dir_all(&dir_wsl);
}
