use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::error::{MessageError, Result};
use crate::types::{FlushReason, MessageBurst, StoredMessage};

/// Tuning parameters for the ingress burst crate (timer + orange crate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstConfig {
    /// Quiet period after the most recent message before closing the burst crate.
    pub quiet_window: Duration,
    /// Upper bound on total burst duration even under continuous rapid typing.
    pub max_window: Duration,
    /// Maximum number of stored messages coalesced into a single burst crate.
    pub max_messages: usize,
}

impl Default for BurstConfig {
    fn default() -> Self {
        Self {
            quiet_window: Duration::from_millis(500),
            max_window: Duration::from_millis(2500),
            max_messages: 16,
        }
    }
}

impl BurstConfig {
    pub fn validate(&self) -> Result<()> {
        if self.max_messages == 0 {
            return Err(MessageError::InvalidConfig(
                "max_messages must be >= 1".to_string(),
            ));
        }
        if self.max_window < self.quiet_window {
            return Err(MessageError::InvalidConfig(
                "max_window must be >= quiet_window".to_string(),
            ));
        }
        Ok(())
    }
}

enum BurstCommand {
    Push(StoredMessage),
    Flush(oneshot::Sender<Option<MessageBurst>>),
    Shutdown(oneshot::Sender<Option<MessageBurst>>),
}

/// Handle to submit already-stored messages into the timer-driven burst crate.
#[derive(Clone)]
pub struct BurstHandle {
    tx: mpsc::UnboundedSender<BurstCommand>,
}

impl BurstHandle {
    /// Spawn a background burst coalescer emitting closed [`MessageBurst`] crates onto `out_tx`.
    pub fn spawn(
        config: BurstConfig,
        out_tx: mpsc::UnboundedSender<MessageBurst>,
    ) -> Result<Self> {
        config.validate()?;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_burst_loop(config, rx, out_tx));
        Ok(Self { tx })
    }

    /// Drop a durably stored message into the active burst crate.
    pub fn push(&self, message: StoredMessage) -> Result<()> {
        self.tx
            .send(BurstCommand::Push(message))
            .map_err(|_| MessageError::Store("burst loop is closed".to_string()))
    }

    /// Flush any buffered messages immediately (`FlushReason::ManualFlush`).
    /// Returns the flushed burst (also delivered onto the burst receiver) or `None` if empty.
    pub async fn flush_now(&self) -> Option<MessageBurst> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(BurstCommand::Flush(reply_tx)).is_err() {
            return None;
        }
        reply_rx.await.ok().flatten()
    }

    /// Gracefully flush any remaining buffered messages (`FlushReason::Shutdown`) and stop the loop.
    pub async fn shutdown(&self) -> Option<MessageBurst> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(BurstCommand::Shutdown(reply_tx)).is_err() {
            return None;
        }
        reply_rx.await.ok().flatten()
    }
}

async fn run_burst_loop(
    config: BurstConfig,
    mut rx: mpsc::UnboundedReceiver<BurstCommand>,
    out_tx: mpsc::UnboundedSender<MessageBurst>,
) {
    let mut pending: Vec<StoredMessage> = Vec::new();
    let mut quiet_deadline: Option<tokio::time::Instant> = None;
    let mut max_deadline: Option<tokio::time::Instant> = None;

    let emit = |pending: &mut Vec<StoredMessage>,
                quiet_deadline: &mut Option<tokio::time::Instant>,
                max_deadline: &mut Option<tokio::time::Instant>,
                reason: FlushReason|
     -> Option<MessageBurst> {
        if pending.is_empty() {
            return None;
        }
        let burst = MessageBurst::from_stored(std::mem::take(pending), reason);
        *quiet_deadline = None;
        *max_deadline = None;
        let _ = out_tx.send(burst.clone());
        Some(burst)
    };

    loop {
        if pending.is_empty() {
            match rx.recv().await {
                Some(BurstCommand::Push(msg)) => {
                    let now = tokio::time::Instant::now();
                    pending.push(msg);
                    if pending.len() >= config.max_messages {
                        emit(
                            &mut pending,
                            &mut quiet_deadline,
                            &mut max_deadline,
                            FlushReason::MaxMessages,
                        );
                    } else if config.quiet_window.is_zero() {
                        emit(
                            &mut pending,
                            &mut quiet_deadline,
                            &mut max_deadline,
                            FlushReason::QuietWindow,
                        );
                    } else {
                        quiet_deadline = Some(now + config.quiet_window);
                        max_deadline = Some(now + config.max_window);
                    }
                }
                Some(BurstCommand::Flush(reply)) => {
                    let _ = reply.send(None);
                }
                Some(BurstCommand::Shutdown(reply)) => {
                    let _ = reply.send(None);
                    break;
                }
                None => break,
            }
            continue;
        }

        let (deadline, reason) = match (quiet_deadline, max_deadline) {
            (Some(q), Some(m)) if m < q => (m, FlushReason::MaxWindow),
            (Some(q), Some(_)) => (q, FlushReason::QuietWindow),
            (Some(q), None) => (q, FlushReason::QuietWindow),
            (None, Some(m)) => (m, FlushReason::MaxWindow),
            (None, None) => (tokio::time::Instant::now(), FlushReason::QuietWindow),
        };

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                emit(&mut pending, &mut quiet_deadline, &mut max_deadline, reason);
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(BurstCommand::Push(msg)) => {
                        let now = tokio::time::Instant::now();
                        pending.push(msg);
                        if pending.len() >= config.max_messages {
                            emit(
                                &mut pending,
                                &mut quiet_deadline,
                                &mut max_deadline,
                                FlushReason::MaxMessages,
                            );
                        } else {
                            // Reset quiet_window only; keep max_deadline anchored to the first message.
                            quiet_deadline = Some(now + config.quiet_window);
                        }
                    }
                    Some(BurstCommand::Flush(reply)) => {
                        let b = emit(
                            &mut pending,
                            &mut quiet_deadline,
                            &mut max_deadline,
                            FlushReason::ManualFlush,
                        );
                        let _ = reply.send(b);
                    }
                    Some(BurstCommand::Shutdown(reply)) => {
                        let b = emit(
                            &mut pending,
                            &mut quiet_deadline,
                            &mut max_deadline,
                            FlushReason::Shutdown,
                        );
                        let _ = reply.send(b);
                        break;
                    }
                    None => {
                        emit(
                            &mut pending,
                            &mut quiet_deadline,
                            &mut max_deadline,
                            FlushReason::Shutdown,
                        );
                        break;
                    }
                }
            }
        }
    }
}
