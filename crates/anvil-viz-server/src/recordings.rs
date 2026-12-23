//! Durable on-disk storage for saved Anvil Iso Studio run recordings (`recordings/*.json`),
//! supporting listing, loading/replaying in the UI surface, and permanent deletion of old runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anvil_categorizer::LlmProviderStatus;
use anvil_iso::{
    BurstFlushReason, DaemonPeerViz, DaemonTopologyViz, FileDiffPreviewViz, FsTreeEntryViz,
    OutboundItemViz, VizEvent,
};
use anvil_projects::GlobalProjectContext;
use serde::{Deserialize, Serialize};

use crate::bridge::{BurstConfigDto, RecordedSimulationDto};

/// Compact metadata summary returned by `GET /api/recordings` without streaming full event logs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedRecordingMetaDto {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub recorded_at_unix_ms: u64,
    pub duration_ms: u64,
    pub event_count: usize,
    pub size_bytes: u64,
    pub model: String,
    pub has_remote_worker: bool,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    #[serde(default)]
    pub total_cached_input_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// Resolve the default persistent directory for saved Studio recordings.
pub fn default_recordings_dir(data_dir: Option<&Path>) -> PathBuf {
    if let Ok(explicit) = std::env::var("ANVIL_VIZ_RECORDINGS_DIR")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit.trim());
    }
    if let Some(dir) = data_dir {
        return dir.join("recordings");
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg.trim())
            .join("anvil-viz")
            .join("recordings");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".local/share/anvil-viz/recordings");
    }
    std::env::temp_dir().join("anvil-viz-recordings")
}

/// Sanitize an arbitrary string into a filesystem-safe recording ID (`[a-z0-9_-]`, max 72 chars).
pub fn sanitize_recording_id(raw: &str) -> String {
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
        if out.len() >= 72 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("rec-{}", unix_now_ms())
    } else {
        trimmed
    }
}

