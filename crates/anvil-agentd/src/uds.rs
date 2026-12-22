//! Local Unix Domain Socket server (`daemon.sock`, mode `0600`).
//!
//! Speaks newline-delimited JSON (`ClientRequestFrame` in -> `DaemonWireFrame` out) with
//! concurrent topic-filtered event subscriptions + gapless `(term, seq)` cursor replay.
//! Because OS permissions restrict socket access to the local user, UDS clients are trusted local
//! operators (able to create pairing codes and revoke devices without a bearer token).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anvil_protocol::{
    ClientRequest, ClientRequestFrame, DaemonWireFrame, SubscriptionTopic, WireError, WireErrorCode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::peer_mesh::PeerMeshManager;

/// Maximum single newline-delimited JSON request frame accepted on the local UDS control plane.
pub(crate) const MAX_UDS_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
struct ActiveSubscription {
    topics: Vec<SubscriptionTopic>,
    destination: Option<String>,
    min_seq: u64,
}

/// Bind a Unix Domain Socket (cleaning up any stale socket first) and spawn its accept loop.
pub fn spawn_uds_server(
    socket_path: PathBuf,
    mesh: PeerMeshManager,
) -> std::io::Result<JoinHandle<()>> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    cleanup_stale_socket(&socket_path)?;

    let listener = UnixListener::bind(&socket_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    let mgr = mesh.clone();
                    tokio::spawn(async move {
                        handle_uds_connection(stream, mgr).await;
                    });
                }
                Err(err) => {
                    warn!("UDS accept error (backing off 50ms): {err}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }))
}

fn cleanup_stale_socket(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    // Probe whether an active daemon is already listening on this socket.
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("another anvil-agentd instance is already listening on {}", path.display()),
        )),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) =>
        {
            std::fs::remove_file(path)?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Bounded outbound wire-frame queue capacity per UDS/WS client (`H11`).
/// Stalled slow consumers that let this queue fill are cleanly disconnected instead of OOMing.
pub(crate) const DEFAULT_OUTBOUND_WIRE_QUEUE_CAP: usize = 512;

/// Maximum time a paginated replay or backfill waits for a slow consumer before disconnecting.
pub(crate) const SLOW_CONSUMER_SEND_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

pub(crate) fn outbound_wire_queue_cap() -> usize {
    std::env::var("ANVIL_WS_OUTBOUND_QUEUE_CAP")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&n| n >= 4)
        .unwrap_or(DEFAULT_OUTBOUND_WIRE_QUEUE_CAP)
}

