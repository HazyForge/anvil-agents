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
}

/// Request sent to `POST /v1/peer/repo/state` to inspect a peer's local git state and
/// collect existing commit OIDs (`known_oids`) for incremental delta bundle export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRepoStateRequest {
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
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
    /// `"both_modified"`, or `"commit_diverged"`.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request sent to `POST /v1/peer/fs/apply` to unpack a tar.gz path archive cleanly on a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerFsApplyRequest {
    pub target_path: String,
    pub entry_kind: String,
    pub archive_base64: String,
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
    /// Short window identifier such as `"5h"`, `"weekly"`, `"7d"`, or `"custom"`.
    pub window: String,
    /// Remaining percentage in `0.0..=100.0`.
    pub remaining_percent: f64,
    /// Used percentage in `0.0..=100.0`.
    pub used_percent: f64,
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

/// Live read-only quota snapshot for one signed-in AI subscription provider (strictly secret-safe).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubscriptionQuotaDto {
    /// Canonical provider key: `"google-ai-ultra"`, `"openai-codex"`, `"anthropic-claude"`.
    pub provider: String,
    pub display_name: String,
    /// Harnesses powered by this subscription (e.g. `["codex", "pi"]`, `["claude"]`, `["agy", "pi"]`).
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
    #[serde(default)]
    pub disk_used_percent: f64,
    #[serde(default)]
    pub active_builders: usize,
    #[serde(default)]
    pub active_harnesses: Vec<String>,
    pub sampled_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Cluster-wide read-only resource snapshot across local and online peer nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterResourcesSnapshot {
    pub sampled_at: String,
    #[serde(default)]
    pub nodes: Vec<NodeResourceSnapshot>,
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
