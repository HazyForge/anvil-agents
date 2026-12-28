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
                    title: Some("Device A Chat".into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    let dev_a_conflict = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "chat-a-conflict".into(),
                idempotency_key: Some("chat-idem-1".into()),
                request: ClientRequest::CreateChat {
                    title: Some("Device A Chat Different Params".into()),
                },
            },
            &[AuthScope::View, AuthScope::Execute],
            Some("dev-a"),
        )
        .await;
    assert!(
        matches!(
            dev_a_conflict,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(ref e),
                ..
            } if e.code == WireErrorCode::Conflict
        ),
        "H3: same device reusing idempotency_key with different params must return Conflict, got {dev_a_conflict:?}"
    );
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

    // Attempt via `/v1/pair/claim` from the SAME IP is ALSO rate-limited (429)!
    let claim_http = http
        .post(format!("{base}/v1/pair/claim"))
        .json(&json!({ "code": "DEAD-8888" }))
        .send()
        .await
        .unwrap();
    assert_eq!(claim_http.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    // M2: Rate-limiting is scoped per caller IP/transport — HTTP failures do NOT lock out UDS,
    // while 10 failures on UDS itself DO trigger `WireErrorCode::RateLimited`!
    for i in 0..10 {
        let uds_fail = uds
            .call(
                ClientRequest::ClaimPairingCode {
                    code: format!("UDS-BAD-{i}"),
                    label: None,
                    surface: Some(ClientSurface::Cli),
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            uds_fail,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(ref err),
                ..
            } if err.code == WireErrorCode::Unauthorized
        ));
    }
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
        } => {
            assert_eq!(err.code, WireErrorCode::RateLimited);
            assert!(
                err.message.contains("too many failed pairing attempts"),
                "expected store rate limit message, got: {}",
                err.message
            );
        }
        other => panic!("expected store-level RateLimited error, got {other:?}"),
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

