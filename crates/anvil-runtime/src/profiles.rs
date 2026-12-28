//! Durable catalog of switchable Anvil runtime **Profiles** and immutable, reusable **Snapshots**.
//!
//! - Every `AnvilRuntime` starts with a built-in `"main"` (`Main`) profile representing the user's
//!   primary building environment. Existing persisted `messages.db`, `projects.db`, `projects/`,
//!   and `daemon.db` state seamlessly becomes `"main"` with zero migration data loss.
//! - Switching profiles auto-checkpoints the outgoing profile's complete Anvil runtime state and
//!   hydrates the target profile without ever touching external or scratch git repo files on disk.
//! - Snapshots are immutable restore points (`<data_dir>/snapshots/<id>.json`) that can be
//!   revisited repeatedly (restored into the active profile) or forked into a brand-new profile.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anvil_projects::{DEFAULT_BUILDER_MODEL, HarnessKind, Project};
use anvil_protocol::{
    AuthScope, BurstConfigSnapshot, DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME, DaemonEvent,
    DaemonEventEnvelope, EventCursor, GoalDirectorConfigDto, ModelExpertiseKbDto, NodeId,
    PeerRuntimeSnapshot, PendingReplyItem, ProfileCatalogDto, ProfileStateSummary,
    QuotaDrainCampaignDto, ReplicatedKbDoc, RuntimeProfileDto, RuntimeSnapshotDto,
    SubscriptionTopic, WorkspaceHostStatus,
};
use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};

const SNAPSHOT_INDEX_FILE: &str = "index.json";
const SNAPSHOT_INDEX_VERSION: u32 = 1;

/// Maximum automatic recovery/reconciliation snapshots kept per node before pruning older auto-backups.
/// Manual / user-captured snapshots (without the `"auto-backup"` tag) are never pruned automatically.
pub const DEFAULT_MAX_AUTO_BACKUPS: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProfileIndexFile {
    active_profile_id: String,
    profiles: Vec<RuntimeProfileDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotIndexEntry {
    meta: RuntimeSnapshotDto,
    file_name: String,
    file_size_bytes: u64,
    modified_unix_secs: u64,
    modified_subsec_nanos: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotIndexFile {
    version: u32,
    entries: BTreeMap<String, SnapshotIndexEntry>,
}

/// Compact incremental delta payload storing only new tail messages & events relative to a parent snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncrementalSnapshotDelta {
    pub parent_snapshot_id: String,
    pub base_message_count: usize,
    pub base_event_count: usize,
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
    pub added_messages_json: Vec<serde_json::Value>,
    #[serde(default)]
    pub added_events: Vec<DaemonEventEnvelope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_stacks_json: Vec<serde_json::Value>,
    #[serde(default)]
    pub projects_json: Vec<serde_json::Value>,
    #[serde(default)]
    pub work_items_json: Vec<serde_json::Value>,
    #[serde(default)]
    pub leases_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harness_events_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub watermarks: BTreeMap<String, String>,
    #[serde(default)]
    pub kb_docs: Vec<ReplicatedKbDoc>,
    #[serde(default)]
    pub pending_replies: Vec<PendingReplyItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_profiles_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composable_contexts_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub building_models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_config: Option<BurstConfigSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_goals_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal_dispatches_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_director_config: Option<GoalDirectorConfigDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_expertise_kb: Option<ModelExpertiseKbDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_drains: Vec<QuotaDrainCampaignDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub question_prompts_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idempotency_keys_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_message_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_event_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_sync_conflicts: Vec<anvil_protocol::WorkspaceSyncConflictDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_checkpoints_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_spans_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interventions_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placement_decisions_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_notifications_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_device_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub device_scopes: BTreeMap<String, Vec<AuthScope>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_artifacts_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub burst_traces_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbox_dismissals_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watcher_cooldowns_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbox_curation_decisions_json: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pause: Option<anvil_protocol::GlobalPauseStateDto>,
}

/// On-disk record for an immutable snapshot (full or incremental delta, backward-compatible with legacy full files).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiskRuntimeSnapshot {
    pub meta: RuntimeSnapshotDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PeerRuntimeSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<IncrementalSnapshotDelta>,
}

/// Lightweight header-only view used at startup so disk-backed snapshots never hold full
/// `PeerRuntimeSnapshot` / `IncrementalSnapshotDelta` JSON payloads resident in RAM.
#[derive(Debug, Clone, Deserialize)]
struct DiskRuntimeSnapshotHeader {
    pub meta: RuntimeSnapshotDto,
}

/// Verified materialized immutable snapshot returned by [`ProfileCatalogStore::load_snapshot`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRuntimeSnapshot {
    pub meta: RuntimeSnapshotDto,
    pub state: PeerRuntimeSnapshot,
}

#[derive(Debug)]
struct CatalogInner {
    active_profile_id: String,
    profiles: Vec<RuntimeProfileDto>,
    /// In-memory cache/backing for profile checkpoints (authoritative when `data_dir` is `None`).
    profile_states: HashMap<String, PeerRuntimeSnapshot>,
    /// Lightweight snapshot metadata index kept resident in RAM.
    snapshot_metas: HashMap<String, RuntimeSnapshotDto>,
    /// File-fingerprint cache persisted to `<snapshots_dir>/index.json` so daemon startup is O(N)
    /// stat calls instead of streaming multi-GB snapshot JSON files from disk.
    snapshot_index: BTreeMap<String, SnapshotIndexEntry>,
    /// Full snapshot payloads kept in RAM ONLY when `snapshots_dir` is `None` (in-memory tests);
    /// disk-backed stores lazy-load snapshot payloads on demand from `<data_dir>/snapshots/<id>.json[.gz]`.
    in_memory_snapshots: HashMap<String, DiskRuntimeSnapshot>,
}

/// Thread-safe persistent (or in-memory) catalog for Anvil runtime Profiles and Snapshots.
pub struct ProfileCatalogStore {
    profiles_dir: Option<PathBuf>,
    snapshots_dir: Option<PathBuf>,
    /// Dedicated operation lock serializing multi-step mutating profile/snapshot disk + index
    /// workflows (`M6`) so concurrent save/update/delete/prune calls never interleave or race.
    op_lock: Mutex<()>,
    inner: Mutex<CatalogInner>,
}

impl ProfileCatalogStore {
    fn lock_op(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.op_lock.lock().map_err(|_| {
            RuntimeError::Storage("profile catalog operation lock poisoned".to_string())
        })
    }

    fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, CatalogInner>> {
        self.inner
            .lock()
            .map_err(|_| RuntimeError::Storage("profile catalog lock poisoned".to_string()))
    }

