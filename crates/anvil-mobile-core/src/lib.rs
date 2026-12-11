//! Canonical Rust mobile client core (`anvil-mobile-core`) with UniFFI Swift/Kotlin bindings
//! (`native` feature, default) and WASM bindings (`wasm` feature) for the local React iOS simulator.
//!
//! Keeps 100% of mobile chat business logic inside Rust — pairing, bearer auth, HTTP/WS
//! transport, self-healing reconnects, `(term, seq)` cursor catch-up, optimistic sends with
//! `idempotency_key`, queue-receipt/pending-reply state reduction, and Follower -> Leader
//! topology resolution — so SwiftUI (iOS), Compose (Android), and the local React simulator
//! remain strictly visual shells over the exact same Rust state model.

#[cfg(feature = "native")]
uniffi::setup_scaffolding!();

#[cfg(feature = "native")]
pub mod client;
pub mod state;
#[cfg(feature = "native")]
pub mod transport;
pub mod types;
#[cfg(feature = "wasm")]
pub mod wasm;

#[cfg(feature = "native")]
pub use client::AnvilMobileClient;
pub use state::{DEFAULT_DESTINATION, MobileChatStore};
#[cfg(feature = "native")]
pub use types::MobileChatObserver;
pub use types::{
    MobileChatActivity, MobileChatMessage, MobileChatSnapshot, MobileClientError,
    MobileClusterSummary, MobileConnectionPhase, MobileCredentials, MobileDeliveryState,
    MobilePendingReply, MobileQuestionAnswer, MobileQuestionOption, MobileQuestionPrompt,
    MobileQueueReceipt, MobileReceiptItem, MobileSenderKind, MobileStructuredQuestion,
    MobileWorkerHost,
};
