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
            _ = out_tx.closed() => break,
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
                                Err(err) => {
                                    warn!(?err, "disconnecting UDS subscriber after incomplete backfill");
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
    finish_writer(writer_task).await;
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

/// The writer may be blocked on a dead socket, even after its channel closes.
pub(crate) async fn finish_writer(mut writer: JoinHandle<()>) {
    if tokio::time::timeout(SLOW_CONSUMER_SEND_TIMEOUT, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        let _ = writer.await;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayError {
    Storage,
    Join,
    NoProgress,
    PageBudget,
    Closed,
}

/// Both transports subscribe before starting replay. The receiver retains the
/// live tail while we read the durable pages, including any lag notification.
/// A partial read must never become the starting cursor for live delivery.
pub(crate) async fn stream_paginated_replay(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
) -> Result<u64, ReplayError> {
    read_history(runtime, topics, destination, after_seq, out_tx, true).await
}

pub(crate) async fn backfill_lagged_events(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
) -> Result<u64, ReplayError> {
    read_history(runtime, topics, destination, after_seq, out_tx, false).await
}

async fn read_history(
    runtime: &anvil_runtime::AnvilRuntime,
    topics: &[SubscriptionTopic],
    destination: Option<&str>,
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
    initial: bool,
) -> Result<u64, ReplayError> {
    let store = runtime.store().clone();
    let filter = topics.to_vec();
    let dest = destination.map(str::to_owned);
    stream_pages(topics, after_seq, out_tx, initial, 10_000, move |cursor| {
        store
            .events_after_paginated(cursor, &filter, dest.as_deref(), 500)
            .map_err(|err| err.to_string())
    })
    .await
}

async fn stream_pages<F>(
    topics: &[SubscriptionTopic],
    after_seq: u64,
    out_tx: &mpsc::Sender<DaemonWireFrame>,
    initial: bool,
    max_pages: usize,
    read: F,
) -> Result<u64, ReplayError>
where
    F: Fn(u64) -> Result<anvil_runtime::event_log::EventsPageResult, String>
        + Send
        + Sync
        + 'static,
{
    let read = std::sync::Arc::new(read);
    let mut last = after_seq;
    let mut replayed = 0u64;
    let mut total = 0;
    for _ in 0..max_pages {
        let reader = read.clone();
        let cursor = last;
        let page = tokio::select! {
            _ = out_tx.closed() => return Err(ReplayError::Closed),
            result = tokio::task::spawn_blocking(move || reader(cursor)) => result
                .map_err(|err| {
                    warn!(%err, cursor, "history reader stopped");
                    ReplayError::Join
                })?
                .map_err(|err| {
                    warn!(%err, cursor, "history query failed");
                    ReplayError::Storage
                })?,
        };
        total = total.max(replayed.saturating_add(page.total_matching));
        for env in page.events {
            let seq = env.cursor.seq;
            if seq <= last {
                return Err(ReplayError::NoProgress);
            }
            if !send_bounded_wire(out_tx, DaemonWireFrame::Event { envelope: env }).await {
                return Err(ReplayError::Closed);
            }
            last = seq;
            replayed += 1;
        }
        if page.has_more && (last <= cursor || page.next_after_seq != last) {
            return Err(ReplayError::NoProgress);
        }
        if initial {
            let frame = if page.has_more {
                DaemonWireFrame::ReplayProgress {
                    replayed_count: replayed,
                    total_to_replay: total.max(replayed),
                    last_replayed_seq: last,
                    head_cursor: page.head_cursor,
                }
            } else {
                DaemonWireFrame::ReplayComplete {
                    subscribed_topics: topics.to_vec(),
                    head_cursor: page.head_cursor,
                    replayed_count: replayed,
                    last_replayed_seq: last,
                    complete: true,
                }
            };
            if !send_bounded_wire(out_tx, frame).await {
                return Err(ReplayError::Closed);
            }
        }
        if !page.has_more {
            return Ok(last);
        }
    }
    Err(ReplayError::PageBudget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::{DaemonEvent, DaemonEventEnvelope, EventCursor, NodeId};
    use anvil_runtime::event_log::EventsPageResult;

    fn page(seq: u64) -> EventsPageResult {
        let event = DaemonEvent::RuntimeReset;
        EventsPageResult {
            events: vec![DaemonEventEnvelope {
                cursor: EventCursor::new(1, seq),
                origin_node: NodeId::new("offline"),
                timestamp: chrono::Utc::now(),
                topic: event.topic(),
                destination: None,
                event,
            }],
            next_after_seq: seq,
            has_more: true,
            total_matching: 3,
            head_cursor: EventCursor::new(1, 3),
        }
    }

    #[tokio::test]
    async fn wi70_t16_lag_and_initial_replay_fail_closed_on_second_page_or_join_failure() {
        for initial in [false, true] {
            for expected in [
                ReplayError::Storage,
                ReplayError::Join,
                ReplayError::NoProgress,
                ReplayError::PageBudget,
            ] {
                let (live, mut rx) = broadcast::channel(1);
                for seq in 1..=3 {
                    live.send(seq).unwrap();
                }
                assert!(matches!(
                    rx.recv().await,
                    Err(broadcast::error::RecvError::Lagged(2))
                ));
                let (tx, mut delivered) = mpsc::channel(8);
                let budget = if expected == ReplayError::PageBudget {
                    1
                } else {
                    3
                };
                let crash = expected == ReplayError::Join;
                let stuck = expected == ReplayError::NoProgress;
                let result = stream_pages(&[], 0, &tx, initial, budget, move |cursor| {
                    if cursor == 0 {
                        return Ok(page(1));
                    }
                    assert_eq!(cursor, 1);
                    if crash {
                        panic!("injected blocking reader panic");
                    }
                    if stuck {
                        return Ok(EventsPageResult {
                            events: vec![],
                            ..page(1)
                        });
                    }
                    Err("injected database error".to_string())
                })
                .await;
                assert_eq!(result, Err(expected));
                drop(tx);
                let mut seqs = Vec::new();
                while let Some(frame) = delivered.recv().await {
                    match frame {
                        DaemonWireFrame::Event { envelope } => seqs.push(envelope.cursor.seq),
                        DaemonWireFrame::ReplayProgress {
                            last_replayed_seq: 1,
                            ..
                        } if initial => {}
                        _ => panic!("must not signal success or skip a cursor"),
                    }
                }
                assert_eq!(seqs, vec![1]);
                assert_eq!(rx.recv().await.unwrap(), 3);
            }
        }
    }
}
