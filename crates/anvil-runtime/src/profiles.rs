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
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anvil_projects::{DEFAULT_BUILDER_MODEL, HarnessKind, Project};
use anvil_protocol::{
    BurstConfigSnapshot, DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME, DaemonEvent,
    DaemonEventEnvelope, EventCursor, NodeId, PeerRuntimeSnapshot, ProfileCatalogDto,
    ProfileStateSummary, RuntimeProfileDto, RuntimeSnapshotDto, SubscriptionTopic,
    WorkspaceHostStatus,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Result, RuntimeError};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProfileIndexFile {
    active_profile_id: String,
    profiles: Vec<RuntimeProfileDto>,
}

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
    /// In-memory cache/backing for immutable snapshots (authoritative when `data_dir` is `None`).
    snapshots: HashMap<String, StoredRuntimeSnapshot>,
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
        let mut snapshots: HashMap<String, StoredRuntimeSnapshot> = HashMap::new();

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
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let Ok(mut stored) = serde_json::from_str::<StoredRuntimeSnapshot>(&raw) else {
                        continue;
                    };
                    if stored.meta.size_bytes == 0 {
                        stored.meta.size_bytes = size_bytes;
                    }
                    snapshots.insert(stored.meta.id.clone(), stored);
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
                snapshots,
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
            g.snapshots.values().map(|s| s.meta.clone()).collect();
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

        let mut g = self.inner.lock().expect("profile catalog lock");
        let existing_ids: HashSet<&str> = g.snapshots.keys().map(String::as_str).collect();
        let base_slug = sanitize_slug(&display_name, "snap");
        let id = deduplicate_slug(&base_slug, &existing_ids);

        let mut stored = StoredRuntimeSnapshot {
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
            },
            state,
        };

        let size_bytes = if let Some(ref dir) = self.snapshots_dir {
            write_json_atomic(&dir.join(format!("{id}.json")), &stored)?
        } else {
            serde_json::to_vec(&stored).map(|b| b.len() as u64).unwrap_or(0)
        };
        stored.meta.size_bytes = size_bytes;
        let meta = stored.meta.clone();
        g.snapshots.insert(id, stored);
        Ok(meta)
    }

    /// Load an immutable snapshot by ID (does not modify or remove it).
    pub fn load_snapshot(&self, snapshot_id: &str) -> Result<StoredRuntimeSnapshot> {
        let valid_id = validate_slug(snapshot_id)?;
        if let Some(ref dir) = self.snapshots_dir {
            let path = dir.join(format!("{valid_id}.json"));
            if path.is_file() {
                let raw = fs::read_to_string(&path)?;
                let mut parsed: StoredRuntimeSnapshot =
                    serde_json::from_str(&raw).map_err(|e| {
                        RuntimeError::Storage(format!("corrupt snapshot '{valid_id}': {e}"))
                    })?;
                if parsed.meta.size_bytes == 0 {
                    parsed.meta.size_bytes = raw.len() as u64;
                }
                return Ok(parsed);
            }
        }
        let g = self.inner.lock().expect("profile catalog lock");
        g.snapshots
            .get(&valid_id)
            .cloned()
            .ok_or_else(|| RuntimeError::NotFound(format!("snapshot '{valid_id}' not found")))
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
        let mut g = self.inner.lock().expect("profile catalog lock");
        let Some(stored) = g.snapshots.get_mut(&valid_id) else {
            return Err(RuntimeError::NotFound(format!(
                "snapshot '{valid_id}' not found"
            )));
        };
        if let Some(raw_name) = name {
            let trimmed = raw_name.trim().to_string();
            if trimmed.is_empty() {
                return Err(RuntimeError::InvalidArgument(
                    "snapshot name must not be empty".to_string(),
                ));
            }
            stored.meta.name = trimmed;
        }
        if let Some(desc) = description {
            stored.meta.description = desc.trim().to_string();
        }
        if let Some(t) = tags {
            stored.meta.tags = normalize_tags(t);
        }
        if let Some(ref dir) = self.snapshots_dir {
            let size = write_json_atomic(&dir.join(format!("{valid_id}.json")), stored)?;
            stored.meta.size_bytes = size;
        }
        Ok(stored.meta.clone())
    }

    /// Permanently delete a saved snapshot.
    pub fn delete_snapshot(&self, snapshot_id: &str) -> Result<bool> {
        let valid_id = validate_slug(snapshot_id)?;
        let mut g = self.inner.lock().expect("profile catalog lock");
        let removed = g.snapshots.remove(&valid_id).is_some();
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
    }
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
    let payload = serde_json::to_vec_pretty(value)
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
    fs::write(&tmp, &payload)?;
    fs::rename(&tmp, target)?;
    Ok(size)
}