    /// Open (or bootstrap) the Profiles & Snapshots store under `data_dir` (or in-memory if `None`).
    pub fn open(data_dir: Option<&Path>) -> Result<Self> {
        let (profiles_dir, snapshots_dir) = match data_dir {
            Some(dir) => (Some(dir.join("profiles")), Some(dir.join("snapshots"))),
            None => (None, None),
        };

        let mut active_profile_id = DEFAULT_PROFILE_ID.to_string();
        let mut profiles: Vec<RuntimeProfileDto> = Vec::new();
        let mut snapshot_metas: HashMap<String, RuntimeSnapshotDto> = HashMap::new();
        let mut snapshot_index: BTreeMap<String, SnapshotIndexEntry> = BTreeMap::new();

        if let Some(ref pdir) = profiles_dir {
            fs::create_dir_all(pdir)?;
            let corrupt_lock = pdir.join("index.json.corrupt-lock");
            if corrupt_lock.is_file() {
                let note = fs::read_to_string(&corrupt_lock).unwrap_or_default();
                return Err(RuntimeError::Storage(format!(
                    "profile catalog index is locked due to prior corruption ({}): {} — repair index.json and remove {} before restarting",
                    corrupt_lock.display(),
                    note.trim(),
                    corrupt_lock.display()
                )));
            }
            let index_path = pdir.join("index.json");
            if index_path.is_file() {
                let raw = fs::read_to_string(&index_path).map_err(|e| {
                    RuntimeError::Storage(format!(
                        "failed reading profile catalog index {}: {e}",
                        index_path.display()
                    ))
                })?;
                match serde_json::from_str::<ProfileIndexFile>(&raw) {
                    Ok(parsed) => {
                        active_profile_id = parsed.active_profile_id;
                        profiles = parsed.profiles;
                    }
                    Err(parse_err) => {
                        // H1 / H13: Quarantine by COPY (leaving corrupt `index.json` in place!)
                        // AND write a persistent `.corrupt-lock` sentinel so systemd `Restart=always`
                        // can NEVER silently bootstrap an empty `[main]` catalog and wipe profiles.
                        let ts = Utc::now().timestamp();
                        let quarantine = pdir.join(format!("index.json.corrupt.{ts}"));
                        let _ = fs::copy(&index_path, &quarantine);
                        let _ = anvil_protocol::sync_parent_dir(&quarantine);
                        let _ = anvil_protocol::atomic_write_file(
                            &corrupt_lock,
                            format!(
                                "quarantined={} parse_error={parse_err}\n",
                                quarantine.display()
                            )
                            .as_bytes(),
                        );
                        return Err(RuntimeError::Storage(format!(
                            "corrupt profile catalog index {} quarantined by copy to {} (original preserved; {} written): {parse_err}",
                            index_path.display(),
                            quarantine.display(),
                            corrupt_lock.display()
                        )));
                    }
                }
            }
        }

        if let Some(ref sdir) = snapshots_dir {
            fs::create_dir_all(sdir)?;
            let index_path = sdir.join(SNAPSHOT_INDEX_FILE);
            let cached_entries: BTreeMap<String, SnapshotIndexEntry> = if index_path.is_file() {
                fs::File::open(&index_path)
                    .ok()
                    .and_then(|f| serde_json::from_reader::<_, SnapshotIndexFile>(BufReader::new(f)).ok())
                    .filter(|idx| idx.version == SNAPSHOT_INDEX_VERSION)
                    .map(|idx| idx.entries)
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            };

            // Discover snapshot files on disk, preferring `.json.gz` if both `.json.gz` and `.json` exist.
            let mut discovered: BTreeMap<String, (PathBuf, String, bool, u64, u64, u32)> =
                BTreeMap::new();
            if let Ok(entries) = fs::read_dir(sdir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(file_name_str) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    let Some((snap_id_str, is_gzip)) = snapshot_file_id_and_gzip(file_name_str) else {
                        continue;
                    };
                    let snap_id = snap_id_str.to_string();
                    let file_name = file_name_str.to_string();
                    let Ok(meta) = entry.metadata() else {
                        continue;
                    };
                    if !meta.is_file() {
                        continue;
                    }
                    let (size_bytes, mod_secs, mod_nanos) = file_fingerprint(&meta);
                    let replace = match discovered.get(&snap_id) {
                        None => true,
                        Some((_, _, prev_gz, _, _, _)) => is_gzip && !prev_gz,
                    };
                    if replace {
                        discovered.insert(
                            snap_id,
                            (
                                path,
                                file_name,
                                is_gzip,
                                size_bytes,
                                mod_secs,
                                mod_nanos,
                            ),
                        );
                    }
                }
            }

            let mut index_dirty = cached_entries.len() != discovered.len() || !index_path.is_file();
            for (snap_id, (path, file_name, is_gzip, size_bytes, mod_secs, mod_nanos)) in discovered
            {
                if let Some(cached) = cached_entries.get(&snap_id)
                    && cached.file_name == file_name
                    && cached.file_size_bytes == size_bytes
                    && cached.modified_unix_secs == mod_secs
                    && cached.modified_subsec_nanos == mod_nanos
                {
                    snapshot_metas.insert(cached.meta.id.clone(), cached.meta.clone());
                    snapshot_index.insert(snap_id, cached.clone());
                    continue;
                }

                index_dirty = true;
                let Ok(mut header) = read_snapshot_header(&path, is_gzip) else {
                    continue;
                };
                if header.meta.size_bytes == 0 || is_gzip {
                    header.meta.size_bytes = size_bytes;
                }
                let idx_entry = SnapshotIndexEntry {
                    meta: header.meta.clone(),
                    file_name,
                    file_size_bytes: size_bytes,
                    modified_unix_secs: mod_secs,
                    modified_subsec_nanos: mod_nanos,
                };
                snapshot_metas.insert(header.meta.id.clone(), header.meta);
                snapshot_index.insert(snap_id, idx_entry);
            }

            if index_dirty {
                let idx_file = SnapshotIndexFile {
                    version: SNAPSHOT_INDEX_VERSION,
                    entries: snapshot_index.clone(),
                };
                let _ = write_json_atomic(&index_path, &idx_file);
            }
        }

        // Ensure built-in "main" profile always exists without disturbing existing prod state.
        let now = Utc::now();
        if !profiles.iter().any(|p| p.id == DEFAULT_PROFILE_ID) {
            profiles.insert(
                0,
                RuntimeProfileDto {
                    id: DEFAULT_PROFILE_ID.to_string(),
                    name: DEFAULT_PROFILE_NAME.to_string(),
                    description: "Primary building workspace profile".to_string(),
                    tags: vec!["building".to_string()],
                    is_default: true,
                    is_active: true,
                    created_at: now,
                    updated_at: now,
                    last_activated_at: Some(now),
                    origin_snapshot_id: None,
                    origin_profile_id: None,
                    summary: ProfileStateSummary::default(),
                },
            );
        }

        if !profiles.iter().any(|p| p.id == active_profile_id) {
            active_profile_id = DEFAULT_PROFILE_ID.to_string();
        }
        for p in &mut profiles {
            p.is_default = p.id == DEFAULT_PROFILE_ID;
            p.is_active = p.id == active_profile_id;
        }

