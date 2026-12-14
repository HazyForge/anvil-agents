use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{ChatActivityState, PendingReplyItem};
use crate::cursor::EventCursor;
use crate::events::DaemonEventEnvelope;
use crate::goals::GoalDirectorConfigDto;
use crate::node::{MeshProviderKind, NodeId, NodePlatform, PeerInfo};
use crate::profiles::BurstConfigSnapshot;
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
    /// Monotonic state epoch bumped on reset, profile switch, or snapshot restore so followers
    /// immediately resync cleanly even if the new profile's `seq` is >= the follower's old `seq`.
    #[serde(default)]
    pub state_epoch: u64,
    /// Number of voting nodes required for continuing leader quorum authority.
    #[serde(default)]
    pub quorum_size: usize,
    /// Lease duration in milliseconds backed by this heartbeat round.
    #[serde(default)]
    pub lease_duration_ms: u64,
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

/// Non-disruptive peer announcement (`POST /v1/peer/announce`) used by non-voting Sandbox nodes
/// to join a running cluster and advertise their endpoint, harnesses, and sandbox boundary
/// without starting an election or disturbing the current Leader's term or voting quorum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAnnounceRequest {
    pub node_id: NodeId,
    pub label: String,
    pub advertise_addr: String,
    #[serde(default)]
    pub harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_provider: Option<MeshProviderKind>,
    #[serde(default)]
    pub platform: NodePlatform,
}

/// Leader/peer acknowledgment to [`PeerAnnounceRequest`], returning the active leader endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAnnounceResponse {
    pub accepted: bool,
    pub term: u64,
    pub responder_id: NodeId,
    pub responder_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_addr: Option<String>,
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
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_activities: Vec<PeerChatActivity>,
    /// Term of the leader's event at the follower's requested `after_seq`, used to detect
    /// silent split-brain term divergence even when `after_seq <= head_cursor.seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term_at_after_seq: Option<u64>,
    /// True when the follower's reported term at `after_seq` did not match the leader's log.
    #[serde(default)]
    pub term_diverged: bool,
    /// True when more events remain after this page and the follower should continue pulling immediately.
    #[serde(default)]
    pub has_more: bool,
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
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_name: Option<String>,
    pub origin_node: NodeId,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub messages_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_stacks_json: Vec<Value>,
    #[serde(default)]
    pub projects_json: Vec<Value>,
    #[serde(default)]
    pub work_items_json: Vec<Value>,
    #[serde(default)]
    pub leases_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harness_events_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub watermarks: BTreeMap<String, String>,
    #[serde(default)]
    pub kb_docs: Vec<ReplicatedKbDoc>,
    #[serde(default)]
    pub events: Vec<DaemonEventEnvelope>,
    #[serde(default)]
    pub pending_replies: Vec<PendingReplyItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_profiles_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composable_contexts_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub building_models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_config: Option<BurstConfigSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_goals_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal_dispatches_json: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_director_config: Option<GoalDirectorConfigDto>,
    /// Persisted interactive question prompts (open and resolved) so profile switches never drop them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub question_prompts_json: Vec<Value>,
    /// Persisted request idempotency keys so retries remain deduplicated across profile switches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idempotency_keys_json: Vec<Value>,
    /// Expected total counts recorded at capture time to verify snapshot completeness before switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_message_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_event_count: Option<u64>,
    /// Persisted unresolved workspace synchronization conflicts (AA-001 / AA-007).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_sync_conflicts: Vec<WorkspaceSyncConflictDto>,
    /// Persisted execution checkpoints so surviving nodes can recover interrupted work after failover (AA-003).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_checkpoints_json: Vec<Value>,
    /// Persisted execution spans so trace/debugger views survive snapshot recovery and failover (Cross-Node #2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_spans_json: Vec<Value>,
    /// Persisted live interventions (Cross-Node #2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interventions_json: Vec<Value>,
    /// Persisted placement decisions (Cross-Node #2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placement_decisions_json: Vec<Value>,
    /// Persisted outbound completion notifications (Cross-Node #2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_notifications_json: Vec<Value>,
}

/// Request sent to `POST /v1/peer/repo/state` to inspect a peer's local git state and
/// collect existing commit OIDs (`known_oids`) for incremental delta bundle export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoStateRequest {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Request sent to `POST /v1/peer/workspace/checkpoint` so execution checkpoint capture always runs
/// on the node that actually owns the workspace filesystem (Cross-Node #1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWorkspaceCheckpointRequest {
    pub project_id: String,
    pub path: String,
    pub checkpoint_id: String,
}

