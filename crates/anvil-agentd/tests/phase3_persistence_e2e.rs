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
use futures_util::SinkExt;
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