        let store = Self {
            profiles_dir,
            snapshots_dir,
            op_lock: Mutex::new(()),
            inner: Mutex::new(CatalogInner {
                active_profile_id,
                profiles,
                profile_states: HashMap::new(),
                snapshot_metas,
                snapshot_index,
                in_memory_snapshots: HashMap::new(),
            }),
        };
        store.persist_index_locked_outer()?;
        Ok(store)
    }

    pub fn active_profile_info(&self) -> (String, String) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let name = g
            .profiles
            .iter()
            .find(|p| p.id == g.active_profile_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| DEFAULT_PROFILE_NAME.to_string());
        (g.active_profile_id.clone(), name)
    }

    pub fn get_profile(&self, profile_id: &str) -> Option<RuntimeProfileDto> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.profiles.iter().find(|p| p.id == profile_id).cloned()
    }

    /// Return the full sorted profile + snapshot catalog, injecting the fresh live summary for
    /// whichever profile is currently active.
    pub fn list_catalog(
        &self,
        state_epoch: u64,
        live_active_summary: Option<ProfileStateSummary>,
    ) -> ProfileCatalogDto {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let active_id = g.active_profile_id.clone();
        let mut profiles: Vec<RuntimeProfileDto> = g
            .profiles
            .iter()
            .cloned()
            .map(|mut p| {
                p.is_default = p.id == DEFAULT_PROFILE_ID;
                p.is_active = p.id == active_id;
                if p.is_active
                    && let Some(ref live) = live_active_summary
                {
                    p.summary = live.clone();
                }
                p
            })
            .collect();

        profiles.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| b.is_active.cmp(&a.is_active))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        let active_name = profiles
            .iter()
            .find(|p| p.id == active_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| DEFAULT_PROFILE_NAME.to_string());

        let mut snapshots: Vec<RuntimeSnapshotDto> =
            g.snapshot_metas.values().cloned().collect();
        snapshots.sort_by(|a, b| {
            b.captured_at
                .cmp(&a.captured_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        ProfileCatalogDto {
            active_profile_id: active_id,
            active_profile_name: active_name,
            state_epoch,
            profiles,
            snapshots,
        }
    }

    /// Persist a profile's full runtime state checkpoint and refresh its summary/timestamp.
    pub fn save_profile_state(
        &self,
        profile_id: &str,
        snapshot: &PeerRuntimeSnapshot,
    ) -> Result<ProfileStateSummary> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(profile_id)?;
        let summary = summarize_snapshot(snapshot);
        if let Some(ref dir) = self.profiles_dir {
            write_gzip_json_atomic(&dir.join(format!("{valid_id}.json.gz")), snapshot)?;
            let legacy = dir.join(format!("{valid_id}.json"));
            if legacy.exists() {
                let _ = fs::remove_file(&legacy);
            }
        }
        let mut g = self.lock_inner()?;
        if self.profiles_dir.is_none() {
            g.profile_states.insert(valid_id.clone(), snapshot.clone());
        }
        let now = Utc::now();
        if let Some(meta) = g.profiles.iter_mut().find(|p| p.id == valid_id) {
            meta.summary = summary.clone();
            meta.updated_at = now;
        }
        self.persist_index(&g)?;
        Ok(summary)
    }

    /// Load a saved profile's last checkpoint (returns `Ok(None)` if never checkpointed yet).
    pub fn load_profile_state(&self, profile_id: &str) -> Result<Option<PeerRuntimeSnapshot>> {
        let valid_id = validate_slug(profile_id)?;
        if let Some(ref dir) = self.profiles_dir {
            let Some((path, is_gzip)) = resolve_snapshot_disk_path(dir, &valid_id) else {
                return Ok(None);
            };
            let parsed: PeerRuntimeSnapshot = read_json_file(&path, is_gzip).map_err(|e| {
                RuntimeError::Storage(format!("corrupt profile checkpoint '{valid_id}': {e}"))
            })?;
            return Ok(Some(parsed));
        }
        let g = self.lock_inner()?;
        Ok(g.profile_states.get(&valid_id).cloned())
    }

    /// Create a new profile entry and persist its initial runtime state snapshot.
    pub fn create_profile(
        &self,
        name: String,
        description: String,
        tags: Vec<String>,
        origin_snapshot_id: Option<String>,
        origin_profile_id: Option<String>,
        initial_state: PeerRuntimeSnapshot,
    ) -> Result<RuntimeProfileDto> {
        let _op = self.lock_op()?;
        let trimmed_name = name.trim().to_string();
        if trimmed_name.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "profile name must not be empty".to_string(),
            ));
        }
        let summary = summarize_snapshot(&initial_state);
        let now = Utc::now();

        let mut g = self.lock_inner()?;
        let existing_ids: HashSet<&str> = g.profiles.iter().map(|p| p.id.as_str()).collect();
        let base_slug = sanitize_slug(&trimmed_name, "profile");
        let id = deduplicate_slug(&base_slug, &existing_ids);

        if let Some(ref dir) = self.profiles_dir {
            write_gzip_json_atomic(&dir.join(format!("{id}.json.gz")), &initial_state)?;
        } else {
            g.profile_states.insert(id.clone(), initial_state);
        }

        let dto = RuntimeProfileDto {
            id: id.clone(),
            name: trimmed_name,
            description: description.trim().to_string(),
            tags: normalize_tags(tags),
            is_default: false,
            is_active: false,
            created_at: now,
            updated_at: now,
            last_activated_at: None,
            origin_snapshot_id,
            origin_profile_id,
            summary,
        };
        g.profiles.push(dto.clone());
        self.persist_index(&g)?;
        Ok(dto)
    }

    /// Mark `profile_id` as the active profile in `index.json`.
    pub fn set_active_profile(&self, profile_id: &str) -> Result<RuntimeProfileDto> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(profile_id)?;
        let mut g = self.lock_inner()?;
        if !g.profiles.iter().any(|p| p.id == valid_id) {
            return Err(RuntimeError::NotFound(format!(
                "profile '{valid_id}' not found"
            )));
        }
        let now = Utc::now();
        g.active_profile_id = valid_id.clone();
        let mut active_dto = None;
        for p in &mut g.profiles {
            p.is_default = p.id == DEFAULT_PROFILE_ID;
            p.is_active = p.id == valid_id;
            if p.is_active {
                p.last_activated_at = Some(now);
                active_dto = Some(p.clone());
            }
        }
        self.persist_index(&g)?;
        active_dto.ok_or_else(|| RuntimeError::NotFound(format!("profile '{valid_id}' not found")))
    }

    /// Ensure a follower receiving a replicated profile ID/name mirrors its active label cleanly.
    pub fn sync_active_profile_hint(&self, profile_id: &str, profile_name: Option<&str>) {
        let Ok(valid_id) = validate_slug(profile_id) else {
            return;
        };
        let Ok(_op) = self.lock_op() else {
            return;
        };
        let Ok(mut g) = self.lock_inner() else {
            return;
        };
        let now = Utc::now();
        if !g.profiles.iter().any(|p| p.id == valid_id) {
            g.profiles.push(RuntimeProfileDto {
                id: valid_id.clone(),
                name: profile_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&valid_id)
                    .to_string(),
                description: String::new(),
                tags: Vec::new(),
                is_default: valid_id == DEFAULT_PROFILE_ID,
                is_active: true,
                created_at: now,
                updated_at: now,
                last_activated_at: Some(now),
                origin_snapshot_id: None,
                origin_profile_id: None,
                summary: ProfileStateSummary::default(),
            });
        }
        g.active_profile_id = valid_id.clone();
        for p in &mut g.profiles {
            p.is_default = p.id == DEFAULT_PROFILE_ID;
            p.is_active = p.id == valid_id;
            if p.is_active {
                if let Some(n) = profile_name.map(str::trim).filter(|s| !s.is_empty()) {
                    p.name = n.to_string();
                }
                p.last_activated_at = Some(now);
            }
        }
        let _ = self.persist_index(&g);
    }

    /// Update profile metadata (name, description, tags).
    pub fn update_profile(
        &self,
        profile_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeProfileDto> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(profile_id)?;
        let mut g = self.lock_inner()?;
        let Some(p) = g.profiles.iter_mut().find(|p| p.id == valid_id) else {
            return Err(RuntimeError::NotFound(format!(
                "profile '{valid_id}' not found"
            )));
        };
        if let Some(raw_name) = name {
            let trimmed = raw_name.trim().to_string();
            if trimmed.is_empty() {
                return Err(RuntimeError::InvalidArgument(
                    "profile name must not be empty".to_string(),
                ));
            }
            p.name = trimmed;
        }
        if let Some(desc) = description {
            p.description = desc.trim().to_string();
        }
        if let Some(t) = tags {
            p.tags = normalize_tags(t);
        }
        p.updated_at = Utc::now();
        let updated = p.clone();
        self.persist_index(&g)?;
        Ok(updated)
    }

    /// Delete a non-default, inactive profile and its checkpoint file.
    pub fn delete_profile(&self, profile_id: &str) -> Result<bool> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(profile_id)?;
        if valid_id == DEFAULT_PROFILE_ID {
            return Err(RuntimeError::InvalidArgument(
                "cannot delete the built-in 'main' profile".to_string(),
            ));
        }
        let mut g = self.lock_inner()?;
        if g.active_profile_id == valid_id {
            return Err(RuntimeError::InvalidArgument(
                "cannot delete the currently active profile; switch to another profile first"
                    .to_string(),
            ));
        }
        let prev_len = g.profiles.len();
        g.profiles.retain(|p| p.id != valid_id);
        if g.profiles.len() == prev_len {
            return Ok(false);
        }
        g.profile_states.remove(&valid_id);
        if let Some(ref dir) = self.profiles_dir {
            for ext in ["json.gz", "json"] {
                let path = dir.join(format!("{valid_id}.{ext}"));
                if path.exists() {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        self.persist_index(&g)?;
        Ok(true)
    }

    /// Save a new immutable snapshot on disk (and in memory) and return its metadata summary.
    pub fn save_snapshot(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
        source_profile_id: String,
        source_profile_name: String,
        state: PeerRuntimeSnapshot,
    ) -> Result<RuntimeSnapshotDto> {
        self.save_snapshot_with_options(
            name,
            description,
            tags,
            source_profile_id,
            source_profile_name,
            state,
            false,
            None,
        )
    }

    /// Save a new immutable snapshot (either full or incremental delta against `base_snapshot_id`),
    /// computing and persisting a canonical SHA-256 checksum for integrity verification (`ANV-03`).
    #[allow(clippy::too_many_arguments)]
    pub fn save_snapshot_with_options(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
        source_profile_id: String,
        source_profile_name: String,
        state: PeerRuntimeSnapshot,
        incremental: bool,
        base_snapshot_id: Option<String>,
    ) -> Result<RuntimeSnapshotDto> {
        let _op = self.lock_op()?;
        verify_snapshot_completeness(&state)?;
        let checksum_sha256 = compute_snapshot_sha256(&state)?;
        let now = Utc::now();
        let display_name = name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{} · {}",
                    source_profile_name,
                    now.format("%Y-%m-%d %H:%M:%S UTC")
                )
            });
        let summary = summarize_snapshot(&state);

        // If incremental was requested, resolve a parent snapshot (explicit or latest from same profile)
        // and verify append-only prefix compatibility before emitting a delta file.
        let mut resolved_delta: Option<(String, IncrementalSnapshotDelta)> = None;
        if incremental {
            let candidate_base_id = match base_snapshot_id {
                Some(ref raw_id) if !raw_id.trim().is_empty() => Some(validate_slug(raw_id)?),
                _ => {
                    let g = self.lock_inner()?;
                    g.snapshot_metas
                        .values()
                        .filter(|m| m.source_profile_id == source_profile_id)
                        .max_by_key(|m| m.captured_at)
                        .map(|m| m.id.clone())
                }
            };
            if let Some(base_id) = candidate_base_id
                && let Ok(base_stored) = self.load_snapshot(&base_id)
                && let Some(delta) = build_incremental_delta(&base_id, &base_stored.state, &state)
            {
                resolved_delta = Some((base_id, delta));
            }
        }

        let mut g = self.lock_inner()?;
        let existing_ids: HashSet<&str> = g.snapshot_metas.keys().map(String::as_str).collect();
        let base_slug = sanitize_slug(&display_name, "snap");
        let id = deduplicate_slug(&base_slug, &existing_ids);

        let (parent_snapshot_id, is_incremental, disk_state, disk_delta) = match resolved_delta {
            Some((pid, delta)) => (Some(pid), true, None, Some(delta)),
            None => (None, false, Some(state), None),
        };

        let mut stored = DiskRuntimeSnapshot {
            meta: RuntimeSnapshotDto {
                id: id.clone(),
                name: display_name,
                description: description.unwrap_or_default().trim().to_string(),
                tags: normalize_tags(tags),
                source_profile_id,
                source_profile_name,
                captured_at: now,
                size_bytes: 0,
                summary,
                checksum_sha256: Some(checksum_sha256),
                parent_snapshot_id,
                incremental: is_incremental,
                verified: true,
            },
            state: disk_state,
            delta: disk_delta,
        };

        let (size_bytes, index_entry) = if let Some(ref dir) = self.snapshots_dir {
            let file_name = format!("{id}.json.gz");
            let path = dir.join(&file_name);
            let size = write_gzip_json_atomic(&path, &stored)?;
            stored.meta.size_bytes = size;
            let entry = build_index_entry(&path, file_name, stored.meta.clone(), size);
            (size, Some(entry))
        } else {
            let size = serialized_json_len(&stored);
            stored.meta.size_bytes = size;
            (size, None)
        };
        stored.meta.size_bytes = size_bytes;
        let meta = stored.meta.clone();
        let is_auto_backup = is_auto_backup_meta(&meta);
        g.snapshot_metas.insert(id.clone(), meta.clone());
        if let Some(entry) = index_entry {
            g.snapshot_index.insert(id.clone(), entry);
        }
        if self.snapshots_dir.is_none() {
            g.in_memory_snapshots.insert(id, stored);
        }
        if is_auto_backup {
            Self::prune_auto_backups_locked(
                &mut g,
                self.snapshots_dir.as_deref(),
                DEFAULT_MAX_AUTO_BACKUPS,
            );
        }
        self.persist_snapshot_index(&g)?;
        Ok(meta)
    }

    /// Return an existing `"auto-backup"` snapshot matching `display_name`'s canonical slug, if present.
    ///
    /// Used by partition-divergence recovery so repeated reconnects for the exact same `(node, term, seq)`
    /// reuse the already-captured backup instead of re-exporting and writing duplicate copies.
    pub fn find_auto_backup_by_name(&self, display_name: &str) -> Option<RuntimeSnapshotDto> {
        let slug = sanitize_slug(display_name, "snap");
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.snapshot_metas
            .get(&slug)
            .filter(|m| is_auto_backup_meta(m))
            .cloned()
    }

    /// Enforce retention cap on `"auto-backup"` snapshots (keeping the newest `max_keep`, never
    /// deleting manual/named snapshots or parents referenced by incremental snapshots).
    /// Returns the number of expired auto-backup snapshots removed.
    pub fn prune_auto_backups(&self, max_keep: usize) -> usize {
        let Ok(_op) = self.lock_op() else {
            return 0;
        };
        let Ok(mut g) = self.lock_inner() else {
            return 0;
        };
        let removed =
            Self::prune_auto_backups_locked(&mut g, self.snapshots_dir.as_deref(), max_keep);
        if removed > 0 {
            let _ = self.persist_snapshot_index(&g);
        }
        removed
    }

    fn prune_auto_backups_locked(
        g: &mut CatalogInner,
        snapshots_dir: Option<&Path>,
        max_keep: usize,
    ) -> usize {
        let protected_parents: HashSet<String> = g
            .snapshot_metas
            .values()
            .filter_map(|m| m.parent_snapshot_id.clone())
            .collect();

        let mut candidates: Vec<(DateTime<Utc>, String)> = g
            .snapshot_metas
            .values()
            .filter(|m| is_auto_backup_meta(m) && !protected_parents.contains(&m.id))
            .map(|m| (m.captured_at, m.id.clone()))
            .collect();

        if candidates.len() <= max_keep {
            return 0;
        }
        // Sort newest-first so we keep the latest `max_keep` auto-backups.
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

        let mut removed = 0usize;
        for (_, id) in candidates.into_iter().skip(max_keep) {
            g.snapshot_metas.remove(&id);
            g.snapshot_index.remove(&id);
            g.in_memory_snapshots.remove(&id);
            if let Some(dir) = snapshots_dir {
                for ext in ["json.gz", "json"] {
                    let path = dir.join(format!("{id}.{ext}"));
                    if path.exists() {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
            removed += 1;
        }
        removed
    }

    /// Load, materialize (walking any incremental parent chain), and verify an immutable snapshot by ID.
    pub fn load_snapshot(&self, snapshot_id: &str) -> Result<StoredRuntimeSnapshot> {
        let mut visited = HashSet::new();
        self.load_snapshot_recursive(snapshot_id, &mut visited)
    }

    fn load_disk_snapshot(&self, snapshot_id: &str) -> Result<DiskRuntimeSnapshot> {
        let valid_id = validate_slug(snapshot_id)?;
        if let Some(ref dir) = self.snapshots_dir
            && let Some((path, is_gzip)) = resolve_snapshot_disk_path(dir, &valid_id)
        {
            let file_size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let mut parsed: DiskRuntimeSnapshot = read_json_file(&path, is_gzip).map_err(|e| {
                RuntimeError::Storage(format!("corrupt snapshot '{valid_id}': {e}"))
            })?;
            if parsed.meta.size_bytes == 0 || is_gzip {
                parsed.meta.size_bytes = file_size;
            }
            return Ok(parsed);
        }
        let g = self.lock_inner()?;
        g.in_memory_snapshots
            .get(&valid_id)
            .cloned()
            .ok_or_else(|| RuntimeError::NotFound(format!("snapshot '{valid_id}' not found")))
    }

    fn load_snapshot_recursive(
        &self,
        snapshot_id: &str,
        visited: &mut HashSet<String>,
    ) -> Result<StoredRuntimeSnapshot> {
        let valid_id = validate_slug(snapshot_id)?;
        if !visited.insert(valid_id.clone()) {
            return Err(RuntimeError::Storage(format!(
                "cyclic incremental snapshot chain detected at '{valid_id}'"
            )));
        }
        let disk = self.load_disk_snapshot(&valid_id)?;
        let materialized = if let Some(full) = disk.state {
            full
        } else if let Some(delta) = disk.delta {
            let parent = self.load_snapshot_recursive(&delta.parent_snapshot_id, visited)?;
            apply_incremental_delta(parent.state, delta)?
        } else {
            return Err(RuntimeError::Storage(format!(
                "snapshot '{valid_id}' has neither full state nor incremental delta"
            )));
        };

        verify_snapshot_completeness(&materialized)?;
        if let Some(ref expected_sha) = disk.meta.checksum_sha256 {
            let actual_sha = compute_snapshot_sha256(&materialized)?;
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(RuntimeError::Storage(format!(
                    "snapshot '{valid_id}' failed SHA-256 integrity check (expected {expected_sha}, got {actual_sha})"
                )));
            }
        }
        Ok(StoredRuntimeSnapshot {
            meta: disk.meta,
            state: materialized,
        })
    }

    /// Update snapshot metadata (name, description, tags) without mutating its captured state.
    pub fn update_snapshot(
        &self,
        snapshot_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<RuntimeSnapshotDto> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(snapshot_id)?;
        let validated_name = match name {
            Some(raw_name) => {
                let trimmed = raw_name.trim().to_string();
                if trimmed.is_empty() {
                    return Err(RuntimeError::InvalidArgument(
                        "snapshot name must not be empty".to_string(),
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        let mut stored = self.load_disk_snapshot(&valid_id)?;
        if let Some(trimmed) = validated_name {
            stored.meta.name = trimmed;
        }
        if let Some(desc) = description {
            stored.meta.description = desc.trim().to_string();
        }
        if let Some(t) = tags {
            stored.meta.tags = normalize_tags(t);
        }
        let index_entry = if let Some(ref dir) = self.snapshots_dir {
            let file_name = format!("{valid_id}.json.gz");
            let path = dir.join(&file_name);
            let size = write_gzip_json_atomic(&path, &stored)?;
            let legacy = dir.join(format!("{valid_id}.json"));
            if legacy.exists() {
                let _ = fs::remove_file(&legacy);
            }
            stored.meta.size_bytes = size;
            Some(build_index_entry(&path, file_name, stored.meta.clone(), size))
        } else {
            None
        };
        let updated_meta = stored.meta.clone();
        let mut g = self.lock_inner()?;
        g.snapshot_metas.insert(valid_id.clone(), updated_meta.clone());
        if let Some(entry) = index_entry {
            g.snapshot_index.insert(valid_id.clone(), entry);
        }
        if self.snapshots_dir.is_none() {
            g.in_memory_snapshots.insert(valid_id, stored);
        }
        self.persist_snapshot_index(&g)?;
        Ok(updated_meta)
    }

    /// Permanently delete a saved snapshot, first promoting any direct incremental child snapshots
    /// into standalone full snapshots so no child restore point is ever orphaned (`ANV-03`).
    pub fn delete_snapshot(&self, snapshot_id: &str) -> Result<bool> {
        let _op = self.lock_op()?;
        let valid_id = validate_slug(snapshot_id)?;
        let dependent_children: Vec<String> = {
            let g = self.lock_inner()?;
            g.snapshot_metas
                .values()
                .filter(|m| m.parent_snapshot_id.as_deref() == Some(valid_id.as_str()))
                .map(|m| m.id.clone())
                .collect()
        };
        for child_id in dependent_children {
            let materialized = self.load_snapshot(&child_id)?;
            let mut promoted = DiskRuntimeSnapshot {
                meta: materialized.meta,
                state: Some(materialized.state),
                delta: None,
            };
            promoted.meta.parent_snapshot_id = None;
            promoted.meta.incremental = false;
            let index_entry = if let Some(ref dir) = self.snapshots_dir {
                let file_name = format!("{child_id}.json.gz");
                let path = dir.join(&file_name);
                let size = write_gzip_json_atomic(&path, &promoted)?;
                let legacy = dir.join(format!("{child_id}.json"));
                if legacy.exists() {
                    let _ = fs::remove_file(&legacy);
                }
                promoted.meta.size_bytes = size;
                Some(build_index_entry(&path, file_name, promoted.meta.clone(), size))
            } else {
                None
            };
            let mut g = self.lock_inner()?;
            g.snapshot_metas
                .insert(child_id.clone(), promoted.meta.clone());
            if let Some(entry) = index_entry {
                g.snapshot_index.insert(child_id.clone(), entry);
            }
            if self.snapshots_dir.is_none() {
                g.in_memory_snapshots.insert(child_id, promoted);
            }
        }

        let mut g = self.lock_inner()?;
        let mut removed = g.snapshot_metas.remove(&valid_id).is_some();
        g.snapshot_index.remove(&valid_id);
        g.in_memory_snapshots.remove(&valid_id);
        if let Some(ref dir) = self.snapshots_dir {
            for ext in ["json.gz", "json"] {
                let path = dir.join(format!("{valid_id}.{ext}"));
                if path.exists() {
                    fs::remove_file(&path)?;
                    removed = true;
                }
            }
        }
        self.persist_snapshot_index(&g)?;
        Ok(removed)
    }

    fn persist_index_locked_outer(&self) -> Result<()> {
        let g = self.lock_inner()?;
        self.persist_index(&g)
    }

    fn persist_index(&self, g: &CatalogInner) -> Result<()> {
        let Some(ref dir) = self.profiles_dir else {
            return Ok(());
        };
        let index = ProfileIndexFile {
            active_profile_id: g.active_profile_id.clone(),
            profiles: g.profiles.clone(),
        };
        let _ = write_json_atomic(&dir.join("index.json"), &index)?;
        Ok(())
    }

    fn persist_snapshot_index(&self, g: &CatalogInner) -> Result<()> {
        let Some(ref dir) = self.snapshots_dir else {
            return Ok(());
        };
        let idx = SnapshotIndexFile {
            version: SNAPSHOT_INDEX_VERSION,
            entries: g.snapshot_index.clone(),
        };
        let _ = write_json_atomic(&dir.join(SNAPSHOT_INDEX_FILE), &idx)?;
        Ok(())
    }
}

/// Compute structured counts from any [`PeerRuntimeSnapshot`].
pub fn summarize_snapshot(snap: &PeerRuntimeSnapshot) -> ProfileStateSummary {
    let mut open_work_item_count = 0usize;
    for wi in &snap.work_items_json {
        let status = wi
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if status == "active" || status == "queued" {
            open_work_item_count += 1;
        }
    }

    let mut distinct_chats: HashSet<String> = HashSet::new();
    for cs in &snap.chat_stacks_json {
        if let Some(dest) = cs.get("destination").and_then(|v| v.as_str())
            && !dest.trim().is_empty()
        {
            distinct_chats.insert(dest.to_string());
        }
    }
    for msg in &snap.messages_json {
        let dest = msg
            .get("destination")
            .and_then(|v| v.as_str())
            .or_else(|| {
                msg.get("metadata")
                    .and_then(|m| m.get("destination"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("local_chat");
        distinct_chats.insert(dest.to_string());
    }

    ProfileStateSummary {
        project_count: snap.projects_json.len(),
        work_item_count: snap.work_items_json.len(),
        open_work_item_count,
        message_count: snap.messages_json.len(),
        chat_stack_count: distinct_chats.len(),
        kb_doc_count: snap.kb_docs.len(),
        context_count: snap.composable_contexts_json.len(),
        agent_profile_count: snap.agent_profiles_json.len(),
        schedule_count: snap.schedules_json.len(),
        event_count: snap.events.len(),
    }
}

/// Construct a clean-slate empty [`PeerRuntimeSnapshot`].
pub fn build_empty_snapshot(
    origin_node: &NodeId,
    term: u64,
    state_epoch: u64,
    active_profile_id: Option<String>,
    active_profile_name: Option<String>,
    burst_config: Option<BurstConfigSnapshot>,
) -> PeerRuntimeSnapshot {
    PeerRuntimeSnapshot {
        term,
        seq: 0,
        state_epoch,
        active_profile_id,
        active_profile_name,
        origin_node: origin_node.clone(),
        captured_at: Utc::now(),
        messages_json: Vec::new(),
        chat_stacks_json: Vec::new(),
        projects_json: Vec::new(),
        work_items_json: Vec::new(),
        leases_json: Vec::new(),
        threads_json: Vec::new(),
        harness_events_json: Vec::new(),
        watermarks: BTreeMap::new(),
        kb_docs: Vec::new(),
        events: Vec::new(),
        pending_replies: Vec::new(),
        schedules_json: Vec::new(),
        agent_profiles_json: Vec::new(),
        composable_contexts_json: Vec::new(),
        building_models: BTreeMap::new(),
        burst_config,
        global_goals_json: Vec::new(),
        goal_dispatches_json: Vec::new(),
        goal_director_config: None,
        model_expertise_kb: None,
        quota_drains: Vec::new(),
        question_prompts_json: Vec::new(),
        idempotency_keys_json: Vec::new(),
        expected_message_count: Some(0),
        expected_event_count: Some(0),
        workspace_sync_conflicts: Vec::new(),
        execution_checkpoints_json: Vec::new(),
        execution_spans_json: Vec::new(),
        interventions_json: Vec::new(),
        placement_decisions_json: Vec::new(),
        completion_notifications_json: Vec::new(),
        revoked_device_ids: Vec::new(),
        device_scopes: BTreeMap::new(),
        project_artifacts_json: Vec::new(),
        burst_traces_json: Vec::new(),
        inbox_dismissals_json: Vec::new(),
        watcher_cooldowns_json: Vec::new(),
        inbox_curation_decisions_json: Vec::new(),
        global_pause: None,
    }
}

/// Verify snapshot internal consistency and completeness counts before switching or restoring (`ANV-03`).
pub fn verify_snapshot_completeness(snap: &PeerRuntimeSnapshot) -> Result<()> {
    if let Some(expected_msgs) = snap.expected_message_count
        && snap.messages_json.len() as u64 != expected_msgs
    {
        return Err(RuntimeError::Storage(format!(
            "snapshot completeness check failed: expected {expected_msgs} messages, found {}",
            snap.messages_json.len()
        )));
    }
    if let Some(expected_events) = snap.expected_event_count
        && snap.events.len() as u64 != expected_events
    {
        return Err(RuntimeError::Storage(format!(
            "snapshot completeness check failed: expected {expected_events} events, found {}",
            snap.events.len()
        )));
    }
    Ok(())
}

struct Sha256Writer<'a>(&'a mut Sha256);

impl Write for Sha256Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Compute a deterministic SHA-256 hex digest over a [`PeerRuntimeSnapshot`] using streaming
/// serialization so large snapshots never allocate a full duplicate byte buffer in RAM.
pub fn compute_snapshot_sha256(snap: &PeerRuntimeSnapshot) -> Result<String> {
    let mut hasher = Sha256::new();
    serde_json::to_writer(Sha256Writer(&mut hasher), snap)
        .map_err(|e| RuntimeError::Storage(format!("serialize snapshot for checksum: {e}")))?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn build_incremental_delta(
    base_id: &str,
    base: &PeerRuntimeSnapshot,
    next: &PeerRuntimeSnapshot,
) -> Option<IncrementalSnapshotDelta> {
    if next.messages_json.len() < base.messages_json.len()
        || next.events.len() < base.events.len()
    {
        return None;
    }
    // Verify append-only prefix match on both messages and events before storing as a delta.
    if next.messages_json[..base.messages_json.len()] != base.messages_json[..] {
        return None;
    }
    if next.events[..base.events.len()] != base.events[..] {
        return None;
    }
    Some(IncrementalSnapshotDelta {
        parent_snapshot_id: base_id.to_string(),
        base_message_count: base.messages_json.len(),
        base_event_count: base.events.len(),
        term: next.term,
        seq: next.seq,
        state_epoch: next.state_epoch,
        active_profile_id: next.active_profile_id.clone(),
        active_profile_name: next.active_profile_name.clone(),
        origin_node: next.origin_node.clone(),
        captured_at: next.captured_at,
        added_messages_json: next.messages_json[base.messages_json.len()..].to_vec(),
        added_events: next.events[base.events.len()..].to_vec(),
        chat_stacks_json: next.chat_stacks_json.clone(),
        projects_json: next.projects_json.clone(),
        work_items_json: next.work_items_json.clone(),
        leases_json: next.leases_json.clone(),
        threads_json: next.threads_json.clone(),
        harness_events_json: next.harness_events_json.clone(),
        watermarks: next.watermarks.clone(),
        kb_docs: next.kb_docs.clone(),
        pending_replies: next.pending_replies.clone(),
        schedules_json: next.schedules_json.clone(),
        agent_profiles_json: next.agent_profiles_json.clone(),
        composable_contexts_json: next.composable_contexts_json.clone(),
        building_models: next.building_models.clone(),
        burst_config: next.burst_config,
        global_goals_json: next.global_goals_json.clone(),
        goal_dispatches_json: next.goal_dispatches_json.clone(),
        goal_director_config: next.goal_director_config.clone(),
        model_expertise_kb: next.model_expertise_kb.clone(),
        quota_drains: next.quota_drains.clone(),
        question_prompts_json: next.question_prompts_json.clone(),
        idempotency_keys_json: next.idempotency_keys_json.clone(),
        expected_message_count: next.expected_message_count,
        expected_event_count: next.expected_event_count,
        workspace_sync_conflicts: next.workspace_sync_conflicts.clone(),
        execution_checkpoints_json: next.execution_checkpoints_json.clone(),
        execution_spans_json: next.execution_spans_json.clone(),
        interventions_json: next.interventions_json.clone(),
        placement_decisions_json: next.placement_decisions_json.clone(),
        completion_notifications_json: next.completion_notifications_json.clone(),
        revoked_device_ids: next.revoked_device_ids.clone(),
        device_scopes: next.device_scopes.clone(),
        project_artifacts_json: next.project_artifacts_json.clone(),
        burst_traces_json: next.burst_traces_json.clone(),
        inbox_dismissals_json: next.inbox_dismissals_json.clone(),
        watcher_cooldowns_json: next.watcher_cooldowns_json.clone(),
        inbox_curation_decisions_json: next.inbox_curation_decisions_json.clone(),
        global_pause: next.global_pause.clone(),
    })
}

fn apply_incremental_delta(
    mut base: PeerRuntimeSnapshot,
    delta: IncrementalSnapshotDelta,
) -> Result<PeerRuntimeSnapshot> {
    if base.messages_json.len() != delta.base_message_count
        || base.events.len() != delta.base_event_count
    {
        return Err(RuntimeError::Storage(format!(
            "incremental snapshot parent '{}' count mismatch (msgs {}/{}, events {}/{})",
            delta.parent_snapshot_id,
            base.messages_json.len(),
            delta.base_message_count,
            base.events.len(),
            delta.base_event_count
        )));
    }
    base.messages_json.extend(delta.added_messages_json);
    base.events.extend(delta.added_events);
    Ok(PeerRuntimeSnapshot {
        term: delta.term,
        seq: delta.seq,
        state_epoch: delta.state_epoch,
        active_profile_id: delta.active_profile_id,
        active_profile_name: delta.active_profile_name,
        origin_node: delta.origin_node,
        captured_at: delta.captured_at,
        messages_json: base.messages_json,
        chat_stacks_json: delta.chat_stacks_json,
        projects_json: delta.projects_json,
        work_items_json: delta.work_items_json,
        leases_json: delta.leases_json,
        threads_json: delta.threads_json,
        harness_events_json: delta.harness_events_json,
        watermarks: delta.watermarks,
        kb_docs: delta.kb_docs,
        events: base.events,
        pending_replies: delta.pending_replies,
        schedules_json: delta.schedules_json,
        agent_profiles_json: delta.agent_profiles_json,
        composable_contexts_json: delta.composable_contexts_json,
        building_models: delta.building_models,
        burst_config: delta.burst_config,
        global_goals_json: delta.global_goals_json,
        goal_dispatches_json: delta.goal_dispatches_json,
        goal_director_config: delta.goal_director_config,
        model_expertise_kb: delta.model_expertise_kb,
        quota_drains: delta.quota_drains,
        question_prompts_json: delta.question_prompts_json,
        idempotency_keys_json: delta.idempotency_keys_json,
        expected_message_count: delta.expected_message_count,
        expected_event_count: delta.expected_event_count,
        workspace_sync_conflicts: delta.workspace_sync_conflicts,
        execution_checkpoints_json: delta.execution_checkpoints_json,
        execution_spans_json: delta.execution_spans_json,
        interventions_json: delta.interventions_json,
        placement_decisions_json: delta.placement_decisions_json,
        completion_notifications_json: delta.completion_notifications_json,
        revoked_device_ids: delta.revoked_device_ids,
        device_scopes: delta.device_scopes,
        project_artifacts_json: delta.project_artifacts_json,
        burst_traces_json: delta.burst_traces_json,
        inbox_dismissals_json: delta.inbox_dismissals_json,
        watcher_cooldowns_json: delta.watcher_cooldowns_json,
        inbox_curation_decisions_json: delta.inbox_curation_decisions_json,
        global_pause: delta.global_pause,
    })
}

/// Construct the canonical 3-project seeded fixture [`PeerRuntimeSnapshot`] (`hazy-trade`,
/// `hazy-chat`, `scout`) with zero fake tasks and matching `ProjectUpserted` events so both
/// Stacks and the 3D Iso campus render all 3 fixtures immediately upon switching.
pub fn build_seeded_fixtures_snapshot(
    origin_node: &NodeId,
    term: u64,
    state_epoch: u64,
    active_profile_id: Option<String>,
    active_profile_name: Option<String>,
    burst_config: Option<BurstConfigSnapshot>,
) -> PeerRuntimeSnapshot {
    let now = Utc::now();
    let projects = [
        Project::new("hazy-trade", "Hazy Trade")
            .with_aliases(["hazy trade", "hazy-trade-next"])
            .with_summary("Rust trading engine, price markers, and charting UI")
            .with_preferred_harness(HarnessKind::Pi, DEFAULT_BUILDER_MODEL),
        Project::new("hazy-chat", "Hazy Chat")
            .with_aliases(["hazy chat"])
            .with_summary("Local-first encrypted chat app with distinct icon & brand style")
            .with_preferred_harness(HarnessKind::Pi, DEFAULT_BUILDER_MODEL),
        Project::new("scout", "HazyForge Scout")
            .with_aliases(["hazyforge scout"])
            .with_summary("Lead discovery scraper, lead marking UI, and Facebook comment runner")
            .with_preferred_harness(HarnessKind::Pi, DEFAULT_BUILDER_MODEL),
    ];

    let mut projects_json = Vec::with_capacity(projects.len());
    let mut events = Vec::with_capacity(projects.len());
    for (idx, p) in projects.into_iter().enumerate() {
        let seq = (idx + 1) as u64;
        events.push(DaemonEventEnvelope {
            cursor: EventCursor::new(term, seq),
            origin_node: origin_node.clone(),
            timestamp: now,
            topic: SubscriptionTopic::Projects,
            destination: None,
            event: DaemonEvent::ProjectUpserted {
                project_id: p.id.to_string(),
                name: p.name.clone(),
                summary: p.summary.clone(),
                aliases: p.aliases.clone(),
                workspace_host: None,
                workspace_path: None,
                host_status: WorkspaceHostStatus::Unbound,
                preferred_harness: p.properties.preferred_harness.as_str().to_string(),
                preferred_model: p.properties.preferred_model.clone(),
                builder_paused: p.properties.builder_paused,
                stack_revision: p.stack_revision,
                properties_json: serde_json::to_value(&p.properties).ok(),
            },
        });
        if let Ok(v) = serde_json::to_value(&p) {
            projects_json.push(v);
        }
    }

    let mut snap = build_empty_snapshot(
        origin_node,
        term,
        state_epoch,
        active_profile_id,
        active_profile_name,
        burst_config,
    );
    snap.seq = events.len() as u64;
    snap.projects_json = projects_json;
    snap.events = events;
    snap.expected_event_count = Some(snap.events.len() as u64);
    snap.expected_message_count = Some(0);
    snap
}

pub fn sanitize_slug(raw: &str, fallback_prefix: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 56 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("{fallback_prefix}-{}", &Uuid::new_v4().simple().to_string()[..8])
    } else {
        trimmed
    }
}

pub fn validate_slug(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err(RuntimeError::InvalidArgument(
            "profile/snapshot id must be 1..=80 characters".to_string(),
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(RuntimeError::InvalidArgument(format!(
            "profile/snapshot id '{trimmed}' contains disallowed characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn deduplicate_slug(base: &str, existing: &HashSet<&str>) -> String {
    if !existing.contains(base) {
        return base.to_string();
    }
    for n in 2..=9999 {
        let cand = format!("{base}-{n}");
        if !existing.contains(cand.as_str()) {
            return cand;
        }
    }
    format!("{base}-{}", &Uuid::new_v4().simple().to_string()[..8])
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags {
        let clean = raw.trim().to_string();
        if clean.is_empty() {
            continue;
        }
        let key = clean.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(clean);
        }
    }
    out
}

struct CountingWriter<W> {
    inner: W,
    bytes: u64,
}

impl<W> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, bytes: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes = self.bytes.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct SinkByteCounter(u64);

impl Write for SinkByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_json_len<T: Serialize>(value: &T) -> u64 {
    let mut sink = SinkByteCounter(0);
    let _ = serde_json::to_writer(&mut sink, value);
    sink.0
}

fn is_auto_backup_meta(meta: &RuntimeSnapshotDto) -> bool {
    meta.tags
        .iter()
        .any(|t| t.eq_ignore_ascii_case("auto-backup"))
}

fn snapshot_file_id_and_gzip(file_name: &str) -> Option<(&str, bool)> {
    if file_name == SNAPSHOT_INDEX_FILE || file_name.starts_with('.') {
        return None;
    }
    if let Some(id) = file_name.strip_suffix(".json.gz") {
        if !id.is_empty() {
            return Some((id, true));
        }
    } else if let Some(id) = file_name.strip_suffix(".json")
        && !id.is_empty()
    {
        return Some((id, false));
    }
    None
}

fn resolve_snapshot_disk_path(dir: &Path, id: &str) -> Option<(PathBuf, bool)> {
    let gz = dir.join(format!("{id}.json.gz"));
    if gz.is_file() {
        return Some((gz, true));
    }
    let plain = dir.join(format!("{id}.json"));
    if plain.is_file() {
        return Some((plain, false));
    }
    None
}

fn file_fingerprint(meta: &fs::Metadata) -> (u64, u64, u32) {
    let size = meta.len();
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    (size, secs, nanos)
}

fn build_index_entry(
    path: &Path,
    file_name: String,
    meta: RuntimeSnapshotDto,
    fallback_size: u64,
) -> SnapshotIndexEntry {
    let (file_size_bytes, modified_unix_secs, modified_subsec_nanos) = fs::metadata(path)
        .map(|m| file_fingerprint(&m))
        .unwrap_or((fallback_size, 0, 0));
    SnapshotIndexEntry {
        meta,
        file_name,
        file_size_bytes,
        modified_unix_secs,
        modified_subsec_nanos,
    }
}

fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path, is_gzip: bool) -> Result<T> {
    let file = fs::File::open(path)?;
    let buf = BufReader::with_capacity(128 * 1024, file);
    if is_gzip {
        let dec = BufReader::with_capacity(128 * 1024, GzDecoder::new(buf));
        serde_json::from_reader(dec)
            .map_err(|e| RuntimeError::Storage(format!("parse gzip {}: {e}", path.display())))
    } else {
        serde_json::from_reader(buf)
            .map_err(|e| RuntimeError::Storage(format!("parse {}: {e}", path.display())))
    }
}

fn read_snapshot_header(path: &Path, is_gzip: bool) -> Result<DiskRuntimeSnapshotHeader> {
    read_json_file(path, is_gzip)
}

fn write_json_atomic<T: Serialize>(target: &Path, value: &T) -> Result<u64> {
    anvil_protocol::atomic_write_with(target, false, |file| {
        let mut writer = CountingWriter::new(BufWriter::with_capacity(128 * 1024, file));
        serde_json::to_writer(&mut writer, value)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writer.flush()?;
        let bytes = writer.bytes;
        let inner = writer.inner.into_inner().map_err(|e| e.into_error())?;
        Ok((inner, bytes))
    })
    .map_err(|e| RuntimeError::Storage(format!("write {}: {e}", target.display())))
}

fn write_gzip_json_atomic<T: Serialize>(target: &Path, value: &T) -> Result<u64> {
    anvil_protocol::atomic_write_with(target, false, |file| {
        let gz = GzEncoder::new(BufWriter::with_capacity(128 * 1024, file), Compression::fast());
        let mut writer = BufWriter::with_capacity(128 * 1024, gz);
        serde_json::to_writer(&mut writer, value)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writer.flush()?;
        let gz = writer.into_inner().map_err(|e| e.into_error())?;
        let buf = gz.finish()?;
        let file = buf.into_inner().map_err(|e| e.into_error())?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok((file, size))
    })
    .map_err(|e| RuntimeError::Storage(format!("write gzip {}: {e}", target.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anvil-profiles-{tag}-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn snapshot_catalog_uses_index_gzip_legacy_json_and_prunes_auto_backups() {
        let dir = temp_store_dir("index-and-prune");
        let node = NodeId::new("node-test");
        let store = ProfileCatalogStore::open(Some(&dir)).expect("open store");

        // 1. Write a manual snapshot -> saved as `.json.gz`, readable, checksum-verified, indexed.
        let snap1 = build_seeded_fixtures_snapshot(
            &node,
            1,
            1,
            Some("main".into()),
            Some("Main".into()),
            None,
        );
        let manual = store
            .save_snapshot(
                Some("Manual Keep".into()),
                Some("Operator snapshot".into()),
                vec!["release".into()],
                "main".into(),
                "Main".into(),
                snap1.clone(),
            )
            .expect("save manual snapshot");
        assert!(dir.join("snapshots").join(format!("{}.json.gz", manual.id)).is_file());
        assert!(dir.join("snapshots").join(SNAPSHOT_INDEX_FILE).is_file());

        // 2. Drop a legacy uncompressed `.json` snapshot on disk and verify reopening indexes both.
        let legacy_snap = build_empty_snapshot(
            &node,
            2,
            1,
            Some("main".into()),
            Some("Main".into()),
            None,
        );
        let legacy_sha = compute_snapshot_sha256(&legacy_snap).unwrap();
        let legacy_disk = DiskRuntimeSnapshot {
            meta: RuntimeSnapshotDto {
                id: "legacy-plain".into(),
                name: "Legacy Plain".into(),
                description: String::new(),
                tags: vec!["legacy".into()],
                source_profile_id: "main".into(),
                source_profile_name: "Main".into(),
                captured_at: Utc::now(),
                size_bytes: 0,
                summary: summarize_snapshot(&legacy_snap),
                checksum_sha256: Some(legacy_sha),
                parent_snapshot_id: None,
                incremental: false,
                verified: true,
            },
            state: Some(legacy_snap),
            delta: None,
        };
        write_json_atomic(&dir.join("snapshots").join("legacy-plain.json"), &legacy_disk).unwrap();

        let reopened = ProfileCatalogStore::open(Some(&dir)).expect("reopen with legacy + gz");
        let loaded_manual = reopened.load_snapshot(&manual.id).expect("load gz snapshot");
        assert_eq!(loaded_manual.state.projects_json.len(), 3);
        let loaded_legacy = reopened.load_snapshot("legacy-plain").expect("load legacy plain json");
        assert_eq!(loaded_legacy.meta.name, "Legacy Plain");

        // 3. Save 8 auto-backups -> retention automatically caps auto-backups at DEFAULT_MAX_AUTO_BACKUPS
        //    while keeping manual & legacy snapshots untouched, and find_auto_backup_by_name finds latest!
        let mut last_auto_name = String::new();
        for i in 1..=8u64 {
            last_auto_name = format!("Partition Diverged Backup (ubuntu-wsl) · term {i} seq {i}");
            let s = build_empty_snapshot(
                &node,
                i,
                1,
                Some("main".into()),
                Some("Main".into()),
                None,
            );
            reopened
                .save_snapshot(
                    Some(last_auto_name.clone()),
                    None,
                    vec!["auto-backup".into(), "partition-diverged".into()],
                    "main".into(),
                    "Main".into(),
                    s,
                )
                .expect("save auto-backup");
        }
        assert!(
            reopened.find_auto_backup_by_name(&last_auto_name).is_some(),
            "existing auto-backup should be discoverable by canonical display name"
        );
        let catalog = reopened.list_catalog(1, None);
        let auto_count = catalog
            .snapshots
            .iter()
            .filter(|s| s.tags.iter().any(|t| t == "auto-backup"))
            .count();
        assert_eq!(
            auto_count, DEFAULT_MAX_AUTO_BACKUPS,
            "auto-backup snapshots must be capped at DEFAULT_MAX_AUTO_BACKUPS"
        );
        assert!(
            catalog.snapshots.iter().any(|s| s.id == manual.id),
            "manual snapshot must never be pruned by auto-backup retention"
        );
        assert!(
            catalog.snapshots.iter().any(|s| s.id == "legacy-plain"),
            "legacy manual snapshot must never be pruned by auto-backup retention"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase3_h13_corrupt_profiles_index_quarantines_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-profiles-corrupt-{}",
            Uuid::new_v4().simple()
        ));
        let pdir = dir.join("profiles");
        fs::create_dir_all(&pdir).unwrap();
        let index_path = pdir.join("index.json");
        fs::write(&index_path, b"{definitely-not-valid-json").unwrap();

        let err = ProfileCatalogStore::open(Some(&dir))
            .err()
            .expect("H1/H13: corrupt profiles/index.json must fail closed");
        assert!(
            err.to_string().contains("quarantined"),
            "expected quarantine error message, got: {err}"
        );
        // Phase D H1: corrupt file MUST remain in place (quarantine by copy) AND drop a persistent
        // `.corrupt-lock` sentinel so systemd `Restart=always` never initializes an empty catalog!
        assert!(
            index_path.exists(),
            "H1: corrupt index.json must remain in place after quarantine copy"
        );
        assert!(
            pdir.join("index.json.corrupt-lock").exists(),
            "H1: index.json.corrupt-lock sentinel must be created"
        );
        let quarantined: Vec<String> = fs::read_dir(&pdir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.starts_with("index.json.corrupt."))
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "H1: exactly one index.json.corrupt.<ts> quarantine copy must exist"
        );
        assert_eq!(
            fs::read_to_string(pdir.join(&quarantined[0])).unwrap(),
            "{definitely-not-valid-json"
        );

        // Second open (simulating systemd Restart=always) MUST STILL fail closed!
        let second_err = ProfileCatalogStore::open(Some(&dir))
            .err()
            .expect("H1: second open after corrupt quarantine MUST still fail closed");
        assert!(
            second_err.to_string().contains("corrupt-lock"),
            "H1: second open must cite corrupt-lock sentinel, got: {second_err}"
        );

        // Even if someone deletes index.json without removing `.corrupt-lock`, it still fails closed.
        let _ = fs::remove_file(&index_path);
        assert!(
            ProfileCatalogStore::open(Some(&dir)).is_err(),
            "H1: open must fail closed while corrupt-lock exists"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
