//! Streaming Peer Ops Code transport (`/v1/peer/ops/ws` and `/v1/peer/ops/events/ws`).
//!
//! - `serve_peer_ops_exec_ws`: runs on a target peer host, enforces node-local [`OpsCodePolicy`]
//!   + pluggable [`OpsCodeAuthorizer`], executes scripts via [`anvil_runtime::OpsCodeRunner`],
//!   and streams stdout/stderr chunks + final status back to the Leader over WebSocket.
//! - `stream_ops_code_over_peer_ws`: called by the Leader (`PeerMeshManager`) to dispatch a script
//!   to a remote peer, forward streamed chunks in real time, and relay cancellation immediately.
//! - `serve_peer_ops_events_ws` + `run_follower_ops_event_relay`: streams ephemeral live
//!   `DaemonEvent::OpsCodeChunk` frames from the Leader down to Followers so clients connected to
//!   ANY peer see live streaming terminal output seamlessly.

use std::time::{Duration, Instant};

use anvil_protocol::{
    DaemonEvent, DaemonEventEnvelope, NodeId, OpsCodeExecRequest, OpsCodeNodeResult,
    PeerOpsWsClientFrame, PeerOpsWsServerFrame,
};
use anvil_runtime::AnvilRuntime;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket as AxumWebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message as TungsteniteMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::{debug, warn};

use crate::peer_mesh::{CLUSTER_TOKEN_HEADER, LEADER_ID_HEADER, LEADER_TERM_HEADER, PeerMeshManager};

