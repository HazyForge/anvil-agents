use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{ChatActivityState, PendingReplyItem};
use crate::cursor::EventCursor;
use crate::events::DaemonEventEnvelope;
use crate::node::{MeshProviderKind, NodeId, NodePlatform, PeerInfo};
use crate::wire::{ClientRequestFrame, DaemonWireFrame};

/// Leader election vote request sent between symmetric `anvil-agentd` peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerVoteRequest {
    pub term: u64,
    pub candidate_id: NodeId,
    pub candidate_label: String,
    pub candidate_addr: String,
    pub last_cursor: EventCursor,
    #[serde(default)]
    pub priority: u32,
}

/// Leader election vote response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerVoteResponse {
    pub term: u64,
    pub vote_granted: bool,
    pub voter_id: NodeId,
    pub voter_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_leader_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_leader_addr: Option<String>,
}

/// Periodic heartbeat sent from the elected Leader to every peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerHeartbeatRequest {
    pub term: u64,
    pub leader_id: NodeId,
    pub leader_label: String,
    pub leader_addr: String,
    pub head_cursor: EventCursor,
    #[serde(default)]
    pub known_peers: Vec<PeerInfo>,
    #[serde(default)]
    pub leader_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_provider: Option<MeshProviderKind>,
    #[serde(default)]
    pub leader_platform: NodePlatform,
}

/// Follower acknowledgment to Leader heartbeat, advertising its applied cursor & local harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerHeartbeatResponse {
    pub term: u64,
    pub accepted: bool,
    pub follower_id: NodeId,
    pub follower_label: String,
    pub last_applied_cursor: EventCursor,
    #[serde(default)]
    pub follower_harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_provider: Option<MeshProviderKind>,
    #[serde(default)]
    pub follower_platform: NodePlatform,
}

/// Ephemeral live chat activity state mirrored from Leader to Followers so mobile clients
/// attached to a Follower peer see live `Buffering`/`Thinking`/`Composing` indicators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerChatActivity {
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub activity: ChatActivityState,
}

/// Incremental replicated event batch pulled by a follower peer (`GET /v1/peer/events?after_seq=...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerEventsResponse {
    pub term: u64,
    pub leader_id: NodeId,
    pub events: Vec<DaemonEventEnvelope>,
    pub head_cursor: EventCursor,
    #[serde(default)]
    pub snapshot_required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_activities: Vec<PeerChatActivity>,
}

/// Markdown KB document carried in full state replication snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicatedKbDoc {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub content: String,
}

/// Full portable runtime snapshot used when a new or lagging peer joins/rejoins the cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerRuntimeSnapshot {
    pub term: u64,
    pub seq: u64,
    pub origin_node: NodeId,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub messages_json: Vec<Value>,
    #[serde(default)]
    pub projects_json: Vec<Value>,
    #[serde(default)]
    pub work_items_json: Vec<Value>,
    #[serde(default)]
    pub leases_json: Vec<Value>,
    #[serde(default)]
    pub kb_docs: Vec<ReplicatedKbDoc>,
    #[serde(default)]
    pub events: Vec<DaemonEventEnvelope>,
    #[serde(default)]
    pub pending_replies: Vec<PendingReplyItem>,
}

/// Transparent Follower -> Leader request forwarding envelope so mobile/TUI clients connected
/// to any peer work seamlessly without knowing which peer currently holds leadership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerForwardRequest {
    pub origin_peer: NodeId,
    pub frame: ClientRequestFrame,
}

/// Response returned from Leader back to Follower for a forwarded client request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerForwardResponse {
    pub handled_by: NodeId,
    pub term: u64,
    pub response: DaemonWireFrame,
}