/// Response from `POST /v1/peer/workspace/checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWorkspaceCheckpointResponse {
    pub ok: bool,
    pub workspace_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_checkpoint_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<String>,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/workspace/fingerprint` so checkpoint recovery assessment always
/// inspects the node that actually owns the workspace filesystem (Cross-Node #1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWorkspaceFingerprintRequest {
    pub project_id: String,
    pub path: String,
}

/// Response from `POST /v1/peer/workspace/fingerprint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWorkspaceFingerprintResponse {
    pub ok: bool,
    pub workspace_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_head: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<String>,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One dirty (modified, added, deleted, or untracked) file observed in a peer workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDirtyFile {
    pub path: String,
    /// `"modified"`, `"added"`, `"deleted"`, `"renamed"`, or `"untracked"`.
    pub status: String,
}

/// One conflicting or destination-only file surfaced before workspace replication overwrites work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSyncConflictFileDto {
    pub path: String,
    /// `"destination_modified"`, `"destination_untracked"`, `"destination_deleted"`,
    /// `"destination_staged"`, `"destination_unmerged"`, `"both_modified"`,
    /// `"commit_diverged"`, `"branch_diverged"`, or `"tag_diverged"`.
    pub conflict_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_status: Option<String>,
}

/// Actionable workspace synchronization conflict persisted for inspection and resolution in Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSyncConflictDto {
    pub conflict_id: String,
    pub project_id: String,
    pub source_worker: String,
    #[serde(default)]
    pub source_label: String,
    pub source_path: String,
    pub target_worker: String,
    #[serde(default)]
    pub target_label: String,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tree_oid: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub destination_commits_ahead: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<WorkspaceSyncConflictFileDto>,
    pub detected_at: DateTime<Utc>,
}

/// Operator-chosen resolution for a workspace synchronization conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceSyncResolution {
    /// Cancel/dismiss the pending sync and keep destination untouched.
    KeepDestination,
    /// Save destination changes to an internal git backup ref (`refs/anvil/backup/...`) then apply source.
    BackupTargetAndApplySource,
    /// Force-overwrite destination with source without preserving destination-only changes.
    OverwriteTargetWithSource,
    /// Sync in the opposite direction (pull destination's changes back to source instead).
    SyncDestinationToSource,
}

/// Response from `POST /v1/peer/repo/state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoStateResponse {
    pub resolved_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    #[serde(default)]
    pub is_dirty: bool,
    #[serde(default)]
    pub changed_files_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<WorkspaceDirtyFile>,
    /// Commit OIDs already present in this peer's repo (used as `^<oid>` exclusions for delta bundles).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_oids: Vec<String>,
    /// True when `.git/index` currently contains staged changes relative to `HEAD`.
    #[serde(default)]
    pub has_staged_changes: bool,
    /// Non-empty when workspace integrity checks found blocking issues (corrupt git state, lockfile, merge/rebase, unmerged paths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub integrity_issues: Vec<String>,
    /// Build toolchains inferred from workspace manifests on disk (e.g. `rust`, `node`, `python`, `go`, `swift`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_toolchains: Vec<String>,
}

/// Request sent to `POST /v1/peer/repo/export` to package a project's git repository (plus an
/// optional clean internal sync snapshot of dirty tracked/untracked edits) as a portable git bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoBundleExportRequest {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub source_node_id: String,
    /// Existing commit OIDs on the target peer so the bundle can be an incremental delta.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_oids: Vec<String>,
    /// When true, capture tracked + untracked non-ignored edits into `refs/anvil/sync/<node>`
    /// without mutating `HEAD` or `.git/index`.
    #[serde(default = "default_true")]
    pub include_dirty: bool,
}

fn default_true() -> bool {
    true
}

/// Response from `POST /v1/peer/repo/export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoBundleExportResponse {
    pub ok: bool,
    pub resolved_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    #[serde(default)]
    pub has_dirty_snapshot: bool,
    #[serde(default)]
    pub empty_repo: bool,
    #[serde(default)]
    pub incremental: bool,
    #[serde(default)]
    pub skipped_up_to_date: bool,
    #[serde(default)]
    pub bundle_bytes_len: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bundle_base64: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    /// Authoritative source `refs/heads/*` map (`branch -> commit_oid`) for ref preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub source_branch_refs: std::collections::BTreeMap<String, String>,
    /// Authoritative source `refs/tags/*` map (`tag -> object_oid`) for tag preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub source_tag_refs: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/repo/apply` to unpack a git bundle onto the target peer and
