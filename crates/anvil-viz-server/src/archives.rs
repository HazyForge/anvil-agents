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
use std::sync::{Arc, Mutex};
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
    anvil_protocol::atomic_write_file(target, bytes)
        .map_err(|e| format!("failed atomically writing {}: {e}", target.display()))
}

/// Default maximum number of compressed event archives retained on disk (`M7`).
pub const DEFAULT_MAX_ARCHIVES: usize = 200;

fn configured_max_archives() -> usize {
    std::env::var("ANVIL_VIZ_MAX_ARCHIVES")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_ARCHIVES)
}

/// Lossless, collision-free hex encoding of arbitrary `profile_id` bytes for baseline filenames (`M5`).
fn encode_profile_filename(profile_id: &str) -> String {
    let mut out = String::with_capacity(2 + profile_id.len() * 2);
    out.push_str("p-");
    for b in profile_id.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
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
    max_retained: usize,
    state_lock: Arc<Mutex<()>>,
}

impl EventArchiveStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_retained: configured_max_archives(),
            state_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_max_retained(mut self, max_retained: usize) -> Self {
        self.max_retained = max_retained.max(1);
        self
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

    fn state_corrupt_lock_path(&self) -> PathBuf {
        self.dir.join("state.json.corrupt-lock")
    }

    fn sequence_baseline_path_for_profile(
        &self,
        profile_id: &str,
        state_epoch: u64,
        cutoff_seq: u64,
    ) -> PathBuf {
        let encoded = encode_profile_filename(profile_id);
        self.dir
            .join("baselines")
            .join(format!("{encoded}.e{state_epoch}.s{cutoff_seq}.json.gz"))
    }

    fn baseline_path_for_profile(&self, profile_id: &str) -> PathBuf {
        let encoded = encode_profile_filename(profile_id);
        self.dir.join("baselines").join(format!("{encoded}.json.gz"))
    }

    fn legacy_baseline_path_for_profile(&self, profile_id: &str) -> PathBuf {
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

        let _g = self
            .state_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        atomic_write_bytes(&self.gz_path_for(&id), &gz_bytes)?;
        atomic_write_bytes(&self.meta_path_for(&id), &meta_json)?;
        let _ = self.prune_excess_archives_locked(self.max_retained);
        Ok(meta)
    }

    /// Retain at most `max_keep` newest event archives, protecting any `last_archive_id`
    /// currently referenced by an active profile watermark (`M7`/`M9`).
    pub fn prune_excess_archives(&self, max_keep: usize) -> Result<usize, String> {
        let _g = self
            .state_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.prune_excess_archives_locked(max_keep)
    }

    fn prune_excess_archives_locked(&self, max_keep: usize) -> Result<usize, String> {
        let listed = self.list_archives()?;
        if listed.len() <= max_keep {
            return Ok(0);
        }
        let protected: BTreeSet<String> = self
            .read_state_index_locked()
            .map(|idx| {
                idx.profiles
                    .values()
                    .filter_map(|p| p.last_archive_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut kept = 0usize;
        let mut removed = 0usize;
        for meta in listed {
            if protected.contains(&meta.id) || kept < max_keep {
                kept += 1;
                continue;
            }
            if self.delete_archive_locked(&meta.id).unwrap_or(false) {
                removed += 1;
            }
        }
        Ok(removed)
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
        let _g = self
            .state_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.delete_archive_locked(raw_id)
    }

    fn delete_archive_locked(&self, raw_id: &str) -> Result<bool, String> {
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

    fn read_state_index_locked(&self) -> Result<ArchiveStateIndexFile, String> {
        let lock_path = self.state_corrupt_lock_path();
        if lock_path.is_file() {
            let note = fs::read_to_string(&lock_path).unwrap_or_default();
            return Err(format!(
                "archive state index is locked due to prior corruption ({}): {}",
                lock_path.display(),
                note.trim()
            ));
        }
        let path = self.state_index_path();
        if !path.exists() {
            return Ok(ArchiveStateIndexFile::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed reading archive state index {}: {e}", path.display()))?;
        match serde_json::from_str::<ArchiveStateIndexFile>(&raw) {
            Ok(idx) => Ok(idx),
            Err(parse_err) => {
                // H1 / M5: Quarantine by COPY (keeping corrupt `state.json` in place!) AND write
                // `state.json.corrupt-lock` so subsequent requests/restarts never silently reset
                // to an empty watermark index.
                let quarantine = self
                    .dir
                    .join(format!("state.json.corrupt.{}", unix_now_ms()));
                let _ = fs::copy(&path, &quarantine);
                let _ = anvil_protocol::sync_parent_dir(&quarantine);
                let _ = atomic_write_bytes(
                    &lock_path,
                    format!(
                        "quarantined={} parse_error={parse_err}\n",
                        quarantine.display()
                    )
                    .as_bytes(),
                );
                Err(format!(
                    "corrupt archive state index {} quarantined by copy to {} (original preserved; {} written): {parse_err}",
                    path.display(),
                    quarantine.display(),
                    lock_path.display()
                ))
            }
        }
    }

    fn write_state_index_locked(&self, idx: &ArchiveStateIndexFile) -> Result<(), String> {
        let raw = serde_json::to_vec_pretty(idx)
            .map_err(|e| format!("failed serializing archive state index: {e}"))?;
        atomic_write_bytes(&self.state_index_path(), &raw)
    }

    /// Read the persisted archive state metadata for `profile_id`, surfacing corrupt `state.json` errors (`M5`).
    pub fn load_profile_state_checked(
        &self,
        profile_id: &str,
    ) -> Result<Option<ProfileArchiveStateDto>, String> {
        let _g = self
            .state_lock
            .lock()
            .map_err(|_| "archive state lock poisoned".to_string())?;
        let idx = self.read_state_index_locked()?;
        Ok(idx.profiles.get(profile_id).cloned())
    }

    /// Read the persisted archive state metadata for `profile_id` (without reading baseline bytes).
    pub fn load_profile_state(&self, profile_id: &str) -> Option<ProfileArchiveStateDto> {
        match self.load_profile_state_checked(profile_id) {
            Ok(st) => st,
            Err(err) => {
                eprintln!("[anvil-viz] failed loading archive state index: {err}");
                None
            }
        }
    }

    /// Load the persisted archive watermark AND compact baseline events for `profile_id`.
    pub fn load_profile_checkpoint(
        &self,
        profile_id: &str,
    ) -> Option<(ProfileArchiveStateDto, Vec<VizEvent>)> {
        let _g = self.state_lock.lock().unwrap_or_else(|e| e.into_inner());
        let state = self
            .read_state_index_locked()
            .ok()?
            .profiles
            .get(profile_id)
            .cloned()?;
        let seq_path = self.sequence_baseline_path_for_profile(
            profile_id,
            state.state_epoch,
            state.cutoff_seq,
        );
        let primary = self.baseline_path_for_profile(profile_id);
        let legacy = self.legacy_baseline_path_for_profile(profile_id);
        let path = if seq_path.is_file() {
            seq_path
        } else if primary.is_file() {
            primary
        } else if legacy.is_file() {
            legacy
        } else {
            return None;
        };
        let compressed = fs::read(&path).ok()?;
        let raw = gunzip_bytes(&compressed).ok()?;
        let baseline = serde_json::from_slice::<StoredProfileBaseline>(&raw).ok()?;
        if baseline.profile_id != profile_id
            || baseline.state_epoch != state.state_epoch
            || baseline.cutoff_seq != state.cutoff_seq
        {
            return None;
        }
        Some((state, baseline.events))
    }

    /// Atomically persist both the sequence-keyed compact baseline events and the profile watermark
    /// state (`M9`): writes `<encoded>.e<epoch>.s<cutoff_seq>.json.gz` BEFORE updating `state.json`
    /// so a crash between writes never overwrites the previously active baseline file.
    pub fn save_profile_checkpoint(
        &self,
        state: &ProfileArchiveStateDto,
        baseline_events: &[VizEvent],
    ) -> Result<(), String> {
        let _g = self
            .state_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let mut idx = self.read_state_index_locked()?;
        let seq_path = self.sequence_baseline_path_for_profile(
            &state.profile_id,
            state.state_epoch,
            state.cutoff_seq,
        );
        atomic_write_bytes(&seq_path, &gz)?;
        idx.profiles.insert(state.profile_id.clone(), state.clone());
        self.write_state_index_locked(&idx)?;
        // Prune superseded baseline files for this profile strictly AFTER `state.json` commits.
        self.cleanup_old_baselines_for_profile_locked(&state.profile_id, Some(&seq_path));
        Ok(())
    }

    fn cleanup_old_baselines_for_profile_locked(
        &self,
        profile_id: &str,
        keep_path: Option<&Path>,
    ) {
        let baselines_dir = self.dir.join("baselines");
        let encoded = encode_profile_filename(profile_id);
        let prefix = format!("{encoded}.e");
        let primary = self.baseline_path_for_profile(profile_id);
        let legacy = self.legacy_baseline_path_for_profile(profile_id);
        if let Ok(entries) = fs::read_dir(&baselines_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if keep_path.is_some_and(|k| k == p) {
                    continue;
                }
                let fname = entry.file_name();
                let name = fname.to_string_lossy();
                if (name.starts_with(&prefix) && name.ends_with(".json.gz"))
                    || p == primary
                    || p == legacy
                {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    /// Clear the active archive watermark and compact baseline for `profile_id` (leaving saved
    /// archive bundles intact on disk for replay/download).
    pub fn clear_profile_checkpoint(&self, profile_id: &str) -> Result<bool, String> {
        let _g = self
            .state_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut idx = self.read_state_index_locked()?;
        let existed = idx.profiles.remove(profile_id).is_some();
        if existed {
            self.write_state_index_locked(&idx)?;
        }
        let baselines_dir = self.dir.join("baselines");
        let encoded = encode_profile_filename(profile_id);
        let prefix = format!("{encoded}.e");
        let mut b_existed = false;
        if let Ok(entries) = fs::read_dir(&baselines_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = entry.file_name();
                let name = fname.to_string_lossy();
                if (name.starts_with(&prefix) && name.ends_with(".json.gz"))
                    || p == self.baseline_path_for_profile(profile_id)
                    || p == self.legacy_baseline_path_for_profile(profile_id)
                {
                    b_existed = true;
                    let _ = fs::remove_file(&p);
                }
            }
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

    #[test]
    fn phase3_m5_m7_corrupt_state_quarantine_lossless_profile_filenames_and_retention_cap() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-viz-archives-p3-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = EventArchiveStore::new(dir.clone()).with_max_retained(2);

        // 1. Lossless profile baseline filenames: profiles that sanitize identically MUST NOT collide!
        let st_a = ProfileArchiveStateDto {
            profile_id: "team/alpha".into(),
            state_epoch: 1,
            cutoff_seq: 10,
            total_archived_events: 10,
            archive_count: 1,
            baseline_event_count: 1,
            last_archived_at_unix_ms: 1000,
            last_archive_id: Some("arch-a".into()),
        };
        let st_b = ProfileArchiveStateDto {
            profile_id: "team-alpha".into(),
            state_epoch: 1,
            cutoff_seq: 20,
            total_archived_events: 20,
            archive_count: 1,
            baseline_event_count: 1,
            last_archived_at_unix_ms: 2000,
            last_archive_id: Some("arch-b".into()),
        };
        let ev_a = vec![VizEvent::ProjectUpserted {
            project_id: "proj-a".into(),
            name: "A".into(),
            summary: "A".into(),
            default_agent: "codex".into(),
        }];
        let ev_b = vec![VizEvent::ProjectUpserted {
            project_id: "proj-b".into(),
            name: "B".into(),
            summary: "B".into(),
            default_agent: "codex".into(),
        }];
        store.save_profile_checkpoint(&st_a, &ev_a).unwrap();
        store.save_profile_checkpoint(&st_b, &ev_b).unwrap();
        let (la, ba) = store.load_profile_checkpoint("team/alpha").unwrap();
        let (lb, bb) = store.load_profile_checkpoint("team-alpha").unwrap();
        assert_eq!(la.cutoff_seq, 10);
        assert_eq!(lb.cutoff_seq, 20);
        assert_eq!(ba.len(), 1);
        assert_eq!(bb.len(), 1);

        // 2. Archive retention cap prunes oldest archives beyond max_retained=2 while protecting active last_archive_id.
        for i in 1..=4u64 {
            let mut rec = sample_recording(&format!("arch-cap-{i}"), 5);
            rec.recorded_at_unix_ms = 10_000 + i * 100;
            store
                .save_archive(&rec, ArchiveBuildMeta::default())
                .unwrap();
        }
        let listed = store.list_archives().unwrap();
        assert_eq!(listed.len(), 2, "M7: EventArchiveStore must enforce retention cap");
        assert_eq!(listed[0].id, "arch-cap-4");
        assert_eq!(listed[1].id, "arch-cap-3");

        // 2b. M9: Saving an updated checkpoint writes a sequence-keyed baseline file before
        //     updating `state.json` and cleans up the superseded baseline afterward.
        let mut st_a2 = st_a.clone();
        st_a2.cutoff_seq = 30;
        st_a2.total_archived_events = 30;
        store.save_profile_checkpoint(&st_a2, &ev_a).unwrap();
        let (la2, ba2) = store.load_profile_checkpoint("team/alpha").unwrap();
        assert_eq!(la2.cutoff_seq, 30);
        assert_eq!(ba2.len(), 1);
        let baselines: Vec<String> = fs::read_dir(dir.join("baselines"))
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert!(
            baselines.iter().any(|n| n.ends_with(".e1.s30.json.gz")),
            "M9: expected sequence-keyed baseline .e1.s30.json.gz, got {baselines:?}"
        );
        assert!(
            !baselines.iter().any(|n| n.ends_with(".e1.s10.json.gz")),
            "M9: superseded baseline .e1.s10.json.gz should be cleaned after state.json commit: {baselines:?}"
        );

        // 3. Corrupt archives/state.json MUST be quarantined by copy + corrupt-lock and fail closed
        //    repeatedly without wiping watermarks! (Phase D H1)
        let state_path = dir.join("state.json");
        fs::write(&state_path, b"{corrupt-archive-state").unwrap();
        let err = store.load_profile_state_checked("team/alpha").unwrap_err();
        assert!(
            err.contains("quarantined"),
            "H1/M5: corrupt state.json must quarantine and fail closed, got: {err}"
        );
        assert!(
            state_path.exists(),
            "H1: corrupt state.json must stay in place after quarantine copy"
        );
        assert!(
            dir.join("state.json.corrupt-lock").exists(),
            "H1: state.json.corrupt-lock sentinel must be written"
        );
        let quarantined: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("state.json.corrupt."))
            .collect();
        assert_eq!(quarantined.len(), 1);

        // Subsequent request MUST STILL fail closed (never bootstrap empty state!).
        let err2 = store.load_profile_state_checked("team/alpha").unwrap_err();
        assert!(
            err2.contains("corrupt-lock"),
            "H1: subsequent load after corrupt quarantine must still fail closed, got: {err2}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
