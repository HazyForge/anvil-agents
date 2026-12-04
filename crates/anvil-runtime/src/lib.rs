//! Headless canonical runtime for `anvil-agentd`.
//!
//! Owns the full Anvil Agents execution engine (`MessageIngress`, `BurstPipeline`,
//! `ProjectRegistry`, `OutboundChatBus`, `WorkerRegistry`, durable `(term, seq)` event log,
//! device pairing/auth, notification hooks, pluggable `MeshNetworkAdapter`, and symmetric
//! peer `LeadershipController`) with zero HTTP/UI/simulation coupling.

pub mod error;
pub mod event_log;
pub mod identity;
pub mod leadership;
pub mod mesh;
pub mod notifications;
pub mod runtime;

pub use error::{Result, RuntimeError};
pub use event_log::DaemonStore;
pub use identity::{load_or_create_node_identity, resolve_workspace_worker_id};
pub use leadership::LeadershipController;
pub use mesh::{
    AutoMeshAdapter, MeshNetworkAdapter, NetBirdMeshAdapter, StaticMeshAdapter,
    TailscaleMeshAdapter, build_mesh_adapter, parse_netbird_status_json,
    parse_tailscale_status_json,
};
pub use notifications::dispatch_notification_hooks;
pub use runtime::{AnvilRuntime, AnvilRuntimeConfig, AnvilRuntimeOverrides};
