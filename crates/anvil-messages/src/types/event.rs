use serde::{Deserialize, Serialize};

use super::burst::MessageBurst;
use super::message::StoredMessage;

/// Observable lifecycle events emitted by [`crate::MessageIngress`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IngressEvent {
    MessageStored { message: StoredMessage },
    BurstFlushed { burst: MessageBurst },
}
