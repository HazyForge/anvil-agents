//! Canonical Rust mobile client core (`anvil-mobile-core`) with UniFFI Swift/Kotlin bindings.
//!
//! Keeps 100% of mobile chat business logic inside Rust — pairing, bearer auth, HTTP/WS
//! transport, self-healing reconnects, `(term, seq)` cursor catch-up, optimistic sends with
//! `idempotency_key`, queue-receipt/pending-reply state reduction, and Follower -> Leader
//! topology resolution — so SwiftUI (iOS) or Compose (Android) remains strictly a visual layer.

uniffi::setup_scaffolding!();

pub mod client;
pub mod state;
pub mod transport;
pub mod types;

pub use client::AnvilMobileClient;
pub use state::{DEFAULT_DESTINATION, MobileChatStore};
pub use types::{
    MobileChatActivity, MobileChatMessage, MobileChatObserver, MobileChatSnapshot,
    MobileClientError, MobileClusterSummary, MobileConnectionPhase, MobileCredentials,
    MobileDeliveryState, MobilePendingReply, MobileQueueReceipt, MobileReceiptItem,
    MobileSenderKind, MobileWorkerHost,
};
