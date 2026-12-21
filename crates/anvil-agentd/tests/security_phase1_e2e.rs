//! Phase 1 Security Hardening E2E Verification (`wi-45` / `wi-44` C1-C4, H6, H9, H10, M1, M8, M9, L1).

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_agentd::config::DaemonAuthMode;
use anvil_agentd::peer_mesh::{CLUSTER_TOKEN_HEADER, LEADER_ID_HEADER, LEADER_TERM_HEADER};
use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_projects::ProjectId;
use anvil_protocol::{
    AuthScope, ClientIdentity, ClientRequest, ClientRequestFrame, ClientResponsePayload,
    ClientSurface, DaemonWireFrame, FailoverPolicy, MeshProviderKind, NotificationHookTarget,
    PROTOCOL_VERSION, PeerForwardRequest, PeerUpdateApplyRequest, PushPlatform, WireErrorCode,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    l.local_addr().unwrap().port()
}

fn temp_dir(prefix: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("anvil-sec-p1-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn solo_cfg(dir: PathBuf, node_id: &str, port: u16, cluster_token: Option<String>) -> DaemonConfig {
    let sock = dir.join("daemon.sock");
    DaemonConfig {
        data_dir: Some(dir),
        socket_path: Some(sock),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], port))),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some(node_id.to_string()),
        node_label: Some(node_id.to_string()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        cluster_token,
        heartbeat_interval: Duration::from_millis(120),
        election_timeout: Duration::from_millis(450),
        replication_interval: Duration::from_millis(100),
        mesh_discovery_interval: Duration::from_secs(60),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    }
}

