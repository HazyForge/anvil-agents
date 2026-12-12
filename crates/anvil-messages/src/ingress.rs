use std::sync::Arc;

use tokio::sync::{broadcast, mpsc};

use crate::burst::{BurstConfig, BurstHandle};
use crate::error::{MessageError, Result};
use crate::store::HistoryStore;
use crate::types::{InboundMessage, IngressEvent, MessageBurst, StoredMessage};

/// End-to-end ingress abstraction combining the durable `history stack` ([`HistoryStore`])
/// with the timer-driven orange burst crate ([`BurstHandle`]).
///
/// Enforces Invariant #1: every accepted [`InboundMessage`] is durably persisted to
/// `HistoryStore` BEFORE it enters the burst window, so raw messages are never lost
/// even if the burst is later superseded, dropped as fluff, or interrupted by a crash.
#[derive(Clone)]
pub struct MessageIngress {
    store: Arc<dyn HistoryStore>,
    burst: BurstHandle,
    events: broadcast::Sender<IngressEvent>,
}

impl MessageIngress {
    /// Spawn a [`MessageIngress`] and return its downstream [`mpsc::UnboundedReceiver<MessageBurst>`].
    pub fn spawn(
        store: Arc<dyn HistoryStore>,
        config: BurstConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<MessageBurst>)> {
        let (events, _) = broadcast::channel(256);
        let (raw_burst_tx, mut raw_burst_rx) = mpsc::unbounded_channel::<MessageBurst>();
        let (out_burst_tx, out_burst_rx) = mpsc::unbounded_channel::<MessageBurst>();

        let burst = BurstHandle::spawn(config, raw_burst_tx)?;

        // Forward closed bursts to both the downstream pipeline consumer and event subscribers.
        let events_bg = events.clone();
        tokio::spawn(async move {
            while let Some(b) = raw_burst_rx.recv().await {
                let _ = events_bg.send(IngressEvent::BurstFlushed { burst: b.clone() });
                if out_burst_tx.send(b).is_err() {
                    break;
                }
            }
        });

        Ok((
            Self {
                store,
                burst,
                events,
            },
            out_burst_rx,
        ))
    }

    /// Persist `message` verbatim to the `history stack` immediately, then enqueue into the burst crate.
    pub async fn ingest(&self, message: InboundMessage) -> Result<StoredMessage> {
        if message.content.trim().is_empty() {
            return Err(MessageError::InvalidInput(
                "message content must not be empty or whitespace-only".to_string(),
            ));
        }
        let stored = self.store.append(message).await?;
        let _ = self.events.send(IngressEvent::MessageStored {
            message: stored.clone(),
        });
        self.burst.push(stored.clone())?;
        Ok(stored)
    }

    /// Re-enqueue an already-persisted [`StoredMessage`] into the burst pipeline without inserting
    /// a duplicate record in [`HistoryStore`] (used for non-duplicating processing retries, `ANV-13`).
    pub async fn requeue_stored(&self, stored: StoredMessage) -> Result<()> {
        self.burst.push(stored)?;
        Ok(())
    }

    /// Convenience helper for user text messages.
    pub async fn ingest_user(&self, content: impl Into<String>) -> Result<StoredMessage> {
        self.ingest(InboundMessage::user(content)).await
    }

    /// Immediately flush any currently buffered burst crate without waiting for `quiet_window`.
    pub async fn flush_now(&self) -> Option<MessageBurst> {
        self.burst.flush_now().await
    }

    /// Gracefully drain remaining buffered messages and close the burst loop.
    pub async fn shutdown(&self) -> Option<MessageBurst> {
        self.burst.shutdown().await
    }

    /// Access the underlying `history stack` adapter.
    pub fn history(&self) -> &Arc<dyn HistoryStore> {
        &self.store
    }

    /// Subscribe to real-time [`IngressEvent`]s (`MessageStored`, `BurstFlushed`).
    pub fn subscribe(&self) -> broadcast::Receiver<IngressEvent> {
        self.events.subscribe()
    }
}