/// Serve one streaming remote ops execution session on this peer host (`GET /v1/peer/ops/ws`).
pub async fn serve_peer_ops_exec_ws(
    runtime: AnvilRuntime,
    has_cluster_token: bool,
    mut socket: AxumWebSocket,
) {
    // 1. Wait for initial `Start` frame (bounded wait so idle connections never linger).
    let start_req = match tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = socket.recv().await {
            match msg {
                Ok(AxumWsMessage::Text(txt)) => {
                    match serde_json::from_str::<PeerOpsWsClientFrame>(&txt) {
                        Ok(PeerOpsWsClientFrame::Start { request }) => return Ok(request),
                        Ok(PeerOpsWsClientFrame::Cancel { .. }) => {
                            return Err("received cancel before start".to_string());
                        }
                        Err(e) => return Err(format!("invalid ops start frame: {e}")),
                    }
                }
                Ok(AxumWsMessage::Ping(p)) => {
                    let _ = socket.send(AxumWsMessage::Pong(p)).await;
                }
                Ok(AxumWsMessage::Close(_)) | Err(_) => {
                    return Err("client closed websocket before start".to_string());
                }
                _ => {}
            }
        }
        Err("websocket closed before start frame".to_string())
    })
    .await
    {
        Ok(Ok(req)) => req,
        Ok(Err(err)) => {
            let err_frame = PeerOpsWsServerFrame::Error {
                exec_id: String::new(),
                message: err,
            };
            if let Ok(txt) = serde_json::to_string(&err_frame) {
                let _ = socket.send(AxumWsMessage::Text(txt.into())).await;
            }
            return;
        }
        Err(_) => {
            let err_frame = PeerOpsWsServerFrame::Error {
                exec_id: String::new(),
                message: "timed out waiting for ops start frame".to_string(),
            };
            if let Ok(txt) = serde_json::to_string(&err_frame) {
                let _ = socket.send(AxumWsMessage::Text(txt.into())).await;
            }
            return;
        }
    };

    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<PeerOpsWsServerFrame>();
    let (cancel_tx, cancel_rx) = watch::channel(false);

    let runner = runtime.ops_runner().clone();
    let exec_task = tokio::spawn(async move {
        runner
            .execute_local_streaming(
                start_req,
                true,
                has_cluster_token,
                Some(frame_tx),
                Some(cancel_rx),
            )
            .await
    });

    // 2. Pump server frames out while watching for remote cancel / disconnect.
    loop {
        tokio::select! {
            maybe_frame = frame_rx.recv() => {
                match maybe_frame {
                    Some(frame) => {
                        let is_terminal = matches!(
                            frame,
                            PeerOpsWsServerFrame::Finished { .. } | PeerOpsWsServerFrame::Error { .. }
                        );
                        if let Ok(txt) = serde_json::to_string(&frame)
                            && socket.send(AxumWsMessage::Text(txt.into())).await.is_err()
                        {
                            let _ = cancel_tx.send(true);
                            break;
                        }
                        if is_terminal {
                            let _ = socket.send(AxumWsMessage::Close(None)).await;
                            break;
                        }
                    }
                    None => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(AxumWsMessage::Text(txt))) => {
                        if let Ok(PeerOpsWsClientFrame::Cancel { .. }) =
                            serde_json::from_str::<PeerOpsWsClientFrame>(&txt)
                        {
                            let _ = cancel_tx.send(true);
                        }
                    }
                    Some(Ok(AxumWsMessage::Ping(p))) => {
                        if socket.send(AxumWsMessage::Pong(p)).await.is_err() {
                            let _ = cancel_tx.send(true);
                            break;
                        }
                    }
                    Some(Ok(AxumWsMessage::Close(_))) | Some(Err(_)) | None => {
                        let _ = cancel_tx.send(true);
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    if let Ok(res) = exec_task.await
        && res.ok
    {
        runtime.refresh_local_platform_capabilities().await;
    }
}

/// Connect from Leader to a target peer's `GET /v1/peer/ops/ws`, stream live chunks into
/// `frame_tx`, relay cancellation from `cancel_rx`, and return the peer's [`OpsCodeNodeResult`].
#[allow(clippy::too_many_arguments)]
pub async fn stream_ops_code_over_peer_ws(
    peer_base_url: &str,
    cluster_token: Option<&str>,
    leader_term: u64,
    leader_id: &str,
    target_node_id: &str,
    target_node_label: &str,
    request: OpsCodeExecRequest,
    frame_tx: mpsc::UnboundedSender<PeerOpsWsServerFrame>,
    mut cancel_rx: watch::Receiver<bool>,
) -> OpsCodeNodeResult {
    let started = Instant::now();
    let exec_id = request.exec_id.clone();
    let language = request.language;

    let make_err = |msg: String| OpsCodeNodeResult {
        exec_id: exec_id.clone(),
        node_id: NodeId::new(target_node_id),
        node_label: target_node_label.to_string(),
        language,
        ok: false,
        exit_code: -1,
        timed_out: false,
        cancelled: false,
        truncated: false,
        duration_ms: started.elapsed().as_millis() as u64,
        stdout: String::new(),
        stderr: String::new(),
        error: Some(msg),
    };

    let ws_base = peer_base_url
        .trim_end_matches('/')
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let ws_url = format!("{ws_base}/v1/peer/ops/ws");

    let mut ws_req = match ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(err) => return make_err(format!("invalid peer ops ws url '{ws_url}': {err}")),
    };
    if let Some(tok) = cluster_token
        && let Ok(val) = tok.parse()
    {
        ws_req.headers_mut().insert(CLUSTER_TOKEN_HEADER, val);
    }
    if let Ok(term_val) = leader_term.to_string().parse() {
        ws_req.headers_mut().insert(LEADER_TERM_HEADER, term_val);
    }
    if !leader_id.trim().is_empty()
        && let Ok(id_val) = leader_id.trim().parse()
    {
        ws_req.headers_mut().insert(LEADER_ID_HEADER, id_val);
    }

    let (ws_stream, _) = match tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(ws_req),
    )
    .await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(err)) => {
            return make_err(format!(
                "failed connecting to peer '{target_node_label}' at {ws_url}: {err}"
            ));
        }
        Err(_) => {
            return make_err(format!(
                "timed out connecting to peer '{target_node_label}' at {ws_url}"
            ));
        }
    };

    let (mut write, mut read) = ws_stream.split();
    let start_frame = PeerOpsWsClientFrame::Start { request };
    let encoded = match serde_json::to_string(&start_frame) {
        Ok(s) => s,
        Err(e) => return make_err(format!("serialize ops start frame failed: {e}")),
    };
    if let Err(err) = write.send(TungsteniteMsg::Text(encoded.into())).await {
        return make_err(format!("failed sending ops start frame to peer: {err}"));
    }

    let mut cancel_sent = false;
    let mut final_result: Option<OpsCodeNodeResult> = None;

    loop {
        tokio::select! {
            msg = read.next() => {
                match msg {
                    Some(Ok(TungsteniteMsg::Text(txt))) => {
                        match serde_json::from_str::<PeerOpsWsServerFrame>(&txt) {
                            Ok(PeerOpsWsServerFrame::Finished { result }) => {
                                let _ = frame_tx.send(PeerOpsWsServerFrame::Finished {
                                    result: result.clone(),
                                });
                                final_result = Some(result);
                                break;
                            }
                            Ok(PeerOpsWsServerFrame::Error { message, .. }) => {
                                final_result = Some(make_err(message));
                                break;
                            }
                            Ok(other) => {
                                let _ = frame_tx.send(other);
                            }
                            Err(err) => {
                                debug!(peer = %target_node_label, "unrecognized peer ops frame: {err}");
                            }
                        }
                    }
                    Some(Ok(TungsteniteMsg::Ping(p))) => {
                        let _ = write.send(TungsteniteMsg::Pong(p)).await;
                    }
                    Some(Ok(TungsteniteMsg::Close(_))) | None => break,
                    Some(Err(err)) => {
                        final_result = Some(make_err(format!("peer ops ws error: {err}")));
                        break;
                    }
                    _ => {}
                }
            }
            _ = async {
                if cancel_sent {
                    std::future::pending::<()>().await;
                } else {
                    if *cancel_rx.borrow() {
                        return;
                    }
                    while cancel_rx.changed().await.is_ok() {
                        if *cancel_rx.borrow() {
                            return;
                        }
                    }
                    std::future::pending::<()>().await;
                }
            } => {
                cancel_sent = true;
                let cancel_frame = PeerOpsWsClientFrame::Cancel {
                    exec_id: exec_id.clone(),
                };
                if let Ok(txt) = serde_json::to_string(&cancel_frame) {
                    let _ = write.send(TungsteniteMsg::Text(txt.into())).await;
                }
            }
        }
    }

    final_result.unwrap_or_else(|| {
        make_err(format!(
            "peer '{target_node_label}' closed ops stream before returning final result"
        ))
    })
}

