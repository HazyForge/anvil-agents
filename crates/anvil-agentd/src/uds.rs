//! Local Unix Domain Socket server (`daemon.sock`, mode `0600`).
//!
//! Speaks newline-delimited JSON (`ClientRequestFrame` in -> `DaemonWireFrame` out) with
//! concurrent topic-filtered event subscriptions + gapless `(term, seq)` cursor replay.
//! Because OS permissions restrict socket access to the local user, UDS clients are trusted local
//! operators (able to create pairing codes and revoke devices without a bearer token).

use std::path::{Path, PathBuf};

use anvil_protocol::{
    ClientRequest, ClientRequestFrame, DaemonWireFrame, SubscriptionTopic, WireError, WireErrorCode,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::peer_mesh::PeerMeshManager;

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
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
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
                    warn!("UDS accept error: {err}");
                    break;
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
        Err(_) => {
            std::fs::remove_file(path)?;
            Ok(())
        }
    }
}

async fn handle_uds_connection(stream: UnixStream, mesh: PeerMeshManager) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<DaemonWireFrame>();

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
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if write_half.flush().await.is_err() {
                break;
            }
        }
    });

    let mut sub_rx: broadcast::Receiver<anvil_protocol::DaemonEventEnvelope> =
        mesh.runtime().subscribe();
    let mut active_sub: Option<ActiveSubscription> = None;
    let mut line_buf = String::new();

    loop {
        tokio::select! {
            read_res = reader.read_line(&mut line_buf) => {
                match read_res {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        let raw = line_buf.trim().to_string();
                        line_buf.clear();
                        if raw.is_empty() {
                            continue;
                        }
                        let frame: ClientRequestFrame = match serde_json::from_str(&raw) {
                            Ok(f) => f,
                            Err(err) => {
                                let _ = out_tx.send(DaemonWireFrame::err(
                                    "parse-error",
                                    WireError::new(WireErrorCode::InvalidRequest, format!("invalid JSON frame: {err}")),
                                ));
                                continue;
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
                                let last_replayed = stream_paginated_replay(
                                    mesh.runtime(),
                                    &resolved_topics,
                                    destination.as_deref(),
                                    after_seq,
                                    &out_tx,
                                );
                                active_sub = Some(ActiveSubscription {
                                    topics: resolved_topics,
                                    destination,
                                    min_seq: last_replayed,
                                });
                            }
                            ClientRequest::Unsubscribe => {
                                active_sub = None;
                                let _ = out_tx.send(DaemonWireFrame::ok(
                                    frame.request_id,
                                    anvil_protocol::ClientResponsePayload::Ack {
                                        message: "unsubscribed".to_string(),
                                    },
                                ));
                            }
                            _ => {
                                let resp = mesh.execute_or_forward(frame, true).await;
                                if out_tx.send(resp).is_err() {
                                    break;
                                }
                            }
                        }
                    }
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
                                if out_tx.send(DaemonWireFrame::Event { envelope: env }).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(sub) = &mut active_sub {
                            sub.min_seq = backfill_lagged_events(
                                mesh.runtime(),
                                &sub.topics,
                                sub.destination.as_deref(),
                                sub.min_seq,
                                &out_tx,
                            );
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

/// Canonical paginated replay streamer shared by UDS and WebSocket transports (`ANV-08`).
///
/// Streams ALL matching durable events strictly after `after_seq` across as many 500-event pages
/// as needed (never truncating at 2,000), emitting `ReplayProgress` between pages and sending
/// `ReplayComplete` only once every matching event up to `head_cursor` has been queued.
pub(crate) fn stream_paginated_replay(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::UnboundedSender<DaemonWireFrame>,
) -> u64 {
    const PAGE_SIZE: usize = 500;
    let mut cursor_seq = after_seq;
    let mut last_replayed = after_seq;
    let mut replayed_count = 0u64;
    let mut total_to_replay: Option<u64> = None;
    let mut final_head = runtime.head_cursor();
    let mut complete = true;

    for _ in 0..10_000 {
        let Ok(page) = runtime
            .store()
            .events_after_paginated(cursor_seq, topics, destination, PAGE_SIZE)
        else {
            complete = false;
            break;
        };
        if total_to_replay.is_none() {
            total_to_replay = Some(page.total_matching);
        }
        final_head = page.head_cursor;
        for env in page.events {
            last_replayed = last_replayed.max(env.cursor.seq);
            replayed_count = replayed_count.saturating_add(1);
            if out_tx.send(DaemonWireFrame::Event { envelope: env }).is_err() {
                return last_replayed;
            }
        }
        if page.has_more {
            let total = total_to_replay.unwrap_or(replayed_count).max(replayed_count);
            if out_tx
                .send(DaemonWireFrame::ReplayProgress {
                    replayed_count,
                    total_to_replay: total,
                    last_replayed_seq: last_replayed,
                    head_cursor: final_head,
                })
                .is_err()
            {
                return last_replayed;
            }
            if page.next_after_seq <= cursor_seq {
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
            let Ok(tail_check) = runtime
                .store()
                .events_after_paginated(cursor_seq, topics, destination, PAGE_SIZE)
            else {
                break;
            };
            if !tail_check.events.is_empty() {
                for env in tail_check.events {
                    last_replayed = last_replayed.max(env.cursor.seq);
                    replayed_count = replayed_count.saturating_add(1);
                    if out_tx.send(DaemonWireFrame::Event { envelope: env }).is_err() {
                        return last_replayed;
                    }
                }
                if tail_check.has_more && tail_check.next_after_seq > cursor_seq {
                    cursor_seq = tail_check.next_after_seq;
                    continue;
                }
            }
        }
        break;
    }

    let _ = out_tx.send(DaemonWireFrame::ReplayComplete {
        subscribed_topics: topics.to_vec(),
        head_cursor: final_head,
        replayed_count,
        last_replayed_seq: last_replayed,
        complete,
    });
    last_replayed
}

/// Automatically recover durable events dropped when the in-memory broadcast channel lagged (`ANV-08`).
pub(crate) fn backfill_lagged_events(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::UnboundedSender<DaemonWireFrame>,
) -> u64 {
    const PAGE_SIZE: usize = 500;
    let mut cursor_seq = after_seq;
    let mut last_delivered = after_seq;
    for _ in 0..10_000 {
        let Ok(page) = runtime
            .store()
            .events_after_paginated(cursor_seq, topics, destination, PAGE_SIZE)
        else {
            break;
        };
        if page.events.is_empty() {
            break;
        }
        for env in page.events {
            last_delivered = last_delivered.max(env.cursor.seq);
            if out_tx.send(DaemonWireFrame::Event { envelope: env }).is_err() {
                return last_delivered;
            }
        }
        if !page.has_more || page.next_after_seq <= cursor_seq {
            break;
        }
        cursor_seq = page.next_after_seq;
    }
    last_delivered
}