/// restore the active branch plus any dirty working-tree snapshot cleanly without WIP commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoBundleApplyRequest {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    pub source_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    #[serde(default)]
    pub has_dirty_snapshot: bool,
    #[serde(default)]
    pub empty_repo: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bundle_base64: String,
    /// Source working tree OID (used to detect identical no-op syncs without touching destination disk).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tree_oid: Option<String>,
    /// Last-synced baseline `HEAD` commit on target (if known) to detect destination-only commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_head: Option<String>,
    /// Last-synced baseline working tree OID on target (if known) to detect destination-only edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tree_oid: Option<String>,
    /// True when the operator explicitly approved overwriting divergent destination state.
    #[serde(default)]
    pub force_overwrite: bool,
    /// When overwriting divergent destination state, save destination state to a backup git ref first.
    #[serde(default)]
    pub create_backup_ref: bool,
    /// True when the export produced a 0-byte no-op delta (source refs already exist on target).
    #[serde(default)]
    pub skipped_up_to_date: bool,
    /// Optional human-readable label for the source node (for conflict diagnostics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    /// Optional resolved workspace path on the source node (for conflict diagnostics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Changed file paths on the source side (enables exact `both_modified` classification on remote peers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_changed_files: Vec<String>,
    /// Authoritative source `refs/heads/*` map (`branch -> commit_oid`) for ref preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub source_branch_refs: std::collections::BTreeMap<String, String>,
    /// Authoritative source `refs/tags/*` map (`tag -> object_oid`) for tag preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub source_tag_refs: std::collections::BTreeMap<String, String>,
}

/// Response from `POST /v1/peer/repo/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoBundleApplyResponse {
    pub ok: bool,
    pub resolved_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    #[serde(default)]
    pub dirty_restored: bool,
    #[serde(default)]
    pub restored_files_count: usize,
    #[serde(default)]
    pub skipped_no_op: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<WorkspaceSyncConflictDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/fs/export` to package any arbitrary file or directory on a peer
/// as a gzip-compressed tar archive for Just-In-Time over-the-wire transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsExportRequest {
    pub path: String,
    #[serde(default = "default_true")]
    pub exclude_build_artifacts: bool,
}

/// Response from `POST /v1/peer/fs/export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsExportResponse {
    pub ok: bool,
    pub resolved_path: String,
    pub entry_kind: String,
    #[serde(default)]
    pub files_count: usize,
    #[serde(default)]
    pub uncompressed_bytes: u64,
    #[serde(default)]
    pub archive_bytes_len: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub archive_base64: String,
    /// Hex-encoded SHA-256 checksum of the raw tar.gz archive bytes for transfer integrity (AA-014).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/fs/apply` to unpack a tar.gz path archive cleanly on a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsApplyRequest {
    pub target_path: String,
    pub entry_kind: String,
    pub archive_base64: String,
    /// Optional expected hex-encoded SHA-256 checksum of the decoded archive bytes (AA-014).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
}

/// Response from `POST /v1/peer/fs/apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsApplyResponse {
    pub ok: bool,
    pub resolved_path: String,
    pub entry_kind: String,
    #[serde(default)]
    pub files_extracted: usize,
    #[serde(default)]
    pub bytes_extracted: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One file or directory entry returned by read-only workspace tree inspection (`POST /v1/peer/fs/tree`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsTreeEntry {
    pub path: String,
    pub is_dir: bool,
    pub status: String,
    #[serde(default)]
    pub added_lines: u32,
    #[serde(default)]
    pub removed_lines: u32,
}

/// One git worktree entry belonging to a workspace repository (`POST /v1/peer/fs/tree`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerWorktreeInfo {
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default)]
    pub is_main: bool,
    #[serde(default)]
    pub is_detached: bool,
    #[serde(default)]
    pub is_locked: bool,
    #[serde(default)]
    pub is_prunable: bool,
    #[serde(default)]
    pub dirty_count: usize,
    #[serde(default)]
    pub is_active_workspace: bool,
    #[serde(default)]
    pub ahead_count: usize,
    #[serde(default)]
    pub behind_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_areas: Vec<String>,
}

/// Full read-only visual diff payload for one file in a workspace (`POST /v1/peer/fs/diff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFileVisualDiff {
    pub project_id: String,
    pub path: String,
    pub status: String,
    #[serde(default)]
    pub added_lines: u32,
    #[serde(default)]
    pub removed_lines: u32,
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub unified_diff: String,
    #[serde(default)]
    pub old_content: String,
    #[serde(default)]
    pub new_content: String,
}

/// Request sent to `POST /v1/peer/fs/tree` to inspect a workspace's files, git status, and worktrees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsTreeRequest {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default = "default_true")]
    pub include_worktrees: bool,
}

/// Response from `POST /v1/peer/fs/tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsTreeResponse {
    pub ok: bool,
    pub resolved_path: String,
    #[serde(default)]
    pub active_workspace_path: String,
    #[serde(default)]
    pub entries: Vec<PeerFsTreeEntry>,
    #[serde(default)]
    pub worktrees: Vec<PeerWorktreeInfo>,
    /// Compact per-file `(status, len, mtime_ms)` map for live delta/edit detection.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fingerprint: BTreeMap<String, (String, u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/fs/diff` to read a file's visual diff inside a workspace or worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsDiffRequest {
    pub project_id: String,
    pub workspace_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    pub path: String,
}