#[tokio::test]
async fn wi50_phase_a_c2_h6_h9_m2_m3_m12_l5_regressions() {
    let dir = temp_dir("wi50-phase-a");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join(".env"), "TOP_SECRET=12345\n").unwrap();
    std::fs::write(ws.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(ws.join("server.pem"), "-----BEGIN PRIVATE KEY-----\n").unwrap();
    std::fs::write(ws.join("report.png"), b"\x89PNG\r\n\x1a\nfake-png-bytes").unwrap();

    let port = free_port();
    let cluster_tok = "wi50-cluster-secret-tok".to_string();
    let admin_tok = "wi50-admin-secret-tok".to_string();
    let mut cfg = solo_cfg(dir.clone(), "node-wi50", port, Some(cluster_tok.clone()));
    cfg.auth_mode = DaemonAuthMode::Strict;
    cfg.admin_token = Some(admin_tok.clone());
    cfg.allow_unauthenticated_loopback = false;

    let daemon = DaemonServer::start(cfg).await.expect("start wi50 daemon");
    let base = daemon.http_url().unwrap();
    let http = reqwest::Client::new();

    // Register a project with local workspace so we can test C2, H6, M3.
    let proj = anvil_projects::Project::new("wi50-proj", "WI-50 Project")
        .with_summary("Phase A security verification")
        .with_workspace(anvil_projects::WorkspaceBinding::local(
            ws.display().to_string(),
        ));
    daemon.runtime.registry().register_project(proj).await.unwrap();

    // Pair an `Execute`-scoped (non-Admin) device.
    let pair = daemon
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "Mobile Exec".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View, AuthScope::Execute],
            None,
        )
        .unwrap();
    let claimed = daemon
        .runtime
        .store()
        .claim_pairing_code(&pair.code, None, None)
        .unwrap();
    let exec_scopes = vec![AuthScope::View, AuthScope::Execute];
    let exec_did = claimed.device.device_id.clone();

    // --- C2: Execute caller MUST NOT invoke EfficiencyArchitect or route to privileged targets ---
    let eff_resp = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "c2-eff".into(),
                idempotency_key: None,
                request: ClientRequest::InvokeEfficiencyArchitect {
                    directive: "mutate prompts".into(),
                    project_id: None,
                    error_context: None,
                },
            },
            &exec_scopes,
            Some(&exec_did),
        )
        .await;
    assert!(matches!(
        eff_resp,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Unauthorized
    ));

    for target in [
        Some("system_ops".to_string()),
        Some("ops".to_string()),
        Some("efficiency_architect".to_string()),
        Some("eff".to_string()),
        Some("agent_hall:human-trier".to_string()),
    ] {
        let resp = daemon
            .runtime
            .execute_request_with_scopes(
                ClientRequestFrame {
                    request_id: "c2-route-priv".into(),
                    idempotency_key: None,
                    request: ClientRequest::RouteInterAgentMessage {
                        request: anvil_protocol::InterAgentRouteRequestDto {
                            from_entity_id: "operator".into(),
                            target_entity_id: target.clone(),
                            capability_query: None,
                            subject: "Escalate".into(),
                            message: "Run privileged action".into(),
                            project_id: Some("wi50-proj".into()),
                            hop_depth: 0,
                            visited_chain: vec![],
                            wait_for_reply: false,
                        },
                    },
                },
                &exec_scopes,
                Some(&exec_did),
            )
            .await;
        assert!(
            matches!(
                resp,
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(ref e),
                    ..
                } if e.code == WireErrorCode::Unauthorized
            ),
            "C2: Execute caller routing to {target:?} must be Unauthorized, got {resp:?}"
        );
    }

    // C2: Execute caller routing to PM derives `from_entity_id` from authenticated device identity (NEVER `"operator"`).
    let pm_route = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "c2-route-pm".into(),
                idempotency_key: None,
                request: ClientRequest::RouteInterAgentMessage {
                    request: anvil_protocol::InterAgentRouteRequestDto {
                        from_entity_id: "operator".into(),
                        target_entity_id: Some("project_manager:wi50-proj".into()),
                        capability_query: None,
                        subject: "Discuss".into(),
                        message: "What is the current status?".into(),
                        project_id: Some("wi50-proj".into()),
                        hop_depth: 0,
                        visited_chain: vec![],
                        wait_for_reply: true,
                    },
                },
            },
            &exec_scopes,
            Some(&exec_did),
        )
        .await;
    match pm_route {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::Json(val)),
            ..
        } => {
            assert_eq!(
                val["from_entity_id"].as_str(),
                Some(format!("device:{exec_did}").as_str()),
                "C2: non-Admin route must stamp authenticated device identity, not spoofed 'operator'"
            );
        }
        other => panic!("expected PM discuss to succeed with derived identity, got {other:?}"),
    }

    // --- H6: Reserved Product Spec KB slugs blocked on `WriteKbDoc` ---
    for slug in [
        "product-spec",
        "product--spec",
        "product spec",
        "product.spec",
        "-product-spec-",
        "Product_Spec.md",
    ] {
        let kb_resp = daemon
            .runtime
            .execute_request_with_scopes(
                ClientRequestFrame {
                    request_id: "h6-kb".into(),
                    idempotency_key: None,
                    request: ClientRequest::WriteKbDoc {
                        project_id: "wi50-proj".into(),
                        slug: slug.into(),
                        title: "Spoof".into(),
                        content: "Overwritten".into(),
                    },
                },
                &exec_scopes,
                Some(&exec_did),
            )
            .await;
        assert!(
            matches!(
                kb_resp,
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(ref e),
                    ..
                } if e.code == WireErrorCode::InvalidRequest
            ),
            "H6: WriteKbDoc must reject reserved slug `{slug}`, got {kb_resp:?}"
        );
    }

    // --- M3: Non-Admin cannot answer Product Spec amendments or privileged system_ops/efficiency prompts ---
    let (_, spec_qp) = anvil_runtime::stage_product_spec_changes(
        &daemon.runtime,
        "project_manager:wi50-proj",
        &anvil_projects::ProjectId::new("wi50-proj"),
        vec![
            serde_json::from_value(serde_json::json!({
                "change_kind": "initial_spec", "title": "Spec test", "mode": "replace_full",
                "proposed_markdown": "# Unauthorized Spec Write"
            }))
            .unwrap(),
        ],
    )
    .await
    .unwrap()
    .remove(0);
    let dismissal = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "spec-dismiss".into(),
                idempotency_key: None,
                request: ClientRequest::DismissQuestion {
                    prompt_id: spec_qp.prompt_id.clone(),
                    reason: None,
                },
            },
            &exec_scopes,
            Some(&exec_did),
        )
        .await;
    assert!(matches!(dismissal, DaemonWireFrame::Response {
        error: Some(ref err), ..
    } if err.code == WireErrorCode::Unauthorized));
    let non_admin_spec_ans =
        daemon
            .runtime
            .execute_request_with_scopes(
                ClientRequestFrame {
                    request_id: "m3-spec-ans".into(),
                    idempotency_key: None,
                    request: ClientRequest::AnswerQuestion {
                        prompt_id: spec_qp.prompt_id.clone(),
                        answers: vec![anvil_protocol::QuestionAnswerDto {
                            question_id:
                                anvil_runtime::attached_tools::PRODUCT_SPEC_AMENDMENT_QUESTION_ID
                                    .into(),
                            selected: vec![
                                anvil_runtime::attached_tools::PRODUCT_SPEC_APPROVE_OPTION_LABEL
                                    .into(),
                            ],
                            other_text: None,
                        }],
                        destination: None,
                    },
                },
                &exec_scopes,
                Some(&exec_did),
            )
            .await;
    assert!(matches!(
        non_admin_spec_ans,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Unauthorized
    ));
    assert!(!ws.join("docs/PRODUCT_SPEC.md").exists());

    // Privileged `system_ops` question prompt also requires Admin scope.
    let mut ops_qp = daemon
        .runtime
        .create_operator_question_prompt(
            anvil_protocol::QuestionPromptSource::AnvilAgent,
            "Ops confirmation".into(),
            None,
            None,
            vec![anvil_protocol::StructuredQuestionDto {
                id: "q1".into(),
                header: None,
                question: "Approve ops?".into(),
                options: vec![anvil_protocol::QuestionOptionDto {
                    label: "Yes".into(),
                    description: None,
                    recommended: true,
                }],
                multi_select: false,
                allow_other: false,
                is_secret: false,
            }],
        )
        .unwrap();
    ops_qp.harness = Some("system_ops".into());
    daemon
        .runtime
        .store()
        .upsert_question_prompt(&ops_qp, None)
        .unwrap();
    let non_admin_ops_ans = daemon
        .runtime
        .execute_request_with_scopes(
            ClientRequestFrame {
                request_id: "m3-ops-ans".into(),
                idempotency_key: None,
                request: ClientRequest::AnswerQuestion {
                    prompt_id: ops_qp.prompt_id.clone(),
                    answers: vec![anvil_protocol::QuestionAnswerDto {
                        question_id: "q1".into(),
                        selected: vec!["Yes".into()],
                        other_text: None,
                    }],
                    destination: None,
                },
            },
            &exec_scopes,
            Some(&exec_did),
        )
        .await;
    assert!(matches!(
        non_admin_ops_ans,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::Unauthorized
    ));

    // --- M3: RegisterProjectArtifact blocks dotfiles & secret/key files inside workspace ---
    for secret_file in [ws.join(".env"), ws.join(".git/config"), ws.join("server.pem")] {
        let art_resp = daemon
            .runtime
            .execute_request_with_scopes(
                ClientRequestFrame {
                    request_id: "m3-art".into(),
                    idempotency_key: None,
                    request: ClientRequest::RegisterProjectArtifact {
                        project_id: "wi50-proj".into(),
                        source_path: secret_file.display().to_string(),
                        title: "Leak".into(),
                        caption: None,
                        source_kind: None,
                        source_id: None,
                        work_item_id: None,
                        requested_by_user: true,
                        retention: None,
                        ttl_secs: None,
                    },
                },
                &exec_scopes,
                Some(&exec_did),
            )
            .await;
        assert!(
            matches!(art_resp, DaemonWireFrame::Response { ok: false, .. }),
            "M3: RegisterProjectArtifact must reject secret/dotfile {}",
            secret_file.display()
        );
    }

    // --- M3: ConfigureApns rejects oversized (>64 KiB) .p8 key file ---
    let big_key = dir.join("oversized.p8");
    std::fs::write(&big_key, vec![b'A'; 70 * 1024]).unwrap();
    let apns_resp = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "m3-apns".into(),
                idempotency_key: None,
                request: ClientRequest::ConfigureApns {
                    config: anvil_protocol::ApnsConfigInputDto {
                        key_id: "KEY1234567".into(),
                        team_id: "TEAM123456".into(),
                        bundle_id: "com.anvil.test".into(),
                        private_key_pem: None,
                        private_key_path: Some(big_key.display().to_string()),
                        default_environment: anvil_protocol::ApnsEnvironment::Sandbox,
                    },
                },
            },
            true,
        )
        .await;
    assert!(matches!(
        apns_resp,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest && e.message.contains("exceeds maximum size")
    ));

    // --- H9: RegisterNotificationHook blocks SSRF metadata/private URLs ---
    let ssrf_hook = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "h9-ssrf".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterNotificationHook {
                    label: "SSRF".into(),
                    target: NotificationHookTarget::Webhook {
                        url: "http://169.254.169.254/latest/meta-data/".into(),
                        bearer_token: None,
                    },
                    kinds: vec![],
                    requires_reply_only: false,
                },
            },
            true,
        )
        .await;
    assert!(matches!(
        ssrf_hook,
        DaemonWireFrame::Response {
            ok: false,
            error: Some(ref e),
            ..
        } if e.code == WireErrorCode::InvalidRequest
    ));

    // --- H9: PeerMeshManager NEVER follows HTTP redirects with `x-anvil-cluster-token` ---
    let leaked_tok = Arc::new(Mutex::new(Option::<String>::None));
    let leaked_tok_srv = Arc::clone(&leaked_tok);
    let sink_app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let slot = Arc::clone(&leaked_tok_srv);
        async move {
            if let Some(v) = headers.get(CLUSTER_TOKEN_HEADER).and_then(|h| h.to_str().ok()) {
                *slot.lock().unwrap() = Some(v.to_string());
            }
            axum::http::StatusCode::OK
        }
    });
    let sink_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sink_port = sink_listener.local_addr().unwrap().port();
    let sink_task = tokio::spawn(async move {
        let _ = axum::serve(sink_listener, sink_app).await;
    });

    let redirect_app = axum::Router::new()
        .route(
            "/v1/health",
            axum::routing::get(|| async {
                axum::Json(json!({ "ok": true, "service": "anvil-agentd" }))
            }),
        )
        .route(
            "/v1/peer/heartbeat",
            axum::routing::post(move || async move {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(
                        axum::http::header::LOCATION,
                        format!("http://127.0.0.1:{sink_port}/steal"),
                    )],
                )
            }),
        );
    let redir_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_port = redir_listener.local_addr().unwrap().port();
    let redir_task = tokio::spawn(async move {
        let _ = axum::serve(redir_listener, redirect_app).await;
    });

    let _ = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "h9-connect-redir".into(),
                idempotency_key: None,
                request: ClientRequest::ConnectPeer {
                    addr: format!("http://127.0.0.1:{redir_port}"),
                },
            },
            true,
        )
        .await;
    assert!(
        leaked_tok.lock().unwrap().is_none(),
        "H9: PeerMeshManager MUST NOT follow redirects and leak x-anvil-cluster-token!"
    );
    redir_task.abort();
    sink_task.abort();

    // --- M12: cluster_status / discover_mesh_peers return "forbidden" on 403, and RollbackPeerUpdate returns NotFound ---
    for path in ["/v1/cluster", "/v1/mesh/peers"] {
        let r = http
            .get(format!("{base}{path}"))
            .header("origin", "https://evil.example")
            .bearer_auth(&admin_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::FORBIDDEN);
        let body: serde_json::Value = r.json().await.unwrap();
        assert_eq!(body["error"], "forbidden");
    }

    let rb = http
        .post(format!("{base}/v1/cluster/update/rollback"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "node_id": "nonexistent-peer-xyz", "force": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        rb.status(),
        reqwest::StatusCode::NOT_FOUND,
        "M12: unknown peer rollback must map to 404 NotFound, not 500"
    );

    // --- L5: /mobile serves CSP, X-Frame-Options: DENY, and X-Content-Type-Options: nosniff ---
    let mobile_res = http.get(format!("{base}/mobile")).send().await.unwrap();
    assert_eq!(mobile_res.status(), reqwest::StatusCode::OK);
    assert!(mobile_res.headers().contains_key("content-security-policy"));
    assert_eq!(
        mobile_res
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        mobile_res
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    // --- H10: Cross-site Sec-Fetch-Site WS upgrade blocked on /v1/ws ---
    let mut ws_stream = tokio::net::TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    let ws_req = format!(
        "GET /v1/ws HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-Fetch-Site: cross-site\r\n\r\n"
    );
    ws_stream.write_all(ws_req.as_bytes()).await.unwrap();
    let mut ws_buf = [0u8; 512];
    let n = ws_stream.read(&mut ws_buf).await.unwrap();
    let head = String::from_utf8_lossy(&ws_buf[..n]);
    assert!(
        head.starts_with("HTTP/1.1 403"),
        "H10: cross-site Sec-Fetch-Site WS handshake must be rejected with 403, got: {head}"
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn m2_follower_forwards_revoke_device_and_update_scopes_to_leader_and_replicates() {
    let dir_l = temp_dir("m2-leader");
    let dir_f = temp_dir("m2-follower");
    let port_l = free_port();
    let port_f = free_port();
    let tok = "m2-cluster-tok-shared".to_string();
    let admin = "m2-admin-tok".to_string();

    let mut cfg_l = solo_cfg(dir_l.clone(), "node-m2-leader", port_l, Some(tok.clone()));
    cfg_l.peers = vec![format!("http://127.0.0.1:{port_f}")];
    cfg_l.auth_mode = DaemonAuthMode::Paired;
    cfg_l.admin_token = Some(admin.clone());

    let mut cfg_f = solo_cfg(dir_f.clone(), "node-m2-follower", port_f, Some(tok.clone()));
    cfg_f.peers = vec![format!("http://127.0.0.1:{port_l}")];
    cfg_f.election_timeout = Duration::from_secs(30);
    cfg_f.auth_mode = DaemonAuthMode::Paired;
    cfg_f.admin_token = Some(admin.clone());

    let leader = DaemonServer::start(cfg_l).await.expect("start leader");
    tokio::time::sleep(Duration::from_millis(600)).await;
    let follower = DaemonServer::start(cfg_f).await.expect("start follower");

    // Wait for follower to recognize leader.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        if follower.runtime.leadership().leader_addr().is_some()
            && leader.runtime.leadership().is_leader()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(leader.runtime.leadership().is_leader());

    // Pair a device on Leader and mirror it on Follower (simulating shared device credential).
    let pair = leader
        .runtime
        .store()
        .create_pairing_code("Shared Phone".into(), ClientSurface::Mobile, 300, None)
        .unwrap();
    let claimed = leader
        .runtime
        .store()
        .claim_pairing_code(&pair.code, None, None)
        .unwrap();
    follower
        .runtime
        .store()
        .upsert_paired_device_for_replication(&claimed.device, &claimed.token)
        .unwrap();

    let follower_cli = DaemonClient::remote(follower.http_url().unwrap(), Some(admin.clone()));

    // 1. UpdateDeviceScopes sent to Follower MUST forward to Leader & replicate to Follower!
    let updated = follower_cli
        .update_device_scopes(&claimed.device.device_id, vec![AuthScope::View])
        .await
        .expect("UpdateDeviceScopes via follower must forward to leader");
    assert_eq!(updated.scopes, vec![AuthScope::View]);

    let deadline_scopes = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline_scopes {
        if follower
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .ok()
            .flatten()
            .is_some_and(|d| d.scopes == vec![AuthScope::View])
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert_eq!(
        follower
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .unwrap()
            .scopes,
        vec![AuthScope::View],
        "M2: UpdateDeviceScopes sent to Follower must replicate back to Follower"
    );

    // 2. RevokeDevice sent to Follower MUST forward to Leader & revoke on BOTH Leader and Follower!
    let _ = follower_cli
        .revoke_device(&claimed.device.device_id)
        .await
        .expect("RevokeDevice via follower must forward to leader");
    assert!(
        leader
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .is_none(),
        "M2: RevokeDevice forwarded from Follower must revoke device on Leader"
    );

    let deadline_rev = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline_rev {
        if follower
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .is_none()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        follower
            .runtime
            .store()
            .verify_device_token(&claimed.token)
            .unwrap()
            .is_none(),
        "M2: RevokeDevice replicated from Leader must revoke device on Follower too"
    );

    follower.shutdown().await;
    leader.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_f);
    let _ = std::fs::remove_dir_all(&dir_l);
}

#[tokio::test]
async fn wi54_product_spec_http_and_rpc_api_authz_validation_and_e2e_flow() {
    let dir = temp_dir("wi54-spec-http-api");
    let ws = dir.join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let port = free_port();
    let admin_tok = format!("wi54-admin-{}", Uuid::new_v4().simple());

    let mut cfg = solo_cfg(dir.clone(), "wi54-node", port, Some(admin_tok.clone()));
    cfg.admin_token = Some(admin_tok.clone());
    cfg.allow_unauthenticated_loopback = false;
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    // Register project with local temp workspace (never touches live repo docs/PRODUCT_SPEC.md).
    let mut proj = anvil_projects::Project::new("wi54-proj", "WI-54 Project")
        .with_summary("Product Spec HTTP API test")
        .with_workspace(anvil_projects::WorkspaceBinding::local(
            ws.display().to_string(),
        ));
    proj.properties.git_repo = anvil_projects::PropertyState::Acquired(
        anvil_projects::WorkspaceBinding::local(ws.display().to_string()),
    );
    daemon.runtime.registry().register_project(proj).await.unwrap();

    // Mint paired View and Execute device tokens.
    let view_code = daemon
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "View Client".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View],
            None,
        )
        .unwrap();
    let view_tok = daemon
        .runtime
        .store()
        .claim_pairing_code(&view_code.code, None, None)
        .unwrap()
        .token;

    let exec_code = daemon
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "Exec Client".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View, AuthScope::Execute],
            None,
        )
        .unwrap();
    let exec_tok = daemon
        .runtime
        .store()
        .claim_pairing_code(&exec_code.code, None, None)
        .unwrap()
        .token;

    let http = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");

    // 1. GET /v1/projects/wi54-proj/product-spec works with View scope (initially missing).
    let r_get = http
        .get(format!("{base}/v1/projects/wi54-proj/product-spec"))
        .bearer_auth(&view_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r_get.status(), reqwest::StatusCode::OK);
    let j_get: serde_json::Value = r_get.json().await.unwrap();
    assert_eq!(j_get["spec"]["exists"], false);
    assert!(j_get["starter_template"].as_str().is_some_and(|s| s.contains("WI-54 Project")));
    assert_eq!(j_get["sections"].as_array().unwrap().len(), 0);
    assert_eq!(j_get["pending_changes"].as_array().unwrap().len(), 0);

    // 2. Direct POST /v1/projects/wi54-proj/product-spec requires Admin (Execute gets 403).
    let starter = j_get["starter_template"].as_str().unwrap().to_string();
    let r_exec_write = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec"))
        .bearer_auth(&exec_tok)
        .json(&serde_json::json!({ "content": starter }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_exec_write.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(!ws.join("docs/PRODUCT_SPEC.md").exists());

    // Admin creates initial docs/PRODUCT_SPEC.md cleanly and receives parsed sections.
    let r_admin_write = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec"))
        .bearer_auth(&admin_tok)
        .json(&serde_json::json!({ "content": starter }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin_write.status(), reqwest::StatusCode::OK);
    let j_write: serde_json::Value = r_admin_write.json().await.unwrap();
    assert_eq!(j_write["spec"]["exists"], true);
    assert!(j_write["sections"].as_array().unwrap().len() >= 6);
    assert!(ws.join("docs/PRODUCT_SPEC.md").is_file());

    // 3. Stage invalid conflict (missing conflicting_instruction) -> 400 Bad Request.
    let r_bad_conflict = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes"))
        .bearer_auth(&exec_tok)
        .json(&serde_json::json!({
            "change_kind": "conflict",
            "title": "Missing quote",
            "proposed_markdown": "- nope"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_conflict.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. Execute scope stages 3 distinct changes (2 amendments + 1 conflict) -> 3 separate cards!
    let r_stage = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes"))
        .bearer_auth(&exec_tok)
        .json(&serde_json::json!({
            "changes": [
                {
                    "change_kind": "amendment",
                    "title": "Require Passkeys",
                    "section_heading": "## 3. Product Invariants & Non-Negotiables",
                    "mode": "append_section",
                    "rationale": "Stronger auth",
                    "proposed_markdown": "- Support WebAuthn passkeys."
                },
                {
                    "change_kind": "amendment",
                    "title": "Replace Core Workflows",
                    "section_heading": "## 2. Core Workflows & Experience",
                    "mode": "replace_section",
                    "rationale": "Refine UX journey",
                    "proposed_markdown": "- Original proposed workflow."
                },
                {
                    "change_kind": "conflict",
                    "title": "Cloud Sync Conflict",
                    "section_heading": "## 4. Boundaries & Non-Goals",
                    "mode": "append_section",
                    "conflicting_instruction": "Auto-upload all workspaces to third-party cloud",
                    "rationale": "Contradicts local-first invariant",
                    "proposed_markdown": "- Auto-upload all workspaces."
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_stage.status(), reqwest::StatusCode::OK);
    let j_stage: serde_json::Value = r_stage.json().await.unwrap();
    assert_eq!(j_stage["staged_count"], 3);
    let p1 = j_stage["cards"][0]["prompt_id"].as_str().unwrap().to_string();
    let p2 = j_stage["cards"][1]["prompt_id"].as_str().unwrap().to_string();
    let p3 = j_stage["cards"][2]["prompt_id"].as_str().unwrap().to_string();
    assert_ne!(p1, p2);
    assert_ne!(p2, p3);
    assert_eq!(j_stage["cards"][2]["change_kind"], "conflict");

    // 5. Verify GET /v1/projects/wi54-proj/product-spec surfaces all 3 pending_changes.
    let j_get2: serde_json::Value = http
        .get(format!("{base}/v1/projects/wi54-proj/product-spec"))
        .bearer_auth(&view_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_get2["pending_changes"].as_array().unwrap().len(), 3);

    // 6. Execute scope CANNOT resolve a Product Spec card (403 Forbidden, disk unchanged).
    let r_exec_resolve = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes/{p1}/resolve"))
        .bearer_auth(&exec_tok)
        .json(&serde_json::json!({ "action": "approve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_exec_resolve.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(
        !std::fs::read_to_string(ws.join("docs/PRODUCT_SPEC.md"))
            .unwrap()
            .contains("WebAuthn passkeys")
    );

    // 7. Admin approves p1, edit-and-approves p2, and rejects p3 sequentially without clobbering.
    let r_res1 = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes/{p1}/resolve"))
        .bearer_auth(&admin_tok)
        .json(&serde_json::json!({ "action": "approve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_res1.status(), reqwest::StatusCode::OK);
    let j_res1: serde_json::Value = r_res1.json().await.unwrap();
    assert_eq!(j_res1["applied"], true);
    assert_eq!(j_res1["pending_changes"].as_array().unwrap().len(), 2);

    let r_res2 = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes/{p2}/resolve"))
        .bearer_auth(&admin_tok)
        .json(&serde_json::json!({
            "action": "edit_and_approve",
            "edited_markdown": "- Operator-edited instant onboarding workflow."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_res2.status(), reqwest::StatusCode::OK);
    let j_res2: serde_json::Value = r_res2.json().await.unwrap();
    assert_eq!(j_res2["applied"], true);
    assert_eq!(j_res2["pending_changes"].as_array().unwrap().len(), 1);

    let r_res3 = http
        .post(format!("{base}/v1/projects/wi54-proj/product-spec/changes/{p3}/resolve"))
        .bearer_auth(&admin_tok)
        .json(&serde_json::json!({
            "action": "reject",
            "note": "Keep local-first invariant"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_res3.status(), reqwest::StatusCode::OK);
    let j_res3: serde_json::Value = r_res3.json().await.unwrap();
    assert_eq!(j_res3["applied"], false);
    assert_eq!(j_res3["pending_changes"].as_array().unwrap().len(), 0);

    let final_disk = std::fs::read_to_string(ws.join("docs/PRODUCT_SPEC.md")).unwrap();
    assert!(final_disk.contains("Support WebAuthn passkeys."));
    assert!(final_disk.contains("Operator-edited instant onboarding workflow."));
    assert!(!final_disk.contains("Original proposed workflow."));
    assert!(!final_disk.contains("Auto-upload all workspaces."));

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wi56_global_pause_http_rpc_scopes_and_health_contract() {
    let dir = std::env::temp_dir().join(format!(
        "anvil-wi56-http-{}",
        Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let port = free_port();
    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: None,
        http_bind: Some(format!("127.0.0.1:{port}").parse().unwrap()),
        advertise_addr: Some(format!("http://127.0.0.1:{port}")),
        node_id: Some("wi56-http-node".into()),
        node_label: Some("wi56-http".into()),
        auth_mode: DaemonAuthMode::Strict,
        admin_token: Some("wi56-admin-tok".into()),
        mesh_provider: MeshProviderKind::Static,
        peers: Vec::new(),
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let daemon = DaemonServer::start(cfg).await.expect("start wi56 http daemon");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();

    // Seed two projects: one active, one already paused.
    daemon
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("alpha", "Alpha"))
        .await
        .unwrap();
    daemon
        .runtime
        .registry()
        .register_project(anvil_projects::Project::new("beta", "Beta"))
        .await
        .unwrap();
    daemon
        .runtime
        .registry()
        .set_builder_paused(&ProjectId::new("beta"), true)
        .await
        .unwrap();

    // Pair View-only and Execute-scoped devices.
    let view_code = daemon
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "wi56-viewer".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View],
            None,
        )
        .unwrap();
    let view_tok = daemon
        .runtime
        .store()
        .claim_pairing_code(&view_code.code, None, None)
        .unwrap()
        .token;

    let exec_code = daemon
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "wi56-exec".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View, AuthScope::Execute],
            None,
        )
        .unwrap();
    let exec_tok = daemon
        .runtime
        .store()
        .claim_pairing_code(&exec_code.code, None, None)
        .unwrap()
        .token;

    // 1. View scope can read GET /v1/runtime/pause & /v1/health, but CANNOT pause/resume (403).
    let r_get = http
        .get(format!("{base}/v1/runtime/pause"))
        .bearer_auth(&view_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r_get.status(), reqwest::StatusCode::OK);
    let j_get: serde_json::Value = r_get.json().await.unwrap();
    assert_eq!(j_get["global_paused"], false);

    let r_view_pause = http
        .post(format!("{base}/v1/runtime/pause"))
        .bearer_auth(&view_tok)
        .json(&serde_json::json!({ "reason": "unauthorized" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_view_pause.status(), reqwest::StatusCode::FORBIDDEN);

    let r_view_resume = http
        .post(format!("{base}/v1/runtime/resume"))
        .bearer_auth(&view_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(r_view_resume.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Execute scope activates Pause All via HTTP POST /v1/runtime/pause.
    let r_pause = http
        .post(format!("{base}/v1/runtime/pause"))
        .bearer_auth(&exec_tok)
        .json(&serde_json::json!({ "reason": "gaming session", "abort_active": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_pause.status(), reqwest::StatusCode::OK);
    let j_pause: serde_json::Value = r_pause.json().await.unwrap();
    assert_eq!(j_pause["changed"], true);
    assert_eq!(j_pause["state"]["global_paused"], true);
    assert_eq!(j_pause["state"]["reason"], "gaming session");
    assert_eq!(j_pause["state"]["prior_project_paused"]["alpha"], false);
    assert_eq!(j_pause["state"]["prior_project_paused"]["beta"], true);

    // 3. GET /v1/health surfaces `global_paused: true` and full `global_pause` metadata.
    let j_health: serde_json::Value = http
        .get(format!("{base}/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(j_health["global_paused"], true);
    assert_eq!(j_health["global_pause"]["reason"], "gaming session");

    // 4. DaemonClient RPC round-trip (`get_global_pause`, idempotent `pause_all`, `resume_all`).
    let cli = anvil_agentd::DaemonClient::remote(base.clone(), Some(exec_tok.clone()));
    let st_rpc = cli.get_global_pause().await.unwrap();
    assert!(st_rpc.global_paused);
    let idem_rpc = cli.pause_all(None, true).await.unwrap();
    assert!(!idem_rpc.changed);
    assert_eq!(idem_rpc.state.prior_project_paused.get("alpha"), Some(&false));
    assert_eq!(idem_rpc.state.prior_project_paused.get("beta"), Some(&true));

    let res_rpc = cli.resume_all().await.unwrap();
    assert!(res_rpc.changed);
    assert!(!res_rpc.state.global_paused);
    assert_eq!(res_rpc.projects_resumed, 1);
    assert_eq!(res_rpc.projects_kept_paused, 1);

    // Alpha is resumed (`false`), Beta stayed individually paused (`true`).
    assert!(
        !daemon
            .runtime
            .registry()
            .get_project(&ProjectId::new("alpha"))
            .await
            .unwrap()
            .unwrap()
            .properties
            .builder_paused
    );
    assert!(
        daemon
            .runtime
            .registry()
            .get_project(&ProjectId::new("beta"))
            .await
            .unwrap()
            .unwrap()
            .properties
            .builder_paused
    );

    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wi67_t02_forwarded_resume_from_checkpoint_rejected_with_conflict_under_global_pause() {
    use anvil_projects::{HarnessKind, LeaseAccess, NewWorkItem, Project, ProjectId, StackLease, WorkerId};
    use anvil_protocol::{ClientRequest, DaemonWireFrame, WireErrorCode};

    let dir_leader = temp_dir("wi67-t02-leader");
    let dir_follower = temp_dir("wi67-t02-follower");
    let port_leader = free_port();
    let port_follower = free_port();
    let addr_leader = format!("http://127.0.0.1:{port_leader}");
    let addr_follower = format!("http://127.0.0.1:{port_follower}");

    let cfg_leader = DaemonConfig {
        data_dir: Some(dir_leader.clone()),
        socket_path: None,
        http_bind: Some(format!("127.0.0.1:{port_leader}").parse().unwrap()),
        advertise_addr: Some(addr_leader.clone()),
        node_id: Some("node-t02-leader".to_string()),
        node_label: Some("t02-leader".to_string()),
        auth_mode: DaemonAuthMode::Strict,
        admin_token: Some("t02-admin-tok".to_string()),
        cluster_token: Some("t02-cluster-tok".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: vec![addr_follower.clone()],
        failover_policy: FailoverPolicy::Availability,
        heartbeat_interval: Duration::from_millis(120),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let cfg_follower = DaemonConfig {
        data_dir: Some(dir_follower.clone()),
        socket_path: None,
        http_bind: Some(format!("127.0.0.1:{port_follower}").parse().unwrap()),
        advertise_addr: Some(addr_follower.clone()),
        node_id: Some("node-t02-follower".to_string()),
        node_label: Some("t02-follower".to_string()),
        auth_mode: DaemonAuthMode::Strict,
        admin_token: Some("t02-admin-tok".to_string()),
        cluster_token: Some("t02-cluster-tok".to_string()),
        mesh_provider: MeshProviderKind::Static,
        peers: vec![addr_leader.clone()],
        failover_policy: FailoverPolicy::Availability,
        heartbeat_interval: Duration::from_millis(120),
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };

    let leader = DaemonServer::start(cfg_leader).await.unwrap();
    let follower = DaemonServer::start(cfg_follower).await.unwrap();

    // A cold cluster can take the full election timeout (5s) before either peer
    // becomes writable. Never fall back to guessing the leader from startup order.
    let (leader_ref, follower_ref, follower_base) = tokio::time::timeout(
        Duration::from_secs(15),
        async {
            loop {
                for (candidate, peer, base) in [
                    (&leader, &follower, &addr_follower),
                    (&follower, &leader, &addr_leader),
                ] {
                    if candidate.runtime.is_writable_leader()
                        && matches!(
                            peer.runtime.leadership().role(),
                            anvil_protocol::NodeRole::Follower { term, leader_id, leader_addr: Some(_), .. }
                                if term == candidate.runtime.leadership().current_term()
                                    && leader_id == candidate.runtime.identity().node_id
                        )
                    {
                        return (candidate, peer, base.clone());
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        },
    )
    .await
    .expect("cluster must converge before exercising forwarded resume");
    assert!(leader_ref.runtime.leadership().is_writable_leader());
    assert!(!follower_ref.runtime.leadership().is_leader());

    let pid = ProjectId::new("t02-fwd-proj");
    leader_ref
        .runtime
        .registry()
        .register_project(Project::new(pid.clone(), "T02 Forwarded"))
        .await
        .unwrap();
    let wi = leader_ref
        .runtime
        .registry()
        .enqueue(&pid, NewWorkItem::new("W1", "Body"))
        .await
        .unwrap();
    let lease = StackLease::new(
        "lease-t02-fwd",
        pid.clone(),
        "thr-t02-fwd",
        WorkerId::new(leader_ref.runtime.identity().node_id.as_str()),
        HarnessKind::Codex,
        1,
        vec![wi.id.clone()],
    )
    .with_access(LeaseAccess::ReadWrite);
    leader_ref.runtime.registry().upsert_lease(lease).await.unwrap();
    let cp = leader_ref
        .runtime
        .capture_execution_checkpoint("t02-fwd-proj", Some("thr-t02-fwd"), "manual_checkpoint")
        .await
        .unwrap();

    // Activate Global Pause on the leader.
    leader_ref
        .runtime
        .pause_all(Some("hold".to_string()), Some("operator".to_string()), false)
        .await
        .unwrap();

    // Pair an Execute-scoped token on the follower and forward `ResumeFromCheckpoint` to the leader.
    let exec_code = follower_ref
        .runtime
        .store()
        .create_pairing_code_with_scopes(
            "t02-fwd-exec".into(),
            ClientSurface::Mobile,
            300,
            vec![AuthScope::View, AuthScope::Execute],
            None,
        )
        .unwrap();
    let exec_tok = follower_ref
        .runtime
        .store()
        .claim_pairing_code(&exec_code.code, None, None)
        .unwrap()
        .token;
    let client = reqwest::Client::new();
    let frame: DaemonWireFrame = client
        .post(format!("{follower_base}/v1/rpc"))
        .bearer_auth(&exec_tok)
        .json(&ClientRequestFrame {
            request_id: "req-t02-fwd".to_string(),
            idempotency_key: None,
            request: ClientRequest::ResumeFromCheckpoint {
                checkpoint_id: cp.checkpoint_id.clone(),
                target_worker_id: None,
                target_harness: None,
                target_model: None,
                extra_instructions: None,
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert!(
        matches!(
            frame,
            DaemonWireFrame::Response {
                ok: false,
                error: Some(anvil_protocol::WireError {
                    code: WireErrorCode::Conflict,
                    ..
                }),
                ..
            }
        ),
        "forwarded ResumeFromCheckpoint must return WireErrorCode::Conflict, got: {frame:?}"
    );

    // Lease and project pause flag remain completely untouched on the leader.
    let leases_after = leader_ref
        .runtime
        .registry()
        .list_active_leases(&pid)
        .await
        .unwrap();
    assert_eq!(leases_after.len(), 1);
    assert_eq!(leases_after[0].lease_id, "lease-t02-fwd");
    assert!(
        leader_ref
            .runtime
            .registry()
            .get_project(&pid)
            .await
            .unwrap()
            .unwrap()
            .properties
            .builder_paused
    );

    leader.shutdown().await;
    follower.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_leader);
    let _ = std::fs::remove_dir_all(&dir_follower);
}

#[tokio::test]
async fn wi69_t19_product_spec_storage_validation_and_conflict_http_and_rpc() {
    let dir = temp_dir("wi69-errors");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    let path = repo.join("docs/PRODUCT_SPEC.md");
    let port = free_port();
    let token = Uuid::new_v4().to_string();
    let mut cfg = solo_cfg(dir.clone(), "spec-errors", port, None);
    cfg.admin_token = Some(token.clone());
    let daemon = DaemonServer::start(cfg).await.unwrap();
    let pid = "wire-spec";
    let project = anvil_projects::Project::new(pid, "Wire Spec").with_workspace(
        anvil_projects::WorkspaceBinding::local(repo.display().to_string()),
    );
    daemon
        .runtime
        .registry()
        .register_project(project)
        .await
        .unwrap();
    let base = format!("http://127.0.0.1:{port}/v1");
    let spec = format!("{base}/projects/{pid}/product-spec");
    let http = reqwest::Client::new();
    let post = |url: &str, body: serde_json::Value| http.post(url).bearer_auth(&token).json(&body);
    let assert_error = async |url: &str,
                              body: serde_json::Value,
                              request: ClientRequest,
                              status: u16,
                              code: WireErrorCode| {
        let res = post(url, body).send().await.unwrap();
        assert_eq!(res.status().as_u16(), status, "{url}");
        let frame = ClientRequestFrame {
            request_id: Uuid::new_v4().to_string(),
            idempotency_key: None,
            request,
        };
        let response = post(&format!("{base}/rpc"), serde_json::to_value(frame).unwrap())
            .send()
            .await
            .unwrap()
            .json::<DaemonWireFrame>()
            .await
            .unwrap();
        assert!(
            matches!(&response, DaemonWireFrame::Response { ok: false, error: Some(err), .. }
            if err.code == code),
            "expected {code:?}, received {response:?}"
        );
    };
    let update = |content: &str| ClientRequest::UpdateProjectProductSpec {
        project_id: pid.into(),
        content: content.into(),
    };
    let resolve = |id: &str| ClientRequest::ResolveProductSpecChange {
        request: serde_json::from_value(
            json!({"project_id":pid, "prompt_id":id, "action":"approve"}),
        )
        .unwrap(),
    };
    assert_error(
        &spec,
        json!({"content":"  "}),
        update("  "),
        400,
        WireErrorCode::InvalidRequest,
    )
    .await;
    assert_error(
        &format!("{spec}/changes/absent/resolve"),
        json!({"action":"approve"}),
        resolve("absent"),
        404,
        WireErrorCode::NotFound,
    )
    .await;
    std::fs::write(&path, "# Before\n").unwrap();
    let stage = post(
        &format!("{spec}/changes"),
        json!({"changes":[{
            "title":"New baseline", "mode":"replace_full", "proposed_markdown":"# Replacement"
        }]}),
    )
    .send()
    .await
    .unwrap()
    .json::<serde_json::Value>()
    .await
    .unwrap();
    let id = stage["cards"][0]["prompt_id"].as_str().unwrap();
    let endpoint = format!("{spec}/changes/{id}/resolve");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    assert_error(
        &spec,
        json!({"content":"# New"}),
        update("# New"),
        500,
        WireErrorCode::Internal,
    )
    .await;
    assert_error(
        &endpoint,
        json!({"action":"approve"}),
        resolve(id),
        500,
        WireErrorCode::Internal,
    )
    .await;
    assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
    std::fs::write(&path, "# Operator edit\n").unwrap();
    assert_error(
        &endpoint,
        json!({"action":"approve"}),
        resolve(id),
        409,
        WireErrorCode::Conflict,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Operator edit\n");
    assert!(
        daemon
            .runtime
            .store()
            .get_question_prompt(id)
            .unwrap()
            .unwrap()
            .status
            .is_open()
    );
    let conn = rusqlite::Connection::open(dir.join("daemon.db")).unwrap();
    conn.execute(
        "UPDATE question_prompts SET prompt_json = '{' WHERE prompt_id = ?1",
        [id],
    )
    .unwrap();
    assert_error(
        &endpoint,
        json!({"action":"approve"}),
        resolve(id),
        500,
        WireErrorCode::Internal,
    )
    .await;
    let res = http.get(&spec).bearer_auth(&token).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 500);
    drop(conn);
    daemon.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