async fn handle_uds_connection(stream: UnixStream, mesh: PeerMeshManager) {
    let (mut read_half, mut write_half) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<DaemonWireFrame>(outbound_wire_queue_cap());

    // Dedicated writer task serializing all wire frames as JSONL.
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let mut line = match serde_json::to_string(&frame) {
                Ok(s) => s,
                Err(err) => {
                    let req_id = match &frame {
                        DaemonWireFrame::Response { request_id, .. } => request_id.clone(),
                        _ => "serialize-error".to_string(),
                    };
                    let fallback = DaemonWireFrame::err(
                        req_id,
                        WireError::new(
                            WireErrorCode::Internal,
                            format!("failed serializing daemon wire frame: {err}"),
                        ),
                    );
                    match serde_json::to_string(&fallback) {
                        Ok(s) => s,
                        Err(_) => continue,
                    }
                }
            };
            line.push('\n');
            if tokio::time::timeout(
                SLOW_CONSUMER_SEND_TIMEOUT,
                write_half.write_all(line.as_bytes()),
            )
            .await
            .map_or(true, |r| r.is_err())
            {
                break;
            }
            if tokio::time::timeout(SLOW_CONSUMER_SEND_TIMEOUT, write_half.flush())
                .await
                .map_or(true, |r| r.is_err())
            {
                break;
            }
        }
    });

    let mut sub_rx: broadcast::Receiver<anvil_protocol::DaemonEventEnvelope> =
        mesh.runtime().subscribe();
    let mut active_sub: Option<ActiveSubscription> = None;
    let mut pending_bytes: Vec<u8> = Vec::with_capacity(4096);

    loop {
        // Drain any complete newline-delimited frames already buffered before entering `select!`.
        if let Some(nl_pos) = pending_bytes.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = pending_bytes.drain(..=nl_pos).collect();
            if line_bytes.len() > MAX_UDS_FRAME_BYTES {
                let _ = out_tx.try_send(DaemonWireFrame::err(
                    "frame-too-large",
                    WireError::new(
                        WireErrorCode::InvalidRequest,
                        format!(
                            "UDS request frame exceeds maximum size of {} bytes",
                            MAX_UDS_FRAME_BYTES
                        ),
                    ),
                ));
                break;
            }
            if !process_uds_raw_line(&line_bytes, &mesh, &out_tx, &mut active_sub).await {
                break;
            }
            continue;
        }
        if pending_bytes.len() > MAX_UDS_FRAME_BYTES {
            let _ = out_tx.try_send(DaemonWireFrame::err(
                "frame-too-large",
                WireError::new(
                    WireErrorCode::InvalidRequest,
                    format!(
                        "UDS request frame exceeds maximum size of {} bytes",
                        MAX_UDS_FRAME_BYTES
                    ),
                ),
            ));
            break;
        }

        tokio::select! {
            // `AsyncReadExt::read_buf` is cancel-safe, preventing partial-frame corruption when
            // subscribed `sub_rx` events arrive mid-frame.
            read_res = read_half.read_buf(&mut pending_bytes) => {
                match read_res {
                    Ok(0) => {
                        if !pending_bytes.is_empty() {
                            if pending_bytes.len() <= MAX_UDS_FRAME_BYTES {
                                let tail = std::mem::take(&mut pending_bytes);
                                let _ = process_uds_raw_line(&tail, &mesh, &out_tx, &mut active_sub).await;
                            } else {
                                let _ = out_tx.try_send(DaemonWireFrame::err(
                                    "frame-too-large",
                                    WireError::new(
                                        WireErrorCode::InvalidRequest,
                                        format!(
                                            "UDS request frame exceeds maximum size of {} bytes",
                                            MAX_UDS_FRAME_BYTES
                                        ),
                                    ),
                                ));
                            }
                        }
                        break; // EOF
                    }
                    Ok(_) => {}
                    Err(err) => {
                        debug!("UDS read error: {err}");
                        break;
                    }
                }
            }
            ev_res = sub_rx.recv(), if active_sub.is_some() => {
                match ev_res {
                    Ok(env) => {
                        if let Some(sub) = &mut active_sub {
                            if matches!(
                                env.event,
                                anvil_protocol::DaemonEvent::RuntimeReset
                                    | anvil_protocol::DaemonEvent::RuntimeStateLoaded { .. }
                            ) {
                                sub.min_seq = 0;
                            }
                            if env.cursor.seq > 0 && env.cursor.seq <= sub.min_seq && env.event.is_durable() {
                                continue;
                            }
                            if env.matches_filter(&sub.topics, sub.destination.as_deref()) {
                                if env.event.is_durable() {
                                    sub.min_seq = sub.min_seq.max(env.cursor.seq);
                                }
                                match out_tx.try_send(DaemonWireFrame::Event { envelope: env }) {
                                    Ok(()) => {}
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        warn!("disconnecting slow UDS subscriber (outbound queue full)");
                                        break;
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(sub) = &mut active_sub {
                            match backfill_lagged_events(
                                mesh.runtime(),
                                &sub.topics,
                                sub.destination.as_deref(),
                                sub.min_seq,
                                &out_tx,
                            )
                            .await
                            {
                                Ok(new_seq) => sub.min_seq = new_seq,
                                Err(()) => {
                                    warn!("disconnecting slow UDS subscriber during lagged backfill");
                                    break;
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
}

async fn send_bounded_wire(
    out_tx: &mpsc::Sender<DaemonWireFrame>,
    frame: DaemonWireFrame,
) -> bool {
    tokio::time::timeout(SLOW_CONSUMER_SEND_TIMEOUT, out_tx.send(frame))
        .await
        .map_or(false, |res| res.is_ok())
}

/// Process one newline-delimited UDS request line. Returns `false` if the outbound channel closed
/// or the subscriber stalled beyond backpressure limits.
async fn process_uds_raw_line(
    line_bytes: &[u8],
    mesh: &PeerMeshManager,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
    active_sub: &mut Option<ActiveSubscription>,
) -> bool {
    let raw = match std::str::from_utf8(line_bytes) {
        Ok(s) => s.trim(),
        Err(err) => {
            return send_bounded_wire(
                out_tx,
                DaemonWireFrame::err(
                    "parse-error",
                    WireError::new(
                        WireErrorCode::InvalidRequest,
                        format!("invalid UTF-8 frame: {err}"),
                    ),
                ),
            )
            .await;
        }
    };
    if raw.is_empty() {
        return true;
    }
    let frame: ClientRequestFrame = match serde_json::from_str(raw) {
        Ok(f) => f,
        Err(err) => {
            return send_bounded_wire(
                out_tx,
                DaemonWireFrame::err(
                    "parse-error",
                    WireError::new(
                        WireErrorCode::InvalidRequest,
                        format!("invalid JSON frame: {err}"),
                    ),
                ),
            )
            .await;
        }
    };

    match frame.request {
        ClientRequest::Subscribe {
            topics,
            since,
            destination,
        } => {
            let resolved_topics = if topics.is_empty() {
                SubscriptionTopic::all()
            } else {
                topics
            };
            let after_seq = since.map(|c| c.seq).unwrap_or(0);
            let Ok(last_replayed) = stream_paginated_replay(
                mesh.runtime(),
                &resolved_topics,
                destination.as_deref(),
                after_seq,
                out_tx,
            )
            .await
            else {
                return false;
            };
            if out_tx.is_closed() {
                return false;
            }
            *active_sub = Some(ActiveSubscription {
                topics: resolved_topics,
                destination,
                min_seq: last_replayed,
            });
            true
        }
        ClientRequest::Unsubscribe => {
            *active_sub = None;
            send_bounded_wire(
                out_tx,
                DaemonWireFrame::ok(
                    frame.request_id,
                    anvil_protocol::ClientResponsePayload::Ack {
                        message: "unsubscribed".to_string(),
                    },
                ),
            )
            .await
        }
        _ => {
            let resp = mesh
                .execute_or_forward_with_scopes_and_caller(
                    frame,
                    &anvil_protocol::AuthScope::full_admin(),
                    None,
                    Some("uds"),
                )
                .await;
            send_bounded_wire(out_tx, resp).await
        }
    }
}

/// Canonical paginated replay streamer shared by UDS and WebSocket transports (`ANV-08`, `H11`).
///
/// Offloads each 500-event SQLite/Postgres page read onto `spawn_blocking` so Tokio async workers
/// and Raft timers never stall, and applies bounded backpressure with slow-consumer disconnect.
pub(crate) async fn stream_paginated_replay(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
) -> std::result::Result<u64, ()> {
    const PAGE_SIZE: usize = 500;
    const MAX_PAGES: usize = 10_000;
    let mut cursor_seq = after_seq;
    let mut last_replayed = after_seq;
    let mut replayed_count = 0u64;
    let mut total_to_replay: Option<u64> = None;
    let mut final_head = runtime.head_cursor();
    let mut complete = false;
    let store = std::sync::Arc::clone(runtime.store());
    let topics_owned = topics.to_vec();
    let dest_owned = destination.map(ToString::to_string);

    for _ in 0..MAX_PAGES {
        let store_c = std::sync::Arc::clone(&store);
        let topics_c = topics_owned.clone();
        let dest_c = dest_owned.clone();
        let page_res = tokio::task::spawn_blocking(move || {
            store_c.events_after_paginated(cursor_seq, &topics_c, dest_c.as_deref(), PAGE_SIZE)
        })
        .await;
        let Ok(Ok(page)) = page_res else {
            break;
        };
        if total_to_replay.is_none() {
            total_to_replay = Some(page.total_matching);
        }
        final_head = page.head_cursor;
        for env in page.events {
            last_replayed = last_replayed.max(env.cursor.seq);
            replayed_count = replayed_count.saturating_add(1);
            if !send_bounded_wire(out_tx, DaemonWireFrame::Event { envelope: env }).await {
                return Err(());
            }
        }
        if page.has_more {
            let total = total_to_replay.unwrap_or(replayed_count).max(replayed_count);
            if !send_bounded_wire(
                out_tx,
                DaemonWireFrame::ReplayProgress {
                    replayed_count,
                    total_to_replay: total,
                    last_replayed_seq: last_replayed,
                    head_cursor: final_head,
                },
            )
            .await
            {
                return Err(());
            }
            if page.next_after_seq <= cursor_seq {
                complete = true;
                break;
            }
            cursor_seq = page.next_after_seq;
            continue;
        }
        // Check if additional durable events arrived while streaming earlier pages.
        let latest_head = runtime.head_cursor();
        final_head = latest_head;
        if latest_head.seq > cursor_seq && latest_head.seq > last_replayed {
            cursor_seq = last_replayed;
            let store_c = std::sync::Arc::clone(&store);
            let topics_c = topics_owned.clone();
            let dest_c = dest_owned.clone();
            let tail_res = tokio::task::spawn_blocking(move || {
                store_c.events_after_paginated(cursor_seq, &topics_c, dest_c.as_deref(), PAGE_SIZE)
            })
            .await;
            let Ok(Ok(tail_check)) = tail_res else {
                break;
            };
            if !tail_check.events.is_empty() {
                for env in tail_check.events {
                    last_replayed = last_replayed.max(env.cursor.seq);
                    replayed_count = replayed_count.saturating_add(1);
                    if !send_bounded_wire(out_tx, DaemonWireFrame::Event { envelope: env }).await {
                        return Err(());
                    }
                }
                if tail_check.has_more && tail_check.next_after_seq > cursor_seq {
                    cursor_seq = tail_check.next_after_seq;
                    continue;
                }
            }
        }
        complete = true;
        break;
    }

    if !send_bounded_wire(
        out_tx,
        DaemonWireFrame::ReplayComplete {
            subscribed_topics: topics_owned,
            head_cursor: final_head,
            replayed_count,
            last_replayed_seq: last_replayed,
            complete,
        },
    )
    .await
    {
        return Err(());
    }
    Ok(last_replayed)
}

/// Automatically recover durable events dropped when the in-memory broadcast channel lagged (`ANV-08`, `H11`).
pub(crate) async fn backfill_lagged_events(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
) -> std::result::Result<u64, ()> {
    const PAGE_SIZE: usize = 500;
    let mut cursor_seq = after_seq;
    let mut last_delivered = after_seq;
    let store = std::sync::Arc::clone(runtime.store());
    let topics_owned = topics.to_vec();
    let dest_owned = destination.map(ToString::to_string);
    for _ in 0..10_000 {
        let store_c = std::sync::Arc::clone(&store);
        let topics_c = topics_owned.clone();
        let dest_c = dest_owned.clone();
        let page_res = tokio::task::spawn_blocking(move || {
            store_c.events_after_paginated(cursor_seq, &topics_c, dest_c.as_deref(), PAGE_SIZE)
        })
        .await;
        let Ok(Ok(page)) = page_res else {
            break;
        };
        if page.events.is_empty() {
            break;
        }
        for env in page.events {
            last_delivered = last_delivered.max(env.cursor.seq);
            if !send_bounded_wire(out_tx, DaemonWireFrame::Event { envelope: env }).await {
                return Err(());
            }
        }
        if !page.has_more || page.next_after_seq <= cursor_seq {
            break;
        }
        cursor_seq = page.next_after_seq;
    }
    Ok(last_delivered)
}