/// Response from `POST /v1/peer/fs/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsDiffResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<PeerFileVisualDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One time-window quota bucket (e.g. 5-hour or 7-day rolling quota) for a subscription provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindowDto {
    pub id: String,
    pub label: String,
    /// Short window identifier such as `"5h"`, `"weekly"`, `"7d"`, `"monthly"`, or `"custom"`.
    pub window: String,
    /// Remaining percentage in `0.0..=100.0` (only exact when `metered == true`).
    pub remaining_percent: f64,
    /// Used percentage in `0.0..=100.0` (only exact when `metered == true`).
    pub used_percent: f64,
    /// Whether `remaining_percent` is a live provider-reported percentage (`true`) vs. an active
    /// unmetered allowance whose exact % is not exposed by the upstream API (`false`, e.g. Google
    /// AI Ultra external-harness monthly pilot pool).
    #[serde(default = "default_true")]
    pub metered: bool,
    /// Optional ISO-8601 UTC timestamp when this window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Optional seconds until reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_after_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_dollars: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_dollars: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_dollars: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Live read-only quota snapshot for one signed-in AI subscription pool (strictly secret-safe).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscriptionQuotaDto {
    /// Canonical provider/pool key:
    /// - `"google-ai-ultra"` (Antigravity Gemini Models -> `agy`)
    /// - `"antigravity-3p"` (Antigravity Claude & GPT Models -> `agy` with Claude/GPT models)
    /// - `"antigravity-<slug>"` (any additional Antigravity quota group reported by `agy usage`)
    /// - `"google-ai-ultra-external"` (Google AI Ultra External Harnesses monthly pool -> `pi`/`opencode`)
    /// - `"openai-codex"` (OpenAI Codex / ChatGPT subscription -> `codex`, `pi`)
    /// - `"anthropic-claude"` (Direct Anthropic Claude subscription -> `claude`)
    pub provider: String,
    pub display_name: String,
    /// Harnesses powered by this quota pool (e.g. `["agy"]`, `["pi"]`, `["codex", "pi"]`, `["claude"]`).
    #[serde(default)]
    pub harnesses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Non-secret display identifier (e.g. email or org name when returned by the provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Node label where the subscription credentials were read.
    pub source_node: String,
    /// `"ok"`, `"unconfigured"`, or `"error"`.
    pub status: String,
    #[serde(default)]
    pub windows: Vec<QuotaWindowDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits_balance: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_availability: BTreeMap<String, bool>,
    /// Optional pool description / eligible models or routing note for operators and AI orchestrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub fetched_at: String,
}

/// Cluster-wide read-only snapshot of all configured subscription quotas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscriptionQuotasSnapshot {
    pub fetched_at: String,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub subscriptions: Vec<SubscriptionQuotaDto>,
}

/// Structured provider retry/backoff telemetry wire DTO (`ANV-33`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderBackoffDto {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_delay_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Authoritative per-node active builder entry reported by the executing machine (`ANV-30` / Cross-Node #4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeActiveBuilderDto {
    pub project_id: String,
    pub harness: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub model: String,
    /// `"busy"` (actively executing) or `"waiting"` (paused on provider backoff).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_backoff: Option<ProviderBackoffDto>,
}

/// Canonical disk-space breakdown accounting for filesystem-reserved blocks (AA-009 / ANV-34).
///
/// Single shared calculation used across telemetry advisories, Cluster Doctor, CLI, Studio,
/// and placement scheduling:
/// - `available_percent = available_bytes / total_bytes * 100.0`
/// - `actual_used_percent = used_bytes / total_bytes * 100.0` (kept distinct from reserved space!)
/// - `reserved_bytes = total_bytes.saturating_sub(used_bytes.saturating_add(available_bytes))`
/// - `effective_used_percent = (total_bytes - available_bytes) / total_bytes * 100.0 = 100.0 - available_percent`
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DiskSpaceStats {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub reserved_bytes: u64,
    pub total_gib: f64,
    pub used_gib: f64,
    pub available_gib: f64,
    pub reserved_gib: f64,
    /// Unrounded `available_bytes / total_bytes * 100.0` for pre-rounding threshold evaluation (ANV-34).
    #[serde(default)]
    pub available_percent_exact: f64,
    /// Unrounded `available_bytes / 1024^3` for pre-rounding threshold evaluation (ANV-34).
    #[serde(default)]
    pub available_gib_exact: f64,
    /// Display-rounded (0.1%) `available_bytes / total_bytes * 100.0`, accounting for reserved blocks.
    pub available_percent: f64,
    /// Display-rounded (0.1%) actual `used_bytes / total_bytes * 100.0` (distinct from reserved blocks; ANV-34).
    #[serde(default)]
    pub actual_used_percent: f64,
    /// Display-rounded (0.1%) `(total_bytes - available_bytes) / total_bytes * 100.0` (used + reserved).
    pub effective_used_percent: f64,
}

