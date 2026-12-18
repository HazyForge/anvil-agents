//! Abstraction #1 for Anvil Agents:
//! - Inbound messages & durably stored messages (`InboundMessage`, `StoredMessage`)
//! - Swappable `HistoryStore` adapter (`InMemoryHistoryStore`, optional `SqliteHistoryStore`)
//! - Timer-driven burst coalescing crate (`BurstConfig`, `BurstHandle`, `MessageBurst`)
//! - End-to-end `MessageIngress` enforcing store-before-burst durability

pub mod burst;
pub mod error;
pub mod ingress;
pub mod store;
pub mod types;

pub use burst::{BurstConfig, BurstHandle};
pub use error::{MessageError, Result};
pub use ingress::MessageIngress;
pub use store::{HistoryStore, InMemoryHistoryStore};
#[cfg(feature = "postgres")]
pub use store::PostgresHistoryStore;
#[cfg(feature = "sqlite")]
pub use store::SqliteHistoryStore;
pub use types::{
    BurstId, ChatArchiveSearchHit, ChatStackSummary, DEFAULT_CHAT_DESTINATION, FlushReason,
    InboundMessage, IngressEvent, MessageBurst, MessageId, Sender, StoredMessage,
    normalize_destination,
};
