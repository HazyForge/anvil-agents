//! Persistent, gzip-compressed Event Archive store & per-profile archive watermark/baseline
//! checkpointing (`~/.local/share/anvil-viz/archives/`).
//!
//! Archiving puts older Iso event streams safely to the side as compressed replayable bundles
//! (`<id>.json.gz` + fast `<id>.meta.json` sidecar) and records a compact live baseline + daemon
//! sequence watermark (`cutoff_seq`) per profile so browser refreshes and `anvil-viz-server`
//! restarts hydrate instantaneously without replaying tens of thousands of historical events.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anvil_iso::VizEvent;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};

use crate::bridge::RecordedSimulationDto;
use crate::recordings::{sanitize_recording_id, validate_recording_id};

/// Compact metadata summary for one saved Event Archive bundle (persisted in `<id>.meta.json`
/// so listing archives never reads or decompresses multi-megabyte event payloads).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventArchiveMetaDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub profile_id: String,
    #[serde(default)]
    pub profile_name: String,
    #[serde(default)]
    pub state_epoch: u64,
    #[serde(default)]
    pub from_seq: u64,
    #[serde(default)]
    pub to_seq: u64,
    pub archived_at_unix_ms: u64,
    pub duration_ms: u64,
    /// Total replayable events stored in this archive bundle.
    pub event_count: usize,
    /// Newly archived events put aside in this operation (excluding carried baseline header).
    #[serde(default)]
    pub archived_event_count: usize,
    /// Compact baseline events retained live right after archiving.
    #[serde(default)]
    pub baseline_event_count: usize,
    /// Compressed on-disk payload size in bytes.
    pub size_bytes: u64,
    /// Uncompressed JSON size in bytes.
    #[serde(default)]
    pub uncompressed_bytes: u64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub has_remote_worker: bool,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    #[serde(default)]
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// Persistent per-profile archive watermark state (stored in `archives/state.json` and exposed
/// to Iso Studio so the HUD knows how many historical events have been put aside).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileArchiveStateDto {
    pub profile_id: String,
    pub state_epoch: u64,
    /// Highest durable daemon event `seq` archived for `(profile_id, state_epoch)`.
    /// On restart/reconnect, `anvil-viz-server` loads the saved compact baseline and replays ONLY
    /// daemon events with `seq > cutoff_seq`.
    pub cutoff_seq: u64,
    /// Cumulative count of archived events put aside in this profile & epoch.
    pub total_archived_events: usize,
    /// Number of archive operations performed in this profile & epoch.
    pub archive_count: usize,
    /// Number of baseline events stored in the saved compact checkpoint.
    pub baseline_event_count: usize,
    pub last_archived_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_archive_id: Option<String>,
}

/// Persisted compact baseline accompanying a [`ProfileArchiveStateDto`] watermark.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProfileBaseline {
    pub profile_id: String,
    pub state_epoch: u64,
    pub cutoff_seq: u64,
    pub saved_at_unix_ms: u64,
    pub events: Vec<VizEvent>,
}

/// Extra contextual fields attached when saving a new archive bundle.
#[derive(Debug, Clone, Default)]
pub struct ArchiveBuildMeta {
    pub note: String,
    pub profile_id: String,
    pub profile_name: String,
    pub state_epoch: u64,
    pub from_seq: u64,
    pub to_seq: u64,
    pub archived_event_count: usize,
    pub baseline_event_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ArchiveStateIndexFile {
    #[serde(default)]
    profiles: BTreeMap<String, ProfileArchiveStateDto>,
}

/// Resolve the default persistent directory for Iso Studio event archives.
pub fn default_archives_dir(data_dir: Option<&Path>) -> PathBuf {
    if let Ok(explicit) = std::env::var("ANVIL_VIZ_ARCHIVES_DIR")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit.trim());
    }
    if let Some(dir) = data_dir {
        return dir.join("archives");
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim())
            .join("anvil-viz")
            .join("archives");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".local/share/anvil-viz/archives");
    }
    std::env::temp_dir().join("anvil-viz-archives")
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating archive dir {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("archive"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp = target.with_file_name(tmp_name);
    fs::write(&tmp, bytes)
        .map_err(|e| format!("failed writing temp file {}: {e}", tmp.display()))?;
    fs::rename(&tmp, target)
        .map_err(|e| format!("failed finalizing file {}: {e}", target.display()))?;
    Ok(())
}

fn gzip_bytes(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(raw)
        .map_err(|e| format!("gzip write failed: {e}"))?;
    enc.finish()
        .map_err(|e| format!("gzip finish failed: {e}"))
}

fn gunzip_bytes(compressed: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = GzDecoder::new(compressed);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| format!("gunzip failed: {e}"))?;
    Ok(out)
}