/// Compute canonical disk-space metrics from exact byte counts (AA-009 / ANV-34).
pub fn compute_disk_space_stats(
    total_bytes: u64,
    used_bytes: u64,
    available_bytes: u64,
) -> DiskSpaceStats {
    const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let round1 = |v: f64| (v * 10.0).round() / 10.0;
    let clamped_avail = available_bytes.min(total_bytes);
    let reserved_bytes = total_bytes.saturating_sub(used_bytes.saturating_add(clamped_avail));
    let available_gib_exact = clamped_avail as f64 / BYTES_PER_GIB;
    let (available_percent_exact, available_percent, actual_used_percent, effective_used_percent) =
        if total_bytes > 0 {
            let avail_pct = ((clamped_avail as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0);
            let actual_used_pct = ((used_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0);
            let avail_r = round1(avail_pct);
            let actual_r = round1(actual_used_pct);
            let eff_used_r = round1((100.0 - avail_pct).clamp(0.0, 100.0));
            (avail_pct, avail_r, actual_r, eff_used_r)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
    DiskSpaceStats {
        total_bytes,
        used_bytes,
        available_bytes: clamped_avail,
        reserved_bytes,
        total_gib: round1(total_bytes as f64 / BYTES_PER_GIB),
        used_gib: round1(used_bytes as f64 / BYTES_PER_GIB),
        available_gib: round1(available_gib_exact),
        reserved_gib: round1(reserved_bytes as f64 / BYTES_PER_GIB),
        available_percent_exact,
        available_gib_exact,
        available_percent,
        actual_used_percent,
        effective_used_percent,
    }
}

/// Live read-only CPU, memory, disk, and active builder telemetry for one cluster node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeResourceSnapshot {
    pub node_id: String,
    pub node_label: String,
    pub role: String,
    pub online: bool,
    #[serde(default)]
    pub logical_cpus: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg_5m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg_15m: Option<f64>,
    #[serde(default)]
    pub mem_total_mib: u64,
    #[serde(default)]
    pub mem_used_mib: u64,
    #[serde(default)]
    pub mem_available_mib: u64,
    #[serde(default)]
    pub mem_used_percent: f64,
    #[serde(default)]
    pub swap_total_mib: u64,
    #[serde(default)]
    pub swap_used_mib: u64,
    #[serde(default)]
    pub disk_path: String,
    #[serde(default)]
    pub disk_total_gib: f64,
    #[serde(default)]
    pub disk_used_gib: f64,
    #[serde(default)]
    pub disk_available_gib: f64,
    /// Effective unavailable disk percentage `(total - available) / total * 100` (accounts for reserved space).
    #[serde(default)]
    pub disk_used_percent: f64,
    /// Exact filesystem capacity in bytes (AA-009).
    #[serde(default)]
    pub disk_total_bytes: u64,
    /// Exact used bytes reported by filesystem (AA-009).
    #[serde(default)]
    pub disk_used_bytes: u64,
    /// Exact non-root available bytes reported by filesystem (AA-009).
    #[serde(default)]
    pub disk_available_bytes: u64,
    /// Filesystem-reserved bytes (`total - used - available`, e.g. ext4 5% root reserve; AA-009).
    #[serde(default)]
    pub disk_reserved_bytes: u64,
    /// Canonical available percentage `available_bytes / total_bytes * 100.0` (AA-009 / ANV-34).
    #[serde(default)]
    pub disk_available_percent: f64,
    /// Actual used disk percentage `used_bytes / total_bytes * 100.0`, distinct from reserved blocks (ANV-34).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_actual_used_percent: Option<f64>,
    #[serde(default)]
    pub active_builders: usize,
    /// False when telemetry for this node is absent/errored/offline, distinguishing unknown from measured `0` (ANV-30).
    #[serde(default = "default_true")]
    pub active_builders_known: bool,
    #[serde(default)]
    pub active_harnesses: Vec<String>,
    /// Authoritative structured active builder entries reported by the executing node (ANV-30 / Cross-Node #4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_builder_entries: Vec<NodeActiveBuilderDto>,
    /// Deterministic fingerprint of the underlying physical/VM host (AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_id: Option<String>,
    /// Human-readable label for the shared physical host (AA-011).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_host_label: Option<String>,
    /// Sibling node labels sharing the same physical CPU/RAM pool (e.g. WSL2 Ubuntu + Arch; AA-011).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_hardware_peers: Vec<String>,
    pub sampled_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl NodeResourceSnapshot {
    /// Authoritative active builder count on this node (`Some(n)` when measured, `None` when
    /// telemetry is absent/offline/errored — distinguishing absent telemetry from measured `0`, ANV-30).
    pub fn canonical_active_builders(&self) -> Option<usize> {
        if !self.online || !self.active_builders_known || self.error.is_some() {
            return None;
        }
        Some(self.active_builders)
    }

    /// Exact (unrounded) canonical available disk percentage for threshold evaluation BEFORE rounding (ANV-34).
    /// Returns `None` when total filesystem size is unknown or zero.
    pub fn canonical_disk_available_percent_exact(&self) -> Option<f64> {
        if self.disk_total_bytes > 0 {
            return Some(
                compute_disk_space_stats(
                    self.disk_total_bytes,
                    self.disk_used_bytes,
                    self.disk_available_bytes,
                )
                .available_percent_exact,
            );
        }
        if self.disk_total_gib > 0.0 {
            return Some(((self.disk_available_gib / self.disk_total_gib) * 100.0).clamp(0.0, 100.0));
        }
        None
    }

    /// Exact (unrounded) available disk space in GiB for threshold evaluation BEFORE rounding (ANV-34).
    /// Returns `None` when total filesystem size is unknown or zero.
    pub fn canonical_disk_available_gib_exact(&self) -> Option<f64> {
        if self.disk_total_bytes > 0 {
            return Some(
                compute_disk_space_stats(
                    self.disk_total_bytes,
                    self.disk_used_bytes,
                    self.disk_available_bytes,
                )
                .available_gib_exact,
            );
        }
        if self.disk_total_gib > 0.0 {
            return Some(self.disk_available_gib.max(0.0));
        }
        None
    }

    /// Canonical display-rounded (0.1%) available disk percentage shared across alerts, Cluster Doctor,
    /// CLI, Studio, and scheduling (`available_bytes / total_bytes * 100.0`, accounting for reserved space; AA-009 / ANV-34).
    pub fn canonical_disk_available_percent(&self) -> Option<f64> {
        self.canonical_disk_available_percent_exact()
            .map(|pct| (pct * 10.0).round() / 10.0)
    }

    /// Actual used disk percentage (`used_bytes / total_bytes * 100.0`, display-rounded 0.1%),
    /// kept distinct from filesystem-reserved blocks and available space (ANV-34).
    pub fn canonical_disk_actual_used_percent(&self) -> Option<f64> {
        if self.disk_total_bytes > 0 {
            return Some(
                compute_disk_space_stats(
                    self.disk_total_bytes,
                    self.disk_used_bytes,
                    self.disk_available_bytes,
                )
                .actual_used_percent,
            );
        }
        if self.disk_total_gib > 0.0 {
            let pct = ((self.disk_used_gib / self.disk_total_gib) * 100.0).clamp(0.0, 100.0);
            return Some((pct * 10.0).round() / 10.0);
        }
        None
    }

    /// Canonical effective unavailable disk percentage (`100.0 - available_percent_exact`, rounded 0.1%).
    pub fn canonical_disk_unavailable_percent(&self) -> Option<f64> {
        self.canonical_disk_available_percent_exact()
            .map(|avail| ((100.0 - avail).clamp(0.0, 100.0) * 10.0).round() / 10.0)
    }

    /// Reserved filesystem space in GiB (`disk_reserved_bytes`, or derived from `total - used - avail`).
    pub fn canonical_disk_reserved_gib(&self) -> f64 {
        const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        if self.disk_total_bytes > 0 {
            let res = self.disk_reserved_bytes.max(
                self.disk_total_bytes
                    .saturating_sub(self.disk_used_bytes.saturating_add(self.disk_available_bytes)),
            );
            return ((res as f64 / BYTES_PER_GIB) * 10.0).round() / 10.0;
        }
        let derived = (self.disk_total_gib - self.disk_used_gib - self.disk_available_gib).max(0.0);
        (derived * 10.0).round() / 10.0
    }
}

/// Canonical per-project operational state digest exchanged between nodes for Cluster Doctor
/// operational consistency checks even when event replication lag is zero (AA-006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationalProjectDigest {
    pub project_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_path: Option<String>,
    #[serde(default)]
    pub stack_revision: u64,
    #[serde(default)]
    pub builder_paused: bool,
    #[serde(default)]
    pub preferred_harness: String,
    /// `work_item_id -> canonical fingerprint (status, priority, assigned_machine)`
    #[serde(default)]
    pub work_items: BTreeMap<String, String>,
    /// `"{worker_id}:{harness}" -> canonical fingerprint (status, thread_id)`
    #[serde(default)]
    pub threads: BTreeMap<String, String>,
    /// `lease_id -> canonical fingerprint (state, worker_id, harness, thread_id, claimed_work_ids)`
    #[serde(default)]
    pub leases: BTreeMap<String, String>,
    /// `worker_id -> canonical fingerprint (path, branch, head, sync, tree, dirty, sync_generation)`
    #[serde(default)]
    pub replicas: BTreeMap<String, String>,
    /// Count of persisted execution spans for this project (Cross-Node #2).
    #[serde(default)]
    pub execution_spans_count: usize,
    /// `checkpoint_id -> canonical fingerprint (status, worker_id, git_head, available)` (Cross-Node #2).
    #[serde(default)]
    pub checkpoints: BTreeMap<String, String>,
}

/// Snapshot of a node's materialized operational tables paired with its exact `(term, seq)` cursor (AA-006).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationalStateSummaryDto {
    pub node_id: String,
    pub node_label: String,
    pub head_cursor: EventCursor,
    pub active_profile_id: String,
    pub state_epoch: u64,
    #[serde(default)]
    pub projects: BTreeMap<String, OperationalProjectDigest>,
    /// Sorted open workspace sync conflict IDs (ANV-28 / Cross-Node #2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_conflict_ids: Vec<String>,
}

/// Deduplicated physical-host CPU/RAM resource pool aggregating sibling nodes (e.g. WSL2
/// Ubuntu + Arch) without double-counting shared CPU/RAM while retaining independent disks (AA-011).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedHostPoolDto {
    pub physical_host_id: String,
    pub physical_host_label: String,
    #[serde(default)]
    pub member_node_ids: Vec<String>,
    #[serde(default)]
    pub member_node_labels: Vec<String>,
    /// Deduplicated logical CPU count on the shared physical/VM host (NOT summed across siblings).
    pub logical_cpus: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f64>,
    /// Deduplicated RAM capacity in MiB on the shared physical/VM host (NOT summed across siblings).
    pub mem_total_mib: u64,
    pub mem_used_mib: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_percent: Option<f64>,
    /// Combined active builders running across all sibling nodes sharing this physical host.
    pub combined_active_builders: usize,
    /// Number of independent filesystems measured separately across pool members.
    pub independent_disks_count: usize,
}

