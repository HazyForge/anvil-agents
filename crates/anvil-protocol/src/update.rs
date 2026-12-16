//! Cluster-native build identity, staged release manifests, and drain-safe peer auto-update DTOs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::node::NodeId;

/// Cryptographic & compile-time identity of a running `anvil-agentd` binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeBuildInfo {
    /// Crate version (`CARGO_PKG_VERSION`).
    pub version: String,
    /// Short Git commit SHA captured at build time (or `"unknown"`).
    pub git_sha: String,
    /// Whether the working tree had uncommitted modifications when compiled.
    #[serde(default)]
    pub git_dirty: bool,
    /// Unix timestamp (seconds) when the binary was compiled — establishes monotonic build ordering.
    #[serde(default)]
    pub built_at_epoch_secs: u64,
    /// Rust target triple (e.g. `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`).
    pub target_triple: String,
    /// Lowercase hex SHA-256 digest of the executable binary on disk.
    pub binary_sha256: String,
}

impl NodeBuildInfo {
    /// Compact human-readable build identifier (e.g. `v0.1.0@1691c3c (a1b2c3d4)`).
    pub fn short_label(&self) -> String {
        let dirty = if self.git_dirty { "*" } else { "" };
        let sha8: String = self.binary_sha256.chars().take(8).collect();
        if sha8.is_empty() {
            format!("v{}@{}{dirty}", self.version, self.git_sha)
        } else {
            format!("v{}@{}{dirty} ({sha8})", self.version, self.git_sha)
        }
    }

    /// Returns `true` when `self` represents a strictly newer binary than `other` for the same target.
    pub fn is_strictly_newer_than(&self, other: &Self) -> bool {
        if self.target_triple != other.target_triple {
            return false;
        }
        if !self.binary_sha256.is_empty() && self.binary_sha256 == other.binary_sha256 {
            return false;
        }
        self.built_at_epoch_secs > other.built_at_epoch_secs
    }
}

/// Metadata for one release binary staged on the Leader for mesh rollout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedReleaseDescriptor {
    pub target_triple: String,
    pub version: String,
    pub git_sha: String,
    #[serde(default)]
    pub git_dirty: bool,
    #[serde(default)]
    pub built_at_epoch_secs: u64,
    pub binary_sha256: String,
    pub size_bytes: u64,
    /// Where this release came from (`"leader_self"` or `"staged_dir"`).
    #[serde(default = "default_release_source")]
    pub source: String,
}

fn default_release_source() -> String {
    "leader_self".to_string()
}

impl StagedReleaseDescriptor {
    pub fn as_build_info(&self) -> NodeBuildInfo {
        NodeBuildInfo {
            version: self.version.clone(),
            git_sha: self.git_sha.clone(),
            git_dirty: self.git_dirty,
            built_at_epoch_secs: self.built_at_epoch_secs,
            target_triple: self.target_triple.clone(),
            binary_sha256: self.binary_sha256.clone(),
        }
    }

    pub fn short_label(&self) -> String {
        self.as_build_info().short_label()
    }
}

/// Leader's catalog of staged binaries available over `/v1/peer/update/artifact/{target_triple}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterReleaseManifest {
    pub leader_id: NodeId,
    pub leader_label: String,
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub releases: Vec<StagedReleaseDescriptor>,
}

/// Lifecycle phase of a peer daemon's self-update state machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerUpdateStateKind {
    #[default]
    Idle,
    Downloading,
    Verifying,
    Draining,
    Swapping,
    Restarting,
    Succeeded,
    RolledBack,
    Failed,
}

impl PeerUpdateStateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Draining => "draining",
            Self::Swapping => "swapping",
            Self::Restarting => "restarting",
            Self::Succeeded => "succeeded",
            Self::RolledBack => "rolled_back",
            Self::Failed => "failed",
        }
    }

    pub const fn is_in_progress(self) -> bool {
        matches!(
            self,
            Self::Downloading | Self::Verifying | Self::Draining | Self::Swapping | Self::Restarting
        )
    }
}

/// Self-update health & progress reported by a peer in heartbeats and `/v1/peer/update/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateNodeStatus {
    #[serde(default)]
    pub state: PeerUpdateStateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_git_sha: Option<String>,
    #[serde(default)]
    pub active_builders: usize,
    #[serde(default)]
    pub draining_for_update: bool,
    #[serde(default)]
    pub can_rollback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_sha256: Option<String>,
    #[serde(default = "default_true")]
    pub self_update_enabled: bool,
    /// `"in_place"` | `"data_dir_trampoline"` | `"disabled"`.
    #[serde(default = "default_install_mode")]
    pub install_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

fn default_install_mode() -> String {
    "in_place".to_string()
}

impl Default for PeerUpdateNodeStatus {
    fn default() -> Self {
        Self {
            state: PeerUpdateStateKind::Idle,
            target_sha256: None,
            target_git_sha: None,
            active_builders: 0,
            draining_for_update: false,
            can_rollback: false,
            rollback_sha256: None,
            self_update_enabled: true,
            install_mode: default_install_mode(),
            detail: None,
            last_error: None,
            updated_at: Utc::now(),
        }
    }
}

