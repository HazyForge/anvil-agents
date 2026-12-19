use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cursor::EventCursor;
use crate::update::{NodeBuildInfo, PeerUpdateNodeStatus};

/// Wire protocol version negotiated on `Hello`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Convenience alias representing whichever daemon node is handling the request locally.
/// Persisted bindings & events always record the real [`NodeId`] so multi-host peers never collide.
pub const LOCAL_NODE_ALIAS: &str = "local";

/// Stable, persistent identifier for an `anvil-agentd` peer node.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    pub fn new(raw: impl Into<String>) -> Self {
        let s = raw.into();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            Self::generate()
        } else {
            Self(trimmed.to_string())
        }
    }

    pub fn generate() -> Self {
        Self(format!("node-{}", Uuid::new_v4().simple()))
    }

    pub fn local_alias() -> Self {
        Self(LOCAL_NODE_ALIAS.to_string())
    }

    pub fn is_local_alias(&self) -> bool {
        self.0.eq_ignore_ascii_case(LOCAL_NODE_ALIAS)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for NodeId {
    fn default() -> Self {
        Self::local_alias()
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for NodeId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for NodeId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Persistent identity metadata stored on disk in `<data_dir>/node.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeIdentity {
    pub node_id: NodeId,
    pub label: String,
    pub created_at: DateTime<Utc>,
}

/// Leadership role of a peer node in the `anvil-agentd` cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum NodeRole {
    Leader {
        term: u64,
        elected_at: DateTime<Utc>,
    },
    Follower {
        term: u64,
        leader_id: NodeId,
        leader_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader_addr: Option<String>,
    },
    Electing {
        term: u64,
    },
}

impl NodeRole {
    pub fn is_leader(&self) -> bool {
        matches!(self, Self::Leader { .. })
    }

    pub fn term(&self) -> u64 {
        match self {
            Self::Leader { term, .. } | Self::Follower { term, .. } | Self::Electing { term } => {
                *term
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Leader { .. } => "leader",
            Self::Follower { .. } => "follower",
            Self::Electing { .. } => "electing",
        }
    }
}

/// Failover behavior when the current leader becomes unreachable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailoverPolicy {
    /// Uses `Availability` for 1–2 node personal setups and `Quorum` for 3+ node clusters.
    #[default]
    Auto,
    /// Surviving peer promotes itself when the leader times out so work keeps moving even in a 2-node pair.
    Availability,
    /// Strict majority quorum (`votes > total_nodes / 2`) required to elect a leader.
    Quorum,
}

impl FailoverPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Availability => "availability",
            Self::Quorum => "quorum",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "availability" | "survivor" | "ap" => Some(Self::Availability),
            "quorum" | "raft" | "cp" => Some(Self::Quorum),
            _ => None,
        }
    }
}

/// Overlay / mesh network adapter provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshProviderKind {
    #[default]
    Auto,
    NetBird,
    Tailscale,
    Static,
}

impl MeshProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::NetBird => "netbird",
            Self::Tailscale => "tailscale",
            Self::Static => "static",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "netbird" | "nb" | "wt0" => Some(Self::NetBird),
            "tailscale" | "ts" | "tailscale0" => Some(Self::Tailscale),
            "static" | "lan" | "direct" | "none" => Some(Self::Static),
            _ => None,
        }
    }
}

impl fmt::Display for MeshProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Local host overlay network status returned by a `MeshNetworkAdapter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshLocalEndpoint {
    pub provider: MeshProviderKind,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Default for MeshLocalEndpoint {
    fn default() -> Self {
        Self {
            provider: MeshProviderKind::Static,
            online: true,
            ip: Some("127.0.0.1".to_string()),
            dns_name: None,
            interface: None,
            detail: Some("loopback/static".to_string()),
        }
    }
}

/// Candidate peer discovered from a mesh overlay (NetBird / Tailscale / static config).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredMeshPeer {
    pub provider: MeshProviderKind,
    pub label: String,
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    pub online: bool,
    pub endpoint_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Network origin classification for incoming connections (informational; tokens are always enforced).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshPeerTrust {
    Loopback,
    NetBird,
    Tailscale,
    LanOrStatic,
    Unknown,
}

/// Discovered build/runtime toolchain installed on a node (AA-014).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Host OS, environment, architecture, physical-host fingerprint, discovered toolchains, and
/// probed/operator capability tags advertised across peers.
///
/// Enables smooth, zero-friction machine placement (e.g. automatically routing iOS/Xcode/SwiftUI
/// builds to a connected `macos` node, recognizing shared WSL2 physical hardware, or surfacing
/// clear diagnostics when no matching node exists).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePlatform {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Deterministic fingerprint of the underlying physical/VM host (shared by WSL2 distros
    /// running on the same Windows host so CPU/RAM are not double-counted; AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_id: Option<String>,
    /// Human-readable label for the shared physical host (e.g. `"WSL2 Shared VM (DESKTOP)"`; AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_label: Option<String>,
    /// Discovered toolchains and their exact versions/paths on this node (AA-014).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toolchains: Vec<ToolchainInfo>,
    /// Coding harnesses verified as locally installed and configured with credentials/auth on this
    /// node (fast zero-network local check: CLI present + non-empty auth/credentials or API key).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_harnesses: Vec<String>,
    /// True when this node runs in isolated Sandbox Node mode (non-voting cluster observer,
    /// explicit-only workload placement, jailed to `sandbox_root`).
    #[serde(default)]
    pub sandbox: bool,
    /// Canonical host root directory confining workspaces, path syncs, and ops commands on a Sandbox Node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_root: Option<String>,
    /// True when this node runs as a permanent non-voting worker peer (executes builds/ops/CUA and
    /// forwards client RPCs to the Leader, never votes in elections, never becomes Leader, and
    /// never replicates the Leader's control-plane SQLite state). Unlike `sandbox`, worker-only
    /// nodes are persistent full-citizen workers eligible for normal placement and not path-jailed.
    #[serde(default)]
    pub worker_only: bool,
}

impl NodePlatform {
    pub fn is_sandbox(&self) -> bool {
        self.sandbox
            || self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case("sandbox"))
    }
    pub fn is_worker_only(&self) -> bool {
        self.worker_only
    }
    /// True when this node does not participate in leader elections, voting quorum, or
    /// control-plane SQLite replication (either `--sandbox` or `--worker-only`).
    pub fn is_non_voting(&self) -> bool {
        self.is_sandbox() || self.is_worker_only()
    }
    pub fn is_empty(&self) -> bool {
        self.os.trim().is_empty()
            && self.environment.trim().is_empty()
            && self.arch.trim().is_empty()
            && self.capabilities.is_empty()
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        let needle = cap.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.os.eq_ignore_ascii_case(&needle)
            || self.environment.eq_ignore_ascii_case(&needle)
            || self.arch.eq_ignore_ascii_case(&needle)
            || self
                .capabilities
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&needle))
    }

    /// Compact human tag suitable for chat chips (e.g. `"mac · ios"`, `"arch"`, `"wsl"`, `"linux"`).
    pub fn short_badge(&self) -> String {
        let env = self.environment.trim().to_ascii_lowercase();
        let os = self.os.trim().to_ascii_lowercase();
        let base = if env == "macos" || os == "macos" || os == "darwin" {
            "mac"
        } else if env == "wsl" {
            "wsl"
        } else if env == "archlinux" || env == "arch" {
            "arch"
        } else if !env.is_empty() {
            env.as_str()
        } else if !os.is_empty() {
            os.as_str()
        } else {
            ""
        };
        if self.is_sandbox() {
            if base.is_empty() {
                "sandbox".to_string()
            } else {
                format!("{base}·sandbox")
            }
        } else if self.has_capability("ios") || self.has_capability("xcode") {
            if base.is_empty() {
                "ios".to_string()
            } else {
                format!("{base}·ios")
            }
        } else if self.has_capability("gpu") || self.has_capability("cuda") {
            if base.is_empty() {
                "gpu".to_string()
            } else {
                format!("{base}·gpu")
            }
        } else {
            base.to_string()
        }
    }
}