/// Cluster-wide read-only resource snapshot across local and online peer nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterResourcesSnapshot {
    pub sampled_at: String,
    #[serde(default)]
    pub nodes: Vec<NodeResourceSnapshot>,
    /// Deduplicated physical-host pools (avoiding CPU/RAM double-counting across WSL2 siblings; AA-011).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_host_pools: Vec<SharedHostPoolDto>,
}

/// Read-only request sent to `POST /v1/peer/telemetry` to inspect a peer's local resources
/// and/or signed-in subscription quotas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerTelemetryRequest {
    #[serde(default = "default_true")]
    pub include_resources: bool,
    #[serde(default)]
    pub include_quotas: bool,
    #[serde(default)]
    pub refresh_quotas: bool,
    /// When true, include canonical operational table digests (projects, queues, threads, leases,
    /// replicas) paired with the peer's live `head_cursor` for Cluster Doctor consistency checks (AA-006).
    #[serde(default)]
    pub include_operational_state: bool,
}

/// Response from `POST /v1/peer/telemetry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerTelemetryResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<NodeResourceSnapshot>,
    #[serde(default)]
    pub subscriptions: Vec<SubscriptionQuotaDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operational_state: Option<OperationalStateSummaryDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Configurable thresholds for the zero-LLM deterministic resource & subscription quota watcher