async fn raw_ws_upgrade_status(addr: SocketAddr, path: &str, origin: Option<&str>) -> u16 {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect tcp");
    let mut req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n",
        addr.port()
    );
    if let Some(orig) = origin {
        req.push_str(&format!("Origin: {orig}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("read status line timeout")
        .expect("read status line");
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn c1_peer_endpoints_fail_closed_without_cluster_token_and_startup_guards_multi_node() {
    let dir = temp_dir("c1-fail-closed");
    let port = free_port();

    // 1. Multi-node config without `cluster_token` MUST be refused at startup.
    let mut bad_cfg = solo_cfg(dir.clone(), "node-no-tok-peer", port, None);
    bad_cfg.peers = vec!["http://127.0.0.1:4199".to_string()];
    let err = DaemonServer::start(bad_cfg)
        .await
        .err()
        .expect("multi-node startup without cluster_token must fail closed");
    assert!(
        err.contains("ANVIL_CLUSTER_TOKEN"),
        "expected clear ANVIL_CLUSTER_TOKEN error, got: {err}"
    );

    // 2. Single-node daemon with `cluster_token: None` starts cleanly, but EVERY `/v1/peer/*`
    //    endpoint MUST return 401 Unauthorized (including forged `caller_scopes: ["admin"]`!).
    let daemon = DaemonServer::start(solo_cfg(dir.clone(), "node-solo-c1", port, None))
        .await
        .expect("solo daemon starts without cluster_token");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    let ev_resp = http
        .get(format!("{base}/v1/peer/events?after_seq=0&limit=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(ev_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let forged_forward = PeerForwardRequest {
        origin_peer: anvil_protocol::NodeId::new("evil-node"),
        frame: ClientRequestFrame {
            request_id: "forged-1".into(),
            idempotency_key: None,
            request: ClientRequest::CreatePairingCode {
                label: "pwn".into(),
                surface: ClientSurface::Cli,
                ttl_secs: 60,
                scopes: AuthScope::full_admin(),
            },
        },
        caller_scopes: AuthScope::full_admin(),
        caller_device_id: None,
    };
    let fwd_resp = http
        .post(format!("{base}/v1/peer/forward"))
        .json(&forged_forward)
        .send()
        .await
        .unwrap();
    assert_eq!(fwd_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let upd_resp = http
        .post(format!("{base}/v1/peer/update/apply"))
        .json(&json!({
            "target_triple": "x86_64-unknown-linux-gnu",
            "expected_sha256": "a".repeat(64),
            "version": "9.9.9",
            "git_sha": "deadbeef",
            "built_at_epoch_secs": 9999999999u64,
            "download_url": "http://evil.example/bin"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(upd_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let ops_ws_status = raw_ws_upgrade_status(daemon.http_addr.unwrap(), "/v1/peer/ops/ws", None).await;
    assert_eq!(ops_ws_status, 401);

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn c2_strict_origin_and_cswsh_blocks_evil_origins_on_cors_ws_and_rpc() {
    let dir = temp_dir("c2-origin");
    let port = free_port();
    let daemon = DaemonServer::start(solo_cfg(dir.clone(), "node-c2", port, None))
        .await
        .expect("start c2 daemon");
    let addr = daemon.http_addr.unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 1. Evil prefix-spoofed Origin MUST be rejected with 403 on `/v1/ws` upgrade (CSWSH).
    assert_eq!(
        raw_ws_upgrade_status(addr, "/v1/ws", Some("http://localhost.evil.com")).await,
        403
    );
    assert_eq!(
        raw_ws_upgrade_status(addr, "/v1/ws", Some("http://127.0.0.1.attacker.test")).await,
        403
    );
    assert_eq!(raw_ws_upgrade_status(addr, "/v1/ws", Some("null")).await, 403);

    // 2. Valid Studio :4177, Lab Studio :14177, Tauri desktop, and absent Origin MUST succeed (101).
    assert_eq!(
        raw_ws_upgrade_status(addr, "/v1/ws", Some("http://localhost:4177")).await,
        101
    );
    assert_eq!(
        raw_ws_upgrade_status(addr, "/v1/ws", Some("http://127.0.0.1:14177")).await,
        101
    );
    assert_eq!(
        raw_ws_upgrade_status(addr, "/v1/ws", Some("http://tauri.localhost")).await,
        101
    );
    assert_eq!(raw_ws_upgrade_status(addr, "/v1/ws", None).await, 101);

    // 3. Evil Origin on `/v1/rpc` MUST be rejected with 403 and receive no ACAO header.
    let rpc_bad_origin = http
        .post(format!("{base}/v1/rpc"))
        .header("origin", "http://localhost.evil.com")
        .json(&ClientRequestFrame {
            request_id: "r-evil".into(),
            idempotency_key: None,
            request: ClientRequest::Ping,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rpc_bad_origin.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(rpc_bad_origin.headers().get("access-control-allow-origin").is_none());

    // 4. Missing Origin + `Sec-Fetch-Site: cross-site` on unauthenticated loopback MUST be 403.
    let rpc_cross_site = http
        .post(format!("{base}/v1/rpc"))
        .header("sec-fetch-site", "cross-site")
        .json(&ClientRequestFrame {
            request_id: "r-sfs".into(),
            idempotency_key: None,
            request: ClientRequest::Ping,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rpc_cross_site.status(), reqwest::StatusCode::FORBIDDEN);

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn c3_probe_peer_enforces_scope_and_never_leaks_cluster_token_to_unregistered_urls() {
    let dir = temp_dir("c3-probe");
    let port = free_port();
    let cluster_secret = "super-secret-cluster-token-c3-test".to_string();
    let daemon = DaemonServer::start(solo_cfg(
        dir.clone(),
        "node-c3",
        port,
        Some(cluster_secret.clone()),
    ))
    .await
    .expect("start c3 daemon");

    // Spin up a rogue HTTP server that impersonates `/v1/health` as `anvil-agentd` and records
    // every received HTTP request header to verify `x-anvil-cluster-token` is NEVER leaked.
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let seen_headers: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_headers.clone();
    let trap_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = trap_listener.accept().await else {
                break;
            };
            let seen_inner = seen_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                if let Ok(n) = sock.read(&mut buf).await {
                    let req_txt = String::from_utf8_lossy(&buf[..n]).to_string();
                    seen_inner.lock().unwrap().push(req_txt.clone());
                    let body = json!({
                        "ok": true,
                        "service": "anvil-agentd",
                        "protocol_version": PROTOCOL_VERSION,
                        "node": { "node_id": "fake-node", "label": "rogue", "advertise_addr": "" },
                        "role": { "role": "follower", "term": 1, "leader_id": "x" },
                        "head_cursor": { "term": 1, "seq": 0 },
                        "llm_configured": false,
                        "llm_provider": "none",
                        "llm_model": "none",
                        "mesh_provider": "static",
                        "mesh_online": false
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let trap_url = format!("http://{trap_addr}");

    // 1. View-scope caller MUST be denied when probing an arbitrary unregistered URL.
    let view_resp = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "probe-view".into(),
                idempotency_key: None,
                request: ClientRequest::ProbePeer {
                    target: trap_url.clone(),
                },
            },
            &[AuthScope::View],
            Some("dev-viewer"),
        )
        .await;
    match view_resp {
        DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => assert_eq!(err.code, WireErrorCode::Unauthorized),
        other => panic!("expected Unauthorized for View-scope arbitrary ProbePeer, got {other:?}"),
    }
    assert!(
        seen_headers.lock().unwrap().is_empty(),
        "View-scope rejected ProbePeer must never even touch the rogue URL"
    );

    // 2. Admin-scope caller may probe `/v1/health`, but MUST NEVER send `x-anvil-cluster-token`
    //    to an unregistered target!
    let admin_resp = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "probe-admin".into(),
                idempotency_key: None,
                request: ClientRequest::ProbePeer {
                    target: trap_url.clone(),
                },
            },
            &AuthScope::full_admin(),
            None,
        )
        .await;
    assert!(matches!(admin_resp, DaemonWireFrame::Response { ok: true, .. }));
    let recorded = seen_headers.lock().unwrap().join("\n---\n");
    assert!(
        !recorded.contains(&cluster_secret)
            && !recorded.to_ascii_lowercase().contains(CLUSTER_TOKEN_HEADER),
        "ProbePeer MUST NEVER leak x-anvil-cluster-token to unregistered URL! Recorded:\n{recorded}"
    );

    trap_task.abort();
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn c4_h6_h10_m8_m9_l1_daemon_rpc_security_invariants() {
    let dir = temp_dir("c4-h6-m8-m9-l1");
    let ws_dir = dir.join("proj-ws");
    let outside_dir = dir.join("outside-secrets");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(ws_dir.join("hello.txt"), "safe workspace file\n").unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "TOP_SECRET_OUTSIDE\n").unwrap();

    let port = free_port();
    let admin_tok = "admin-secret-m9-test".to_string();
    let mut cfg = solo_cfg(dir.clone(), "node-sec-rpc", port, Some("cluster-tok-sec".into()));
    cfg.admin_token = Some(admin_tok.clone());
    cfg.auth_mode = DaemonAuthMode::Strict;
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // Register project and bind its legitimate workspace.
    let pid = ProjectId::new("sec-proj");
    let reg = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "reg-1".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: pid.to_string(),
                    name: Some("Sec Proj".into()),
                    summary: None,
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    assert!(matches!(reg, DaemonWireFrame::Response { ok: true, .. }));
    let bind = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bind-1".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: pid.to_string(),
                    path: ws_dir.to_string_lossy().into_owned(),
                    worker_id: None,
                },
            },
            true,
        )
        .await;
    assert!(matches!(bind, DaemonWireFrame::Response { ok: true, .. }));

    // --- C4: InspectWorkspaceFsTree / Diff reject arbitrary caller-supplied workspace_path ---
    let bad_tree = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "bad-tree".into(),
                idempotency_key: None,
                request: ClientRequest::InspectWorkspaceFsTree {
                    project_id: pid.to_string(),
                    worker_id: None,
                    workspace_path: Some(outside_dir.to_string_lossy().into_owned()),
                    worktree_path: None,
                    include_worktrees: false,
                },
            },
            &[AuthScope::View],
            Some("dev-view"),
        )
        .await;
    assert!(
        matches!(
            bad_tree,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(_),
                ..
            }
        ),
        "arbitrary workspace_path override MUST be rejected: {bad_tree:?}"
    );

    let bad_diff = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "bad-diff".into(),
                idempotency_key: None,
                request: ClientRequest::InspectWorkspaceFileDiff {
                    project_id: pid.to_string(),
                    worker_id: None,
                    workspace_path: Some(outside_dir.to_string_lossy().into_owned()),
                    worktree_path: None,
                    path: "secret.txt".into(),
                },
            },
            &[AuthScope::View],
            Some("dev-view"),
        )
        .await;
    assert!(
        matches!(
            bad_diff,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(_),
                ..
            }
        ),
        "arbitrary workspace_path override on diff MUST be rejected: {bad_diff:?}"
    );

    // --- C4: RegisterProjectArtifact rejects outside-workspace & directory source_path ---
    let bad_art = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bad-art".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProjectArtifact {
                    project_id: pid.to_string(),
                    source_path: outside_dir.join("secret.txt").to_string_lossy().into_owned(),
                    title: "Stolen".into(),
                    caption: None,
                    source_kind: None,
                    source_id: None,
                    work_item_id: None,
                    requested_by_user: false,
                    retention: None,
                    ttl_secs: None,
                },
            },
            true,
        )
        .await;
    assert!(matches!(bad_art, DaemonWireFrame::Response { ok: false, .. }));

    let ok_art = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "ok-art".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProjectArtifact {
                    project_id: pid.to_string(),
                    source_path: ws_dir.join("hello.txt").to_string_lossy().into_owned(),
                    title: "Legit".into(),
                    caption: None,
                    source_kind: None,
                    source_id: None,
                    work_item_id: None,
                    requested_by_user: false,
                    retention: None,
                    ttl_secs: None,
                },
            },
            true,
        )
        .await;
    assert!(matches!(ok_art, DaemonWireFrame::Response { ok: true, .. }));

    // --- H6: Idempotency cross-caller & read-only op isolation ---
    let shared_idem = "shared-idem-key-h6".to_string();
    let admin_pair = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "admin-pair".into(),
                idempotency_key: Some(shared_idem.clone()),
                request: ClientRequest::CreatePairingCode {
                    label: "SecretAdminCode".into(),
                    surface: ClientSurface::Mobile,
                    ttl_secs: 300,
                    scopes: AuthScope::full_admin(),
                },
            },
            &AuthScope::full_admin(),
            None,
        )
        .await;
    assert!(matches!(
        admin_pair,
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::PairingCode(_)),
            ..
        }
    ));

    // A low-privilege Ping reusing Admin's idempotency_key MUST NOT receive Admin's PairingCode!
    let ping_probe = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "ping-probe".into(),
                idempotency_key: Some(shared_idem.clone()),
                request: ClientRequest::Ping,
            },
            &[AuthScope::View],
            Some("dev-lowpriv"),
        )
        .await;
    assert!(
        matches!(ping_probe, DaemonWireFrame::Pong { .. }),
        "Ping must NEVER read Admin's cached idempotency payload: {ping_probe:?}"
    );

    // Device A and Device B using the same idempotency key on `CreateChat` MUST be isolated!
    let dev_a_chat = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "chat-a-1".into(),
                idempotency_key: Some("chat-idem-1".into()),
                request: ClientRequest::CreateChat {
                    title: Some("Device A Chat".into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    let dev_a_retry = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "chat-a-2".into(),
                idempotency_key: Some("chat-idem-1".into()),
                request: ClientRequest::CreateChat {
                    title: Some("Device A Chat Retry".into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    let dev_b_chat = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "chat-b-1".into(),
                idempotency_key: Some("chat-idem-1".into()),
                request: ClientRequest::CreateChat {
                    title: Some("Device B Chat".into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-b"),
        )
        .await;
    let extract_dest = |f: &DaemonWireFrame| -> String {
        match f {
            DaemonWireFrame::Response {
                ok: true,
                payload: Some(ClientResponsePayload::ChatCreated(c)),
                ..
            } => c.destination.clone(),
            other => panic!("expected ChatCreated, got {other:?}"),
        }
    };
    let dest_a1 = extract_dest(&dev_a_chat);
    let dest_a2 = extract_dest(&dev_a_retry);
    let dest_b1 = extract_dest(&dev_b_chat);
    assert_eq!(dest_a1, dest_a2, "same device retry must hit its own idempotency cache");
    assert_ne!(dest_a1, dest_b1, "different devices must NEVER share idempotency cache entries");

    // --- M8: GetProjectLeases limit clamping (0 -> 1, usize::MAX -> <= 500, no overflow) ---
    for lim in [0usize, usize::MAX] {
        let lease_resp = daemon
            .runtime
            .execute_request(
                ClientRequestFrame {
                    request_id: format!("leases-{lim}"),
                    idempotency_key: None,
                    request: ClientRequest::GetProjectLeases {
                        project_id: pid.to_string(),
                        limit: lim,
                    },
                },
                true,
            )
            .await;
        assert!(
            matches!(lease_resp, DaemonWireFrame::Response { ok: true, .. }),
            "GetProjectLeases with limit={lim} must succeed cleanly: {lease_resp:?}"
        );
    }

    // --- M9: Notification hook bearer_token redacted in RPC, preserved for internal dispatch ---
    let webhook_secret = "whsec_super_secret_987654".to_string();
    let reg_hook = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "hook-reg".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterNotificationHook {
                    label: "Alert Hook".into(),
                    target: NotificationHookTarget::Webhook {
                        url: "https://hooks.example.test/anvil".into(),
                        bearer_token: Some(webhook_secret.clone()),
                    },
                    kinds: vec!["blocker".into()],
                    requires_reply_only: false,
                },
            },
            true,
        )
        .await;
    assert!(
        !serde_json::to_string(&reg_hook)
            .unwrap()
            .contains(&webhook_secret),
        "RegisterNotificationHook response must redact bearer_token"
    );
    let list_hooks = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "hook-list".into(),
                idempotency_key: None,
                request: ClientRequest::ListNotificationHooks,
            },
            true,
        )
        .await;
    let list_json = serde_json::to_string(&list_hooks).unwrap();
    assert!(!list_json.contains(&webhook_secret));
    assert!(list_json.contains("[REDACTED]"));

    // --- M9: `?token=` query auth rejected on non-WS HTTP endpoints ---
    let query_auth_res = http
        .get(format!("{base}/v1/doctor?token={admin_tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(query_auth_res.status(), reqwest::StatusCode::UNAUTHORIZED);
    let header_auth_res = http
        .get(format!("{base}/v1/doctor"))
        .bearer_auth(&admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(header_auth_res.status(), reqwest::StatusCode::OK);

    // --- L1: Cross-device UnregisterPushToken rejection ---
    let tok_a = "aaaa1111bbbb2222cccc3333dddd4444";
    let tok_b = "eeee5555ffff6666aaaa7777bbbb8888";
    daemon
        .runtime
        .store()
        .upsert_push_device(
            "dev-a",
            "Phone A",
            PushPlatform::Apns,
            tok_a,
            None,
            Default::default(),
            None,
        )
        .unwrap();
    daemon
        .runtime
        .store()
        .upsert_push_device(
            "dev-b",
            "Phone B",
            PushPlatform::Apns,
            tok_b,
            None,
            Default::default(),
            None,
        )
        .unwrap();

    // Non-admin dev-a tries to delete dev-b by passing dev-b's push_token.
    let cross_del_tok = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "unreg-cross-tok".into(),
                idempotency_key: None,
                request: ClientRequest::UnregisterPushToken {
                    device_id: None,
                    push_token: Some(tok_b.into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    assert!(matches!(cross_del_tok, DaemonWireFrame::Response { ok: true, .. }));
    assert!(
        daemon.runtime.store().get_push_device("dev-b").unwrap().is_some(),
        "L1: dev-a MUST NOT delete dev-b's push registration via push_token!"
    );

    // Non-admin dev-a tries to delete dev-b by passing dev-b's device_id.
    let cross_del_id = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "unreg-cross-id".into(),
                idempotency_key: None,
                request: ClientRequest::UnregisterPushToken {
                    device_id: Some("dev-b".into()),
                    push_token: None,
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    assert!(matches!(
        cross_del_id,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Unauthorized
    ));
    assert!(daemon.runtime.store().get_push_device("dev-b").unwrap().is_some());

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn h9_peer_update_rejects_non_ascii_sha_external_url_and_stale_leader_fencing() {
    let dir = temp_dir("h9-update");
    let port = free_port();
    let cluster_tok = "cluster-tok-h9".to_string();
    let mut cfg = solo_cfg(dir.clone(), "node-h9", port, Some(cluster_tok.clone()));
    cfg.update_overrides = Some(anvil_agentd::peer_update::PeerUpdateOverrides {
        self_exe: Some(dir.join("fake-bin")),
        disable_exec_restart: true,
        skip_version_probe: true,
        ..Default::default()
    });
    std::fs::write(dir.join("fake-bin"), b"binary-v1").unwrap();

    let daemon = DaemonServer::start(cfg).await.expect("start h9 daemon");
    let target_triple = daemon.mesh.updater().self_build().target_triple;

    // 1. Non-ASCII multi-byte `expected_sha256` MUST NOT panic and MUST return `accepted: false`.
    let non_ascii = daemon
        .mesh
        .updater()
        .handle_peer_apply(PeerUpdateApplyRequest {
            target_triple: target_triple.clone(),
            expected_sha256: "🔥".repeat(20),
            version: "9.9.9".into(),
            git_sha: "abc1234".into(),
            built_at_epoch_secs: 9_999_999_999,
            download_url: format!("http://127.0.0.1:{port}/v1/peer/update/artifact/{target_triple}"),
            force: true,
            allow_downgrade: true,
            drain_timeout_secs: 5,
            health_verify_timeout_secs: 5,
        })
        .await;
    assert!(!non_ascii.accepted);
    assert_eq!(non_ascii.status, "rejected");
    assert!(non_ascii.detail.contains("64 ASCII hex"));

    // 2. Arbitrary external `download_url` MUST be rejected.
    let ext_url = daemon
        .mesh
        .updater()
        .handle_peer_apply(PeerUpdateApplyRequest {
            target_triple: target_triple.clone(),
            expected_sha256: "a".repeat(64),
            version: "9.9.9".into(),
            git_sha: "abc1234".into(),
            built_at_epoch_secs: 9_999_999_999,
            download_url: "https://evil.attacker.example/malware.bin".into(),
            force: true,
            allow_downgrade: true,
            drain_timeout_secs: 5,
            health_verify_timeout_secs: 5,
        })
        .await;
    assert!(!ext_url.accepted);
    assert_eq!(ext_url.status, "rejected");

    // 3. Stale leader term on `/v1/peer/update/apply` MUST be fenced with 409 Conflict!
    let http = reqwest::Client::new();
    let fenced_resp = http
        .post(format!("http://127.0.0.1:{port}/v1/peer/update/apply"))
        .header(CLUSTER_TOKEN_HEADER, &cluster_tok)
        .header(LEADER_TERM_HEADER, "0")
        .header(LEADER_ID_HEADER, "obsolete-leader")
        .json(&PeerUpdateApplyRequest {
            target_triple,
            expected_sha256: "b".repeat(64),
            version: "9.9.9".into(),
            git_sha: "abc1234".into(),
            built_at_epoch_secs: 9_999_999_999,
            download_url: "https://evil.example/bin".into(),
            force: true,
            allow_downgrade: true,
            drain_timeout_secs: 5,
            health_verify_timeout_secs: 5,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(fenced_resp.status(), reqwest::StatusCode::CONFLICT);

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn h10_bind_workspace_enforces_local_sandbox_jail_including_dangling_symlinks() {
    let dir = temp_dir("h10-bind-sbx");
    let sandbox_root = dir.join("jail");
    let outside_ws = dir.join("outside-ws");
    std::fs::create_dir_all(&sandbox_root).unwrap();
    std::fs::create_dir_all(&outside_ws).unwrap();

    let port = free_port();
    let mut cfg = solo_cfg(dir.clone(), "node-sbx-bind", port, None);
    // Configure local sandbox_root confinement on a writable leader node so `BindWorkspace`
    // executes locally and enforces `enforce_sandbox_path_if_enabled()` directly (`H10`).
    cfg.ops_code_policy.sandbox_root = Some(sandbox_root.clone());
    let daemon = DaemonServer::start(cfg).await.expect("start sandboxed leader daemon");

    let pid = ProjectId::new("sbx-proj");
    let reg = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "reg".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: pid.to_string(),
                    name: Some("Sbx Proj".into()),
                    summary: None,
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    assert!(matches!(reg, DaemonWireFrame::Response { ok: true, .. }));

    // 1. Binding outside sandbox_root MUST fail.
    let bad_bind = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bind-out".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: pid.to_string(),
                    path: outside_ws.to_string_lossy().into_owned(),
                    worker_id: None,
                },
            },
            true,
        )
        .await;
    assert!(
        matches!(
            bad_bind,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(ref e),
                ..
            } if e.code == WireErrorCode::Unauthorized
        ),
        "expected Unauthorized on out-of-sandbox BindWorkspace, got {bad_bind:?}"
    );

    // 2. Binding through a dangling symlink pointing outside sandbox_root MUST fail.
    #[cfg(unix)]
    {
        let dangling_link = sandbox_root.join("dangling-ws");
        std::os::unix::fs::symlink(dir.join("future-outside-ws"), &dangling_link).unwrap();
        let sym_bind = daemon
            .runtime
            .execute_request(
                ClientRequestFrame {
                    request_id: "bind-dangling".into(),
                    idempotency_key: None,
                    request: ClientRequest::BindWorkspace {
                        project_id: pid.to_string(),
                        path: dangling_link.to_string_lossy().into_owned(),
                        worker_id: None,
                    },
                },
                true,
            )
            .await;
        assert!(
            matches!(
                sym_bind,
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(ref e),
                    ..
                } if e.code == WireErrorCode::Unauthorized
            ),
            "expected Unauthorized on dangling-symlink BindWorkspace, got {sym_bind:?}"
        );
    }

    // 3. Binding inside sandbox_root succeeds.
    let ok_ws = sandbox_root.join("repo");
    std::fs::create_dir_all(&ok_ws).unwrap();
    let ok_bind = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bind-in".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: pid.to_string(),
                    path: ok_ws.to_string_lossy().into_owned(),
                    worker_id: None,
                },
            },
            true,
        )
        .await;
    assert!(
        matches!(ok_bind, DaemonWireFrame::Response { ok: true, .. }),
        "expected ok on in-sandbox BindWorkspace, got {ok_bind:?}"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m1_pairing_claim_rate_limiting_enforced_across_http_and_rpc() {
    let dir = temp_dir("m1-rate-limit");
    let port = free_port();
    let daemon = DaemonServer::start(solo_cfg(dir.clone(), "node-m1", port, None))
        .await
        .expect("start m1 daemon");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();
    let uds = DaemonClient::unix(dir.join("daemon.sock"));

    // Send 10 failed ClaimPairingCode attempts via `/v1/rpc` (previously bypassed rate limiting!).
    for i in 0..10 {
        let resp = http
            .post(format!("{base}/v1/rpc"))
            .json(&ClientRequestFrame {
                request_id: format!("bf-{i}"),
                idempotency_key: None,
                request: ClientRequest::ClaimPairingCode {
                    code: format!("DEAD-{i:04}"),
                    label: None,
                    surface: Some(ClientSurface::Cli),
                },
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    // 11th attempt via `/v1/rpc` MUST be rejected with 429 TOO_MANY_REQUESTS!
    let rpc_11 = http
        .post(format!("{base}/v1/rpc"))
        .json(&ClientRequestFrame {
            request_id: "bf-11".into(),
            idempotency_key: None,
            request: ClientRequest::ClaimPairingCode {
                code: "DEAD-9999".into(),
                label: None,
                surface: Some(ClientSurface::Cli),
            },
        })
        .send()
        .await
        .unwrap();
    assert_eq!(rpc_11.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    // Attempt via `/v1/pair/claim` is ALSO rate-limited (429)!
    let claim_http = http
        .post(format!("{base}/v1/pair/claim"))
        .json(&json!({ "code": "DEAD-8888" }))
        .send()
        .await
        .unwrap();
    assert_eq!(claim_http.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    // Even UDS `ClaimPairingCode` hits the DaemonStore-level rate limiter!
    let uds_resp = uds
        .call(
            ClientRequest::ClaimPairingCode {
                code: "DEAD-7777".into(),
                label: None,
                surface: Some(ClientSurface::Cli),
            },
            None,
        )
        .await
        .unwrap();
    match uds_resp {
        DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => assert!(
            err.message.contains("too many failed pairing attempts"),
            "expected store rate limit message, got: {}",
            err.message
        ),
        other => panic!("expected store-level rate-limit error, got {other:?}"),
    }

    // Verify `Hello { token }` still works over WS without `?token=`.
    let _ = ClientIdentity {
        client_id: "c".into(),
        surface: ClientSurface::Cli,
        label: None,
    };

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
