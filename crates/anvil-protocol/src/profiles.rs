use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Canonical built-in default profile ID representing the user's primary building environment.
pub const DEFAULT_PROFILE_ID: &str = "main";

/// Display name for the default building profile on initial bootstrap.
pub const DEFAULT_PROFILE_NAME: &str = "Main";

/// Compact counts describing an Anvil runtime profile or immutable snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileStateSummary {
    #[serde(default)]
    pub project_count: usize,
    #[serde(default)]
    pub work_item_count: usize,
    #[serde(default)]
    pub open_work_item_count: usize,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub chat_stack_count: usize,
    #[serde(default)]
    pub kb_doc_count: usize,
    #[serde(default)]
    pub context_count: usize,
    #[serde(default)]
    pub agent_profile_count: usize,
    #[serde(default)]
    pub schedule_count: usize,
    #[serde(default)]
    pub event_count: usize,
}

/// How a newly created runtime profile should be initialized.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSeedMode {
    /// Start from a completely clean slate (0 projects, 0 messages, 0 events).
    #[default]
    Blank,
    /// Pre-seed with the 3 empty fixture projects (`hazy-trade`, `hazy-chat`, `scout`).
    SeededFixtures,
    /// Clone the currently active live profile's complete Anvil runtime state.
    CloneCurrent,
    /// Clone another existing profile specified by `source_profile_id`.
    CloneProfile,
    /// Fork from an immutable saved snapshot specified by `source_snapshot_id`.
    FromSnapshot,
}

impl ProfileSeedMode {
    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "blank" | "empty" | "clean" | "clean_slate" => Some(Self::Blank),
            "seeded_fixtures" | "fixtures" | "fixture" | "seeded" | "seed" => {
                Some(Self::SeededFixtures)
            }
            "clone_current" | "current" | "clone" => Some(Self::CloneCurrent),
            "clone_profile" | "profile" => Some(Self::CloneProfile),
            "from_snapshot" | "snapshot" | "fork_snapshot" => Some(Self::FromSnapshot),
            _ => None,
        }
    }
}

/// Portable burst & checkpoint window settings carried inside snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstConfigSnapshot {
    pub quiet_window_ms: u64,
    pub max_window_ms: u64,
    pub max_messages: usize,
    #[serde(default = "default_checkpoint_interval_secs")]
    pub checkpoint_interval_secs: u64,
}

fn default_checkpoint_interval_secs() -> u64 {
    90
}

/// Metadata summary for one switchable Anvil runtime profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProfileDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_profile_id: Option<String>,
    #[serde(default)]
    pub summary: ProfileStateSummary,
}

/// Metadata summary for one immutable, reusable Anvil runtime snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSnapshotDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source_profile_id: String,
    pub source_profile_name: String,
    pub captured_at: DateTime<Utc>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub summary: ProfileStateSummary,
    /// SHA-256 hex digest of the canonical materialized snapshot payload for integrity checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_sha256: Option<String>,
    /// Parent snapshot ID when stored as an incremental delta snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_snapshot_id: Option<String>,
    /// True when stored on disk as an incremental delta over `parent_snapshot_id`.
    #[serde(default)]
    pub incremental: bool,
    /// True when completeness and checksum verification succeeded.
    #[serde(default = "default_verified_true")]
    pub verified: bool,
}

fn default_verified_true() -> bool {
    true
}

/// Complete catalog of switchable runtime profiles and reusable immutable snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCatalogDto {
    pub active_profile_id: String,
    pub active_profile_name: String,
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default)]
    pub profiles: Vec<RuntimeProfileDto>,
    #[serde(default)]
    pub snapshots: Vec<RuntimeSnapshotDto>,
}