fn extract_project_ids(events: &[VizEvent]) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for ev in events {
        let pid = match ev {
            VizEvent::ProjectUpserted { project_id, .. }
            | VizEvent::ProjectSummaryUpdated { project_id, .. }
            | VizEvent::ProjectPropertiesUpdated { project_id, .. }
            | VizEvent::WorkQueued { project_id, .. }
            | VizEvent::WorkActivated { project_id, .. }
            | VizEvent::WorkCompleted { project_id, .. }
            | VizEvent::BuilderThreadUpdated { project_id, .. }
            | VizEvent::BuilderToolActivity { project_id, .. }
            | VizEvent::LeaseUpdated { project_id, .. }
            | VizEvent::WorkspaceTreeSnapshot { project_id, .. }
            | VizEvent::WorkspaceFileEdited { project_id, .. } => Some(project_id.as_str()),
            _ => None,
        };
        if let Some(p) = pid.map(str::trim).filter(|s| !s.is_empty() && *s != "*") {
            ids.insert(p.to_string());
        }
    }
    ids.into_iter().collect()
}

fn has_remote_worker(rec: &RecordedSimulationDto) -> bool {
    let leader_node_id = rec
        .daemon_topology
        .as_ref()
        .map(|t| t.node_id.as_str())
        .unwrap_or("");
    let leader_label = rec
        .daemon_topology
        .as_ref()
        .map(|t| t.node_label.as_str())
        .unwrap_or("");
    rec.events.iter().any(|ev| match ev {
        VizEvent::ProjectPropertiesUpdated { worker_id, .. }
        | VizEvent::BuilderThreadUpdated { worker_id, .. }
        | VizEvent::FeederDispatched { worker_id, .. }
        | VizEvent::BuilderCheckpointReceived { worker_id, .. } => {
            !worker_id.is_empty()
                && worker_id != "local"
                && worker_id != leader_node_id
                && worker_id != leader_label
        }
        _ => false,
    })
}

/// Persistent file-backed store for compressed Iso event archives & per-profile watermarks.
#[derive(Debug, Clone)]
pub struct EventArchiveStore {
    dir: PathBuf,
}

