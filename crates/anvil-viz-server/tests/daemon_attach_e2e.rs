use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_iso::VizEvent;
use anvil_protocol::{FailoverPolicy, MeshProviderKind};
use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge, ServerWireMsg};
use uuid::Uuid;

#[tokio::test]
async fn viz_server_attaches_to_anvil_agentd_streams_events_and_protects_reset() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-viz-attach-e2e-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sock = dir.join("daemon.sock");

    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: None,
        advertise_addr: None,
        node_id: Some("viz-attached-node".to_string()),
        node_label: Some("studio-host".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let daemon = DaemonServer::start(cfg).await.expect("start anvil-agentd");
    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client.clone(), BurstConfigDto::default())
        .await
        .expect("attach LiveBridge to daemon");
    assert!(bridge.is_daemon_attached());

    let mut wire_rx = bridge.subscribe();

    // Send Studio + Mobile messages and register a project via Studio's LiveBridge -> lands in anvil-agentd and streams back as VizEvents with client thumbprints!
    bridge
        .ingest_message("hello from studio attached mode".to_string(), None)
        .await
        .expect("ingest via attached bridge");
    bridge
        .ingest_message_with_origin(
            "hello from mobile surface".to_string(),
            None,
            Some("mobile".to_string()),
            None,
        )
        .await
        .expect("ingest mobile surface via attached bridge");
    bridge
        .register_project(
            "hazy-trade".to_string(),
            "Hazy Trade".to_string(),
            "Trading bot".to_string(),
            None,
        )
        .await
        .expect("register project via attached bridge");

    let mut saw_msg = false;
    let mut saw_mobile_msg = false;
    let mut saw_proj = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_msg && saw_mobile_msg && saw_proj) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, wire_rx.recv()).await {
            Ok(Ok(ServerWireMsg::Event { event, .. })) => match event {
                VizEvent::MessageStored {
                    content,
                    source_surface,
                    origin_node,
                    ..
                } if content.contains("hello from studio attached mode") => {
                    assert_eq!(source_surface.as_deref(), Some("studio"));
                    assert_eq!(origin_node.as_deref(), Some("viz-attached-node"));
                    saw_msg = true;
                }
                VizEvent::MessageStored {
                    content,
                    source_surface,
                    origin_node,
                    ..
                } if content.contains("hello from mobile surface") => {
                    assert_eq!(source_surface.as_deref(), Some("mobile"));
                    assert_eq!(origin_node.as_deref(), Some("viz-attached-node"));
                    saw_mobile_msg = true;
                }
                VizEvent::ProjectUpserted { project_id, .. } if project_id == "hazy-trade" => {
                    saw_proj = true;
                }
                _ => {}
            },
            _ => break,
        }
    }
    assert!(saw_msg, "Studio WS must receive studio MessageStored streamed from anvil-agentd");
    assert!(saw_mobile_msg, "Studio WS must receive mobile MessageStored thumbprint from anvil-agentd");
    assert!(saw_proj, "Studio WS must receive ProjectUpserted streamed from anvil-agentd");

    // Verify durable state landed on the background daemon itself.
    let tl = client
        .chat_timeline(Some("local_chat".into()), None, None, 20)
        .await
        .expect("daemon timeline");
    assert_eq!(tl.entries.len(), 2);
    assert_eq!(tl.entries[0].content, "hello from studio attached mode");
    assert_eq!(tl.entries[1].content, "hello from mobile surface");

    // Verify destructive reset is blocked while attached to live daemon!
    let reset_err = bridge.reset().await.expect_err("reset must be refused while attached");
    assert!(reset_err.contains("anvil-agentd"));

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
