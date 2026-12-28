//! Phase 3 (`wi-47`) persistence atomicity & bounded WebSocket backpressure E2E tests.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anvil_agentd::client::DaemonClient;
use anvil_agentd::{DaemonConfig, DaemonServer};
use anvil_protocol::{
    ClientIdentity, ClientRequest, ClientRequestFrame, ClientSurface, DaemonWireFrame,
    FailoverPolicy, MeshProviderKind,
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as TungMessage;
use uuid::Uuid;

static ENV_MUTEX: Mutex<()> = Mutex::new(());

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anvil-phase3-e2e-{prefix}-{}",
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

fn standalone_cfg(data_dir: PathBuf, node_id: &str, port: u16, token: &str) -> DaemonConfig {
    DaemonConfig {
        data_dir: Some(data_dir.clone()),
        database_url: None,
        socket_path: Some(data_dir.join("daemon.sock")),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some(node_id.to_string()),
        node_label: Some(node_id.to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        cluster_token: Some(token.to_string()),
        admin_token: Some(token.to_string()),
        allow_unauthenticated_loopback: true,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

#[tokio::test]
async fn phase3_h1_sqlite_fault_injected_restore_rolls_back_and_restarts_runtime_loops() {
    let _env_guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("h1-sqlite-rollback");
    let port = free_port();
    let token = format!("tok-p3-h1-{}", Uuid::new_v4().simple());

    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "node-p3-h1", port, &token))
        .await
        .expect("start standalone daemon");
    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token.clone()));

    // 1. Seed initial state & capture snapshot v1.
    let resp = client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-v1".into(),
                name: Some("Project V1".into()),
                summary: Some("Before snapshot".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(resp, DaemonWireFrame::Response { ok: true, .. }));
    let snap = daemon
        .runtime
        .capture_snapshot(Some("snap-v1".into()), None, vec![])
        .await
        .expect("capture snap-v1");

    // 2. Advance live state past snap-v1.
    let resp2 = client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-v2".into(),
                name: Some("Project V2".into()),
                summary: Some("Must survive failed restore".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(resp2, DaemonWireFrame::Response { ok: true, .. }));

    // 3. Inject fault mid-restore (after SQLite swap + daemon clear, before commit).
    unsafe {
        std::env::set_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE", "after_daemon_clear");
    }
    let restore_res = daemon.runtime.restore_snapshot(&snap.id, false).await;
    unsafe {
        std::env::remove_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE");
    }
    assert!(
        restore_res.is_err(),
        "H1: fault-injected snapshot restore must return Err"
    );

    // 4. Verify previous state rolled back intact (proj-v2 still present!).
    let projects_after = client.list_projects().await.expect("list projects after rollback");
    assert!(
        projects_after.iter().any(|p| p.project_id == "proj-v2"),
        "H1: failed restore must roll back to previous state including proj-v2; got {:?}",
        projects_after.iter().map(|p| &p.project_id).collect::<Vec<_>>()
    );

    // 5. Verify torn-down ingress + background loops restarted cleanly by accepting a new message
    //    AND persisting a new project mutation!
    let send_resp = client
        .call(
            ClientRequest::SendMessage {
                sender: Some("phase3-test".into()),
                content: "verify ingress alive after rollback".into(),
                destination: Some("local_chat".into()),
                source_surface: Some(ClientSurface::Cli),
                target_worker: None,
                reply_context: None,
            },
            None,
        )
        .await
        .expect("send message after rollback");
    assert!(
        matches!(send_resp, DaemonWireFrame::Response { ok: true, .. }),
        "H1: ingress must be alive after failed restore rollback: {send_resp:?}"
    );
    let resp3 = client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-recovered".into(),
                name: Some("Recovered".into()),
                summary: Some("Created after rollback".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(resp3, DaemonWireFrame::Response { ok: true, .. }));

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase3_h11_ws_slow_consumer_bounded_disconnect_and_transport_error_break() {
    let _env_guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("ANVIL_WS_OUTBOUND_QUEUE_CAP", "4");
    }

    let dir = temp_dir("h11-ws-bounded");
    let port = free_port();
    let token = format!("tok-p3-h11-{}", Uuid::new_v4().simple());

    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "node-p3-h11", port, &token))
        .await
        .expect("start daemon");
    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token.clone()));

    // 1. Connect a slow WS subscriber that subscribes and NEVER reads again.
    let ws_url = format!("ws://127.0.0.1:{port}/v1/ws");
    let (mut slow_ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect slow ws");
    let hello = ClientRequestFrame {
        request_id: "hello-slow".into(),
        idempotency_key: None,
        request: ClientRequest::Hello {
            client: ClientIdentity {
                client_id: "slow-consumer".into(),
                surface: ClientSurface::Cli,
                label: Some("slow-consumer".into()),
            },
            protocol_version: anvil_protocol::PROTOCOL_VERSION,
            token: Some(token.clone()),
        },
    };
    slow_ws
        .send(TungMessage::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
        .unwrap();
    let sub = ClientRequestFrame {
        request_id: "sub-slow".into(),
        idempotency_key: None,
        request: ClientRequest::Subscribe {
            topics: Vec::new(),
            since: None,
            destination: None,
        },
    };
    slow_ws
        .send(TungMessage::Text(serde_json::to_string(&sub).unwrap().into()))
        .await
        .unwrap();

    // Wait until session registers.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if !daemon.runtime.list_active_sessions().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(daemon.runtime.list_active_sessions().len(), 1);

    // Emit a large burst of 400 events with big payloads (~12.8 MiB) so the loopback TCP send
    // buffer + 4-slot bounded channel fill completely while `slow_ws` never drains a byte!
    let big_summary = "X".repeat(32 * 1024);
    for i in 0..400 {
        let _ = daemon.runtime.emit_event(anvil_protocol::DaemonEvent::ProjectUpserted {
            project_id: format!("flood-{i}"),
            name: format!("Flood {i}"),
            summary: big_summary.clone(),
            aliases: vec![],
            workspace_host: None,
            workspace_path: None,
            host_status: anvil_protocol::WorkspaceHostStatus::Unbound,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.3-astra".into(),
            builder_paused: false,
            stack_revision: i as u64,
            properties_json: None,
        });
    }

    // Slow consumer MUST be evicted cleanly from active sessions without hurting healthy RPCs!
    let evict_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < evict_deadline {
        if daemon.runtime.list_active_sessions().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        daemon.runtime.list_active_sessions().is_empty(),
        "H11: stalled slow WS consumer must be disconnected cleanly once bounded queue fills"
    );
    drop(slow_ws);

    // 2. Send a corrupted WebSocket frame (invalid reserved opcode bits -> triggers `Some(Err(_))`
    //    inside `handle_ws`), verifying clean break and session unregistration without spinning!
    let mut raw_tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("raw tcp connect");
    let ws_key = "dGhlIHNhbXBsZSBub25jZQ==";
    let req = format!(
        "GET /v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    raw_tcp.write_all(req.as_bytes()).await.unwrap();
    let mut buf = [0u8; 1024];
    let n = raw_tcp.read(&mut buf).await.unwrap();
    let handshake = String::from_utf8_lossy(&buf[..n]);
    assert!(handshake.starts_with("HTTP/1.1 101"), "unexpected handshake: {handshake}");

    let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < reg_deadline {
        if !daemon.runtime.list_active_sessions().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(daemon.runtime.list_active_sessions().len(), 1);

    // Invalid WS frame with RSV1+RSV2+RSV3 bits set + reserved opcode 0x0F -> tungstenite protocol error (`Some(Err)`).
    raw_tcp.write_all(&[0xFF, 0x80, 0x00, 0x00, 0x00, 0x00]).await.unwrap();

    let err_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < err_deadline {
        if daemon.runtime.list_active_sessions().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        daemon.runtime.list_active_sessions().is_empty(),
        "H11: handle_ws must break cleanly on Some(Err) and unregister the session"
    );
    drop(raw_tcp);

    // Healthy HTTP client still works immediately!
    let health = client.health().await.expect("daemon still healthy");
    assert!(health.ok);

    unsafe {
        std::env::remove_var("ANVIL_WS_OUTBOUND_QUEUE_CAP");
    }
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase_d_c7_snapshot_preserves_extra_tables_lossless_rollback_and_swap_journal_recovery() {
    let _env_guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("c7-extra-tables-and-journal");
    let port = free_port();
    let token = format!("tok-pd-c7-{}", Uuid::new_v4().simple());

    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "node-pd-c7", port, &token))
        .await
        .expect("start standalone daemon");
    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token.clone()));

    // 1. Seed a project + rows in the 5 previously unexported tables (project_artifacts,
    //    burst_traces, inbox_dismissals, watcher_cooldowns, inbox_curation_decisions).
    let resp = client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-c7".into(),
                name: Some("Project C7".into()),
                summary: Some("Extra tables test".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(resp, DaemonWireFrame::Response { ok: true, .. }));

    let now = chrono::Utc::now();
    let art = anvil_projects::ProjectArtifact {
        id: "art-c7-1".into(),
        project_id: anvil_projects::ProjectId::new("proj-c7"),
        title: "Design Doc".into(),
        caption: Some("preserved across snapshot".into()),
        kind: anvil_projects::ArtifactKind::Document,
        mime_type: "text/markdown".into(),
        storage_rel_path: "artifacts/design.md".into(),
        size_bytes: 100,
        sha256: Some("deadbeef".into()),
        width: None,
        height: None,
        duration_ms: None,
        source_kind: anvil_projects::ArtifactSourceKind::Operator,
        source_id: None,
        backing_project_id: None,
        work_item_id: None,
        requested_by_user: false,
        retention: anvil_projects::ArtifactRetentionPolicy::default(),
        expires_at: None,
        purged_at: None,
        viewed_at: None,
        last_viewed_at: None,
        view_count: 0,
        created_at: now,
        updated_at: now,
    };
    daemon.runtime.registry().upsert_artifact(art).await.unwrap();
    daemon
        .runtime
        .store()
        .upsert_burst_clauses("burst-c7", &[serde_json::json!({"clause": "a"})])
        .unwrap();
    daemon
        .runtime
        .store()
        .dismiss_inbox_entry("entry-c7", Some("fp-1"), None, now)
        .unwrap();
    daemon
        .runtime
        .store()
        .record_watcher_cooldown("watcher-c7", "scope-c7", "fp-w", 7200, now)
        .unwrap();
    let curation = anvil_protocol::InboxCurationRecordDto {
        entry_id: "cur-c7".into(),
        fingerprint: "fp-c".into(),
        decision_kind: anvil_protocol::InboxCurationDecisionKind::Supersede,
        canonical_entry_id: None,
        group_key: None,
        override_title: None,
        override_summary: None,
        override_severity: None,
        operator_brief: None,
        original_title: Some("Noise".into()),
        original_category: None,
        project_id: Some("proj-c7".into()),
        reason: "deduped".into(),
        law_id: None,
        curated_by: "steward".into(),
        expires_at: None,
        user_restored: false,
        created_at: now,
        updated_at: now,
    };
    daemon
        .runtime
        .store()
        .upsert_inbox_curation(&curation)
        .unwrap();

    // Capture snapshot v1 containing all 5 tables.
    let snap = daemon
        .runtime
        .capture_snapshot(Some("snap-c7-full".into()), None, vec![])
        .await
        .expect("capture snap-c7-full");

    // 2. Now add post-snapshot state (including `completion_notifications` & `goal_director_config`)
    //    and test lossless rollback first!
    daemon
        .runtime
        .store()
        .record_completion_notification("proj-c7", "wi-1", None, now)
        .unwrap();
    let mut custom_gd = daemon.runtime.goal_director_config();
    custom_gd.veto_window_secs = 77;
    daemon
        .runtime
        .store()
        .set_meta(
            "goal_director_config_json",
            &serde_json::to_string(&custom_gd).unwrap(),
        )
        .unwrap();

    // Test lossless rollback: inject fault mid-restore and verify post-snapshot
    // completion_notifications & goal_director_config survive rollback!
    unsafe {
        std::env::set_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE", "after_daemon_clear");
    }
    let fail_res = daemon.runtime.restore_snapshot(&snap.id, false).await;
    unsafe {
        std::env::remove_var("ANVIL_TEST_FAIL_REPLACE_AT_STAGE");
    }
    assert!(fail_res.is_err(), "C7: injected failure must trigger rollback");
    assert!(
        daemon
            .runtime
            .store()
            .has_completion_notification("proj-c7", "wi-1")
            .unwrap(),
        "C7: lossless rollback must preserve completion_notifications"
    );
    let gd_after_rollback = daemon
        .runtime
        .store()
        .get_meta("goal_director_config_json")
        .unwrap()
        .unwrap();
    assert!(
        gd_after_rollback.contains("77"),
        "C7: lossless rollback must preserve goal_director_config_json"
    );

    // 3. Now perform a clean restore of `snap-c7-full` after wiping runtime via `reset_runtime`,
    //    verifying all 5 previously unexported tables come back intact!
    daemon
        .runtime
        .reset_runtime()
        .await
        .expect("reset runtime fresh");
    assert!(
        daemon
            .runtime
            .registry()
            .list_artifacts(None, true, 50)
            .await
            .unwrap()
            .is_empty()
    );
    daemon
        .runtime
        .restore_snapshot(&snap.id, false)
        .await
        .expect("restore snap-c7-full");

    let arts_after = daemon
        .runtime
        .registry()
        .list_artifacts(Some(&anvil_projects::ProjectId::new("proj-c7")), true, 50)
        .await
        .unwrap();
    assert_eq!(arts_after.len(), 1, "C7: project_artifacts must survive snapshot restore");
    assert_eq!(arts_after[0].id, "art-c7-1");
    assert!(
        daemon
            .runtime
            .store()
            .list_active_inbox_dismissals(now)
            .unwrap()
            .contains_key("entry-c7"),
        "C7: inbox_dismissals must survive snapshot restore"
    );
    assert!(
        daemon
            .runtime
            .store()
            .list_all_inbox_curations()
            .unwrap()
            .iter()
            .any(|c| c.entry_id == "cur-c7"),
        "C7: inbox_curation_decisions must survive snapshot restore"
    );
    let extra = daemon.runtime.store().export_extra_runtime_rows().unwrap();
    assert!(
        extra
            .burst_traces
            .iter()
            .any(|r| r.get("burst_id").and_then(|v| v.as_str()) == Some("burst-c7")),
        "C7: burst_traces must survive snapshot restore"
    );
    assert!(
        extra
            .watcher_cooldowns
            .iter()
            .any(|r| r.get("watcher_id").and_then(|v| v.as_str()) == Some("watcher-c7")),
        "C7: watcher_cooldowns must survive snapshot restore"
    );

    // 4. Verify startup recovery of an interrupted `.restore-swap.json` journal!
    daemon.shutdown().await;
    let rollback_dir = dir.join(".restore-rollback-9999");
    std::fs::create_dir_all(&rollback_dir).unwrap();
    for rel in [
        "projects.db",
        "projects.db-wal",
        "projects.db-shm",
        "messages.db",
        "messages.db-wal",
        "messages.db-shm",
    ] {
        let src = dir.join(rel);
        if src.exists() {
            std::fs::copy(&src, rollback_dir.join(rel)).unwrap();
        }
    }
    // Corrupt live projects.db to simulate a mid-swap crash before journal commit.
    std::fs::write(dir.join("projects.db"), b"corrupt-partial-swap").unwrap();
    let journal = serde_json::json!({
        "rollback_dir": ".restore-rollback-9999",
        "stage": "swapping",
        "updated_at": chrono::Utc::now().to_rfc3339()
    });
    std::fs::write(
        dir.join(".restore-swap.json"),
        serde_json::to_vec_pretty(&journal).unwrap(),
    )
    .unwrap();

    // Starting a new DaemonServer on `dir` MUST recover from `.restore-swap.json`, restoring
    // the clean backup `projects.db` and removing the journal!
    let port2 = free_port();
    let recovered = DaemonServer::start(standalone_cfg(dir.clone(), "node-pd-c7", port2, &token))
        .await
        .expect("C7: daemon startup must recover interrupted .restore-swap.json");
    assert!(
        !dir.join(".restore-swap.json").exists(),
        "C7: .restore-swap.json must be removed after startup recovery"
    );
    let client2 = DaemonClient::remote(format!("http://127.0.0.1:{port2}"), Some(token));
    let projects_recovered = client2.list_projects().await.unwrap();
    assert!(
        projects_recovered.iter().any(|p| p.project_id == "proj-c7"),
        "C7: startup swap-journal recovery must restore projects.db with proj-c7"
    );

    recovered.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase_d_l1_peer_events_consistent_snapshot_and_l4_nonblocking_refresh() {
    let dir = temp_dir("l1-l4-peer-events");
    let port = free_port();
    let token = format!("tok-pd-l1-{}", Uuid::new_v4().simple());

    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "node-pd-l1", port, &token))
        .await
        .expect("start standalone daemon");
    let client = DaemonClient::remote(format!("http://127.0.0.1:{port}"), Some(token.clone()));

    let resp = client
        .call(
            ClientRequest::RegisterProject {
                id: "proj-l1".into(),
                name: Some("Project L1".into()),
                summary: Some("Peer events test".into()),
                aliases: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(resp, DaemonWireFrame::Response { ok: true, .. }));

    // L1: Call `/v1/peer/events` and verify `head_cursor`, `events`, and `state_epoch` match cleanly.
    let http = reqwest::Client::new();
    let peer_resp = http
        .get(format!("http://127.0.0.1:{port}/v1/peer/events?after_seq=0&limit=50"))
        .header("x-anvil-cluster-token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(peer_resp.status(), reqwest::StatusCode::OK);
    let body: anvil_protocol::PeerEventsResponse = peer_resp.json().await.unwrap();
    assert!(body.head_cursor.seq >= 1);
    assert!(!body.events.is_empty());
    assert_eq!(
        body.events.last().unwrap().cursor.seq,
        body.head_cursor.seq,
        "L1: head_cursor and events queried together must agree"
    );

    // L4: Concurrent stale non-blocking quota/resource refresh calls must not deadlock or panic.
    let (r1, r2, r3, r4) = tokio::join!(
        daemon.runtime.inspect_subscription_quotas_nonblocking(),
        daemon.runtime.inspect_subscription_quotas_nonblocking(),
        daemon.runtime.inspect_node_resources_cached(Duration::from_secs(0)),
        daemon.runtime.inspect_node_resources_cached(Duration::from_secs(0)),
    );
    assert!(r1.cached);
    assert!(r2.cached);
    assert!(!r3.nodes.is_empty());
    assert!(!r4.nodes.is_empty());

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn subscribe_frame() -> String {
    serde_json::to_string(&ClientRequestFrame {
        request_id: "wi70-sub".into(),
        idempotency_key: None,
        request: ClientRequest::Subscribe {
            topics: Vec::new(),
            since: None,
            destination: None,
        },
    })
    .unwrap()
}

#[tokio::test]
async fn wi70_t16_ws_and_uds_disconnect_on_corrupt_second_page() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let _guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("replay-gap");
    let port = free_port();
    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "replay", port, "offline"))
        .await
        .unwrap();
    let store = daemon.runtime.store();
    // Seed >1 page cheaply without broadcasting to the live receiver.
    let db = rusqlite::Connection::open(dir.join("daemon.db")).unwrap();
    let start = daemon.runtime.head_cursor().seq;
    let head = start + 503;
    let rows: Vec<_> = (start + 1..=head)
        .map(|seq| {
            let event = anvil_protocol::DaemonEvent::RuntimeReset;
            anvil_protocol::DaemonEventEnvelope {
                cursor: anvil_protocol::EventCursor::new(1, seq),
                origin_node: anvil_protocol::NodeId::new("offline"),
                timestamp: chrono::Utc::now(),
                topic: event.topic(),
                destination: None,
                event,
            }
        })
        .collect();
    store.insert_replicated_events_batch(&rows).unwrap();
    db.execute(
        "UPDATE daemon_events SET envelope_json = 'bad' WHERE seq = ?1",
        [head - 1],
    )
    .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/v1/ws"))
        .await
        .unwrap();
    ws.send(TungMessage::Text(subscribe_frame().into()))
        .await
        .unwrap();
    let mut uds = tokio::net::UnixStream::connect(dir.join("daemon.sock"))
        .await
        .unwrap();
    uds.write_all(format!("{}\n", subscribe_frame()).as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(uds).lines();
    tokio::time::timeout(Duration::from_secs(12), async {
        for websocket in [true, false] {
            let mut seen = 0;
            loop {
                let raw = if websocket {
                    match ws.next().await {
                        Some(Ok(TungMessage::Text(text))) => text.to_string(),
                        Some(Ok(TungMessage::Close(_))) | None | Some(Err(_)) => break,
                        _ => continue,
                    }
                } else {
                    let Some(line) = lines.next_line().await.unwrap() else {
                        break;
                    };
                    line
                };
                match serde_json::from_str::<DaemonWireFrame>(&raw).unwrap() {
                    DaemonWireFrame::Event { envelope } => {
                        assert!(envelope.cursor.seq < head - 1);
                        seen += 1;
                    }
                    DaemonWireFrame::ReplayProgress { .. } => {}
                    other => panic!("unexpected replay frame {other:?}"),
                }
            }
            assert_eq!(seen, 500, "second page failed, websocket={websocket}");
        }
    })
    .await
    .unwrap();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn wi70_t20_ws_writer_timeout_unregisters_idle_reader() {
    let _guard = ENV_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("idle-writer");
    let port = free_port();
    let daemon = DaemonServer::start(standalone_cfg(dir.clone(), "idle", port, "offline"))
        .await
        .unwrap();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let stream = socket.connect(([127, 0, 0, 1], port).into()).await.unwrap();
    let (mut ws, _) =
        tokio_tungstenite::client_async(format!("ws://127.0.0.1:{port}/v1/ws"), stream)
            .await
            .unwrap();
    ws.send(TungMessage::Text(subscribe_frame().into()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Some(Ok(TungMessage::Text(text))) = ws.next().await {
            if matches!(
                serde_json::from_str(&text),
                Ok(DaemonWireFrame::ReplayComplete { complete: true, .. })
            ) {
                return;
            }
        }
        panic!("subscription failed");
    })
    .await
    .unwrap();
    assert_eq!(daemon.runtime.list_active_sessions().len(), 1);
    // ONE frame larger than the loopback send buffer: no queue overflow,
    // inbound traffic, further broadcasts or client close to wake the reader.
    daemon
        .runtime
        .emit_event(anvil_protocol::DaemonEvent::ProjectUpserted {
            project_id: "large".into(),
            name: "large".into(),
            summary: "w".repeat(12 * 1024 * 1024),
            aliases: vec![],
            workspace_host: None,
            workspace_path: None,
            host_status: anvil_protocol::WorkspaceHostStatus::Unbound,
            preferred_harness: "codex".into(),
            preferred_model: "offline".into(),
            builder_paused: true,
            stack_revision: 1,
            properties_json: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(16), async {
        while !daemon.runtime.list_active_sessions().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("writer timeout must unregister a session even with an idle reader");
    drop(ws);
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