/// Serve live ephemeral `DaemonEvent::OpsCodeChunk` events from the Leader to connected Followers
/// over `GET /v1/peer/ops/events/ws` so clients on any Follower observe streaming output in real time.
pub async fn serve_peer_ops_events_ws(runtime: AnvilRuntime, mut socket: AxumWebSocket) {
    let mut rx = runtime.subscribe();
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(env) => {
                        if matches!(env.event, DaemonEvent::OpsCodeChunk { .. }) {
                            let Ok(txt) = serde_json::to_string(&env) else { continue };
                            if socket.send(AxumWsMessage::Text(txt.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(AxumWsMessage::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(AxumWsMessage::Ping(p))) => {
                        if socket.send(AxumWsMessage::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Background loop on Follower peers that subscribes to the active Leader's `/v1/peer/ops/events/ws`
/// and re-broadcasts live `DaemonEvent::OpsCodeChunk` events locally for any attached client.
pub async fn run_follower_ops_event_relay(mgr: PeerMeshManager) {
    loop {
        if mgr.runtime().leadership().is_leader() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            continue;
        }

        let Some(leader_addr) = mgr.runtime().leadership().leader_addr() else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let leader_id = mgr
            .runtime()
            .leadership()
            .leader_id()
            .map(|id| id.to_string());
        let effective_base = mgr
            .resolve_reachable_peer_addr(leader_id.as_deref(), &leader_addr)
            .await;
        let ws_base = effective_base
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let ws_url = format!("{ws_base}/v1/peer/ops/events/ws");

        let mut ws_req = match ws_url.as_str().into_client_request() {
            Ok(r) => r,
            Err(err) => {
                warn!("invalid leader ops events ws url '{ws_url}': {err}");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        if let Some(tok) = mgr.cluster_token()
            && let Ok(val) = tok.parse()
        {
            ws_req.headers_mut().insert(CLUSTER_TOKEN_HEADER, val);
        }

        match tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::connect_async(ws_req),
        )
        .await
        {
            Ok(Ok((ws_stream, _))) => {
                debug!(url = %ws_url, "connected follower ops chunk relay to leader");
                let (_, mut read) = ws_stream.split();
                let mut leader_check = tokio::time::interval(Duration::from_millis(750));
                loop {
                    tokio::select! {
                        msg = read.next() => {
                            match msg {
                                Some(Ok(TungsteniteMsg::Text(txt))) => {
                                    if let Ok(env) = serde_json::from_str::<DaemonEventEnvelope>(&txt)
                                        && matches!(env.event, DaemonEvent::OpsCodeChunk { .. })
                                    {
                                        let _ = mgr.runtime().emit_event(env.event);
                                    }
                                }
                                Some(Ok(TungsteniteMsg::Close(_))) | Some(Err(_)) | None => break,
                                _ => {}
                            }
                        }
                        _ = leader_check.tick() => {
                            if mgr.runtime().leadership().is_leader() {
                                break;
                            }
                            let cur_leader = mgr.runtime().leadership().leader_addr();
                            if cur_leader.as_deref() != Some(leader_addr.as_str()) {
                                break;
                            }
                        }
                    }
                }
            }
            _ => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