impl EventArchiveStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn gz_path_for(&self, valid_id: &str) -> PathBuf {
        self.dir.join(format!("{valid_id}.json.gz"))
    }

    fn json_path_for(&self, valid_id: &str) -> PathBuf {
        self.dir.join(format!("{valid_id}.json"))
    }

    fn meta_path_for(&self, valid_id: &str) -> PathBuf {
        self.dir.join(format!("{valid_id}.meta.json"))
    }

    fn state_index_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    fn baseline_path_for_profile(&self, profile_id: &str) -> PathBuf {
        let safe = sanitize_recording_id(profile_id);
        self.dir.join("baselines").join(format!("{safe}.json.gz"))
    }

    /// Save an archived event bundle atomically as compressed `.json.gz` + `.meta.json` sidecar.
    pub fn save_archive(
        &self,
        rec: &RecordedSimulationDto,
        extra: ArchiveBuildMeta,
    ) -> Result<EventArchiveMetaDto, String> {
        let id = validate_recording_id(&rec.id)?;
        let raw_json = serde_json::to_vec(rec)
            .map_err(|e| format!("failed serializing event archive '{id}': {e}"))?;
        let uncompressed_bytes = raw_json.len() as u64;
        let gz_bytes = gzip_bytes(&raw_json)?;
        let size_bytes = gz_bytes.len() as u64;

        let run_tokens = anvil_iso::compute_run_tokens_from_events(&rec.events);
        let meta = EventArchiveMetaDto {
            id: id.clone(),
            name: rec.name.clone(),
            note: if extra.note.trim().is_empty() {
                rec.description.clone()
            } else {
                extra.note
            },
            profile_id: extra.profile_id,
            profile_name: extra.profile_name,
            state_epoch: extra.state_epoch,
            from_seq: extra.from_seq,
            to_seq: extra.to_seq,
            archived_at_unix_ms: rec.recorded_at_unix_ms,
            duration_ms: rec.duration_ms,
            event_count: rec.events.len(),
            archived_event_count: if extra.archived_event_count > 0 {
                extra.archived_event_count
            } else {
                rec.events.len()
            },
            baseline_event_count: extra.baseline_event_count,
            size_bytes,
            uncompressed_bytes,
            model: rec.llm_status.model.clone(),
            has_remote_worker: has_remote_worker(rec),
            project_ids: extract_project_ids(&rec.events),
            total_input_tokens: run_tokens.total.input_tokens,
            total_output_tokens: run_tokens.total.output_tokens,
            total_cached_input_tokens: run_tokens.total.cached_input_tokens,
            total_tokens: run_tokens.total.total_tokens,
        };

        let meta_json = serde_json::to_vec_pretty(&meta)
            .map_err(|e| format!("failed serializing archive metadata '{id}': {e}"))?;

        atomic_write_bytes(&self.gz_path_for(&id), &gz_bytes)?;
        atomic_write_bytes(&self.meta_path_for(&id), &meta_json)?;
        Ok(meta)
    }

    /// List all archived event bundles sorted newest-first using fast `.meta.json` sidecars.
    pub fn list_archives(&self) -> Result<Vec<EventArchiveMetaDto>, String> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&self.dir)
            .map_err(|e| format!("failed reading archives dir {}: {e}", self.dir.display()))?;
        let mut by_id: BTreeMap<String, EventArchiveMetaDto> = BTreeMap::new();
        let mut candidate_payload_ids: BTreeSet<String> = BTreeSet::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname.starts_with('.') || fname == "state.json" {
                continue;
            }
            if let Some(id) = fname.strip_suffix(".meta.json") {
                if let Ok(raw) = fs::read_to_string(&path)
                    && let Ok(meta) = serde_json::from_str::<EventArchiveMetaDto>(&raw)
                {
                    by_id.insert(id.to_string(), meta);
                }
            } else if let Some(id) = fname.strip_suffix(".json.gz") {
                candidate_payload_ids.insert(id.to_string());
            } else if let Some(id) = fname.strip_suffix(".json") {
                candidate_payload_ids.insert(id.to_string());
            }
        }

        // Lazily rebuild sidecar metadata for any payload file missing `.meta.json`
        for id in candidate_payload_ids {
            if by_id.contains_key(&id) {
                continue;
            }
            if let Ok(rec) = self.load_archive(&id) {
                let gz = self.gz_path_for(&id);
                let plain = self.json_path_for(&id);
                let size_bytes = fs::metadata(&gz)
                    .or_else(|_| fs::metadata(&plain))
                    .map(|m| m.len())
                    .unwrap_or(0);
                let run_tokens = anvil_iso::compute_run_tokens_from_events(&rec.events);
                let meta = EventArchiveMetaDto {
                    id: rec.id.clone(),
                    name: rec.name.clone(),
                    note: rec.description.clone(),
                    profile_id: String::new(),
                    profile_name: String::new(),
                    state_epoch: 0,
                    from_seq: 0,
                    to_seq: 0,
                    archived_at_unix_ms: rec.recorded_at_unix_ms,
                    duration_ms: rec.duration_ms,
                    event_count: rec.events.len(),
                    archived_event_count: rec.events.len(),
                    baseline_event_count: 0,
                    size_bytes,
                    uncompressed_bytes: size_bytes,
                    model: rec.llm_status.model.clone(),
                    has_remote_worker: has_remote_worker(&rec),
                    project_ids: extract_project_ids(&rec.events),
                    total_input_tokens: run_tokens.total.input_tokens,
                    total_output_tokens: run_tokens.total.output_tokens,
                    total_cached_input_tokens: run_tokens.total.cached_input_tokens,
                    total_tokens: run_tokens.total.total_tokens,
                };
                if let Ok(raw_meta) = serde_json::to_vec_pretty(&meta) {
                    let _ = atomic_write_bytes(&self.meta_path_for(&id), &raw_meta);
                }
                by_id.insert(id, meta);
            }
        }

        let mut out: Vec<EventArchiveMetaDto> = by_id.into_values().collect();
        out.sort_by(|a, b| {
            b.archived_at_unix_ms
                .cmp(&a.archived_at_unix_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    /// Load & decompress one full archived event bundle by ID for Iso Replay or JSON export.
    pub fn load_archive(&self, raw_id: &str) -> Result<RecordedSimulationDto, String> {
        let id = validate_recording_id(raw_id)?;
        let gz_path = self.gz_path_for(&id);
        if gz_path.is_file() {
            let compressed = fs::read(&gz_path)
                .map_err(|e| format!("failed reading event archive '{id}': {e}"))?;
            let raw = gunzip_bytes(&compressed)?;
            return serde_json::from_slice::<RecordedSimulationDto>(&raw)
                .map_err(|e| format!("corrupt gzip event archive '{id}': {e}"));
        }
        let plain_path = self.json_path_for(&id);
        if plain_path.is_file() {
            let raw = fs::read_to_string(&plain_path)
                .map_err(|e| format!("failed reading event archive '{id}': {e}"))?;
            return serde_json::from_str::<RecordedSimulationDto>(&raw)
                .map_err(|e| format!("corrupt event archive '{id}': {e}"));
        }
        Err(format!("event archive '{id}' not found"))
    }

    /// Permanently delete an archive bundle and its metadata sidecar from disk.
    pub fn delete_archive(&self, raw_id: &str) -> Result<bool, String> {
        let id = validate_recording_id(raw_id)?;
        let mut deleted = false;
        for path in [
            self.gz_path_for(&id),
            self.json_path_for(&id),
            self.meta_path_for(&id),
        ] {
            if path.exists() {
                fs::remove_file(&path)
                    .map_err(|e| format!("failed deleting {}: {e}", path.display()))?;
                deleted = true;
            }
        }
        Ok(deleted)
    }

    fn read_state_index(&self) -> ArchiveStateIndexFile {
        let path = self.state_index_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return ArchiveStateIndexFile::default();
        };
        serde_json::from_str::<ArchiveStateIndexFile>(&raw).unwrap_or_default()
    }

    fn write_state_index(&self, idx: &ArchiveStateIndexFile) -> Result<(), String> {
        let raw = serde_json::to_vec_pretty(idx)
            .map_err(|e| format!("failed serializing archive state index: {e}"))?;
        atomic_write_bytes(&self.state_index_path(), &raw)
    }

    /// Read the persisted archive state metadata for `profile_id` (without reading baseline bytes).
    pub fn load_profile_state(&self, profile_id: &str) -> Option<ProfileArchiveStateDto> {
        let idx = self.read_state_index();
        idx.profiles.get(profile_id).cloned()
    }

    /// Load the persisted archive watermark AND compact baseline events for `profile_id`.
    pub fn load_profile_checkpoint(
        &self,
        profile_id: &str,
    ) -> Option<(ProfileArchiveStateDto, Vec<VizEvent>)> {
        let state = self.load_profile_state(profile_id)?;
        let path = self.baseline_path_for_profile(profile_id);
        let compressed = fs::read(&path).ok()?;
        let raw = gunzip_bytes(&compressed).ok()?;
        let baseline = serde_json::from_slice::<StoredProfileBaseline>(&raw).ok()?;
        if baseline.state_epoch != state.state_epoch || baseline.cutoff_seq != state.cutoff_seq {
            return None;
        }
        Some((state, baseline.events))
    }

    /// Atomically persist both the compact baseline events and the profile watermark state.
    pub fn save_profile_checkpoint(
        &self,
        state: &ProfileArchiveStateDto,
        baseline_events: &[VizEvent],
    ) -> Result<(), String> {
        let baseline = StoredProfileBaseline {
            profile_id: state.profile_id.clone(),
            state_epoch: state.state_epoch,
            cutoff_seq: state.cutoff_seq,
            saved_at_unix_ms: unix_now_ms(),
            events: baseline_events.to_vec(),
        };
        let raw = serde_json::to_vec(&baseline)
            .map_err(|e| format!("failed serializing profile baseline: {e}"))?;
        let gz = gzip_bytes(&raw)?;
        atomic_write_bytes(&self.baseline_path_for_profile(&state.profile_id), &gz)?;

        let mut idx = self.read_state_index();
        idx.profiles.insert(state.profile_id.clone(), state.clone());
        self.write_state_index(&idx)?;
        Ok(())
    }

    /// Clear the active archive watermark and compact baseline for `profile_id` (leaving saved
    /// archive bundles intact on disk for replay/download).
    pub fn clear_profile_checkpoint(&self, profile_id: &str) -> Result<bool, String> {
        let mut idx = self.read_state_index();
        let existed = idx.profiles.remove(profile_id).is_some();
        let bpath = self.baseline_path_for_profile(profile_id);
        let b_existed = bpath.exists();
        if b_existed {
            let _ = fs::remove_file(&bpath);
        }
        if existed {
            self.write_state_index(&idx)?;
        }
        Ok(existed || b_existed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BurstConfigDto;
    use anvil_categorizer::LlmProviderStatus;
    use anvil_projects::GlobalProjectContext;

    fn sample_recording(id: &str, count: usize) -> RecordedSimulationDto {
        let mut events = Vec::with_capacity(count + 1);
        events.push(VizEvent::ProjectUpserted {
            project_id: "anvil-agents".into(),
            name: "Anvil Agents".into(),
            summary: "Harness".into(),
            default_agent: "codex".into(),
        });
        for i in 0..count {
            events.push(VizEvent::BuilderToolActivity {
                project_id: "anvil-agents".into(),
                thread_id: "codex-1".into(),
                tool_call_id: format!("tc-{i}"),
                tool_name: "read".into(),
                phase: "completed".into(),
                is_error: false,
                summary: format!("read file #{i}"),
            });
        }
        RecordedSimulationDto {
            id: id.to_string(),
            name: "Test Archive".into(),
            description: "Archive test".into(),
            source: "event_archive".into(),
            tags: vec!["archive".into()],
            recorded_at_unix_ms: unix_now_ms(),
            duration_ms: 4200,
            event_count: events.len(),
            llm_status: LlmProviderStatus {
                configured: true,
                provider: "test".into(),
                model: "gpt-6.3".into(),
                auth_source: "test".into(),
                fallback_tiers: Vec::new(),
                error: None,
            },
            burst_config: BurstConfigDto::default(),
            global_context_prompt: String::new(),
            global_context: GlobalProjectContext::default(),
            daemon_topology: None,
            event_offsets_ms: vec![0; events.len()],
            events,
        }
    }

    #[test]
    fn compressed_archive_save_list_load_delete_and_checkpoint_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-viz-archives-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = EventArchiveStore::new(dir.clone());

        let rec = sample_recording("arch-main-1", 400);
        let meta = store
            .save_archive(
                &rec,
                ArchiveBuildMeta {
                    note: "Put aside 400 noisy tool events".into(),
                    profile_id: "main".into(),
                    profile_name: "Main".into(),
                    state_epoch: 43,
                    from_seq: 1,
                    to_seq: 401,
                    archived_event_count: 401,
                    baseline_event_count: 1,
                },
            )
            .expect("save archive");
        assert_eq!(meta.event_count, 401);
        assert_eq!(meta.project_ids, vec!["anvil-agents".to_string()]);
        assert!(
            meta.size_bytes < meta.uncompressed_bytes / 4,
            "gzip should shrink repetitive events dramatically ({} vs {})",
            meta.size_bytes,
            meta.uncompressed_bytes
        );

        let listed = store.list_archives().expect("list archives");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "arch-main-1");
        assert_eq!(listed[0].to_seq, 401);

        let loaded = store.load_archive("arch-main-1").expect("load archive");
        assert_eq!(loaded.events.len(), 401);

        // Save and reload per-profile checkpoint + baseline
        let state = ProfileArchiveStateDto {
            profile_id: "main".into(),
            state_epoch: 43,
            cutoff_seq: 401,
            total_archived_events: 401,
            archive_count: 1,
            baseline_event_count: 1,
            last_archived_at_unix_ms: meta.archived_at_unix_ms,
            last_archive_id: Some(meta.id.clone()),
        };
        let baseline = vec![rec.events[0].clone()];
        store
            .save_profile_checkpoint(&state, &baseline)
            .expect("save checkpoint");

        let (loaded_state, loaded_baseline) = store
            .load_profile_checkpoint("main")
            .expect("load checkpoint");
        assert_eq!(loaded_state, state);
        assert_eq!(loaded_baseline.len(), 1);

        // Clear checkpoint leaves saved archive bundle intact
        assert!(store.clear_profile_checkpoint("main").expect("clear"));
        assert!(store.load_profile_checkpoint("main").is_none());
        assert_eq!(store.list_archives().expect("still listed").len(), 1);

        // Permanent delete removes payload + sidecar
        assert!(store.delete_archive("arch-main-1").expect("delete"));
        assert!(store.list_archives().expect("empty after delete").is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