/// Known state of one peer daemon in the cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub node_id: NodeId,
    pub label: String,
    pub advertise_addr: String,
    pub role: String,
    pub term: u64,
    pub online: bool,
    pub last_seen_at: DateTime<Utc>,
    pub last_applied_seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_provider: Option<MeshProviderKind>,
    #[serde(default)]
    pub platform: NodePlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<NodeBuildInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_status: Option<PeerUpdateNodeStatus>,
}

/// High-level cluster quorum and write-authority state exposed to clients and Studio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterHealthState {
    /// Cluster has valid leadership authority (single-node or active majority quorum).
    #[default]
    Healthy,
    /// Cluster lacks a voting majority; writes and conflicting execution are suspended.
    DegradedNoQuorum,
    /// Former leader lost continuing quorum authority during a partition and stepped down / fenced writes.
    PartitionedSuspended,
    /// Connectivity returned after divergence; explicit operator reconciliation is pending.
    Reconciling,
}

impl ClusterHealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::DegradedNoQuorum => "degraded_no_quorum",
            Self::PartitionedSuspended => "partitioned_suspended",
            Self::Reconciling => "reconciling",
        }
    }

    pub fn is_degraded(self) -> bool {
        !matches!(self, Self::Healthy)
    }
}

/// Explicit operator action to reconcile a node whose local log diverged during a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciliationStrategy {
    /// Save a local recovery snapshot of diverged state, then adopt the authoritative leader's state.
    BackupAndAdoptLeader,
    /// Immediately adopt the authoritative leader's state (discarding local diverged tail).
    AdoptLeader,
    /// Mark the divergence report reviewed/cleared once resolved.
    Acknowledge,
}

/// Summary of diverged cluster state requiring explicit reconciliation after a partition heals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciliationSummaryDto {
    pub detected_at: DateTime<Utc>,
    pub local_term: u64,
    pub local_seq: u64,
    pub leader_id: NodeId,
    pub leader_term: u64,
    pub leader_seq: u64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_snapshot_id: Option<String>,
}

/// Full cluster view returned by `GetClusterStatus` and `GET /v1/cluster`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterStatus {
    pub self_node: NodeIdentity,
    pub role: NodeRole,
    pub term: u64,
    pub failover_policy: FailoverPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_advertise_addr: Option<String>,
    pub head_cursor: EventCursor,
    pub mesh: MeshLocalEndpoint,
    #[serde(default)]
    pub self_platform: NodePlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_build: Option<NodeBuildInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub self_harnesses: Vec<String>,
    #[serde(default)]
    pub peers: Vec<PeerInfo>,
    #[serde(default)]
    pub cluster_health: ClusterHealthState,
    #[serde(default = "default_one")]
    pub quorum_size: usize,
    #[serde(default = "default_one")]
    pub reachable_voting_nodes: usize,
    #[serde(default = "default_one")]
    pub total_voting_nodes: usize,
    #[serde(default = "default_node_true")]
    pub has_quorum: bool,
    #[serde(default = "default_node_true")]
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_valid_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reconciliation: Option<ReconciliationSummaryDto>,
}

fn default_one() -> usize {
    1
}

fn default_node_true() -> bool {
    true
}
