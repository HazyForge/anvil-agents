//! Optional built-in adapters enabled via Cargo feature flags.
//!
//! - `memory` (default): [`InMemoryStore`] session store.
//! - `mock`: [`MockModel`] scripted provider (non-streaming and streaming) for testing.
//! - `tracing`: [`TracingHook`] structured observability hook.

#[cfg(feature = "memory")]
pub mod memory;

#[cfg(feature = "mock")]
pub mod mock;

#[cfg(feature = "tracing")]
pub mod tracing;

#[cfg(feature = "memory")]
pub use memory::InMemoryStore;

#[cfg(feature = "mock")]
pub use mock::MockModel;

#[cfg(feature = "tracing")]
pub use tracing::TracingHook;
