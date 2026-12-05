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
            let Ok(mut line) = serde_json::to_string(&frame) else {
                continue;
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
                                let mut last_replayed = after_seq;
                                if let Ok(missed) = mesh.runtime().store().events_after(
                                    after_seq,
                                    &resolved_topics,
                                    destination.as_deref(),
                                    2000,
                                ) {
                                    for env in missed {
                                        last_replayed = last_replayed.max(env.cursor.seq);
                                        let _ = out_tx.send(DaemonWireFrame::Event { envelope: env });
                                    }
                                }
                                let head = mesh.runtime().head_cursor();
                                let _ = out_tx.send(DaemonWireFrame::ReplayComplete {
                                    subscribed_topics: resolved_topics.clone(),
                                    head_cursor: head,
                                });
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
                            if matches!(env.event, anvil_protocol::DaemonEvent::RuntimeReset) {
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
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
}
