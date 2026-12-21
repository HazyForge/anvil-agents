//! Phase 1 Security Hardening E2E Verification for `anvil-viz-server` (`wi-45`: C2, H14, M8, M9, L4, L5).

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::time::Duration;

use anvil_agentd::{DaemonClient, DaemonConfig, DaemonServer};
use anvil_projects::ProjectId;
use anvil_protocol::{ClientRequest, ClientRequestFrame, FailoverPolicy, MeshProviderKind};
use anvil_viz_server::bridge::{BurstConfigDto, LiveBridge};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    l.local_addr().unwrap().port()
}

fn temp_dir(prefix: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("anvil-viz-sec-{prefix}-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&p).unwrap();
    p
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
        .expect("read status timeout")
        .expect("read status");
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn c2_h14_m8_l4_studio_origin_cswsh_evidence_artifacts_and_error_status() {
    let dir = temp_dir("studio-all");
    let ws_dir = dir.join("workspace");
    std::fs::create_dir_all(ws_dir.join(".git")).unwrap();
    std::fs::write(ws_dir.join(".env"), "API_KEY=do_not_expose").unwrap();
    std::fs::write(ws_dir.join(".git/config"), "[core]\n\trepositoryformatversion = 0\n").unwrap();
    std::fs::write(ws_dir.join("screenshot.png"), b"\x89PNG\r\n\x1a\nfake-png").unwrap();
    std::fs::write(ws_dir.join("xss.svg"), b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>").unwrap();

    // Also create a stray file directly in bare `/tmp` (NOT under `anvil-agentd/`).
    let stray_tmp_file = std::env::temp_dir().join(format!("stray-secret-{}.txt", Uuid::new_v4().simple()));
    std::fs::write(&stray_tmp_file, b"TMP_SECRET_MUST_NOT_SERVE").unwrap();

    let sock = dir.join("daemon.sock");
    let d_port = free_port();
    let cfg = DaemonConfig {
        data_dir: Some(dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], d_port))),
        advertise_addr: Some(format!("http://127.0.0.1:{d_port}")),
        node_id: Some("node-viz-sec".into()),
        node_label: Some("node-viz-sec".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    let pid = ProjectId::new("viz-sec-proj");
    let _ = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "reg".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: pid.to_string(),
                    name: Some("Viz Sec Proj".into()),
                    summary: None,
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    let _ = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bind".into(),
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

    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
        .await
        .expect("attach live bridge");
    let router = anvil_viz_server::routes::build_router(bridge);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // --- C2: Strict Origin on CORS, `/ws` CSWSH, and mutating `/api/ops/run` ---
    let cors_evil = http
        .request(reqwest::Method::OPTIONS, format!("{base}/api/ops/run"))
        .header("origin", "http://localhost.evil.com")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert!(cors_evil.headers().get("access-control-allow-origin").is_none());

    let cors_ok = http
        .request(reqwest::Method::OPTIONS, format!("{base}/api/ops/run"))
        .header("origin", "http://localhost:14177")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(
        cors_ok
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:14177")
    );

    // `/ws` CSWSH check
    assert_eq!(
        raw_ws_upgrade_status(addr, "/ws", Some("http://localhost.evil.com")).await,
        403
    );
    assert_eq!(
        raw_ws_upgrade_status(addr, "/ws", Some("http://localhost:14177")).await,
        101
    );
    assert_eq!(raw_ws_upgrade_status(addr, "/ws", None).await, 101);

    // Mutating `/api/ops/run` rejects evil Origin AND cross-site Sec-Fetch-Site!
    let ops_evil_origin = http
        .post(format!("{base}/api/ops/run"))
        .header("origin", "http://localhost.evil.com")
        .json(&json!({ "code": "print('pwn')", "language": "python" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ops_evil_origin.status(), reqwest::StatusCode::FORBIDDEN);

    let ops_cross_site = http
        .post(format!("{base}/api/ops/run"))
        .header("sec-fetch-site", "cross-site")
        .json(&json!({ "code": "print('pwn')", "language": "python" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ops_cross_site.status(), reqwest::StatusCode::FORBIDDEN);

    // --- H14: Studio evidence endpoint blocks bare `/tmp` and workspace secrets (`.env`, `.git/config`) ---
    let tmp_resp = http
        .get(format!("{base}/api/evidence/artifact"))
        .query(&[("path", stray_tmp_file.to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(
        tmp_resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "bare /tmp file MUST NOT be served by /api/evidence/artifact"
    );

    for secret_path in [ws_dir.join(".env"), ws_dir.join(".git/config")] {
        let resp = http
            .get(format!("{base}/api/evidence/artifact"))
            .query(&[("path", secret_path.to_string_lossy().as_ref())])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "workspace secret {:?} MUST be rejected",
            secret_path
        );
    }

    // Legitimate workspace screenshot PNG succeeds with strict security headers!
    let png_resp = http
        .get(format!("{base}/api/evidence/artifact"))
        .query(&[("path", ws_dir.join("screenshot.png").to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(png_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        png_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        png_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert!(png_resp.headers().get("content-disposition").is_none());

    // Active content (SVG) MUST force `Content-Disposition: attachment` + CSP + nosniff!
    let svg_resp = http
        .get(format!("{base}/api/evidence/artifact"))
        .query(&[("path", ws_dir.join("xss.svg").to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        svg_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        svg_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert!(
        svg_resp
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("attachment;")),
        "SVG evidence MUST force Content-Disposition: attachment"
    );

    // --- M8: `/api/projects/lease` clamps limit=0 cleanly ---
    let lease_resp = http
        .get(format!("{base}/api/projects/lease"))
        .query(&[("project_id", pid.as_str()), ("limit", "0")])
        .send()
        .await
        .unwrap();
    assert_eq!(lease_resp.status(), reqwest::StatusCode::OK);

    // --- L4: `/api/process-contexts` returns 503 + `ok: false` when daemon is down ---
    daemon.shutdown().await;
    let pc_err = http
        .get(format!("{base}/api/process-contexts"))
        .send()
        .await
        .unwrap();
    assert_eq!(pc_err.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let pc_json: serde_json::Value = pc_err.json().await.unwrap();
    assert_eq!(pc_json["ok"], json!(false));

    server.abort();
    let _ = std::fs::remove_file(&stray_tmp_file);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn h14_artifact_content_endpoint_streams_with_csp_nosniff_and_attachment_for_html() {
    // Verify `ANVIL_AGENTD_DATA_DIR` is honored as the canonical artifact root (`H14`).
    let data_dir = temp_dir("art-html-data");
    let prev_env = std::env::var_os("ANVIL_AGENTD_DATA_DIR");
    // SAFETY: scoped to this test binary; restored before test exit.
    unsafe {
        std::env::set_var("ANVIL_AGENTD_DATA_DIR", &data_dir);
    }

    let sock = data_dir.join("daemon.sock");
    let ws_dir = temp_dir("art-html-ws");
    let html_file = ws_dir.join("report.html");
    std::fs::write(&html_file, b"<html><body><script>alert('xss')</script></body></html>").unwrap();

    let d_port = free_port();
    let cfg = DaemonConfig {
        data_dir: Some(data_dir.clone()),
        socket_path: Some(sock.clone()),
        http_bind: Some(SocketAddr::from(([127, 0, 0, 1], d_port))),
        advertise_addr: Some(format!("http://127.0.0.1:{d_port}")),
        node_id: Some(format!("node-art-{}", Uuid::new_v4().simple())),
        node_label: Some("node-art".into()),
        mesh_provider: MeshProviderKind::Static,
        failover_policy: FailoverPolicy::Auto,
        checkpoint_interval_secs: 0,
        enable_live_llm: false,
        ..DaemonConfig::default()
    };
    let daemon = DaemonServer::start(cfg).await.expect("start daemon");

    let pid_str = format!("art-sec-{}", &Uuid::new_v4().simple().to_string()[..8]);
    let _ = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "reg".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProject {
                    id: pid_str.clone(),
                    name: Some("Art Sec".into()),
                    summary: None,
                    aliases: vec![],
                },
            },
            true,
        )
        .await;
    let _ = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "bind".into(),
                idempotency_key: None,
                request: ClientRequest::BindWorkspace {
                    project_id: pid_str.clone(),
                    path: ws_dir.to_string_lossy().into_owned(),
                    worker_id: None,
                },
            },
            true,
        )
        .await;
    let art_resp = daemon
        .runtime
        .execute_request(
            ClientRequestFrame {
                request_id: "reg-art".into(),
                idempotency_key: None,
                request: ClientRequest::RegisterProjectArtifact {
                    project_id: pid_str.clone(),
                    source_path: html_file.to_string_lossy().into_owned(),
                    title: "XSS Report".into(),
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
    let artifact_id = match art_resp {
        anvil_protocol::DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::Json(v)),
            ..
        } => v["artifact"]["id"].as_str().unwrap().to_string(),
        other => panic!("failed registering HTML artifact: {other:?}"),
    };

    let client = DaemonClient::unix(&sock);
    let bridge = LiveBridge::start_attached(client, BurstConfigDto::default())
        .await
        .expect("attach bridge");
    let router = anvil_viz_server::routes::build_router(bridge);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/artifacts/{pid_str}/{artifact_id}/content");

    // 1. Full streamed 200 OK response
    let full = http.get(&url).send().await.unwrap();
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    assert_eq!(
        full.headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        full.headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert!(
        full.headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("attachment;")),
        "HTML artifact MUST force Content-Disposition: attachment"
    );
    let full_body = full.text().await.unwrap();
    assert!(full_body.contains("<html>"));

    // 2. Partial streamed 206 Partial Content response ALSO carries security headers!
    let partial = http
        .get(&url)
        .header("range", "bytes=0-11")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        partial
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        partial
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; sandbox")
    );
    assert!(
        partial
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("attachment;"))
    );
    assert_eq!(partial.text().await.unwrap(), "<html><body>");

    server.abort();
    daemon.shutdown().await;
    // SAFETY: restore env var before exiting test.
    unsafe {
        match prev_env {
            Some(v) => std::env::set_var("ANVIL_AGENTD_DATA_DIR", v),
            None => std::env::remove_var("ANVIL_AGENTD_DATA_DIR"),
        }
    }
    let _ = std::fs::remove_dir_all(&ws_dir);
    let _ = std::fs::remove_dir_all(&data_dir);
}
