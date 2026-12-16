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
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anvil_projects::{DEFAULT_BUILDER_MODEL, HarnessKind, Project};
use anvil_protocol::{
    BurstConfigSnapshot, DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME, DaemonEvent,
    DaemonEventEnvelope, EventCursor, GoalDirectorConfigDto, ModelExpertiseKbDto, NodeId,
    PeerRuntimeSnapshot, PendingReplyItem, ProfileCatalogDto, ProfileStateSummary, ReplicatedKbDoc,
    RuntimeProfileDto, RuntimeSnapshotDto, SubscriptionTopic, WorkspaceHostStatus,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProfileIndexFile {
    active_profile_id: String,
    profiles: Vec<RuntimeProfileDto>,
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
    /// Full snapshot payloads kept in RAM ONLY when `snapshots_dir` is `None` (in-memory tests);
    /// disk-backed stores lazy-load snapshot payloads on demand from `<data_dir>/snapshots/<id>.json`.
    in_memory_snapshots: HashMap<String, DiskRuntimeSnapshot>,
}

/// Thread-safe persistent (or in-memory) catalog for Anvil runtime Profiles and Snapshots.
pub struct ProfileCatalogStore {
    profiles_dir: Option<PathBuf>,
    snapshots_dir: Option<PathBuf>,
    inner: Mutex<CatalogInner>,
}

impl ProfileCatalogStore {
    /// Open (or bootstrap) the Profiles & Snapshots store under `data_dir` (or in-memory if `None`).
    pub fn open(data_dir: Option<&Path>) -> Result<Self> {
        let (profiles_dir, snapshots_dir) = match data_dir {
            Some(dir) => (Some(dir.join("profiles")), Some(dir.join("snapshots"))),
            None => (None, None),
        };

        let mut active_profile_id = DEFAULT_PROFILE_ID.to_string();
        let mut profiles: Vec<RuntimeProfileDto> = Vec::new();
        let mut snapshot_metas: HashMap<String, RuntimeSnapshotDto> = HashMap::new();

        if let Some(ref pdir) = profiles_dir {
            fs::create_dir_all(pdir)?;
            let index_path = pdir.join("index.json");
            if index_path.is_file() {
                if let Ok(raw) = fs::read_to_string(&index_path)
                    && let Ok(parsed) = serde_json::from_str::<ProfileIndexFile>(&raw)
                {
                    active_profile_id = parsed.active_profile_id;
                    profiles = parsed.profiles;
                }
            }
        }

        if let Some(ref sdir) = snapshots_dir {
            fs::create_dir_all(sdir)?;
            if let Ok(entries) = fs::read_dir(sdir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    let Ok(file) = fs::File::open(&path) else {
                        continue;
                    };
                    let reader = std::io::BufReader::new(file);
                    let Ok(mut header) =
                        serde_json::from_reader::<_, DiskRuntimeSnapshotHeader>(reader)
                    else {
                        continue;
                    };
                    if header.meta.size_bytes == 0 {
                        header.meta.size_bytes = size_bytes;
                    }
                    snapshot_metas.insert(header.meta.id.clone(), header.meta);
                }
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
            inner: Mutex::new(CatalogInner {
                active_profile_id,
                profiles,
                profile_states: HashMap::new(),
                snapshot_metas,
                in_memory_snapshots: HashMap::new(),
            }),
        };
        store.persist_index_locked_outer()?;
        Ok(store)
    }

    pub fn active_profile_info(&self) -> (String, String) {
        let g = self.inner.lock().expect("profile catalog lock");
        let name = g
            .profiles
            .iter()
            .find(|p| p.id == g.active_profile_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| DEFAULT_PROFILE_NAME.to_string());
        (g.active_profile_id.clone(), name)
    }

    pub fn get_profile(&self, profile_id: &str) -> Option<RuntimeProfileDto> {
        let g = self.inner.lock().expect("profile catalog lock");
        g.profiles.iter().find(|p| p.id == profile_id).cloned()
    }

    /// Return the full sorted profile + snapshot catalog, injecting the fresh live summary for
    /// whichever profile is currently active.
    pub fn list_catalog(
        &self,
        state_epoch: u64,
        live_active_summary: Option<ProfileStateSummary>,
    ) -> ProfileCatalogDto {
        let g = self.inner.lock().expect("profile catalog lock");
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
        let valid_id = validate_slug(profile_id)?;
        let summary = summarize_snapshot(snapshot);
        if let Some(ref dir) = self.profiles_dir {
            write_json_atomic(&dir.join(format!("{valid_id}.json")), snapshot)?;
        }
        let mut g = self.inner.lock().expect("profile catalog lock");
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
            let path = dir.join(format!("{valid_id}.json"));
            if !path.is_file() {
                return Ok(None);
            }
            let raw = fs::read_to_string(&path)?;
            let parsed: PeerRuntimeSnapshot = serde_json::from_str(&raw).map_err(|e| {
                RuntimeError::Storage(format!("corrupt profile checkpoint '{valid_id}': {e}"))
            })?;
            return Ok(Some(parsed));
        }
        let g = self.inner.lock().expect("profile catalog lock");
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
        let trimmed_name = name.trim().to_string();
        if trimmed_name.is_empty() {
            return Err(RuntimeError::InvalidArgument(
                "profile name must not be empty".to_string(),
            ));
        }
        let summary = summarize_snapshot(&initial_state);
        let now = Utc::now();

        let mut g = self.inner.lock().expect("profile catalog lock");
        let existing_ids: HashSet<&str> = g.profiles.iter().map(|p| p.id.as_str()).collect();
        let base_slug = sanitize_slug(&trimmed_name, "profile");
        let id = deduplicate_slug(&base_slug, &existing_ids);

        if let Some(ref dir) = self.profiles_dir {
            write_json_atomic(&dir.join(format!("{id}.json")), &initial_state)?;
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
        let valid_id = validate_slug(profile_id)?;
        let mut g = self.inner.lock().expect("profile catalog lock");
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
        let mut g = self.inner.lock().expect("profile catalog lock");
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
        let valid_id = validate_slug(profile_id)?;
        let mut g = self.inner.lock().expect("profile catalog lock");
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
        let valid_id = validate_slug(profile_id)?;
        if valid_id == DEFAULT_PROFILE_ID {
            return Err(RuntimeError::InvalidArgument(
                "cannot delete the built-in 'main' profile".to_string(),
            ));
        }
        let mut g = self.inner.lock().expect("profile catalog lock");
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
            let path = dir.join(format!("{valid_id}.json"));
            if path.exists() {
                let _ = fs::remove_file(&path);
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
                    let g = self.inner.lock().expect("profile catalog lock");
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

        let mut g = self.inner.lock().expect("profile catalog lock");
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

        let size_bytes = if let Some(ref dir) = self.snapshots_dir {
            write_json_atomic(&dir.join(format!("{id}.json")), &stored)?
        } else {
            serde_json::to_vec(&stored).map(|b| b.len() as u64).unwrap_or(0)
        };
        stored.meta.size_bytes = size_bytes;
        let meta = stored.meta.clone();
        g.snapshot_metas.insert(id.clone(), meta.clone());
        if self.snapshots_dir.is_none() {
            g.in_memory_snapshots.insert(id, stored);
        }
        Ok(meta)
    }

    /// Load, materialize (walking any incremental parent chain), and verify an immutable snapshot by ID.
    pub fn load_snapshot(&self, snapshot_id: &str) -> Result<StoredRuntimeSnapshot> {
        let mut visited = HashSet::new();
        self.load_snapshot_recursive(snapshot_id, &mut visited)
    }

    fn load_disk_snapshot(&self, snapshot_id: &str) -> Result<DiskRuntimeSnapshot> {
        let valid_id = validate_slug(snapshot_id)?;
        if let Some(ref dir) = self.snapshots_dir {
            let path = dir.join(format!("{valid_id}.json"));
            if path.is_file() {
                let raw = fs::read_to_string(&path)?;
                let mut parsed: DiskRuntimeSnapshot = serde_json::from_str(&raw).map_err(|e| {
                    RuntimeError::Storage(format!("corrupt snapshot '{valid_id}': {e}"))
                })?;
                if parsed.meta.size_bytes == 0 {
                    parsed.meta.size_bytes = raw.len() as u64;
                }
                return Ok(parsed);
            }
        }
        let g = self.inner.lock().expect("profile catalog lock");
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
        if let Some(ref dir) = self.snapshots_dir {
            let size = write_json_atomic(&dir.join(format!("{valid_id}.json")), &stored)?;
            stored.meta.size_bytes = size;
        }
        let updated_meta = stored.meta.clone();
        let mut g = self.inner.lock().expect("profile catalog lock");
        g.snapshot_metas.insert(valid_id.clone(), updated_meta.clone());
        if self.snapshots_dir.is_none() {
            g.in_memory_snapshots.insert(valid_id, stored);
        }
        Ok(updated_meta)
    }

    /// Permanently delete a saved snapshot, first promoting any direct incremental child snapshots
    /// into standalone full snapshots so no child restore point is ever orphaned (`ANV-03`).
    pub fn delete_snapshot(&self, snapshot_id: &str) -> Result<bool> {
        let valid_id = validate_slug(snapshot_id)?;
        let dependent_children: Vec<String> = {
            let g = self.inner.lock().expect("profile catalog lock");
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
            if let Some(ref dir) = self.snapshots_dir {
                let size = write_json_atomic(&dir.join(format!("{child_id}.json")), &promoted)?;
                promoted.meta.size_bytes = size;
            }
            let mut g = self.inner.lock().expect("profile catalog lock");
            g.snapshot_metas
                .insert(child_id.clone(), promoted.meta.clone());
            if self.snapshots_dir.is_none() {
                g.in_memory_snapshots.insert(child_id, promoted);
            }
        }

        let mut g = self.inner.lock().expect("profile catalog lock");
        let removed = g.snapshot_metas.remove(&valid_id).is_some();
        g.in_memory_snapshots.remove(&valid_id);
        if let Some(ref dir) = self.snapshots_dir {
            let path = dir.join(format!("{valid_id}.json"));
            if path.exists() {
                fs::remove_file(&path)?;
                return Ok(true);
            }
        }
        Ok(removed)
    }

    fn persist_index_locked_outer(&self) -> Result<()> {
        let g = self.inner.lock().expect("profile catalog lock");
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

/// Compute a deterministic SHA-256 hex digest over a [`PeerRuntimeSnapshot`].
pub fn compute_snapshot_sha256(snap: &PeerRuntimeSnapshot) -> Result<String> {
    let bytes = serde_json::to_vec(snap)
        .map_err(|e| RuntimeError::Storage(format!("serialize snapshot for checksum: {e}")))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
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

fn write_json_atomic<T: Serialize>(target: &Path, value: &T) -> Result<u64> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec(value)
        .map_err(|e| RuntimeError::Storage(format!("serialize {}: {e}", target.display())))?;
    let size = payload.len() as u64;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state");
    let tmp = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&payload)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, target)?;
    Ok(size)
}