/// Persisted Leader policy governing automatic drain-safe peer rollouts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdatePolicy {
    /// When `true` (default), Leader automatically rolls newer staged binaries out to matching peers.
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    /// Maximum seconds a peer waits for running builders to finish before deferring a rollout.
    #[serde(default = "default_drain_timeout_secs")]
    pub drain_timeout_secs: u64,
    /// Maximum seconds the post-swap startup watchdog waits for `/v1/health` before rolling back.
    #[serde(default = "default_health_verify_timeout_secs")]
    pub health_verify_timeout_secs: u64,
    /// Maximum peers rolled simultaneously (1 = strict one-by-one rolling safety).
    #[serde(default = "default_max_concurrent_peers")]
    pub max_concurrent_peers: usize,
    /// Backoff seconds before automatically retrying a peer after a failed or rolled-back attempt.
    #[serde(default = "default_cooldown_after_failure_secs")]
    pub cooldown_after_failure_secs: u64,
    /// Whether automatic rollouts may replace a peer binary with an older timestamped build.
    #[serde(default)]
    pub allow_downgrade: bool,
}

fn default_drain_timeout_secs() -> u64 {
    1800
}

fn default_health_verify_timeout_secs() -> u64 {
    25
}

fn default_max_concurrent_peers() -> usize {
    1
}

fn default_cooldown_after_failure_secs() -> u64 {
    300
}

impl Default for ClusterUpdatePolicy {
    fn default() -> Self {
        Self {
            auto_update_enabled: true,
            drain_timeout_secs: default_drain_timeout_secs(),
            health_verify_timeout_secs: default_health_verify_timeout_secs(),
            max_concurrent_peers: default_max_concurrent_peers(),
            cooldown_after_failure_secs: default_cooldown_after_failure_secs(),
            allow_downgrade: false,
        }
    }
}

/// Partial update patch for `POST /v1/cluster/update/policy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdatePolicyPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_verify_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_peers: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_after_failure_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_downgrade: Option<bool>,
}

/// Authenticated Leader → Peer RPC (`POST /v1/peer/update/apply`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateApplyRequest {
    pub target_triple: String,
    pub expected_sha256: String,
    pub version: String,
    pub git_sha: String,
    #[serde(default)]
    pub built_at_epoch_secs: u64,
    /// Full URL on the Leader serving the raw binary artifact.
    pub download_url: String,
    /// When `true`, skips drain-timeout deferral and bypasses version monotonicity checks.
    #[serde(default)]
    pub force: bool,
    /// Explicitly allow swapping to an older build timestamp (e.g. pinning / manual rollback).
    #[serde(default)]
    pub allow_downgrade: bool,
    #[serde(default = "default_drain_timeout_secs")]
    pub drain_timeout_secs: u64,
    #[serde(default = "default_health_verify_timeout_secs")]
    pub health_verify_timeout_secs: u64,
}

/// Peer acknowledgment to [`PeerUpdateApplyRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateApplyResponse {
    pub accepted: bool,
    /// `"scheduled"` | `"already_up_to_date"` | `"busy"` | `"rejected"`.
    pub status: String,
    pub detail: String,
    pub node_status: PeerUpdateNodeStatus,
}

/// Authenticated Leader → Peer RPC (`POST /v1/peer/update/rollback`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateRollbackRequest {
    #[serde(default)]
    pub force: bool,
    #[serde(default = "default_drain_timeout_secs")]
    pub drain_timeout_secs: u64,
    #[serde(default = "default_health_verify_timeout_secs")]
    pub health_verify_timeout_secs: u64,
}

/// Peer acknowledgment to [`PeerUpdateRollbackRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateRollbackResponse {
    pub accepted: bool,
    pub status: String,
    pub detail: String,
    pub node_status: PeerUpdateNodeStatus,
}

/// Per-peer summary returned in [`ClusterUpdateStatusDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUpdateSummaryDto {
    pub node_id: NodeId,
    pub label: String,
    pub advertise_addr: String,
    pub online: bool,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_build: Option<NodeBuildInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_release: Option<StagedReleaseDescriptor>,
    pub up_to_date: bool,
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_status: Option<PeerUpdateNodeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
}

/// Fleet-wide update status returned by `GET /v1/cluster/update/status` & `anvil-agentd update status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdateStatusDto {
    pub leader_id: NodeId,
    pub leader_label: String,
    pub leader_build: NodeBuildInfo,
    pub policy: ClusterUpdatePolicy,
    #[serde(default)]
    pub staged_releases: Vec<StagedReleaseDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_rollout_peer_id: Option<NodeId>,
    #[serde(default)]
    pub peers: Vec<PeerUpdateSummaryDto>,
    pub outdated_peer_count: usize,
    pub generated_at: DateTime<Utc>,
}

/// Operator request (`POST /v1/cluster/update/rollout`) to roll out updates remotely.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdateRolloutRequest {
    /// Optional peer node_id or label; when omitted, triggers rollout for all outdated peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Bypass drain deferral and cooldowns.
    #[serde(default)]
    pub force: bool,
    /// Allow rolling out a binary whose build timestamp is not newer than the peer's current binary.
    #[serde(default)]
    pub allow_downgrade: bool,
}

/// Operator response to [`ClusterUpdateRolloutRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdateRolloutResponse {
    pub ok: bool,
    #[serde(default)]
    pub triggered_peers: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<String>,
    pub message: String,
}

/// Operator request (`POST /v1/cluster/update/rollback`) to roll back a peer to its `.prev` binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdateRollbackRequest {
    /// Target peer `node_id` or `label`.
    pub node_id: String,
    #[serde(default)]
    pub force: bool,
}

/// Operator response to [`ClusterUpdateRollbackRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterUpdateRollbackResponse {
    pub ok: bool,
    pub node_id: String,
    pub status: String,
    pub detail: String,
}