/// that wakes `System Ops` (`lane_ops`) in advisory-only mode on sustained threshold breaches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryWatchConfig {
    /// Master switch for the background deterministic threshold watcher (default: true).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Resource sampling cadence in seconds (default: 45s, clamped 15..=600).
    #[serde(default = "default_resource_poll_secs")]
    pub resource_poll_secs: u64,
    /// Subscription quota sampling cadence in seconds (default: 300s, clamped 60..=3600).
    #[serde(default = "default_quota_poll_secs")]
    pub quota_poll_secs: u64,
    /// Alert when any active subscription window drops strictly below this % remaining (0 disables; default 15%).
    #[serde(default = "default_quota_remaining_warn_percent")]
    pub quota_remaining_warn_percent: f64,
    /// Alert when any online node's disk free % drops strictly below this % (0 disables; default 8%).
    #[serde(default = "default_disk_free_warn_percent")]
    pub disk_free_warn_percent: f64,
    /// Alert when any online node's RAM usage % rises strictly above this % (0 disables; default 88%).
    #[serde(default = "default_mem_used_warn_percent")]
    pub mem_used_warn_percent: f64,
    /// Alert when any online node's CPU usage % rises strictly above this % (0 disables; default 90%).
    #[serde(default = "default_cpu_used_warn_percent")]
    pub cpu_used_warn_percent: f64,
    /// Number of consecutive breached samples required before waking System Ops (default: 2).
    #[serde(default = "default_consecutive_samples_required")]
    pub consecutive_samples_required: u8,
    /// Recovery hysteresis buffer in percentage points required before re-arming a fired alert (default: 5%).
    #[serde(default = "default_hysteresis_buffer_percent")]
    pub hysteresis_buffer_percent: f64,
    /// Minimum seconds between repeat alerts for the same `(metric, target)` key (default: 1800s / 30m).
    #[serde(default = "default_watch_cooldown_secs")]
    pub cooldown_secs: u64,
    /// When true, sustained `disk_low` alerts authorize System Ops to automatically clean safe,
    /// regenerable host caches & untouched build artifacts (never persisted Anvil data, git work,
    /// or non-regenerable state snapshots) on the affected node and report reclaimed GiB.
    /// Defaults to `false` (advisory-only).
    #[serde(default)]
    pub disk_cleanup_on_low_disk: bool,
}

