//! Dedicated clean-slate Anvil Agents daemon (`anvil-agentd`) + client library.
//!
//! Provides:
//! - Headless background daemon hosting [`anvil_runtime::AnvilRuntime`]
//! - Local Unix Domain Socket JSONL IPC (`0600` permissions, zero-friction local CLI/TUI/desktop)
//! - Authenticated HTTP + WebSocket API for mobile apps (chat slice), remote TUIs, and Iso Studio
//! - Pluggable NetBird / Tailscale / Static mesh peer discovery & symmetric elected-leader failover

pub mod cli;
pub mod client;
pub mod config;
pub mod http;
pub mod mobile_web;
pub mod peer_mesh;
pub mod peer_update;
pub mod pg_migrate;
pub mod remote_ops;
pub mod remote_worker;
pub mod server;
pub mod uds;

pub use anvil_runtime::telemetry;
pub use client::{DaemonClient, DaemonClientTarget, EventStreamHandle};
pub use config::{
    DEFAULT_HTTP_PORT, DaemonAuthMode, DaemonConfig, default_data_dir, default_socket_path,
};
pub use peer_mesh::PeerMeshManager;
pub use peer_update::{
    PeerUpdateManager, PeerUpdateOverrides, PendingRestartAction, current_node_build_info,
    format_version_banner,
};
pub use server::{DaemonServer, RunningDaemon};