/// Validate a caller-supplied recording ID strictly (no path separators, `..`, or empty strings).
pub fn validate_recording_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return Err("invalid recording id length".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "recording id '{trimmed}' contains disallowed characters"
        ));
    }
    Ok(trimmed.to_string())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn recording_has_remote_worker(rec: &RecordedSimulationDto) -> bool {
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

fn meta_from_recording(rec: &RecordedSimulationDto, size_bytes: u64) -> SavedRecordingMetaDto {
    let run_tokens = anvil_iso::compute_run_tokens_from_events(&rec.events);
    SavedRecordingMetaDto {
        id: rec.id.clone(),
        name: rec.name.clone(),
        description: rec.description.clone(),
        source: if rec.source.trim().is_empty() {
            "saved".to_string()
        } else {
            rec.source.clone()
        },
        tags: rec.tags.clone(),
        recorded_at_unix_ms: rec.recorded_at_unix_ms,
        duration_ms: rec.duration_ms,
        event_count: rec.event_count,
        size_bytes,
        model: rec.llm_status.model.clone(),
        has_remote_worker: recording_has_remote_worker(rec),
        total_input_tokens: run_tokens.total.input_tokens,
        total_output_tokens: run_tokens.total.output_tokens,
        total_cached_input_tokens: run_tokens.total.cached_input_tokens,
        total_tokens: run_tokens.total.total_tokens,
    }
}

/// Default maximum number of saved Studio recordings retained on disk (`M7`).
pub const DEFAULT_MAX_RECORDINGS: usize = 100;

fn configured_max_recordings() -> usize {
    std::env::var("ANVIL_VIZ_MAX_RECORDINGS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_RECORDINGS)
}

/// Persistent file-backed recording library (`<dir>/<id>.json` + `<dir>/<id>.meta.json`).
#[derive(Debug, Clone)]
pub struct RecordingStore {
    dir: PathBuf,
    max_retained: usize,
    /// M9: Serialize mutating recording writes/prunes/deletes so concurrent saves never interleave.
    op_lock: std::sync::Arc<std::sync::Mutex<()>>,
}

impl RecordingStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_retained: configured_max_recordings(),
            op_lock: std::sync::Arc::new(std::sync::Mutex::new(())),
        }
    }

    pub fn with_max_retained(mut self, max_retained: usize) -> Self {
        self.max_retained = max_retained.max(1);
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, valid_id: &str) -> PathBuf {
        self.dir.join(format!("{valid_id}.json"))
    }

    fn meta_path_for(&self, valid_id: &str) -> PathBuf {
        self.dir.join(format!("{valid_id}.meta.json"))
    }

    /// List all saved recordings on disk sorted newest-first using fast `.meta.json` sidecars
    /// (lazily backfilling sidecars for legacy `.json` recordings without parsing full logs every time).
    pub fn list(&self) -> Result<Vec<SavedRecordingMetaDto>, String> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&self.dir)
            .map_err(|e| format!("failed reading recordings dir {}: {e}", self.dir.display()))?;
        let mut by_id: std::collections::BTreeMap<String, SavedRecordingMetaDto> =
            std::collections::BTreeMap::new();
        let mut payload_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname.starts_with('.') {
                continue;
            }
            if let Some(id) = fname.strip_suffix(".meta.json") {
                if let Ok(raw) = fs::read_to_string(&path)
                    && let Ok(meta) = serde_json::from_str::<SavedRecordingMetaDto>(&raw)
                {
                    by_id.insert(id.to_string(), meta);
                }
            } else if let Some(id) = fname.strip_suffix(".json") {
                payload_ids.insert(id.to_string());
            }
        }

        // Drop orphaned sidecars whose payload `.json` was manually removed, and backfill missing sidecars.
        by_id.retain(|id, _| payload_ids.contains(id));
        for id in payload_ids {
            if by_id.contains_key(&id) {
                continue;
            }
            let path = self.path_for(&id);
            let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(rec) = serde_json::from_str::<RecordedSimulationDto>(&raw) else {
                continue;
            };
            let meta = meta_from_recording(&rec, size_bytes);
            if let Ok(meta_bytes) = serde_json::to_vec_pretty(&meta) {
                let _ = anvil_protocol::atomic_write_file(&self.meta_path_for(&id), &meta_bytes);
            }
            by_id.insert(id, meta);
        }

        let mut out: Vec<SavedRecordingMetaDto> = by_id.into_values().collect();
        out.sort_by(|a, b| {
            b.recorded_at_unix_ms
                .cmp(&a.recorded_at_unix_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    /// Load one full saved recording by ID.
    pub fn load(&self, raw_id: &str) -> Result<RecordedSimulationDto, String> {
        let id = validate_recording_id(raw_id)?;
        let path = self.path_for(&id);
        if !path.is_file() {
            return Err(format!("recording '{id}' not found"));
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed reading recording '{id}': {e}"))?;
        serde_json::from_str::<RecordedSimulationDto>(&raw)
            .map_err(|e| format!("corrupt recording '{id}': {e}"))
    }

    /// Save (or overwrite) a recording and its `.meta.json` sidecar atomically on disk, then
    /// enforce the configured retention cap (`M6`, `M7`, `M9`).
    pub fn save(&self, rec: &RecordedSimulationDto) -> Result<SavedRecordingMetaDto, String> {
        let id = validate_recording_id(&rec.id)?;
        let payload = serde_json::to_vec_pretty(rec)
            .map_err(|e| format!("failed serializing recording '{id}': {e}"))?;
        let size_bytes = payload.len() as u64;
        let meta = meta_from_recording(rec, size_bytes);
        let meta_bytes = serde_json::to_vec_pretty(&meta)
            .map_err(|e| format!("failed serializing recording metadata '{id}': {e}"))?;
        let _g = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        anvil_protocol::atomic_write_file(&self.path_for(&id), &payload)
            .map_err(|e| format!("failed saving recording '{id}': {e}"))?;
        anvil_protocol::atomic_write_file(&self.meta_path_for(&id), &meta_bytes)
            .map_err(|e| format!("failed saving recording metadata '{id}': {e}"))?;
        let _ = self.prune_excess_locked(self.max_retained);
        Ok(meta)
    }

    /// Retain at most `max_keep` newest recordings, pruning older `.json` + `.meta.json` pairs (`M7`/`M9`).
    pub fn prune_excess(&self, max_keep: usize) -> Result<usize, String> {
        let _g = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_excess_locked(max_keep)
    }

    fn prune_excess_locked(&self, max_keep: usize) -> Result<usize, String> {
        let listed = self.list()?;
        if listed.len() <= max_keep {
            return Ok(0);
        }
        let mut removed = 0usize;
        for victim in listed.into_iter().skip(max_keep) {
            if self.delete_permanently_locked(&victim.id).unwrap_or(false) {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Permanently delete a saved recording file and its sidecar from disk (cannot be undone).
    pub fn delete_permanently(&self, raw_id: &str) -> Result<bool, String> {
        let _g = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.delete_permanently_locked(raw_id)
    }

    fn delete_permanently_locked(&self, raw_id: &str) -> Result<bool, String> {
        let id = validate_recording_id(raw_id)?;
        let path = self.path_for(&id);
        let meta_path = self.meta_path_for(&id);
        let mut deleted = false;
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("failed deleting recording '{id}': {e}"))?;
            deleted = true;
        }
        if meta_path.exists() {
            let _ = fs::remove_file(&meta_path);
            deleted = true;
        }
        Ok(deleted)
    }
}

/// Build an inspectable, step-by-step architectural walkthrough recording of how Anvil's Leader
/// (`ubuntu-wsl`) coordinates a **Remote Machine Worker (`archlinux-wsl`)** side-by-side with a
/// local project (`anvil-core`), including peer ingress, Mesh RPC dispatch, remote tool streaming,
/// Stage 2 read-only diff verification, Outbound Bus fan-out, and `HOST OFFLINE` isolation & recovery.
pub fn build_remote_machine_worker_walkthrough_recording() -> RecordedSimulationDto {
    let now_ms = unix_now_ms();
    let remote_worker = "archlinux-wsl".to_string();
    let remote_node_id = "node-archlinux-wsl".to_string();
    let leader_node_id = "node-ubuntu-leader".to_string();
    let ws_remote = "/srv/repos/edge-telemetry".to_string();
    let ws_local = "/srv/repos/anvil-agents".to_string();

    let mut events: Vec<VizEvent> = Vec::new();
    let mut offsets_ms: Vec<u64> = Vec::new();
    let mut t: u64 = 0;
    let mut push = |delta_ms: u64, ev: VizEvent| {
        t += delta_ms;
        events.push(ev);
        offsets_ms.push(t);
    };

    // 1. Register local project (`anvil-core` @ local) AND remote machine worker project (`edge-telemetry` @ archlinux-wsl)
    push(
        0,
        VizEvent::ProjectUpserted {
            project_id: "anvil-core".into(),
            name: "Anvil Core (Local)".into(),
            summary: "Local leader checkout on ubuntu-wsl running Codex".into(),
            default_agent: "codex".into(),
        },
    );
    push(
        250,
        VizEvent::ProjectPropertiesUpdated {
            project_id: "anvil-core".into(),
            git_repo_state: "acquired".into(),
            worker_id: "local".into(),
            workspace_path: Some(ws_local.clone()),
            verified_git: true,
            preferred_harness: "codex".into(),
            preferred_model: "gpt-6.3-astra".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        },
    );
    push(
        350,
        VizEvent::ProjectUpserted {
            project_id: "edge-telemetry".into(),
            name: "Edge Telemetry (Remote Arch)".into(),
            summary: "Linux collector service living on remote machine worker archlinux-wsl".into(),
            default_agent: "agy".into(),
        },
    );
    push(
        300,
        VizEvent::ProjectPropertiesUpdated {
            project_id: "edge-telemetry".into(),
            git_repo_state: "acquired".into(),
            worker_id: remote_worker.clone(),
            workspace_path: Some(ws_remote.clone()),
            verified_git: true,
            preferred_harness: "agy".into(),
            preferred_model: "gemini-4-neon-high".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        },
    );
    push(
        300,
        VizEvent::WorkspaceTreeSnapshot {
            project_id: "edge-telemetry".into(),
            worker_id: Some(remote_worker.clone()),
            workspace_path: ws_remote.clone(),
            entries: vec![
                FsTreeEntryViz { path: "Cargo.toml".into(), is_dir: false, status: "clean".into(), added_lines: 0, removed_lines: 0 },
                FsTreeEntryViz { path: "src".into(), is_dir: true, status: "clean".into(), added_lines: 0, removed_lines: 0 },
                FsTreeEntryViz { path: "src/main.rs".into(), is_dir: false, status: "clean".into(), added_lines: 0, removed_lines: 0 },
                FsTreeEntryViz { path: "src/metrics.rs".into(), is_dir: false, status: "clean".into(), added_lines: 0, removed_lines: 0 },
                FsTreeEntryViz { path: "tests".into(), is_dir: true, status: "clean".into(), added_lines: 0, removed_lines: 0 },
                FsTreeEntryViz { path: "tests/health.rs".into(), is_dir: false, status: "clean".into(), added_lines: 0, removed_lines: 0 },
            ],
        },
    );

    // 2. Act 1: Operator sends message from Arch Linux WSL CLI -> forwarded via PEER cable to Ubuntu Leader Gate!
    push(
        900,
        VizEvent::MessageStored {
            seq: 1,
            id: "msg-arch-001".into(),
            sender: "user".into(),
            content: "On edge-telemetry (running on archlinux-wsl), add a /metrics/peer-latency histogram and run cargo test there.".into(),
            source_surface: Some("cli".into()),
            origin_node: Some(remote_node_id.clone()),
            destination: Some("local_chat".into()),
            bypasses_burst_crate: false,
            already_flushed: false,
            reply_context: None,
        },
    );
    push(
        700,
        VizEvent::BurstFlushed {
            burst_id: "b-remote-1".into(),
            burst_seq: 1,
            first_seq: 1,
            last_seq: 1,
            message_seqs: vec![1],
            flush_reason: BurstFlushReason::QuietWindow,
            coalesced_preview: "On edge-telemetry (archlinux-wsl), add /metrics/peer-latency histogram & run cargo test.".into(),
        },
    );
    push(
        500,
        VizEvent::CategorizationStarted {
            burst_id: "b-remote-1".into(),
            model: Some("gpt-6.2-sol".into()),
            message_count: 1,
            preview: "Add /metrics/peer-latency histogram on remote worker edge-telemetry".into(),
        },
    );
    push(
        900,
        VizEvent::BurstCategorized {
            burst_id: "b-remote-1".into(),
            model: "gpt-6.2-sol".into(),
            clause_count: 1,
            input_tokens: 1840,
            output_tokens: 132,
        },
    );
    push(
        550,
        VizEvent::ClauseRouted {
            burst_id: "b-remote-1".into(),
            clause_index: 0,
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            work_id: Some("wi-1".into()),
            priority: 1,
            intent: "enqueue_work".into(),
            title: "Add /metrics/peer-latency histogram on archlinux-wsl".into(),
            directive: "Implement /metrics/peer-latency histogram in src/metrics.rs and verify with cargo test on remote worker archlinux-wsl.".into(),
            reasoning: "Matches project edge-telemetry whose bound workspace lives on remote worker archlinux-wsl.".into(),
            action_summary: "Routed to edge-telemetry (Leader PM coordinates; remote archlinux-wsl runs builder)".into(),
        },
    );

    // 3. Act 2: Project Manager AI on Ubuntu Leader claims StackLease & dispatches across MESH RPC to archlinux-wsl!
    push(
        500,
        VizEvent::WorkQueued {
            project_id: "edge-telemetry".into(),
            work_id: "wi-1".into(),
            title: "Add /metrics/peer-latency histogram".into(),
            priority: 1,
            agent_name: "agy".into(),
        },
    );
    push(
        450,
        VizEvent::ResponderStarted {
            call_id: "pm-call-1".into(),
            burst_id: "b-remote-1".into(),
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            model: Some("gpt-6.2-sol".into()),
            uses_global_context: true,
            input_preview: "Queue wi-1, claim StackLease, and dispatch to remote worker archlinux-wsl (agy)".into(),
            context_preview: "Leader PM runs on ubuntu-wsl; workspace bound to archlinux-wsl:/srv/repos/edge-telemetry".into(),
        },
    );
    push(
        450,
        VizEvent::ProjectToolCallStarted {
            call_id: "pm-call-1".into(),
            tool_call_id: "tc-lease-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "broker_lease".into(),
            arguments_summary: "action=claim work_ids=[wi-1] worker=archlinux-wsl".into(),
        },
    );
    push(
        400,
        VizEvent::LeaseUpdated {
            project_id: "edge-telemetry".into(),
            lease_id: "lease-remote-1".into(),
            harness: "agy".into(),
            worker_id: "archlinux-wsl".into(),
            thread_id: "agy-edge-telemetry".into(),
            stack_revision: 1,
            claimed_work_ids: vec!["wi-1".into()],
            state: "active".into(),
            negotiation_round: 0,
            role: Some("telemetry".into()),
            owned_paths: vec!["src/metrics.rs".into()],
            worktree_path: None,
            access: "read_write".into(),
            skills: Vec::new(),
            context_policy: "project_only".into(),
            note: Some("Leader (ubuntu-wsl) brokered StackLease for remote builder on archlinux-wsl".into()),
        },
    );
    push(
        350,
        VizEvent::ProjectToolCallCompleted {
            call_id: "pm-call-1".into(),
            tool_call_id: "tc-lease-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "broker_lease".into(),
            success: true,
            result_summary: "Claimed lease-remote-1 (r1) over wi-1".into(),
        },
    );
    push(
        400,
        VizEvent::WorkActivated {
            project_id: "edge-telemetry".into(),
            work_id: "wi-1".into(),
            title: "Add /metrics/peer-latency histogram".into(),
            agent_name: "agy".into(),
        },
    );
    push(
        450,
        VizEvent::ProjectToolCallStarted {
            call_id: "pm-call-1".into(),
            tool_call_id: "tc-dispatch-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "dispatch_to_builder".into(),
            arguments_summary: "mode=prompt target=archlinux-wsl:agy (syncs stack-contract.md over Mesh RPC)".into(),
        },
    );
    push(
        500,
        VizEvent::FeederDispatched {
            project_id: "edge-telemetry".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            model: "gemini-4-neon-high".into(),
            requested_model: Some("gemini-4-neon-high".into()),
            mode: "prompt".into(),
            work_ids: vec!["wi-1".into()],
            prompt_preview: "Implement /metrics/peer-latency histogram in src/metrics.rs and run cargo test.".into(),
            disposition: "started".into(),
        },
    );
    push(
        350,
        VizEvent::ProjectToolCallCompleted {
            call_id: "pm-call-1".into(),
            tool_call_id: "tc-dispatch-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "dispatch_to_builder".into(),
            success: true,
            result_summary: "Dispatched turn across Mesh RPC to agy @ archlinux-wsl".into(),
        },
    );
    push(
        350,
        VizEvent::ResponderCompleted {
            call_id: "pm-call-1".into(),
            burst_id: "b-remote-1".into(),
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 1420,
            output_tokens: 168,
            output_preview: "Claimed lease-remote-1 and dispatched wi-1 over mesh to agy on archlinux-wsl.".into(),
        },
    );

    // 4. Remote Machine Worker (`archlinux-wsl`) executes builder tools locally on Arch & streams events back to Leader!
    push(
        600,
        VizEvent::BuilderThreadUpdated {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            model: "gemini-4-neon-high".into(),
            requested_model: Some("gemini-4-neon-high".into()),
            effective_access: Some("read_write".into()),
            effective_sandbox: None,
            ownership: "managed".into(),
            status: "busy".into(),
            active_tool: Some("read".into()),
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: "Running on archlinux-wsl: inspecting src/metrics.rs".into(),
        },
    );
    push(
        550,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-1".into(),
            tool_name: "read".into(),
            phase: "start".into(),
            is_error: false,
            summary: "src/metrics.rs (on archlinux-wsl)".into(),
        },
    );
    push(
        500,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-1".into(),
            tool_name: "read".into(),
            phase: "end".into(),
            is_error: false,
            summary: "read 94 lines of src/metrics.rs".into(),
        },
    );
    push(
        550,
        VizEvent::BuilderThreadUpdated {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            model: "gemini-4-neon-high".into(),
            requested_model: Some("gemini-4-neon-high".into()),
            effective_access: Some("read_write".into()),
            effective_sandbox: None,
            ownership: "managed".into(),
            status: "busy".into(),
            active_tool: Some("edit".into()),
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: "Editing src/metrics.rs on archlinux-wsl to add /metrics/peer-latency".into(),
        },
    );
    push(
        500,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-2".into(),
            tool_name: "edit".into(),
            phase: "start".into(),
            is_error: false,
            summary: "src/metrics.rs".into(),
        },
    );
    push(
        650,
        VizEvent::WorkspaceFileEdited {
            project_id: "edge-telemetry".into(),
            worker_id: Some(remote_worker.clone()),
            harness: "agy".into(),
            tool_name: "edit".into(),
            paths: vec!["src/metrics.rs".into()],
            statuses: vec!["modified".into()],
            added_lines: 18,
            removed_lines: 2,
            diff_previews: vec![FileDiffPreviewViz {
                path: "src/metrics.rs".into(),
                status: "modified".into(),
                added_lines: 18,
                removed_lines: 2,
                unified_diff: "@@ -42,4 +42,20 @@\n pub fn routes() -> Router {\n-    Router::new().route(\"/metrics\", get(render_metrics))\n+    Router::new()\n+        .route(\"/metrics\", get(render_metrics))\n+        .route(\"/metrics/peer-latency\", get(render_peer_latency_histogram))\n }\n+\n+pub async fn render_peer_latency_histogram() -> String {\n+    format_buckets_ms(&PEER_RTT_HISTOGRAM)\n+}".into(),
            }],
        },
    );
    push(
        450,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-2".into(),
            tool_name: "edit".into(),
            phase: "end".into(),
            is_error: false,
            summary: "updated src/metrics.rs (+18/-2)".into(),
        },
    );
    push(
        550,
        VizEvent::BuilderThreadUpdated {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            model: "gemini-4-neon-high".into(),
            requested_model: Some("gemini-4-neon-high".into()),
            effective_access: Some("read_write".into()),
            effective_sandbox: None,
            ownership: "managed".into(),
            status: "busy".into(),
            active_tool: Some("bash".into()),
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: "Running `cargo test` inside archlinux-wsl:/srv/repos/edge-telemetry".into(),
        },
    );
    push(
        550,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-3".into(),
            tool_name: "bash".into(),
            phase: "start".into(),
            is_error: false,
            summary: "cargo test --quiet (archlinux-wsl)".into(),
        },
    );
    push(
        700,
        VizEvent::BuilderToolActivity {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            tool_call_id: "agy-step-3".into(),
            tool_name: "bash".into(),
            phase: "end".into(),
            is_error: false,
            summary: "12 passed; 0 failed".into(),
        },
    );

    // 5. Act 3: Remote Builder settles -> sends checkpoint back across Mesh RPC -> Leader PM inspects diff & publishes update!
    push(
        550,
        VizEvent::BuilderThreadUpdated {
            project_id: "edge-telemetry".into(),
            thread_id: "agy-arch-conv-77".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            model: "gemini-4-neon-high".into(),
            requested_model: Some("gemini-4-neon-high".into()),
            effective_access: Some("read_write".into()),
            effective_sandbox: None,
            ownership: "managed".into(),
            status: "idle".into(),
            active_tool: None,
            active_turn_id: None,
            backoff_reason: None,
            backoff_attempt: None,
            backoff_max_attempts: None,
            backoff_next_retry_at: None,
            paired_state: None,
            rolling_summary: "Settled on archlinux-wsl: added /metrics/peer-latency histogram; cargo test 12/12 passed.".into(),
        },
    );
    push(
        500,
        VizEvent::BuilderCheckpointReceived {
            project_id: "edge-telemetry".into(),
            worker_id: remote_worker.clone(),
            harness: "agy".into(),
            reason: "agent_settled".into(),
            delta_preview: "Added /metrics/peer-latency histogram in src/metrics.rs; cargo test passed (12/12) on archlinux-wsl.".into(),
        },
    );
    push(
        500,
        VizEvent::ResponderStarted {
            call_id: "pm-call-2".into(),
            burst_id: "b-remote-1".into(),
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            model: Some("gpt-6.2-sol".into()),
            uses_global_context: false,
            input_preview: "Verify remote git diff on archlinux-wsl, complete wi-1, release lease".into(),
            context_preview: "Checkpoint received from remote worker archlinux-wsl".into(),
        },
    );
    push(
        450,
        VizEvent::ProjectToolCallStarted {
            call_id: "pm-call-2".into(),
            tool_call_id: "tc-diff-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "inspect_workspace_diff".into(),
            arguments_summary: "worker=archlinux-wsl path=/srv/repos/edge-telemetry (read-only Stage 2)".into(),
        },
    );
    push(
        500,
        VizEvent::ProjectToolCallCompleted {
            call_id: "pm-call-2".into(),
            tool_call_id: "tc-diff-1".into(),
            burst_id: "b-remote-1".into(),
            project_id: "edge-telemetry".into(),
            tool_name: "inspect_workspace_diff".into(),
            success: true,
            result_summary: "1 modified file (src/metrics.rs +18/-2), clean tests".into(),
        },
    );
    push(
        400,
        VizEvent::WorkCompleted {
            project_id: "edge-telemetry".into(),
            work_id: "wi-1".into(),
            title: "Add /metrics/peer-latency histogram".into(),
            result_summary: "Verified on remote worker archlinux-wsl (src/metrics.rs +18/-2, 12/12 tests passed).".into(),
        },
    );
    push(
        350,
        VizEvent::LeaseUpdated {
            project_id: "edge-telemetry".into(),
            lease_id: "lease-remote-1".into(),
            harness: "agy".into(),
            worker_id: "archlinux-wsl".into(),
            thread_id: "agy-edge-telemetry".into(),
            stack_revision: 2,
            claimed_work_ids: vec![],
            state: "settled".into(),
            negotiation_round: 0,
            role: Some("telemetry".into()),
            owned_paths: vec!["src/metrics.rs".into()],
            worktree_path: None,
            access: "read_write".into(),
            skills: Vec::new(),
            context_policy: "project_only".into(),
            note: Some("Verified remote workspace diff and closed StackLease".into()),
        },
    );
    push(
        350,
        VizEvent::ResponderCompleted {
            call_id: "pm-call-2".into(),
            burst_id: "b-remote-1".into(),
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 980,
            output_tokens: 84,
            output_preview: "Marked wi-1 completed after verifying remote diff on archlinux-wsl.".into(),
        },
    );

    let out_item = OutboundItemViz {
        id: "out-remote-1".into(),
        source_component: "project:edge-telemetry".into(),
        lane: "project".into(),
        project_id: Some("edge-telemetry".into()),
        burst_id: Some("b-remote-1".into()),
        work_id: Some("wi-1".into()),
        kind: "result".into(),
        title: Some("edge-telemetry (archlinux-wsl) · wi-1 complete".into()),
        content: "Added `/metrics/peer-latency` in `src/metrics.rs` (+18/-2) on remote worker `archlinux-wsl` via `agy` (`gemini-4-neon-high`); `cargo test` passed (12/12).".into(),
        requires_reply: false,
    };
    push(
        400,
        VizEvent::OutboundQueued {
            item: out_item.clone(),
            pending_count: 1,
            quiet_window_ms: 1200,
            max_window_ms: 4000,
        },
    );
    push(
        600,
        VizEvent::OutboundDelivered {
            batch_id: "batch-remote-1".into(),
            mode: "validated_fast_path".into(),
            items: vec![out_item],
            composed: false,
            fallback_used: false,
            fallback_error: None,
            model: Some("gpt-6.2-sol".into()),
            input_tokens: 0,
            output_tokens: 0,
            message_id: "msg-out-002".into(),
            seq: 2,
            lane: "project".into(),
            project_id: Some("edge-telemetry".into()),
            burst_id: Some("b-remote-1".into()),
            content: "Completed `wi-1` on remote worker `archlinux-wsl` (`agy · gemini-4-neon-high`): added `/metrics/peer-latency` histogram in `src/metrics.rs` (+18/-2) and verified `cargo test` (12/12 passing).".into(),
            widgets: vec![],
            telemetry: None,
            destination: Some("local_chat".into()),
        },
    );

    // 6. Act 4: Show host-aware resilience — archlinux-wsl goes HOST OFFLINE while local anvil-core stays healthy, then reconnects!
    push(
        1100,
        VizEvent::ProjectPropertiesUpdated {
            project_id: "edge-telemetry".into(),
            git_repo_state: "host_offline".into(),
            worker_id: remote_worker.clone(),
            workspace_path: Some(ws_remote.clone()),
            verified_git: true,
            preferred_harness: "agy".into(),
            preferred_model: "gemini-4-neon-high".into(),
            builder_paused: true,
            desired_worktree_limit: 3,
        },
    );
    push(
        1200,
        VizEvent::ProjectPropertiesUpdated {
            project_id: "edge-telemetry".into(),
            git_repo_state: "acquired".into(),
            worker_id: remote_worker,
            workspace_path: Some(ws_remote),
            verified_git: true,
            preferred_harness: "agy".into(),
            preferred_model: "gemini-4-neon-high".into(),
            builder_paused: false,
            desired_worktree_limit: 3,
        },
    );

    let event_count = events.len();
    let duration_ms = offsets_ms.last().copied().unwrap_or(0);

    RecordedSimulationDto {
        id: "remote-worker-ubuntu-arch-walkthrough".to_string(),
        name: "Remote Machine Worker · Ubuntu Leader ⇄ Arch Linux WSL Builder".to_string(),
        description: "Architectural walkthrough comparing a local worker (anvil-core @ ubuntu-wsl) side-by-side with a Remote Machine Worker (edge-telemetry @ archlinux-wsl): peer ingress at Leader Gate, Leader PM StackLease + Mesh RPC dispatch to remote agy builder, live remote tool & diff streaming, Stage 2 diff verification, Outbound Bus fan-out, and HOST OFFLINE isolation + recovery.".to_string(),
        source: "walkthrough".to_string(),
        tags: vec![
            "remote-worker".into(),
            "archlinux-wsl".into(),
            "agy".into(),
            "mesh".into(),
        ],
        recorded_at_unix_ms: now_ms,
        duration_ms,
        event_count,
        llm_status: LlmProviderStatus {
            configured: true,
            provider: "codex-oauth-responses".into(),
            model: "gpt-6.2-sol".into(),
            auth_source: "anvil-agentd:node-ubuntu-leader".into(),
            fallback_tiers: Vec::new(),
            error: None,
        },
        burst_config: BurstConfigDto::default(),
        global_context_prompt: String::new(),
        global_context: GlobalProjectContext::default(),
        daemon_topology: Some(DaemonTopologyViz {
            attached: true,
            role: "leader".into(),
            term: 3,
            node_id: leader_node_id,
            node_label: "ubuntu-wsl".into(),
            mesh_provider: "netbird".into(),
            self_os: "linux".into(),
            self_environment: "wsl".into(),
            self_capabilities: vec!["linux".into(), "wsl".into(), "ubuntu".into()],
            self_harnesses: vec!["codex".into(), "claude".into(), "pi".into()],
            self_cpu_pct: Some(22),
            self_mem_pct: Some(46),
            self_disk_pct: Some(38),
            self_active_builders: 1,
            self_active_builders_known: Some(true),
            self_waiting_agents: 0,
            self_pressure_level: Some("healthy".into()),
            self_availability_label: Some("Available now".into()),
            self_quota_summary: Some("Claude 88% · Codex 91%".into()),
            peers: vec![DaemonPeerViz {
                node_id: remote_node_id,
                label: "archlinux-wsl".into(),
                role: "follower".into(),
                mesh_provider: "netbird".into(),
                online: true,
                os: "linux".into(),
                environment: "wsl".into(),
                capabilities: vec!["linux".into(), "wsl".into(), "archlinux".into(), "rust".into()],
                harnesses: vec!["pi".into()],
                cpu_pct: Some(14),
                mem_pct: Some(31),
                disk_pct: Some(29),
                active_builders: 1,
                active_builders_known: Some(true),
                waiting_agents: 0,
                pressure_level: Some("healthy".into()),
                availability_label: Some("Available now".into()),
                quota_summary: Some("Pi ready".into()),
            }],
        }),
        events,
        event_offsets_ms: offsets_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_store_saves_lists_loads_permanently_deletes_and_blocks_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-viz-rec-store-{}",
            uuid::Uuid::new_v4()
        ));
        let store = RecordingStore::new(dir.clone());
        assert!(store.list().unwrap().is_empty());

        let rec = build_remote_machine_worker_walkthrough_recording();
        let meta = store.save(&rec).expect("save recording");
        assert_eq!(meta.id, rec.id);
        assert!(meta.has_remote_worker);
        assert!(meta.size_bytes > 500);
        assert_eq!(meta.event_count, rec.events.len());

        let listed = store.list().expect("list recordings");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, rec.id);

        let loaded = store.load(&rec.id).expect("load recording");
        assert_eq!(loaded.event_count, rec.events.len());
        assert!(loaded.daemon_topology.is_some());

        // Path traversal rejected strictly
        assert!(store.load("../etc/passwd").is_err());
        assert!(store.delete_permanently("../../foo").is_err());

        // Permanent deletion removes the file from disk
        assert!(store.delete_permanently(&rec.id).expect("delete"));
        assert!(!store.delete_permanently(&rec.id).expect("second delete is false"));
        assert!(store.list().unwrap().is_empty());
        assert!(store.load(&rec.id).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase3_m6_m7_recording_sidecars_and_retention_cap() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-viz-rec-cap-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store = RecordingStore::new(dir.clone()).with_max_retained(2);

        for i in 1..=4u64 {
            let mut rec = build_remote_machine_worker_walkthrough_recording();
            rec.id = format!("rec-cap-{i}");
            rec.recorded_at_unix_ms = 50_000 + i * 100;
            store.save(&rec).expect("save recording");
            assert!(
                dir.join(format!("rec-cap-{i}.meta.json")).is_file(),
                "M7: save() must write .meta.json sidecar"
            );
        }

        let listed = store.list().expect("list via sidecars");
        assert_eq!(listed.len(), 2, "M7: RecordingStore must enforce max_retained cap");
        assert_eq!(listed[0].id, "rec-cap-4");
        assert_eq!(listed[1].id, "rec-cap-3");
        assert!(!dir.join("rec-cap-1.json").exists());
        assert!(!dir.join("rec-cap-1.meta.json").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