fn default_resource_poll_secs() -> u64 {
    45
}
fn default_quota_poll_secs() -> u64 {
    300
}
fn default_quota_remaining_warn_percent() -> f64 {
    15.0
}
fn default_disk_free_warn_percent() -> f64 {
    8.0
}
fn default_mem_used_warn_percent() -> f64 {
    88.0
}
fn default_cpu_used_warn_percent() -> f64 {
    90.0
}
fn default_consecutive_samples_required() -> u8 {
    2
}
fn default_hysteresis_buffer_percent() -> f64 {
    5.0
}
fn default_watch_cooldown_secs() -> u64 {
    1800
}

impl Default for TelemetryWatchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            resource_poll_secs: default_resource_poll_secs(),
            quota_poll_secs: default_quota_poll_secs(),
            quota_remaining_warn_percent: default_quota_remaining_warn_percent(),
            disk_free_warn_percent: default_disk_free_warn_percent(),
            mem_used_warn_percent: default_mem_used_warn_percent(),
            cpu_used_warn_percent: default_cpu_used_warn_percent(),
            consecutive_samples_required: default_consecutive_samples_required(),
            hysteresis_buffer_percent: default_hysteresis_buffer_percent(),
            cooldown_secs: default_watch_cooldown_secs(),
            disk_cleanup_on_low_disk: false,
        }
    }
}

impl TelemetryWatchConfig {
    pub fn clamped(mut self) -> Self {
        self.resource_poll_secs = self.resource_poll_secs.clamp(15, 600);
        self.quota_poll_secs = self.quota_poll_secs.clamp(60, 3600);
        self.quota_remaining_warn_percent = self.quota_remaining_warn_percent.clamp(0.0, 90.0);
        self.disk_free_warn_percent = self.disk_free_warn_percent.clamp(0.0, 50.0);
        self.mem_used_warn_percent = self.mem_used_warn_percent.clamp(0.0, 99.0);
        self.cpu_used_warn_percent = self.cpu_used_warn_percent.clamp(0.0, 100.0);
        self.consecutive_samples_required = self.consecutive_samples_required.clamp(1, 10);
        self.hysteresis_buffer_percent = self.hysteresis_buffer_percent.clamp(1.0, 25.0);
        self.cooldown_secs = self.cooldown_secs.clamp(60, 86_400);
        self
    }
}

/// One concrete deterministic breach emitted when a monitored subscription quota or node resource
/// sustains a crossing past [`TelemetryWatchConfig`] thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryThresholdBreach {
    pub alert_key: String,
    /// `"quota_low"`, `"disk_low"`, `"memory_high"`, or `"cpu_high"`.
    pub kind: String,
    /// Target identifier (e.g. `"anthropic-claude/claude-seven_day"` or `"ubuntu-wsl"`).
    pub subject: String,
    pub measured_percent: f64,
    pub threshold_percent: f64,
    pub detail: String,
}

/// Transparent Follower -> Leader request forwarding envelope so mobile/TUI clients connected
/// to any peer work seamlessly without knowing which peer currently holds leadership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerForwardRequest {
    pub origin_peer: NodeId,
    pub frame: ClientRequestFrame,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caller_scopes: Vec<crate::AuthScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_device_id: Option<String>,
}

/// Response returned from Leader back to Follower for a forwarded client request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerForwardResponse {
    pub handled_by: NodeId,
    pub term: u64,
    pub response: DaemonWireFrame,
}
