use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anvil_categorizer::{
    BuildingModelRegistry, BurstCategorizer, BurstPipeline, CategorizerEvent, ChatWidget,
    ClauseSubject, HarnessCategorizer, HarnessOutboundComposer, HarnessProjectDiscoverer,
    HarnessResponder, LlmProviderStatus, LocalHomeDiscoverySource, OutboundBatchConfig,
    OutboundBusEvent, OutboundChatBus, OutboundComposer, OutboundDelivery, OutboundFacts,
    OutboundItem, OutboundKind, OutboundPublisher, ProjectDiscoverer, ProjectDiscoverySource,
    ProjectFloorTrigger, ProjectStackOrganizer, ReceiptActionKind, ResponseSpeaker, RouteAction,
    StackReceiptHint, StackReceiptVerifier, build_live_openai_model, build_outbound_instant_model,
    normalize_building_model_slot,
};
use anvil_iso::{
    ArtifactGalleryItemViz, ArtifactGalleryViz, BurstFlushReason, ChatWidgetViz, FileDiffPreviewViz,
    FsTreeEntryViz, GoalDispatchNoticeViz, OutboundDeliveryTelemetryViz, OutboundItemViz,
    PmInboxItemViz, ProjectQueueReceiptViz, QuestionAnswerViz, QuestionOptionViz,
    QuestionPromptViz, QueueReceiptItemViz, StructuredQuestionViz, VizEvent, WorktreeViz,
};
use anvil_messages::{
    BurstConfig, FlushReason, HistoryStore, InMemoryHistoryStore, InboundMessage, IngressEvent,
    MessageIngress, Sender, SqliteHistoryStore,
};
use anvil_project_manager::{
    HarnessProjectOrganizer, sync_all_projects_stack_contracts,
};
use anvil_projects::{
    AgentProfile, ComposableContext, ContextPolicy, GlobalProjectContext, HarnessEventRecord,
    HarnessKind, InMemoryKnowledgeBase, InMemoryProjectStore, KnowledgeBase, LeaseState,
    LocalGitLogReader, MarkdownKb, NewHarnessEvent, NewWorkItem, Project, ProjectEvent, ProjectId,
    ProjectProperties, ProjectRegistry, ProjectStore, SqliteProjectStore, StackLease, ThreadStatus,
    TrackedThread, WorkItemId, WorkerId, WorkspaceBinding, validate_and_sanitize_profile_id,
};
use anvil_workers::{
    AvailableSkillInfo, CanonicalThreadEvent, HarnessCapabilities, ThreadSnapshot, WorkerRegistry,
    WorkspaceEvidence, describe_harness_isolation, discover_available_skills, normalize_agy_model,
    normalize_claude_model, normalize_codex_model, normalize_pi_model,
    read_project_root_instructions,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, broadcast, mpsc};
use tokio::task::JoinHandle;

pub const DEFAULT_CHECKPOINT_INTERVAL_SECS: u64 = 90;

/// Optional policy fields forwarded alongside `set_builder_harness_with_policy`.
#[derive(Debug, Clone, Default)]
pub struct SetBuilderPolicyOpts {
    pub strict_model_lock: Option<bool>,
    pub coding_min_tier: Option<String>,
    pub non_coding_flexible: Option<bool>,
    pub temporary_ttl_mins: Option<u64>,
    pub revert_on_pool_reset: Option<String>,
    pub temporary_reason: Option<String>,
    pub clear_temporary_override: bool,
}

fn default_checkpoint_interval_secs() -> u64 {
    DEFAULT_CHECKPOINT_INTERVAL_SECS
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BurstConfigDto {
    pub quiet_window_ms: u64,
    pub max_window_ms: u64,
    pub max_messages: usize,
    /// Per-project debounced periodic checkpoint interval in seconds (`0` disables `scheduled_tick`).
    #[serde(default = "default_checkpoint_interval_secs")]
    pub checkpoint_interval_secs: u64,
}

impl Default for BurstConfigDto {
    fn default() -> Self {
        Self {
            quiet_window_ms: 1800,
            max_window_ms: 6000,
            max_messages: 4,
            checkpoint_interval_secs: DEFAULT_CHECKPOINT_INTERVAL_SECS,
        }
    }
}

impl BurstConfigDto {
    pub fn to_burst_config(self) -> BurstConfig {
        BurstConfig {
            quiet_window: Duration::from_millis(self.quiet_window_ms),
            max_window: Duration::from_millis(self.max_window_ms.max(self.quiet_window_ms)),
            max_messages: self.max_messages.max(1),
        }
    }
}

/// One streamed output chunk stored on an [`OpsCodeRunDto`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsCodeChunkDto {
    pub stream: String,
    pub seq: u64,
    pub data: String,
}

/// Rolling live/recent Ops code execution state included in `/api/state`, `/api/ops/runs`,
/// and updated incrementally over `/ws` via `ServerWireMsg::OpsCodeEvent`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsCodeRunDto {
    pub key: String,
    pub exec_id: String,
    pub node_id: String,
    pub node_label: String,
    pub language: String,
    pub caller: String,
    pub code_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `"running"`, `"ok"`, `"failed"`, `"timed_out"`, or `"cancelled"`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default)]
    pub chunks: Vec<OpsCodeChunkDto>,
    #[serde(skip)]
    pub buffered_bytes: usize,
}

fn apply_ops_code_event(
    runs: &mut Vec<OpsCodeRunDto>,
    ev: &crate::daemon_attach::OpsCodeStreamEventDto,
) {
    const MAX_RUNS: usize = 24;
    const MAX_RUN_BYTES: usize = 64 * 1024;

    match ev {
        crate::daemon_attach::OpsCodeStreamEventDto::Started {
            exec_id,
            node_id,
            node_label,
            language,
            caller,
            code_preview,
            code,
            cwd,
            timestamp_ms,
        } => {
            let key = format!("{exec_id}:{node_id}");
            if let Some(existing) = runs.iter_mut().find(|r| r.key == key) {
                existing.status = "running".to_string();
                existing.language = language.clone();
                existing.caller = caller.clone();
                existing.code_preview = code_preview.clone();
                existing.code = code.clone();
                existing.cwd = cwd.clone();
            } else {
                runs.push(OpsCodeRunDto {
                    key,
                    exec_id: exec_id.clone(),
                    node_id: node_id.clone(),
                    node_label: node_label.clone(),
                    language: language.clone(),
                    caller: caller.clone(),
                    code_preview: code_preview.clone(),
                    code: code.clone(),
                    cwd: cwd.clone(),
                    status: "running".to_string(),
                    exit_code: None,
                    duration_ms: None,
                    truncated: false,
                    error: None,
                    started_at_ms: *timestamp_ms,
                    finished_at_ms: None,
                    chunks: Vec::new(),
                    buffered_bytes: 0,
                });
                if runs.len() > MAX_RUNS {
                    let excess = runs.len() - MAX_RUNS;
                    runs.drain(0..excess);
                }
            }
        }
        crate::daemon_attach::OpsCodeStreamEventDto::Chunk {
            exec_id,
            node_id,
            node_label,
            stream,
            seq,
            data,
        } => {
            let key = format!("{exec_id}:{node_id}");
            let run = match runs.iter_mut().find(|r| r.key == key) {
                Some(r) => r,
                None => {
                    runs.push(OpsCodeRunDto {
                        key: key.clone(),
                        exec_id: exec_id.clone(),
                        node_id: node_id.clone(),
                        node_label: node_label.clone(),
                        language: "python".to_string(),
                        caller: "ops".to_string(),
                        code_preview: String::new(),
                        code: None,
                        cwd: None,
                        status: "running".to_string(),
                        exit_code: None,
                        duration_ms: None,
                        truncated: false,
                        error: None,
                        started_at_ms: unix_now_ms() as i64,
                        finished_at_ms: None,
                        chunks: Vec::new(),
                        buffered_bytes: 0,
                    });
                    if runs.len() > MAX_RUNS {
                        let excess = runs.len() - MAX_RUNS;
                        runs.drain(0..excess);
                    }
                    runs.last_mut().expect("just pushed")
                }
            };
            if run.buffered_bytes < MAX_RUN_BYTES {
                run.buffered_bytes += data.len();
                run.chunks.push(OpsCodeChunkDto {
                    stream: stream.clone(),
                    seq: *seq,
                    data: data.clone(),
                });
            } else {
                run.truncated = true;
            }
        }
        crate::daemon_attach::OpsCodeStreamEventDto::Finished {
            exec_id,
            node_id,
            node_label,
            language,
            ok,
            exit_code,
            timed_out,
            cancelled,
            truncated,
            duration_ms,
            output_excerpt,
            error,
            timestamp_ms,
        } => {
            let key = format!("{exec_id}:{node_id}");
            let status = if *cancelled {
                "cancelled"
            } else if *timed_out {
                "timed_out"
            } else if *ok {
                "ok"
            } else {
                "failed"
            }
            .to_string();
            let run = match runs.iter_mut().find(|r| r.key == key) {
                Some(r) => r,
                None => {
                    runs.push(OpsCodeRunDto {
                        key: key.clone(),
                        exec_id: exec_id.clone(),
                        node_id: node_id.clone(),
                        node_label: node_label.clone(),
                        language: language.clone(),
                        caller: "ops".to_string(),
                        code_preview: String::new(),
                        code: None,
                        cwd: None,
                        status: status.clone(),
                        exit_code: Some(*exit_code),
                        duration_ms: Some(*duration_ms),
                        truncated: *truncated,
                        error: error.clone(),
                        started_at_ms: *timestamp_ms,
                        finished_at_ms: Some(*timestamp_ms),
                        chunks: Vec::new(),
                        buffered_bytes: 0,
                    });
                    if runs.len() > MAX_RUNS {
                        let excess = runs.len() - MAX_RUNS;
                        runs.drain(0..excess);
                    }
                    runs.last_mut().expect("just pushed")
                }
            };
            run.status = status;
            run.exit_code = Some(*exit_code);
            run.duration_ms = Some(*duration_ms);
            run.truncated = run.truncated || *truncated;
            run.error = error.clone();
            run.finished_at_ms = Some(*timestamp_ms);
            if run.chunks.is_empty() && !output_excerpt.trim().is_empty() {
                run.chunks.push(OpsCodeChunkDto {
                    stream: if *ok { "stdout" } else { "stderr" }.to_string(),
                    seq: 0,
                    data: format!("{output_excerpt}\n"),
                });
            }
        }
    }
}

/// Authoritative runtime mode of Studio (`LIVE` vs isolated `SIMULATION`).
/// Replay mode is tracked client-side (read-only over a loaded recording snapshot).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StudioRuntimeModeDto {
    Live,
    Simulation {
        simulation_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolated_profile_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_profile_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_profile_name: Option<String>,
    },
}

impl Default for StudioRuntimeModeDto {
    fn default() -> Self {
        Self::Live
    }
}

/// Actionable chat processing failure surfaced in Studio so failed messages never buffer forever (ANV-13).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatProcessingFailureDto {
    pub message_id: String,
    pub destination: String,
    pub stage: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_hint: Option<String>,
    pub retryable: bool,
    pub retrying: bool,
}

/// Wire protocol streamed over `/ws` to Anvil Iso Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerWireMsg {
    Snapshot {
        events: Vec<VizEvent>,
        burst_config: BurstConfigDto,
        global_context_prompt: String,
        global_context: GlobalProjectContext,
        llm_status: LlmProviderStatus,
        #[serde(default)]
        runtime_mode: StudioRuntimeModeDto,
        #[serde(default)]
        ops_runs: Vec<OpsCodeRunDto>,
        #[serde(default)]
        browser_handoffs: Vec<anvil_protocol::BrowserHandoffSessionDto>,
        #[serde(default)]
        composable_contexts: Vec<ComposableContext>,
        #[serde(default)]
        scheduled_tasks: Vec<anvil_projects::ScheduledTask>,
        #[serde(default)]
        agent_profiles: Vec<anvil_projects::AgentProfile>,
        #[serde(default)]
        building_models: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profiles_catalog: Option<anvil_protocol::ProfileCatalogDto>,
        #[serde(default)]
        workspace_sync_conflicts: Vec<anvil_protocol::WorkspaceSyncConflictDto>,
        #[serde(default)]
        chat_processing_failures: Vec<ChatProcessingFailureDto>,
        #[serde(default)]
        baseline_event_count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archive_state: Option<crate::archives::ProfileArchiveStateDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        global_pause: Option<anvil_protocol::GlobalPauseStateDto>,
    },
    Event {
        event: VizEvent,
        global_context_prompt: String,
        global_context: GlobalProjectContext,
    },
    OpsCodeEvent {
        event: crate::daemon_attach::OpsCodeStreamEventDto,
    },
    BrowserHandoffUpdated {
        session: anvil_protocol::BrowserHandoffSessionDto,
    },
    BrowserHandoffsSynced {
        sessions: Vec<anvil_protocol::BrowserHandoffSessionDto>,
    },
    ConfigUpdated {
        burst_config: BurstConfigDto,
    },
    RuntimeModeUpdated {
        runtime_mode: StudioRuntimeModeDto,
    },
    WorkspaceSyncConflictsUpdated {
        conflicts: Vec<anvil_protocol::WorkspaceSyncConflictDto>,
    },
    ChatProcessingUpdated {
        failures: Vec<ChatProcessingFailureDto>,
    },
    ClusterUpdated {
        cluster: Option<serde_json::Value>,
    },
    ContextsUpdated,
    GoalsUpdated,
    WorkbenchUpdated,
    ProfilesUpdated {
        catalog: anvil_protocol::ProfileCatalogDto,
    },
    BuildingModelsUpdated {
        models: BTreeMap<String, String>,
        default_model: String,
    },
    GlobalPauseUpdated {
        state: anvil_protocol::GlobalPauseStateDto,
    },
    Reset {
        burst_config: BurstConfigDto,
        llm_status: LlmProviderStatus,
    },
}

#[derive(Default)]
struct OpenBurstTracker {
    buffered_count: usize,
    first_at: Option<Instant>,
    last_at: Option<Instant>,
}

/// Real wall-clock event recorder capturing every genuine `VizEvent` emitted by the live runtime
/// alongside its millisecond offset, optional daemon sequence number, and compacted baseline length.
#[derive(Debug)]
struct EventRecorder {
    started_at: Instant,
    events: Vec<VizEvent>,
    offsets_ms: Vec<u64>,
    daemon_seqs: Vec<Option<u64>>,
    baseline_count: usize,
    max_daemon_seq: u64,
}

impl EventRecorder {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            events: Vec::new(),
            offsets_ms: Vec::new(),
            daemon_seqs: Vec::new(),
            baseline_count: 0,
            max_daemon_seq: 0,
        }
    }

    fn push(&mut self, ev: VizEvent) {
        self.push_with_seq(ev, None);
    }

    fn push_with_seq(&mut self, ev: VizEvent, daemon_seq: Option<u64>) {
        if self.events.is_empty() {
            self.started_at = Instant::now();
        }
        let offset = self.started_at.elapsed().as_millis() as u64;
        self.offsets_ms.push(offset);
        self.daemon_seqs.push(daemon_seq);
        if let Some(s) = daemon_seq {
            self.max_daemon_seq = self.max_daemon_seq.max(s);
        }
        self.events.push(ev);
    }

    fn clear(&mut self) {
        self.started_at = Instant::now();
        self.events.clear();
        self.offsets_ms.clear();
        self.daemon_seqs.clear();
        self.baseline_count = 0;
        self.max_daemon_seq = 0;
    }

    fn replace_with_baseline_and_events(
        &mut self,
        baseline: Vec<VizEvent>,
        events: Vec<(VizEvent, Option<u64>)>,
        base_cutoff_seq: u64,
    ) {
        self.started_at = Instant::now();
        let b_len = baseline.len();
        let total = b_len + events.len();
        self.events = Vec::with_capacity(total);
        self.offsets_ms = vec![0; total];
        self.daemon_seqs = Vec::with_capacity(total);
        self.baseline_count = b_len;
        self.max_daemon_seq = base_cutoff_seq;
        for ev in baseline {
            self.events.push(ev);
            self.daemon_seqs.push(None);
        }
        for (ev, seq) in events {
            if let Some(s) = seq {
                self.max_daemon_seq = self.max_daemon_seq.max(s);
            }
            self.events.push(ev);
            self.daemon_seqs.push(seq);
        }
    }

    fn events_cloned(&self) -> Vec<VizEvent> {
        self.events.clone()
    }

    fn non_tick_events_and_offsets(&self) -> (Vec<VizEvent>, Vec<u64>) {
        let mut evs = Vec::with_capacity(self.events.len());
        let mut offs = Vec::with_capacity(self.offsets_ms.len());
        for (ev, off) in self.events.iter().zip(self.offsets_ms.iter()) {
            if !matches!(ev, VizEvent::BurstWindowTick { .. }) {
                evs.push(ev.clone());
                offs.push(*off);
            }
        }
        (evs, offs)
    }
}

fn event_may_mutate_global_context(ev: &VizEvent) -> bool {
    matches!(
        ev,
        VizEvent::ProjectUpserted { .. }
            | VizEvent::ProjectSummaryUpdated { .. }
            | VizEvent::ProjectPropertiesUpdated { .. }
            | VizEvent::WorkQueued { .. }
            | VizEvent::WorkActivated { .. }
            | VizEvent::WorkProgressUpdated { .. }
            | VizEvent::WorkSteered { .. }
            | VizEvent::WorkAmended { .. }
            | VizEvent::WorkCompleted { .. }
            | VizEvent::WorkCancelled { .. }
            | VizEvent::WorkFailed { .. }
            | VizEvent::KbUpdated { .. }
            | VizEvent::ComposableContextUpdated { .. }
    )
}

/// Overview returned by `GET /api/events/archives`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventArchiveOverviewDto {
    pub active_event_count: usize,
    pub baseline_event_count: usize,
    pub active_new_event_count: usize,
    pub active_approx_bytes: usize,
    pub daemon_attached: bool,
    pub profile_id: String,
    pub profile_name: String,
    pub state_epoch: u64,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_state: Option<crate::archives::ProfileArchiveStateDto>,
    pub archives: Vec<crate::archives::EventArchiveMetaDto>,
}

/// Result returned by `POST /api/events/archive`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEventsResultDto {
    pub archive: crate::archives::EventArchiveMetaDto,
    pub archive_state: crate::archives::ProfileArchiveStateDto,
    pub active_event_count: usize,
    pub baseline_event_count: usize,
    pub kept_recent_count: usize,
}

/// Exportable genuine recorded simulation payload (`GET /api/recording` and `/api/recordings/:id`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedSimulationDto {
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
    pub llm_status: LlmProviderStatus,
    pub burst_config: BurstConfigDto,
    pub global_context_prompt: String,
    pub global_context: GlobalProjectContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_topology: Option<anvil_iso::DaemonTopologyViz>,
    pub events: Vec<VizEvent>,
    pub event_offsets_ms: Vec<u64>,
}

/// Explicit post-run expectation verification result for simulations (ANV-12).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SimulationExpectationDto {
    pub id: String,
    pub label: String,
    pub passed: bool,
    pub detail: String,
}

/// Live status of the zero-skip full-lifecycle simulation runner (`GET /api/simulations/status`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulationStatusDto {
    pub running: bool,
    /// `"idle"`, `"running"`, `"completed"`, `"partial"`, `"failed"`, `"timed_out"`, or `"stopped"`
    pub state: String,
    pub act: u8,
    pub total_acts: u8,
    pub phase: String,
    pub started_at_unix_ms: Option<u64>,
    pub finished_at_unix_ms: Option<u64>,
    pub event_count: usize,
    pub error: Option<String>,
    #[serde(default)]
    pub expectations: Vec<SimulationExpectationDto>,
    #[serde(default)]
    pub failed_expectations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_id: Option<String>,
}

impl Default for SimulationStatusDto {
    fn default() -> Self {
        Self {
            running: false,
            state: "idle".to_string(),
            act: 0,
            total_acts: 4,
            phase: "Idle".to_string(),
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
            event_count: 0,
            error: None,
            expectations: Vec::new(),
            failed_expectations: Vec::new(),
            recording_id: None,
        }
    }
}

/// Structured, evidence-backed terminal outcome returned by every simulation runner (ANV-12).
#[derive(Debug, Clone)]
pub struct SimulationRunOutcome {
    pub state: String,
    pub act: u8,
    pub summary: String,
    pub error: Option<String>,
    pub expectations: Vec<SimulationExpectationDto>,
}

impl SimulationRunOutcome {
    pub fn failed_expectations(&self) -> Vec<String> {
        self.expectations
            .iter()
            .filter(|e| !e.passed)
            .map(|e| format!("{}: {}", e.label, e.detail))
            .collect()
    }
}

/// Evaluate structured completion evidence into an exact terminal state (`completed`, `partial`,
/// `timed_out`, or `failed`) — never falsely reporting `completed` when expectations failed or
/// deadlines expired without evidence (ANV-12).
pub fn evaluate_simulation_outcome(
    act: u8,
    timed_out: bool,
    fatal_error: Option<String>,
    expectations: Vec<SimulationExpectationDto>,
    success_summary: String,
) -> SimulationRunOutcome {
    let total = expectations.len();
    let passed = expectations.iter().filter(|e| e.passed).count();
    let failed_list: Vec<String> = expectations
        .iter()
        .filter(|e| !e.passed)
        .map(|e| format!("{}: {}", e.label, e.detail))
        .collect();

    if failed_list.is_empty() && fatal_error.is_none() && !timed_out && total > 0 {
        return SimulationRunOutcome {
            state: "completed".to_string(),
            act,
            summary: success_summary,
            error: None,
            expectations,
        };
    }

    let state = if let Some(ref _err) = fatal_error {
        if passed > 0 && !timed_out {
            "partial"
        } else if timed_out {
            "timed_out"
        } else {
            "failed"
        }
    } else if timed_out {
        "timed_out"
    } else if passed > 0 && !failed_list.is_empty() {
        "partial"
    } else {
        "failed"
    }
    .to_string();

    let reason = if let Some(err) = fatal_error.clone() {
        err
    } else if !failed_list.is_empty() {
        failed_list.join("; ")
    } else if timed_out {
        "Simulation timed out before completion evidence was verified".to_string()
    } else {
        "No completion expectations were recorded".to_string()
    };

    let summary = match state.as_str() {
        "timed_out" => format!(
            "Timed out ({passed}/{total} expectations met) — failed: {reason}"
        ),
        "partial" => format!(
            "Partially completed ({passed}/{total} expectations met) — failed: {reason}"
        ),
        _ => format!("Failed ({passed}/{total} expectations met): {reason}"),
    };

    SimulationRunOutcome {
        state,
        act,
        summary,
        error: Some(reason),
        expectations,
    }
}

fn parse_daemon_response_json(
    resp: anvil_protocol::DaemonWireFrame,
    op: &str,
) -> Result<serde_json::Value, String> {
    match resp {
        anvil_protocol::DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
            ..
        } => Ok(val),
        anvil_protocol::DaemonWireFrame::Response {
            ok: true,
            payload: Some(anvil_protocol::ClientResponsePayload::Ack { message }),
            ..
        } => Ok(serde_json::json!({ "ok": true, "message": message })),
        anvil_protocol::DaemonWireFrame::Response { ok: true, .. } => {
            Ok(serde_json::json!({ "ok": true }))
        }
        anvil_protocol::DaemonWireFrame::Response {
            ok: false,
            error: Some(err),
            ..
        } => Err(anvil_agentd::client::format_wire_error(&err)),
        anvil_protocol::DaemonWireFrame::Response {
            ok: false,
            error: None,
            ..
        } => Err(format!("daemon rejected {op}")),
        other => Err(format!("unexpected daemon response for {op}: {other:?}")),
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn wait_for_wire_event<F>(
    rx: &mut broadcast::Receiver<ServerWireMsg>,
    timeout: Duration,
    mut predicate: F,
) -> Option<VizEvent>
where
    F: FnMut(&VizEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(ServerWireMsg::Event { event, .. })) => {
                if predicate(&event) {
                    return Some(event);
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => return None,
        }
    }
    None
}

type ResponderFactory =
    Arc<dyn Fn(Arc<dyn HistoryStore>) -> Arc<dyn ResponseSpeaker> + Send + Sync>;

type OrganizerFactory = Arc<
    dyn Fn(
            WorkerRegistry,
            Arc<dyn OutboundPublisher>,
            Arc<dyn HistoryStore>,
        ) -> Arc<dyn ProjectStackOrganizer>
        + Send
        + Sync,
>;

struct RuntimeInner {
    history: Arc<dyn HistoryStore>,
    ingress: MessageIngress,
    registry: ProjectRegistry,
    outbound_bus: OutboundChatBus,
    workers: WorkerRegistry,
    pipeline: Option<BurstPipeline>,
    project_organizer: Option<Arc<dyn ProjectStackOrganizer>>,
    floor_tx: mpsc::UnboundedSender<ProjectFloorTrigger>,
    burst_config: BurstConfigDto,
    tasks: Vec<JoinHandle<()>>,
}

/// Live native Rust runtime bridging REAL `anvil-messages` -> REAL LLM `anvil-categorizer` ->
/// REAL unified Project Floor Agent & `anvil-projects` Outside Stack + `anvil-workers` (`pi --mode rpc`) + shared `OutboundChatBus`.
///
/// Zero fake scenarios or mock heuristics: if no real LLM credential is present, `llm_status.configured`
/// is `false` and the exact configuration error is surfaced explicitly.
#[derive(Clone)]
pub struct LiveBridge {
    inner: Arc<RwLock<RuntimeInner>>,
    event_log: Arc<RwLock<EventRecorder>>,
    tracker: Arc<Mutex<OpenBurstTracker>>,
    burst_seq: Arc<AtomicU64>,
    wire_tx: broadcast::Sender<ServerWireMsg>,
    data_dir: Option<PathBuf>,
    categorizer: Option<Arc<dyn BurstCategorizer>>,
    responder_factory: Option<ResponderFactory>,
    organizer_factory: Option<OrganizerFactory>,
    composer: Option<Arc<dyn OutboundComposer>>,
    project_discoverer: Option<Arc<dyn ProjectDiscoverer>>,
    building_models: Option<BuildingModelRegistry>,
    building_models_cache: Arc<RwLock<BTreeMap<String, String>>>,
    global_pause_cache: Arc<RwLock<anvil_protocol::GlobalPauseStateDto>>,
    llm_status: LlmProviderStatus,
    runtime_mode: Arc<RwLock<StudioRuntimeModeDto>>,
    sim_status: Arc<RwLock<SimulationStatusDto>>,
    sim_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    fs_fingerprints: Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
    daemon_workspaces: Arc<Mutex<std::collections::HashMap<(String, String), String>>>,
    daemon_self_node_id: Option<String>,
    daemon_client: Option<anvil_agentd::DaemonClient>,
    daemon_reset_notify: Arc<tokio::sync::Notify>,
    daemon_state_loaded_tx: Arc<tokio::sync::watch::Sender<u64>>,
    archive_reload_notify: Arc<tokio::sync::Notify>,
    latest_pump_seq: Arc<AtomicU64>,
    ops_runs: Arc<RwLock<Vec<OpsCodeRunDto>>>,
    browser_handoffs: Arc<RwLock<Vec<anvil_protocol::BrowserHandoffSessionDto>>>,
    workspace_sync_conflicts: Arc<RwLock<Vec<anvil_protocol::WorkspaceSyncConflictDto>>>,
    chat_processing_failures: Arc<RwLock<Vec<ChatProcessingFailureDto>>>,
    _daemon_pump: Arc<Mutex<Option<JoinHandle<()>>>>,
    recordings: crate::recordings::RecordingStore,
    archives: crate::archives::EventArchiveStore,
    archive_state: Arc<RwLock<Option<crate::archives::ProfileArchiveStateDto>>>,
}

impl LiveBridge {
    pub async fn start(
        data_dir: Option<PathBuf>,
        burst_config: BurstConfigDto,
    ) -> Result<Self, String> {
        let (
            categorizer,
            responder_factory,
            organizer_factory,
            composer,
            project_discoverer,
            building_models,
            llm_status,
        ) = match build_live_openai_model() {
            Ok((model, status)) => {
                let bm = BuildingModelRegistry::new(model.clone(), status.model.clone());
                let cat: Arc<dyn BurstCategorizer> = Arc::new(
                    HarnessCategorizer::new(model.clone()).with_building_models(bm.clone()),
                );
                let resp_model = model.clone();
                let resp_bm = bm.clone();
                let resp_factory: ResponderFactory =
                    Arc::new(move |history: Arc<dyn HistoryStore>| {
                        Arc::new(
                            HarnessResponder::new(resp_model.clone())
                                .with_building_models(resp_bm.clone())
                                .with_history(history),
                        ) as Arc<dyn ResponseSpeaker>
                    });
                let org_model = model.clone();
                let org_bm = bm.clone();
                let factory: OrganizerFactory = Arc::new(
                    move |workers: WorkerRegistry,
                          outbound: Arc<dyn OutboundPublisher>,
                          history: Arc<dyn HistoryStore>| {
                        Arc::new(
                            HarnessProjectOrganizer::new(org_model.clone())
                                .with_building_models(org_bm.clone())
                                .with_workers(workers)
                                .with_outbound(outbound)
                                .with_history(history),
                        ) as Arc<dyn ProjectStackOrganizer>
                    },
                );
                let disc: Option<Arc<dyn ProjectDiscoverer>> =
                    LocalHomeDiscoverySource::from_home().ok().map(|src| {
                        Arc::new(
                            HarnessProjectDiscoverer::new(
                                model.clone(),
                                Arc::new(src) as Arc<dyn ProjectDiscoverySource>,
                            )
                            .with_building_models(bm.clone()),
                        ) as Arc<dyn ProjectDiscoverer>
                    });
                let comp_model = build_outbound_instant_model()
                    .map(|(m, _)| m)
                    .unwrap_or_else(|_| model.clone());
                let comp: Arc<dyn OutboundComposer> = Arc::new(
                    HarnessOutboundComposer::new(comp_model).with_building_models(bm.clone()),
                );
                (
                    Some(cat),
                    Some(resp_factory),
                    Some(factory),
                    Some(comp),
                    disc,
                    Some(bm),
                    status,
                )
            }
            Err(err) => (
                None,
                None,
                None,
                None,
                None,
                None,
                LlmProviderStatus {
                    configured: false,
                    provider: "unconfigured".to_string(),
                    model: "none".to_string(),
                    auth_source: "none".to_string(),
                    fallback_tiers: Vec::new(),
                    error: Some(err.to_string()),
                },
            ),
        };

        let (wire_tx, _) = broadcast::channel(4096);
        let event_log = Arc::new(RwLock::new(EventRecorder::new()));
        let tracker = Arc::new(Mutex::new(OpenBurstTracker::default()));
        let burst_seq = Arc::new(AtomicU64::new(0));
        let fs_fingerprints = Arc::new(Mutex::new(std::collections::HashMap::new()));

        let inner_val = Self::build_inner(
            data_dir.as_ref(),
            burst_config,
            categorizer.clone(),
            responder_factory.clone(),
            organizer_factory.clone(),
            composer.clone(),
            project_discoverer.clone(),
            Arc::clone(&event_log),
            Arc::clone(&tracker),
            Arc::clone(&burst_seq),
            Arc::clone(&fs_fingerprints),
            wire_tx.clone(),
        )
        .await?;

        let recordings_dir = crate::recordings::default_recordings_dir(data_dir.as_deref());
        let archives_dir = crate::archives::default_archives_dir(data_dir.as_deref());
        Ok(Self {
            inner: Arc::new(RwLock::new(inner_val)),
            event_log,
            tracker,
            burst_seq,
            wire_tx,
            data_dir,
            categorizer,
            responder_factory,
            organizer_factory,
            composer,
            project_discoverer,
            building_models,
            building_models_cache: Arc::new(RwLock::new(BTreeMap::new())),
            global_pause_cache: Arc::new(RwLock::new(anvil_protocol::GlobalPauseStateDto::default())),
            llm_status,
            runtime_mode: Arc::new(RwLock::new(StudioRuntimeModeDto::Live)),
            sim_status: Arc::new(RwLock::new(SimulationStatusDto::default())),
            sim_task: Arc::new(Mutex::new(None)),
            fs_fingerprints,
            daemon_workspaces: Arc::new(Mutex::new(std::collections::HashMap::new())),
            daemon_self_node_id: None,
            daemon_client: None,
            daemon_reset_notify: Arc::new(tokio::sync::Notify::new()),
            daemon_state_loaded_tx: Arc::new(tokio::sync::watch::channel(0u64).0),
            archive_reload_notify: Arc::new(tokio::sync::Notify::new()),
            latest_pump_seq: Arc::new(AtomicU64::new(0)),
            ops_runs: Arc::new(RwLock::new(Vec::new())),
            browser_handoffs: Arc::new(RwLock::new(Vec::new())),
            workspace_sync_conflicts: Arc::new(RwLock::new(Vec::new())),
            chat_processing_failures: Arc::new(RwLock::new(Vec::new())),
            _daemon_pump: Arc::new(Mutex::new(None)),
            recordings: crate::recordings::RecordingStore::new(recordings_dir),
            archives: crate::archives::EventArchiveStore::new(archives_dir),
            archive_state: Arc::new(RwLock::new(None)),
        })
    }

    /// Attach `LiveBridge` as a thin Studio client to a running background `anvil-agentd` daemon
    /// (over UDS or remote HTTP/WS) without running a duplicate in-process runtime or touching local DB files.
    pub async fn start_attached(
        client: anvil_agentd::DaemonClient,
        burst_config: BurstConfigDto,
    ) -> Result<Self, String> {
        Self::start_attached_with_data_dir(client, burst_config, None).await
    }

    /// Same as [`Self::start_attached`], with an optional custom `data_dir` for Studio recordings
    /// and event archives (useful in isolated tests and custom deployments).
    pub async fn start_attached_with_data_dir(
        client: anvil_agentd::DaemonClient,
        burst_config: BurstConfigDto,
        data_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        Box::pin(Self::start_attached_with_data_dir_inner(
            client,
            burst_config,
            data_dir,
        ))
        .await
    }

    async fn start_attached_with_data_dir_inner(
        client: anvil_agentd::DaemonClient,
        burst_config: BurstConfigDto,
        data_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        let health = client.health().await?;
        let llm_status = LlmProviderStatus {
            configured: health.llm_configured,
            provider: health.llm_provider,
            model: health.llm_model,
            auth_source: format!("anvil-agentd:{}", health.node.node_id),
            fallback_tiers: health.llm_fallback_tiers,
            error: health.llm_error,
        };

        let (wire_tx, _) = broadcast::channel(4096);
        let event_log = Arc::new(RwLock::new(EventRecorder::new()));
        let tracker = Arc::new(Mutex::new(OpenBurstTracker::default()));
        let burst_seq = Arc::new(AtomicU64::new(0));
        let fs_fingerprints = Arc::new(Mutex::new(std::collections::HashMap::new()));

        // Lightweight empty in-memory shell strictly to satisfy non-attached helper types;
        // live commands and events flow directly through `client` (`anvil-agentd`).
        let inner_val = Box::pin(Self::build_inner(
            None,
            burst_config,
            None,
            None,
            None,
            None,
            None,
            Arc::clone(&event_log),
            Arc::clone(&tracker),
            Arc::clone(&burst_seq),
            Arc::clone(&fs_fingerprints),
            wire_tx.clone(),
        ))
        .await?;

        let inner_arc = Arc::new(RwLock::new(inner_val));
        let daemon_reset_notify = Arc::new(tokio::sync::Notify::new());
        let (daemon_state_loaded_tx, mut initial_ready_rx) = tokio::sync::watch::channel(0u64);
        let daemon_state_loaded_tx = Arc::new(daemon_state_loaded_tx);
        let archive_reload_notify = Arc::new(tokio::sync::Notify::new());
        let latest_pump_seq = Arc::new(AtomicU64::new(health.head_cursor.seq));
        let initial_profile_id = health
            .active_profile_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(anvil_protocol::DEFAULT_PROFILE_ID)
            .to_string();
        let initial_profile = (initial_profile_id, health.state_epoch, health.head_cursor.seq);
        let global_context_cache: AttachedContext =
            Arc::new(RwLock::new(None));
        let recordings_dir = crate::recordings::default_recordings_dir(data_dir.as_deref());
        let archives_dir = crate::archives::default_archives_dir(data_dir.as_deref());
        let archives = crate::archives::EventArchiveStore::new(archives_dir);
        let archive_state: Arc<RwLock<Option<crate::archives::ProfileArchiveStateDto>>> =
            Arc::new(RwLock::new(None));
        let ops_runs = Arc::new(RwLock::new(Vec::<OpsCodeRunDto>::new()));
        let initial_handoffs = client.list_browser_handoffs().await.unwrap_or_default();
        let browser_handoffs = Arc::new(RwLock::new(initial_handoffs));
        let initial_conflicts = client
            .list_workspace_sync_conflicts(None)
            .await
            .unwrap_or_default();
        let workspace_sync_conflicts = Arc::new(RwLock::new(initial_conflicts));
        let chat_processing_failures = Arc::new(RwLock::new(Vec::<ChatProcessingFailureDto>::new()));
        let runtime_mode = Arc::new(RwLock::new(StudioRuntimeModeDto::Live));

        let self_node_id = health.node.node_id.to_string();
        let daemon_workspaces: Arc<Mutex<std::collections::HashMap<(String, String), String>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let daemon_primary_worker: Arc<Mutex<std::collections::HashMap<String, String>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let daemon_thread_harnesses: Arc<Mutex<std::collections::HashMap<String, (String, String)>>> =
            Arc::new(Mutex::new(std::collections::HashMap::new()));
        let fs_scan_inflight: Arc<Mutex<std::collections::HashSet<String>>> =
            Arc::new(Mutex::new(std::collections::HashSet::new()));

        let inner_bg = Arc::clone(&inner_arc);
        let log_bg = Arc::clone(&event_log);
        let tracker_bg = Arc::clone(&tracker);
        let burst_seq_bg = Arc::clone(&burst_seq);
        let fs_fp_bg = Arc::clone(&fs_fingerprints);
        let ws_map_bg = Arc::clone(&daemon_workspaces);
        let primary_wid_bg = Arc::clone(&daemon_primary_worker);
        let th_map_bg = Arc::clone(&daemon_thread_harnesses);
        let fs_inflight_bg = Arc::clone(&fs_scan_inflight);
        let reset_notify_bg = Arc::clone(&daemon_reset_notify);
        let state_loaded_tx_bg = Arc::clone(&daemon_state_loaded_tx);
        let gc_cache_bg = Arc::clone(&global_context_cache);
        let archive_state_bg = Arc::clone(&archive_state);
        let ops_runs_bg = Arc::clone(&ops_runs);
        let browser_handoffs_bg = Arc::clone(&browser_handoffs);
        let sync_conflicts_bg = Arc::clone(&workspace_sync_conflicts);
        let chat_failures_bg = Arc::clone(&chat_processing_failures);
        let runtime_mode_bg = Arc::clone(&runtime_mode);
        let building_models_cache = Arc::new(RwLock::new(BTreeMap::new()));
        let building_models_bg = Arc::clone(&building_models_cache);
        let initial_global_pause = client.get_global_pause().await.unwrap_or_default();
        let global_pause_cache = Arc::new(RwLock::new(initial_global_pause));
        let global_pause_bg = Arc::clone(&global_pause_cache);
        let tx_bg = wire_tx.clone();
        let client_bg = client.clone();
        let llm_status_bg = llm_status.clone();
        let self_node_id_bg = self_node_id.clone();
        let pump = crate::daemon_attach::spawn_daemon_event_pump(
            client.clone(),
            archives.clone(),
            initial_profile,
            Arc::clone(&archive_reload_notify),
            Arc::clone(&latest_pump_seq),
            move |update| {
            let inner = Arc::clone(&inner_bg);
            let log = Arc::clone(&log_bg);
            let trk = Arc::clone(&tracker_bg);
            let bseq = Arc::clone(&burst_seq_bg);
            let fs_fp = Arc::clone(&fs_fp_bg);
            let ws_map = Arc::clone(&ws_map_bg);
            let primary_wid_map = Arc::clone(&primary_wid_bg);
            let th_map = Arc::clone(&th_map_bg);
            let fs_inflight = Arc::clone(&fs_inflight_bg);
            let reset_notify = Arc::clone(&reset_notify_bg);
            let state_loaded_tx = Arc::clone(&state_loaded_tx_bg);
            let gc_cache = Arc::clone(&gc_cache_bg);
            let archive_state_live = Arc::clone(&archive_state_bg);
            let ops_runs_live = Arc::clone(&ops_runs_bg);
            let browser_handoffs_live = Arc::clone(&browser_handoffs_bg);
            let sync_conflicts_live = Arc::clone(&sync_conflicts_bg);
            let chat_failures_live = Arc::clone(&chat_failures_bg);
            let runtime_mode_live = Arc::clone(&runtime_mode_bg);
            let building_models_live = Arc::clone(&building_models_bg);
            let global_pause_live = Arc::clone(&global_pause_bg);
            let tx = tx_bg.clone();
            let cli = client_bg.clone();
            let llm_st = llm_status_bg.clone();
            let self_nid = self_node_id_bg.clone();
            Box::pin(async move {
                match update {
                    crate::daemon_attach::DaemonPumpUpdate::Viz {
                        event: viz,
                        daemon_seq,
                    } => {
                        let fs_scan_request = match &viz {
                            VizEvent::ProjectPropertiesUpdated {
                                project_id,
                                worker_id,
                                workspace_path: Some(ws),
                                ..
                            } if !ws.trim().is_empty() => {
                                let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                let fp_key = format!("{project_id}@{wid}");
                                primary_wid_map
                                    .lock()
                                    .await
                                    .insert(project_id.clone(), wid.clone());
                                let prev_ws = ws_map
                                    .lock()
                                    .await
                                    .insert((project_id.clone(), wid.clone()), ws.clone());
                                let already_scanned_same_ws = prev_ws.as_deref() == Some(ws.as_str())
                                    && fs_fp.lock().await.contains_key(&fp_key);
                                if already_scanned_same_ws {
                                    None
                                } else {
                                    Some((
                                        project_id.clone(),
                                        wid,
                                        ws.clone(),
                                        String::new(),
                                        String::new(),
                                        String::new(),
                                        false,
                                        true,
                                    ))
                                }
                            }
                            VizEvent::WorkspaceReplicated {
                                project_id,
                                target_worker_id,
                                target_path,
                                ..
                            } if !target_path.trim().is_empty() => {
                                let wid = canonicalize_attached_worker_id(target_worker_id, &self_nid);
                                ws_map
                                    .lock()
                                    .await
                                    .insert((project_id.clone(), wid.clone()), target_path.clone());
                                Some((
                                    project_id.clone(),
                                    wid,
                                    target_path.clone(),
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                    false,
                                    true,
                                ))
                            }
                            VizEvent::LeaseUpdated {
                                thread_id,
                                worker_id,
                                harness,
                                ..
                            } if !thread_id.trim().is_empty() && !harness.trim().is_empty() => {
                                let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                th_map
                                    .lock()
                                    .await
                                    .insert(thread_id.clone(), (harness.clone(), wid));
                                None
                            }
                            VizEvent::BuilderThreadUpdated {
                                thread_id,
                                worker_id,
                                harness,
                                ..
                            } if !thread_id.trim().is_empty() && !harness.trim().is_empty() => {
                                let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                let mut tm = th_map.lock().await;
                                let raw_local = worker_id.trim().is_empty()
                                    || worker_id.trim().eq_ignore_ascii_case("local");
                                if !(raw_local && tm.contains_key(thread_id)) {
                                    tm.insert(thread_id.clone(), (harness.clone(), wid));
                                }
                                None
                            }
                            VizEvent::BuilderToolActivity {
                                project_id,
                                thread_id,
                                tool_name,
                                phase,
                                is_error,
                                summary,
                                ..
                            } if matches!(phase.as_str(), "completed" | "finished")
                                && !*is_error
                                && crate::fs_tree::should_check_workspace_after_tool(tool_name) =>
                            {
                                let th_entry = th_map.lock().await.get(thread_id).cloned();
                                let wid = th_entry
                                    .as_ref()
                                    .map(|(_, w)| w.clone())
                                    .or_else(|| None);
                                let resolved_wid = match wid {
                                    Some(w) => w,
                                    None => primary_wid_map
                                        .lock()
                                        .await
                                        .get(project_id)
                                        .cloned()
                                        .unwrap_or_else(|| self_nid.clone()),
                                };
                                let ws = {
                                    let wm = ws_map.lock().await;
                                    wm.get(&(project_id.clone(), resolved_wid.clone()))
                                        .cloned()
                                        .or_else(|| {
                                            wm.iter()
                                                .find(|((p, _), _)| p == project_id)
                                                .map(|(_, path)| path.clone())
                                        })
                                };
                                let harness = th_entry
                                    .map(|(h, _)| h)
                                    .unwrap_or_else(|| {
                                        let lower = thread_id.to_ascii_lowercase();
                                        for h in ["claude", "codex", "agy", "pi"] {
                                            if lower.starts_with(&format!("{h}-"))
                                                || lower.starts_with(&format!("{h}_"))
                                            {
                                                return h.to_string();
                                            }
                                        }
                                        "builder".to_string()
                                    });
                                let explicit_edit = crate::fs_tree::is_file_edit_tool(tool_name);
                                ws.map(|w| {
                                    (
                                        project_id.clone(),
                                        resolved_wid,
                                        w,
                                        harness,
                                        tool_name.clone(),
                                        summary.clone(),
                                        explicit_edit,
                                        false,
                                    )
                                })
                            }
                            VizEvent::BuilderCheckpointReceived {
                                project_id,
                                worker_id,
                                harness,
                                delta_preview,
                                ..
                            } => {
                                let resolved_wid = if !worker_id.trim().is_empty() {
                                    canonicalize_attached_worker_id(worker_id, &self_nid)
                                } else {
                                    primary_wid_map
                                        .lock()
                                        .await
                                        .get(project_id)
                                        .cloned()
                                        .unwrap_or_else(|| self_nid.clone())
                                };
                                let ws = {
                                    let wm = ws_map.lock().await;
                                    wm.get(&(project_id.clone(), resolved_wid.clone()))
                                        .cloned()
                                        .or_else(|| {
                                            wm.iter()
                                                .find(|((p, _), _)| p == project_id)
                                                .map(|(_, path)| path.clone())
                                        })
                                };
                                ws.map(|w| {
                                    (
                                        project_id.clone(),
                                        resolved_wid,
                                        w,
                                        harness.clone(),
                                        "checkpoint".to_string(),
                                        delta_preview.clone(),
                                        false,
                                        false,
                                    )
                                })
                            }
                            _ => None,
                        };

                        if let VizEvent::OutboundDelivered {
                            destination: Some(dest),
                            ..
                        } = &viz
                        {
                            let changed = {
                                let mut list = chat_failures_live.write().await;
                                let before = list.len();
                                list.retain(|f| f.destination != *dest);
                                list.len() != before
                            };
                            if changed {
                                let snapshot = chat_failures_live.read().await.clone();
                                let _ = tx.send(ServerWireMsg::ChatProcessingUpdated {
                                    failures: snapshot,
                                });
                            }
                        }
                        log.write().await.push_with_seq(viz.clone(), daemon_seq);
                        let need_fresh_gc = event_may_mutate_global_context(&viz);
                        let (global_context, global_context_prompt) = {
                            let cached = if !need_fresh_gc {
                                gc_cache.read().await.as_ref().and_then(|(gc, prompt, ts)| {
                                    (ts.elapsed() < Duration::from_secs(5))
                                        .then(|| (gc.clone(), prompt.clone()))
                                })
                            } else {
                                None
                            };
                            match cached {
                                Some(pair) => pair,
                                None => {
                                    let fresh =
                                        crate::daemon_attach::fetch_daemon_global_context(&cli)
                                            .await;
                                    *gc_cache.write().await = Some((
                                        fresh.0.clone(),
                                        fresh.1.clone(),
                                        Instant::now(),
                                    ));
                                    fresh
                                }
                            }
                        };
                        let _ = tx.send(ServerWireMsg::Event {
                            event: viz,
                            global_context_prompt: global_context_prompt.clone(),
                            global_context: global_context.clone(),
                        });

                        if let Some((
                            pid_str,
                            wid_str,
                            ws_path,
                            harness,
                            tool_name,
                            summary,
                            explicit_edit,
                            is_initial_bind,
                        )) = fs_scan_request
                        {
                            spawn_attached_node_fs_scan(
                                cli.clone(),
                                Arc::clone(&fs_fp),
                                Arc::clone(&fs_inflight),
                                Arc::clone(&log),
                                tx.clone(),
                                Arc::clone(&gc_cache),
                                pid_str,
                                wid_str,
                                ws_path,
                                harness,
                                tool_name,
                                summary,
                                explicit_edit,
                                is_initial_bind,
                            )
                            .await;
                        }
                    }
                    crate::daemon_attach::DaemonPumpUpdate::OpsCode(ops_ev) => {
                        {
                            let mut runs = ops_runs_live.write().await;
                            apply_ops_code_event(&mut runs, &ops_ev);
                        }
                        let _ = tx.send(ServerWireMsg::OpsCodeEvent { event: ops_ev });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::BrowserHandoff(session) => {
                        {
                            let mut list = browser_handoffs_live.write().await;
                            if let Some(pos) =
                                list.iter().position(|s| s.session_id == session.session_id)
                            {
                                list[pos] = session.clone();
                            } else {
                                list.insert(0, session.clone());
                                if list.len() > 32 {
                                    list.truncate(32);
                                }
                            }
                            list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                        }
                        let _ = tx.send(ServerWireMsg::BrowserHandoffUpdated { session });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::BrowserHandoffsResync => {
                        if let Ok(fresh_handoffs) = cli.list_browser_handoffs().await {
                            *browser_handoffs_live.write().await = fresh_handoffs.clone();
                            let _ = tx.send(ServerWireMsg::BrowserHandoffsSynced {
                                sessions: fresh_handoffs,
                            });
                        }
                    }
                    crate::daemon_attach::DaemonPumpUpdate::RuntimeReset => {
                        log.write().await.clear();
                        *archive_state_live.write().await = None;
                        *gc_cache.write().await = None;
                        ops_runs_live.write().await.clear();
                        browser_handoffs_live.write().await.clear();
                        chat_failures_live.write().await.clear();
                        fs_fp.lock().await.clear();
                        ws_map.lock().await.clear();
                        primary_wid_map.lock().await.clear();
                        th_map.lock().await.clear();
                        *trk.lock().await = OpenBurstTracker::default();
                        bseq.store(0, Ordering::SeqCst);
                        let cfg = inner.read().await.burst_config;
                        let _ = tx.send(ServerWireMsg::Reset {
                            burst_config: cfg,
                            llm_status: llm_st,
                        });
                        reset_notify.notify_waiters();
                    }
                    crate::daemon_attach::DaemonPumpUpdate::StateReloaded {
                        baseline_events,
                        events,
                        ops_events,
                        base_cutoff_seq,
                        archive_state: reloaded_archive_state,
                        is_initial,
                    } => {
                        let baseline_event_count = baseline_events.len();
                        let combined_events: Vec<VizEvent> = {
                            let mut guard = log.write().await;
                            guard.replace_with_baseline_and_events(
                                baseline_events,
                                events,
                                base_cutoff_seq,
                            );
                            guard.events_cloned()
                        };
                        *archive_state_live.write().await = reloaded_archive_state.clone();
                        let restored_ops_runs = {
                            let mut runs = ops_runs_live.write().await;
                            runs.clear();
                            for ops_ev in &ops_events {
                                apply_ops_code_event(&mut runs, ops_ev);
                            }
                            runs.clone()
                        };
                        fs_fp.lock().await.clear();
                        {
                            let mut wm = ws_map.lock().await;
                            wm.clear();
                            let mut pw = primary_wid_map.lock().await;
                            pw.clear();
                            let mut tm = th_map.lock().await;
                            tm.clear();
                            for ev in &combined_events {
                                match ev {
                                    VizEvent::ProjectPropertiesUpdated {
                                        project_id,
                                        worker_id,
                                        workspace_path: Some(ws),
                                        ..
                                    } if !ws.trim().is_empty() => {
                                        let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                        pw.insert(project_id.clone(), wid.clone());
                                        wm.insert((project_id.clone(), wid), ws.clone());
                                    }
                                    VizEvent::WorkspaceReplicated {
                                        project_id,
                                        target_worker_id,
                                        target_path,
                                        ..
                                    } if !target_path.trim().is_empty() => {
                                        let wid = canonicalize_attached_worker_id(target_worker_id, &self_nid);
                                        wm.insert((project_id.clone(), wid), target_path.clone());
                                    }
                                    VizEvent::LeaseUpdated {
                                        thread_id,
                                        worker_id,
                                        harness,
                                        ..
                                    } if !thread_id.trim().is_empty()
                                        && !harness.trim().is_empty() =>
                                    {
                                        let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                        tm.insert(thread_id.clone(), (harness.clone(), wid));
                                    }
                                    VizEvent::BuilderThreadUpdated {
                                        thread_id,
                                        worker_id,
                                        harness,
                                        ..
                                    } if !thread_id.trim().is_empty()
                                        && !harness.trim().is_empty() =>
                                    {
                                        let wid = canonicalize_attached_worker_id(worker_id, &self_nid);
                                        let raw_local = worker_id.trim().is_empty()
                                            || worker_id.trim().eq_ignore_ascii_case("local");
                                        if !(raw_local && tm.contains_key(thread_id)) {
                                            tm.insert(thread_id.clone(), (harness.clone(), wid));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        *trk.lock().await = OpenBurstTracker::default();
                        bseq.store(0, Ordering::SeqCst);
                        let fresh_handoffs = cli.list_browser_handoffs().await.unwrap_or_default();
                        *browser_handoffs_live.write().await = fresh_handoffs.clone();
                        let (global_context, global_context_prompt) =
                            crate::daemon_attach::fetch_daemon_global_context(&cli).await;
                        *gc_cache.write().await = Some((
                            global_context.clone(),
                            global_context_prompt.clone(),
                            Instant::now(),
                        ));
                        // Also harvest any workspace_replicas from live daemon project overviews so
                        // every node checkout/replica gets its real live FS tree & worktrees!
                        let workspaces_to_scan: Vec<(String, String, String)> = {
                            let mut wm = ws_map.lock().await;
                            let mut pw = primary_wid_map.lock().await;
                            if let Ok(overviews) = cli.list_projects().await {
                                for ov in overviews {
                                    if let Some(ws) = ov.workspace_path.as_deref().filter(|s| !s.trim().is_empty()) {
                                        let wid = canonicalize_attached_worker_id(
                                            ov.workspace_host.as_ref().map(|h| h.as_str()).unwrap_or("local"),
                                            &self_nid,
                                        );
                                        pw.insert(ov.project_id.clone(), wid.clone());
                                        wm.insert((ov.project_id.clone(), wid), ws.to_string());
                                    }
                                    for rep in ov.replicas {
                                        if !rep.path.trim().is_empty() {
                                            let wid = canonicalize_attached_worker_id(&rep.worker_id, &self_nid);
                                            wm.insert((ov.project_id.clone(), wid), rep.path);
                                        }
                                    }
                                }
                            }
                            wm.iter()
                                .map(|((pid, wid), path)| (pid.clone(), wid.clone(), path.clone()))
                                .collect()
                        };
                        let composable_contexts = match cli
                            .call(anvil_protocol::ClientRequest::ListComposableContexts, None)
                            .await
                        {
                            Ok(anvil_protocol::DaemonWireFrame::Response {
                                ok: true,
                                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                                ..
                            }) => serde_json::from_value::<Vec<ComposableContext>>(
                                val["contexts"].clone(),
                            )
                            .unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        let scheduled_tasks = match cli
                            .call(
                                anvil_protocol::ClientRequest::ListScheduledTasks {
                                    project_id: None,
                                },
                                None,
                            )
                            .await
                        {
                            Ok(anvil_protocol::DaemonWireFrame::Response {
                                ok: true,
                                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                                ..
                            }) => serde_json::from_value::<Vec<anvil_projects::ScheduledTask>>(
                                val["tasks"].clone(),
                            )
                            .unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        let agent_profiles = match cli
                            .call(
                                anvil_protocol::ClientRequest::ListAgentProfiles {
                                    project_id: anvil_projects::GLOBAL_AGENT_SCOPE.to_string(),
                                },
                                None,
                            )
                            .await
                        {
                            Ok(anvil_protocol::DaemonWireFrame::Response {
                                ok: true,
                                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                                ..
                            }) => serde_json::from_value::<Vec<anvil_projects::AgentProfile>>(
                                val["profiles"].clone(),
                            )
                            .unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        let building_models = match cli
                            .call(anvil_protocol::ClientRequest::GetBuildingModels, None)
                            .await
                        {
                            Ok(anvil_protocol::DaemonWireFrame::Response {
                                ok: true,
                                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                                ..
                            }) => {
                                let m = serde_json::from_value::<BTreeMap<String, String>>(
                                    val["models"].clone(),
                                )
                                .unwrap_or_default();
                                *building_models_live.write().await = m.clone();
                                m
                            }
                            _ => building_models_live.read().await.clone(),
                        };
                        let profiles_catalog = cli.list_profiles().await.ok();
                        let fresh_conflicts = cli
                            .list_workspace_sync_conflicts(None)
                            .await
                            .unwrap_or_default();
                        *sync_conflicts_live.write().await = fresh_conflicts.clone();
                        chat_failures_live.write().await.clear();
                        let fresh_global_pause = cli.get_global_pause().await.unwrap_or_default();
                        *global_pause_live.write().await = fresh_global_pause.clone();
                        let current_mode = runtime_mode_live.read().await.clone();
                        let cfg = inner.read().await.burst_config;
                        let _ = tx.send(ServerWireMsg::Snapshot {
                            events: combined_events,
                            burst_config: cfg,
                            global_context_prompt: global_context_prompt.clone(),
                            global_context: global_context.clone(),
                            llm_status: llm_st,
                            runtime_mode: current_mode,
                            ops_runs: restored_ops_runs,
                            browser_handoffs: fresh_handoffs,
                            composable_contexts,
                            scheduled_tasks,
                            agent_profiles,
                            building_models,
                            profiles_catalog,
                            workspace_sync_conflicts: fresh_conflicts,
                            chat_processing_failures: Vec::new(),
                            baseline_event_count,
                            archive_state: reloaded_archive_state,
                            global_pause: Some(fresh_global_pause),
                        });
                        let _ = is_initial;
                        state_loaded_tx.send_modify(|seq| *seq = seq.saturating_add(1));

                        // Re-hydrate BOTH local and remote peer 3D FS trees & worktrees asynchronously!
                        for (pid_str, wid_str, ws_path) in workspaces_to_scan {
                            spawn_attached_node_fs_scan(
                                cli.clone(),
                                Arc::clone(&fs_fp),
                                Arc::clone(&fs_inflight),
                                Arc::clone(&log),
                                tx.clone(),
                                Arc::clone(&gc_cache),
                                pid_str,
                                wid_str,
                                ws_path,
                                String::new(),
                                String::new(),
                                String::new(),
                                false,
                                true,
                            )
                            .await;
                        }
                    }
                    crate::daemon_attach::DaemonPumpUpdate::ProfilesCatalogChanged => {
                        if let Ok(catalog) = cli.list_profiles().await {
                            let _ = tx.send(ServerWireMsg::ProfilesUpdated { catalog });
                        }
                    }
                    crate::daemon_attach::DaemonPumpUpdate::BurstConfigUpdated {
                        quiet_window_ms,
                        max_window_ms,
                        max_messages,
                        checkpoint_interval_secs,
                    } => {
                        let cfg = BurstConfigDto {
                            quiet_window_ms,
                            max_window_ms,
                            max_messages,
                            checkpoint_interval_secs,
                        };
                        inner.write().await.burst_config = cfg;
                        let _ = tx.send(ServerWireMsg::ConfigUpdated { burst_config: cfg });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::ClusterChanged => {
                        let cluster_val = cli
                            .cluster_status()
                            .await
                            .ok()
                            .and_then(|c| serde_json::to_value(c).ok());
                        let _ = tx.send(ServerWireMsg::ClusterUpdated {
                            cluster: cluster_val,
                        });
                        // Backfill FS scans for any known node workspaces that have not populated
                        // yet (for instance, when a peer boots after `anvil-viz-server` starts).
                        let missing_scans: Vec<(String, String, String)> = {
                            let wm = ws_map.lock().await;
                            let fp = fs_fp.lock().await;
                            wm.iter()
                                .filter(|((pid, wid), _)| !fp.contains_key(&format!("{pid}@{wid}")))
                                .map(|((pid, wid), path)| (pid.clone(), wid.clone(), path.clone()))
                                .collect()
                        };
                        if !missing_scans.is_empty() {
                            for (pid_str, wid_str, ws_path) in missing_scans {
                                spawn_attached_node_fs_scan(
                                    cli.clone(),
                                    Arc::clone(&fs_fp),
                                    Arc::clone(&fs_inflight),
                                    Arc::clone(&log),
                                    tx.clone(),
                                    Arc::clone(&gc_cache),
                                    pid_str,
                                    wid_str,
                                    ws_path,
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                    false,
                                    true,
                                )
                                .await;
                            }
                        }
                    }
                    crate::daemon_attach::DaemonPumpUpdate::ContextsChanged => {
                        let _ = tx.send(ServerWireMsg::ContextsUpdated);
                    }
                    crate::daemon_attach::DaemonPumpUpdate::GoalsChanged => {
                        let _ = tx.send(ServerWireMsg::GoalsUpdated);
                    }
                    crate::daemon_attach::DaemonPumpUpdate::WorkbenchChanged => {
                        let _ = tx.send(ServerWireMsg::WorkbenchUpdated);
                    }
                    crate::daemon_attach::DaemonPumpUpdate::WorkspaceSyncConflictsChanged => {
                        let conflicts = cli
                            .list_workspace_sync_conflicts(None)
                            .await
                            .unwrap_or_default();
                        *sync_conflicts_live.write().await = conflicts.clone();
                        let _ = tx.send(ServerWireMsg::WorkspaceSyncConflictsUpdated { conflicts });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::MessageProcessingFailed {
                        message_ids,
                        destination,
                        stage,
                        error,
                        actionable_hint,
                        retryable,
                    } => {
                        let snapshot = {
                            let mut list = chat_failures_live.write().await;
                            let target_ids: Vec<String> = if message_ids.is_empty() {
                                vec![format!("err-{}", unix_now_ms())]
                            } else {
                                message_ids
                            };
                            for mid in target_ids {
                                if let Some(existing) = list.iter_mut().find(|f| f.message_id == mid)
                                {
                                    existing.destination = destination.clone();
                                    existing.stage = stage.clone();
                                    existing.error = error.clone();
                                    existing.actionable_hint = actionable_hint.clone();
                                    existing.retryable = retryable;
                                    existing.retrying = false;
                                } else {
                                    list.push(ChatProcessingFailureDto {
                                        message_id: mid,
                                        destination: destination.clone(),
                                        stage: stage.clone(),
                                        error: error.clone(),
                                        actionable_hint: actionable_hint.clone(),
                                        retryable,
                                        retrying: false,
                                    });
                                }
                            }
                            if list.len() > 64 {
                                let excess = list.len() - 64;
                                list.drain(0..excess);
                            }
                            list.clone()
                        };
                        let _ = tx.send(ServerWireMsg::ChatProcessingUpdated { failures: snapshot });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::MessageProcessingRetrying {
                        message_ids,
                        destination,
                    } => {
                        let snapshot = {
                            let mut list = chat_failures_live.write().await;
                            for f in list.iter_mut() {
                                if message_ids.contains(&f.message_id)
                                    || (message_ids.is_empty() && f.destination == destination)
                                {
                                    f.retrying = true;
                                }
                            }
                            list.clone()
                        };
                        let _ = tx.send(ServerWireMsg::ChatProcessingUpdated { failures: snapshot });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::BuildingModelsChanged { models } => {
                        *building_models_live.write().await = models.clone();
                        let _ = tx.send(ServerWireMsg::BuildingModelsUpdated {
                            models,
                            default_model: llm_st.model.clone(),
                        });
                    }
                    crate::daemon_attach::DaemonPumpUpdate::GlobalPauseChanged { state } => {
                        *global_pause_live.write().await = state.clone();
                        let _ = tx.send(ServerWireMsg::GlobalPauseUpdated { state });
                    }
                }
            })
        });

        // Wait cleanly for initial batched hydration (race-free watch channel: returns
        // immediately if initial replay already finished before we begin awaiting).
        let _ = tokio::time::timeout(
            Duration::from_secs(15),
            initial_ready_rx.wait_for(|&seq| seq > 0),
        )
        .await;

        Ok(Self {
            inner: inner_arc,
            event_log,
            tracker,
            burst_seq,
            wire_tx,
            data_dir,
            categorizer: None,
            responder_factory: None,
            organizer_factory: None,
            composer: None,
            project_discoverer: None,
            building_models: None,
            building_models_cache,
            global_pause_cache,
            llm_status,
            runtime_mode,
            sim_status: Arc::new(RwLock::new(SimulationStatusDto::default())),
            sim_task: Arc::new(Mutex::new(None)),
            fs_fingerprints,
            daemon_workspaces,
            daemon_self_node_id: Some(self_node_id),
            daemon_client: Some(client),
            daemon_reset_notify,
            daemon_state_loaded_tx,
            archive_reload_notify,
            latest_pump_seq,
            ops_runs,
            browser_handoffs,
            workspace_sync_conflicts,
            chat_processing_failures,
            _daemon_pump: Arc::new(Mutex::new(Some(pump))),
            recordings: crate::recordings::RecordingStore::new(recordings_dir),
            archives,
            archive_state,
        })
    }

    async fn current_global_context(&self) -> (GlobalProjectContext, String) {
        if let Some(ref cli) = self.daemon_client {
            crate::daemon_attach::fetch_daemon_global_context(cli).await
        } else {
            let reg = self.registry().await;
            read_global(&reg).await
        }
    }

    async fn get_project_live(&self, pid: &ProjectId) -> Result<Option<Project>, String> {
        if let Some(ref cli) = self.daemon_client {
            let (ctx, _) = crate::daemon_attach::fetch_daemon_global_context(cli).await;
            Ok(ctx
                .projects
                .into_iter()
                .find(|p| &p.project.id == pid)
                .map(|p| p.project))
        } else {
            self.registry()
                .await
                .get_project(pid)
                .await
                .map_err(|e| e.to_string())
        }
    }

    async fn project_stack_live(&self, pid: &ProjectId) -> Option<anvil_projects::ProjectStack> {
        if let Some(ref cli) = self.daemon_client {
            let (ctx, _) = crate::daemon_attach::fetch_daemon_global_context(cli).await;
            ctx.projects
                .into_iter()
                .find(|p| &p.project.id == pid)
                .map(|p| p.stack)
        } else {
            self.registry().await.project_stack(pid).await.ok()
        }
    }

    pub fn is_daemon_attached(&self) -> bool {
        self.daemon_client.is_some()
    }

    pub async fn daemon_health(&self) -> Option<anvil_protocol::DaemonHealthDto> {
        match &self.daemon_client {
            Some(cli) => cli.health().await.ok(),
            None => None,
        }
    }

    pub async fn daemon_cluster(&self) -> Option<anvil_protocol::ClusterStatus> {
        match &self.daemon_client {
            Some(cli) => cli.cluster_status().await.ok(),
            None => None,
        }
    }

    pub fn llm_status(&self) -> &LlmProviderStatus {
        &self.llm_status
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_inner(
        data_dir: Option<&PathBuf>,
        burst_config: BurstConfigDto,
        categorizer: Option<Arc<dyn BurstCategorizer>>,
        responder_factory: Option<ResponderFactory>,
        organizer_factory: Option<OrganizerFactory>,
        composer: Option<Arc<dyn OutboundComposer>>,
        project_discoverer: Option<Arc<dyn ProjectDiscoverer>>,
        event_log: Arc<RwLock<EventRecorder>>,
        tracker: Arc<Mutex<OpenBurstTracker>>,
        burst_seq: Arc<AtomicU64>,
        fs_fingerprints: Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
        wire_tx: broadcast::Sender<ServerWireMsg>,
    ) -> Result<RuntimeInner, String> {
        let history_store: Arc<dyn HistoryStore> = match data_dir {
            Some(dir) => Arc::new(
                SqliteHistoryStore::open(dir.join("messages.db"))
                    .map_err(|e| format!("open messages sqlite: {e}"))?,
            ),
            None => Arc::new(InMemoryHistoryStore::new()),
        };

        let project_store: Arc<dyn ProjectStore> = match data_dir {
            Some(dir) => Arc::new(
                SqliteProjectStore::open(dir.join("projects.db"))
                    .map_err(|e| format!("open projects sqlite: {e}"))?,
            ),
            None => Arc::new(InMemoryProjectStore::new()),
        };

        let kb: Arc<dyn KnowledgeBase> = match data_dir {
            Some(dir) => Arc::new(MarkdownKb::new(dir)),
            None => Arc::new(InMemoryKnowledgeBase::new()),
        };

        let worker_runtime_dir = data_dir
            .cloned()
            .unwrap_or_else(|| std::env::temp_dir().join("anvil-agents-studio"));
        let workers = WorkerRegistry::with_local_defaults(worker_runtime_dir).await;

        let git = Arc::new(LocalGitLogReader::new());
        let registry = ProjectRegistry::new(project_store, kb, git);
        let (ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history_store), burst_config.to_burst_config())
                .map_err(|e| format!("spawn message ingress: {e}"))?;

        let receipt_verifier: Arc<dyn StackReceiptVerifier> = Arc::new(registry.clone());
        let outbound_bus = OutboundChatBus::spawn_with_verifier(
            Arc::clone(&history_store),
            composer,
            Some(receipt_verifier),
            OutboundBatchConfig::default(),
        )
        .map_err(|e| format!("spawn outbound chat bus: {e}"))?;

        let outbound_pub: Arc<dyn OutboundPublisher> = Arc::new(outbound_bus.clone());
        let project_organizer =
            organizer_factory.map(|f| f(workers.clone(), outbound_pub, Arc::clone(&history_store)));
        let responder = responder_factory.map(|f| f(Arc::clone(&history_store)));

        let pipeline = categorizer.map(|cat| {
            let mut pipe = BurstPipeline::new(cat, Arc::clone(&history_store), registry.clone())
                .with_outbound_bus(outbound_bus.clone());
            if let Some(resp) = responder {
                pipe = pipe.with_responder(resp);
            }
            if let Some(org) = project_organizer.clone() {
                pipe = pipe.with_project_organizer(org);
            }
            pipe = pipe.with_workspace_adopter(Arc::new(crate::fs_tree::LocalWorkspaceAdopter));
            if let Some(disc) = project_discoverer {
                pipe = pipe.with_project_discoverer(disc);
            }
            pipe
        });

        let (floor_tx, floor_rx) = mpsc::unbounded_channel();

        let tasks = spawn_wiring_tasks(
            &ingress,
            burst_rx,
            &registry,
            &outbound_bus,
            &workers,
            pipeline.as_ref(),
            project_organizer.clone(),
            floor_tx.clone(),
            floor_rx,
            burst_config,
            event_log,
            tracker,
            burst_seq,
            fs_fingerprints,
            wire_tx,
        );

        Ok(RuntimeInner {
            history: history_store,
            ingress,
            registry,
            outbound_bus,
            workers,
            pipeline,
            project_organizer,
            floor_tx,
            burst_config,
            tasks,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerWireMsg> {
        self.wire_tx.subscribe()
    }

    pub async fn snapshot(&self) -> ServerWireMsg {
        self.snapshot_with_options(true).await
    }

    pub async fn snapshot_with_options(&self, include_events: bool) -> ServerWireMsg {
        Box::pin(self.snapshot_with_options_inner(include_events)).await
    }

    async fn snapshot_with_options_inner(&self, include_events: bool) -> ServerWireMsg {
        let (events, baseline_event_count) = {
            let guard = self.event_log.read().await;
            let evs = if include_events {
                guard.events_cloned()
            } else {
                Vec::new()
            };
            (evs, guard.baseline_count)
        };
        let (burst_config, registry) = {
            let guard = self.inner.read().await;
            (guard.burst_config, guard.registry.clone())
        };
        let (global_context, global_context_prompt) = if let Some(ref cli) = self.daemon_client {
            crate::daemon_attach::fetch_daemon_global_context(cli).await
        } else {
            read_global(&registry).await
        };
        let ops_runs = self.ops_runs.read().await.clone();
        let browser_handoffs = self.browser_handoffs.read().await.clone();
        let composable_contexts = self
            .list_composable_contexts()
            .await
            .ok()
            .and_then(|v| serde_json::from_value::<Vec<ComposableContext>>(v["contexts"].clone()).ok())
            .unwrap_or_default();
        let scheduled_tasks = self.list_scheduled_tasks(None).await.unwrap_or_default();
        let agent_profiles = self
            .list_agent_profiles(anvil_projects::GLOBAL_AGENT_SCOPE.to_string())
            .await
            .unwrap_or_default();
        let building_models = self
            .get_building_models()
            .await
            .map(|(m, _)| m)
            .unwrap_or_default();
        let profiles_catalog = self.list_profiles().await.ok();
        let runtime_mode = self.runtime_mode.read().await.clone();
        let workspace_sync_conflicts = if let Some(ref cli) = self.daemon_client {
            let fresh = cli
                .list_workspace_sync_conflicts(None)
                .await
                .unwrap_or_else(|_| Vec::new());
            *self.workspace_sync_conflicts.write().await = fresh.clone();
            fresh
        } else {
            self.workspace_sync_conflicts.read().await.clone()
        };
        let chat_processing_failures = self.chat_processing_failures.read().await.clone();
        let archive_state = self.archive_state.read().await.clone();
        let global_pause = if let Some(ref cli) = self.daemon_client {
            let st = cli
                .get_global_pause()
                .await
                .unwrap_or_else(|_| anvil_protocol::GlobalPauseStateDto::default());
            *self.global_pause_cache.write().await = st.clone();
            Some(st)
        } else {
            Some(self.global_pause_cache.read().await.clone())
        };
        ServerWireMsg::Snapshot {
            events,
            burst_config,
            global_context_prompt,
            global_context,
            llm_status: self.llm_status.clone(),
            runtime_mode,
            ops_runs,
            browser_handoffs,
            composable_contexts,
            scheduled_tasks,
            agent_profiles,
            building_models,
            profiles_catalog,
            workspace_sync_conflicts,
            chat_processing_failures,
            baseline_event_count,
            archive_state,
            global_pause,
        }
    }

    pub async fn allowed_workspace_roots(&self) -> Vec<std::path::PathBuf> {
        let mut roots = Vec::new();
        if let Some(ref cli) = self.daemon_client {
            if let Ok(projects) = cli.list_projects().await {
                for proj in projects {
                    if let Some(ws) = proj.workspace_path
                        && !ws.trim().is_empty()
                    {
                        roots.push(std::path::PathBuf::from(ws));
                    }
                    for rep in proj.replicas {
                        if !rep.path.trim().is_empty() {
                            roots.push(std::path::PathBuf::from(rep.path));
                        }
                    }
                }
            }
        } else {
            let registry = self.inner.read().await.registry.clone();
            if let Ok(projects) = registry.list_projects().await {
                for proj in projects {
                    if let Some(b) = proj.properties.git_repo.as_acquired()
                        && !b.path.trim().is_empty()
                    {
                        roots.push(std::path::PathBuf::from(&b.path));
                    }
                    for rep in &proj.properties.workspace_replicas {
                        if !rep.path.trim().is_empty() {
                            roots.push(std::path::PathBuf::from(&rep.path));
                        }
                    }
                }
            }
        }
        roots
    }

    pub async fn list_profiles(&self) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        if let Some(ref cli) = self.daemon_client {
            return cli.list_profiles().await;
        }
        let now = chrono::Utc::now();
        let registry = self.registry().await;
        let projects = registry.list_projects().await.unwrap_or_default();
        let event_count = self.event_log.read().await.events_cloned().len();
        Ok(anvil_protocol::ProfileCatalogDto {
            active_profile_id: anvil_protocol::DEFAULT_PROFILE_ID.to_string(),
            active_profile_name: anvil_protocol::DEFAULT_PROFILE_NAME.to_string(),
            state_epoch: 0,
            profiles: vec![anvil_protocol::RuntimeProfileDto {
                id: anvil_protocol::DEFAULT_PROFILE_ID.to_string(),
                name: anvil_protocol::DEFAULT_PROFILE_NAME.to_string(),
                description: "Standalone Studio workspace".to_string(),
                tags: vec!["building".to_string()],
                is_default: true,
                is_active: true,
                created_at: now,
                updated_at: now,
                last_activated_at: Some(now),
                origin_snapshot_id: None,
                origin_profile_id: None,
                summary: anvil_protocol::ProfileStateSummary {
                    project_count: projects.len(),
                    event_count,
                    ..Default::default()
                },
            }],
            snapshots: Vec::new(),
        })
    }

    pub async fn inspect_subscription_quotas(
        &self,
        refresh: bool,
    ) -> Result<anvil_protocol::SubscriptionQuotasSnapshot, String> {
        if let Some(ref cli) = self.daemon_client {
            return cli.inspect_subscription_quotas(refresh).await;
        }
        let subs = anvil_agentd::telemetry::probe_local_subscription_quotas("local").await;
        Ok(anvil_protocol::SubscriptionQuotasSnapshot {
            fetched_at: chrono::Utc::now().to_rfc3339(),
            cached: false,
            subscriptions: anvil_agentd::telemetry::merge_cluster_subscription_quotas(subs),
        })
    }

    pub fn daemon_client(&self) -> Option<&anvil_agentd::DaemonClient> {
        self.daemon_client.as_ref()
    }

    pub async fn get_cluster_doctor(&self) -> Result<anvil_protocol::ClusterDoctorReport, String> {
        self.daemon_client
            .as_ref()
            .ok_or_else(|| "Cluster Doctor requires an attached daemon".to_string())?
            .get_cluster_doctor()
            .await
    }

    pub async fn inspect_node_resources(
        &self,
        target_node: Option<&str>,
    ) -> Result<anvil_protocol::ClusterResourcesSnapshot, String> {
        if let Some(ref cli) = self.daemon_client {
            return cli
                .inspect_node_resources(target_node.map(ToString::to_string))
                .await;
        }
        let disk_path = self
            .data_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));
        let snap = anvil_agentd::telemetry::sample_local_node_resources(
            "local",
            "local",
            "leader",
            &disk_path,
            0,
            Vec::new(),
            Vec::new(),
        )
        .await;
        let mut nodes = vec![snap];
        let shared_host_pools = anvil_agentd::telemetry::compute_shared_host_pools(&mut nodes);
        Ok(anvil_protocol::ClusterResourcesSnapshot {
            sampled_at: chrono::Utc::now().to_rfc3339(),
            nodes,
            shared_host_pools,
        })
    }

    pub async fn goal_director_overview(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::GoalDirectorOverviewDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Global Goals & Goal Director require an attached anvil-agentd daemon".to_string(),
            );
        };
        cli.goal_director_overview(days).await
    }

    pub async fn upsert_global_goal(
        &self,
        goal: anvil_protocol::GlobalGoalDto,
    ) -> Result<anvil_protocol::GlobalGoalDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Global Goals require an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.upsert_global_goal(goal).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn delete_global_goal(&self, goal_id: String) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Global Goals require an attached anvil-agentd daemon".to_string());
        };
        let msg = cli.delete_global_goal(goal_id).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(msg)
    }

    pub async fn update_goal_director_config(
        &self,
        config: anvil_protocol::GoalDirectorConfigDto,
    ) -> Result<anvil_protocol::GoalDirectorConfigDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Goal Director config requires an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.update_goal_director_config(config).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn get_model_expertise_kb(&self) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Model Expertise KB requires an attached anvil-agentd daemon".to_string());
        };
        cli.get_model_expertise_kb().await
    }

    pub async fn update_model_expertise_kb(
        &self,
        kb: anvil_protocol::ModelExpertiseKbDto,
    ) -> Result<anvil_protocol::ModelExpertiseKbDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Model Expertise KB requires an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.update_model_expertise_kb(kb).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn trigger_goal_director_sweep(
        &self,
        reason: Option<String>,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Goal Director sweep requires an attached anvil-agentd daemon".to_string());
        };
        let val = cli.trigger_goal_director_sweep(reason, force).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(val)
    }

    pub async fn list_quota_drains(&self) -> Result<Vec<anvil_protocol::QuotaDrainCampaignDto>, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Quota drains require an attached anvil-agentd daemon".to_string());
        };
        cli.list_quota_drains().await
    }

    pub async fn upsert_quota_drain(
        &self,
        drain: anvil_protocol::QuotaDrainCampaignDto,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Quota drains require an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.upsert_quota_drain(drain).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn ingest_quota_reset_notice(
        &self,
        request: anvil_protocol::QuotaResetNoticeIngestRequestDto,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Quota drains require an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.ingest_quota_reset_notice(request).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn cancel_quota_drain(
        &self,
        drain_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::QuotaDrainCampaignDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Quota drains require an attached anvil-agentd daemon".to_string());
        };
        let saved = cli.cancel_quota_drain(drain_id, reason).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(saved)
    }

    pub async fn delete_quota_drain(&self, drain_id: String) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Quota drains require an attached anvil-agentd daemon".to_string());
        };
        let msg = cli.delete_quota_drain(drain_id).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(msg)
    }

    pub async fn veto_goal_dispatch(
        &self,
        dispatch_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Goal Director veto requires an attached anvil-agentd daemon".to_string());
        };
        let updated = cli.veto_goal_dispatch(dispatch_id, reason).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(updated)
    }

    pub async fn execute_goal_dispatch_now(
        &self,
        dispatch_id: String,
    ) -> Result<anvil_protocol::GoalDispatchDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Goal Director execution requires an attached anvil-agentd daemon".to_string());
        };
        let updated = cli.execute_goal_dispatch_now(dispatch_id).await?;
        let _ = self.wire_tx.send(ServerWireMsg::GoalsUpdated);
        Ok(updated)
    }

    pub async fn list_question_prompts(
        &self,
        destination: Option<String>,
        include_resolved: bool,
    ) -> Result<Vec<anvil_protocol::QuestionPromptDto>, String> {
        let Some(ref cli) = self.daemon_client else {
            return Ok(Vec::new());
        };
        cli.list_question_prompts(destination, include_resolved).await
    }

    pub async fn answer_question(
        &self,
        prompt_id: String,
        answers: Vec<anvil_protocol::QuestionAnswerDto>,
        destination: Option<String>,
    ) -> Result<anvil_protocol::QuestionPromptDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Answering structured questions requires an attached anvil-agentd daemon".to_string());
        };
        cli.answer_question(prompt_id, answers, destination).await
    }

    pub async fn dismiss_question(
        &self,
        prompt_id: String,
        reason: Option<String>,
    ) -> Result<anvil_protocol::QuestionPromptDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Dismissing structured questions requires an attached anvil-agentd daemon".to_string());
        };
        cli.dismiss_question(prompt_id, reason).await
    }

    pub async fn daily_usage_analytics(
        &self,
        days: u32,
    ) -> Result<anvil_protocol::DailyUsageAnalyticsDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Daily usage analytics require an attached anvil-agentd daemon".to_string());
        };
        cli.daily_usage_analytics(days).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_profile(
        &self,
        name: String,
        description: Option<String>,
        tags: Vec<String>,
        seed_mode: anvil_protocol::ProfileSeedMode,
        source_profile_id: Option<String>,
        source_snapshot_id: Option<String>,
        switch_immediately: bool,
    ) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        if switch_immediately {
            if let Some(sim_handle) = self.sim_task.lock().await.take() {
                sim_handle.abort();
            }
            *self.sim_status.write().await = SimulationStatusDto::default();
            let mut state_rx = self.daemon_state_loaded_tx.subscribe();
            let prev_gen = *state_rx.borrow_and_update();
            let catalog = cli
                .create_profile(
                    name,
                    description,
                    tags,
                    seed_mode,
                    source_profile_id,
                    source_snapshot_id,
                    true,
                )
                .await?;
            let _ = tokio::time::timeout(
                Duration::from_millis(2500),
                state_rx.wait_for(|&g| g > prev_gen),
            )
            .await;
            return Ok(catalog);
        }
        let catalog = cli
            .create_profile(
                name,
                description,
                tags,
                seed_mode,
                source_profile_id,
                source_snapshot_id,
                false,
            )
            .await?;
        let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated {
            catalog: catalog.clone(),
        });
        Ok(catalog)
    }

    pub async fn switch_profile(
        &self,
        profile_id: &str,
    ) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        if let Some(sim_handle) = self.sim_task.lock().await.take() {
            sim_handle.abort();
        }
        *self.sim_status.write().await = SimulationStatusDto::default();
        let prev_active = cli
            .list_profiles()
            .await
            .ok()
            .map(|c| c.active_profile_id);
        let mut state_rx = self.daemon_state_loaded_tx.subscribe();
        let prev_gen = *state_rx.borrow_and_update();
        let catalog = cli.switch_profile(profile_id).await?;
        if prev_active.as_deref() != Some(catalog.active_profile_id.as_str()) {
            let _ = tokio::time::timeout(
                Duration::from_millis(2500),
                state_rx.wait_for(|&g| g > prev_gen),
            )
            .await;
        }
        let switched_to_sim = catalog
            .profiles
            .iter()
            .find(|p| p.id == catalog.active_profile_id)
            .is_some_and(|p| p.tags.iter().any(|t| t == "simulation"));
        if !switched_to_sim {
            let mut mode = self.runtime_mode.write().await;
            if !matches!(*mode, StudioRuntimeModeDto::Live) {
                *mode = StudioRuntimeModeDto::Live;
                let _ = self.wire_tx.send(ServerWireMsg::RuntimeModeUpdated {
                    runtime_mode: StudioRuntimeModeDto::Live,
                });
            }
        }
        Ok(catalog)
    }

    pub async fn update_profile(
        &self,
        profile_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<anvil_protocol::RuntimeProfileDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        let updated = cli
            .update_profile(profile_id, name, description, tags)
            .await?;
        if let Ok(catalog) = cli.list_profiles().await {
            let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated { catalog });
        }
        Ok(updated)
    }

    pub async fn delete_profile(
        &self,
        profile_id: &str,
    ) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        let catalog = cli.delete_profile(profile_id).await?;
        let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated {
            catalog: catalog.clone(),
        });
        Ok(catalog)
    }

    pub async fn capture_snapshot(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
    ) -> Result<anvil_protocol::RuntimeSnapshotDto, String> {
        self.capture_snapshot_with_options(name, description, tags, false, None)
            .await
    }

    pub async fn capture_snapshot_with_options(
        &self,
        name: Option<String>,
        description: Option<String>,
        tags: Vec<String>,
        incremental: bool,
        base_snapshot_id: Option<String>,
    ) -> Result<anvil_protocol::RuntimeSnapshotDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        let snap = cli
            .capture_snapshot_with_options(name, description, tags, incremental, base_snapshot_id)
            .await?;
        if let Ok(catalog) = cli.list_profiles().await {
            let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated { catalog });
        }
        Ok(snap)
    }

    /// ANV-04: List paired devices & their permissions on the attached daemon.
    pub async fn list_devices(&self) -> Result<Vec<anvil_protocol::PairedDeviceDto>, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Device management requires an attached anvil-agentd daemon".to_string());
        };
        cli.list_devices().await
    }

    /// ANV-04: Create a scoped pairing code on the attached daemon.
    pub async fn create_pairing_code(
        &self,
        label: String,
        surface: anvil_protocol::ClientSurface,
        ttl_secs: u64,
        scopes: Vec<anvil_protocol::AuthScope>,
    ) -> Result<anvil_protocol::PairingCodeDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Device pairing requires an attached anvil-agentd daemon".to_string());
        };
        cli.create_pairing_code_with_scopes(label, surface, ttl_secs, scopes)
            .await
    }

    /// ANV-04: Update the granted permission scopes for an existing paired device.
    pub async fn update_device_scopes(
        &self,
        device_id: &str,
        scopes: Vec<anvil_protocol::AuthScope>,
    ) -> Result<anvil_protocol::PairedDeviceDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Device management requires an attached anvil-agentd daemon".to_string());
        };
        cli.update_device_scopes(device_id, scopes).await
    }

    /// ANV-04: Revoke a paired device and disconnect its active remote sessions.
    pub async fn revoke_device(&self, device_id: &str) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Device management requires an attached anvil-agentd daemon".to_string());
        };
        cli.revoke_device(device_id).await
    }

    /// ANV-04: List active authenticated remote sessions and their permissions.
    pub async fn list_active_sessions(
        &self,
    ) -> Result<Vec<anvil_protocol::ActiveSessionDto>, String> {
        let Some(ref cli) = self.daemon_client else {
            return Ok(Vec::new());
        };
        cli.list_active_sessions().await
    }

    /// ANV-04: Force-disconnect one active remote session by session_id.
    pub async fn disconnect_session(&self, session_id: &str) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Session management requires an attached anvil-agentd daemon".to_string());
        };
        cli.disconnect_session(session_id).await
    }

    /// ANV-02: List pending workspace replication conflicts for inspection & resolution in Studio.
    pub async fn list_workspace_sync_conflicts(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<anvil_protocol::WorkspaceSyncConflictDto>, String> {
        let Some(ref cli) = self.daemon_client else {
            return Ok(Vec::new());
        };
        let list = cli.list_workspace_sync_conflicts(project_id.clone()).await?;
        if project_id.is_none() {
            *self.workspace_sync_conflicts.write().await = list.clone();
        }
        Ok(list)
    }

    /// ANV-02: Resolve a workspace replication conflict explicitly from Studio.
    pub async fn resolve_workspace_sync_conflict(
        &self,
        conflict_id: &str,
        resolution: anvil_protocol::WorkspaceSyncResolution,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Workspace sync conflict resolution requires an attached anvil-agentd daemon"
                    .to_string(),
            );
        };
        let val = cli
            .resolve_workspace_sync_conflict(conflict_id, resolution)
            .await?;
        if let Ok(fresh) = cli.list_workspace_sync_conflicts(None).await {
            *self.workspace_sync_conflicts.write().await = fresh.clone();
            let _ = self
                .wire_tx
                .send(ServerWireMsg::WorkspaceSyncConflictsUpdated { conflicts: fresh });
        }
        Ok(val)
    }

    /// ANV-07: Explicitly reconcile cluster state after a network partition heals.
    pub async fn reconcile_cluster(
        &self,
        strategy: anvil_protocol::ReconciliationStrategy,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Cluster reconciliation requires an attached anvil-agentd daemon".to_string());
        };
        let summary = cli.reconcile_cluster(strategy).await?;
        if let Ok(cluster) = cli.cluster_status().await {
            let _ = self.wire_tx.send(ServerWireMsg::ClusterUpdated {
                cluster: serde_json::to_value(cluster).ok(),
            });
        }
        Ok(summary)
    }

    /// ANV-13: Retry processing a failed chat message without duplicating it in history.
    pub async fn retry_message_processing(
        &self,
        message_id: &str,
        destination: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Retrying message processing requires an attached anvil-agentd daemon".to_string(),
            );
        };
        cli.retry_message_processing(message_id, destination).await
    }

    pub async fn restore_snapshot(
        &self,
        snapshot_id: &str,
        backup_current: bool,
    ) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        if let Some(sim_handle) = self.sim_task.lock().await.take() {
            sim_handle.abort();
        }
        *self.sim_status.write().await = SimulationStatusDto::default();
        let mut state_rx = self.daemon_state_loaded_tx.subscribe();
        let prev_gen = *state_rx.borrow_and_update();
        let catalog = cli.restore_snapshot(snapshot_id, backup_current).await?;
        let _ = tokio::time::timeout(
            Duration::from_millis(2500),
            state_rx.wait_for(|&g| g > prev_gen),
        )
        .await;
        Ok(catalog)
    }

    pub async fn update_snapshot(
        &self,
        snapshot_id: &str,
        name: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    ) -> Result<anvil_protocol::RuntimeSnapshotDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        let updated = cli
            .update_snapshot(snapshot_id, name, description, tags)
            .await?;
        if let Ok(catalog) = cli.list_profiles().await {
            let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated { catalog });
        }
        Ok(updated)
    }

    pub async fn delete_snapshot(
        &self,
        snapshot_id: &str,
    ) -> Result<anvil_protocol::ProfileCatalogDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err(
                "Profiles & Snapshots require Studio to be attached to anvil-agentd".to_string(),
            );
        };
        let catalog = cli.delete_snapshot(snapshot_id).await?;
        let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated {
            catalog: catalog.clone(),
        });
        Ok(catalog)
    }

    pub async fn ops_runs_snapshot(&self) -> Vec<OpsCodeRunDto> {
        self.ops_runs.read().await.clone()
    }

    pub async fn browser_handoffs_snapshot(
        &self,
    ) -> Vec<anvil_protocol::BrowserHandoffSessionDto> {
        if let Some(ref cli) = self.daemon_client
            && let Ok(fresh) = cli.list_browser_handoffs().await
        {
            *self.browser_handoffs.write().await = fresh.clone();
            return fresh;
        }
        self.browser_handoffs.read().await.clone()
    }

    pub async fn capture_browser_handoff_frame(
        &self,
        session_id: &str,
    ) -> Result<anvil_protocol::BrowserHandoffFrameDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.capture_browser_handoff_frame(session_id).await
    }

    pub async fn dispatch_browser_handoff_input(
        &self,
        session_id: &str,
        input: anvil_protocol::BrowserHandoffInput,
    ) -> Result<anvil_protocol::BrowserHandoffFrameDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.dispatch_browser_handoff_input(session_id, input).await
    }

    pub async fn relay_browser_oauth_callback(
        &self,
        session_id: &str,
        callback_url: &str,
    ) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.relay_browser_oauth_callback(session_id, callback_url)
            .await
    }

    pub async fn complete_browser_handoff(
        &self,
        session_id: &str,
        note: Option<String>,
    ) -> Result<anvil_protocol::BrowserHandoffSessionDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.complete_browser_handoff(session_id, note).await
    }

    pub async fn close_browser_handoff(
        &self,
        session_id: &str,
    ) -> Result<anvil_protocol::BrowserHandoffSessionDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.close_browser_handoff(session_id).await
    }

    pub async fn start_harness_login(
        &self,
        req: anvil_protocol::StartHarnessLoginRequest,
    ) -> Result<anvil_protocol::BrowserHandoffSessionDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.start_harness_login(req).await
    }

    pub async fn verify_browser_handoff_auth(
        &self,
        session_id: &str,
    ) -> Result<anvil_protocol::BrowserHandoffSessionDto, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.verify_browser_handoff_auth(session_id).await
    }

    pub async fn run_ops_code(
        &self,
        req: anvil_protocol::OpsCodeExecRequest,
    ) -> Result<anvil_protocol::OpsCodeBatchResult, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.run_ops_code(req).await
    }

    pub async fn cancel_ops_code(&self, exec_id: &str) -> Result<String, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Studio is not attached to a live anvil-agentd daemon".to_string());
        };
        cli.cancel_ops_code(exec_id).await
    }

    async fn current_daemon_topology(&self) -> Option<anvil_iso::DaemonTopologyViz> {
        let health = self.daemon_health().await?;
        let cluster = self.daemon_cluster().await;
        let capacity = match self.daemon_client.as_ref() {
            Some(cli) => cli.get_cluster_capacity_report(false).await.ok(),
            None => None,
        };
        let find_cap = |nid: &str, lbl: &str| {
            capacity.as_ref().and_then(|rep| {
                rep.machines
                    .iter()
                    .find(|m| m.node_id == nid || m.node_label.eq_ignore_ascii_case(lbl))
            })
        };
        let summarize_quotas = |cap: Option<&anvil_protocol::MachineCapacityDto>| -> Option<String> {
            fn short_label(q: &anvil_protocol::SubscriptionQuotaDto) -> &str {
                match q.provider.as_str() {
                    "google-ai-ultra" => "AGY-G",
                    "antigravity-3p" => "AGY-3P",
                    "google-ai-ultra-external" => "EXT",
                    "openai-codex" => "Codex",
                    "anthropic-claude" => "Claude",
                    _ => q.display_name.as_str(),
                }
            }
            let parts: Vec<String> = cap?
                .provider_quotas
                .iter()
                .filter_map(|q| {
                    let lbl = short_label(q);
                    if q.status == "ok" {
                        if let Some((win, is_low_burst)) = q.compact_summary_window(20.0) {
                            if is_low_burst {
                                Some(format!("{lbl} {:.0}% (5h!)", win.remaining_percent))
                            } else {
                                Some(format!("{lbl} {:.0}%", win.remaining_percent))
                            }
                        } else if q.windows.iter().any(|w| !w.metered) {
                            Some(format!("{lbl} active"))
                        } else {
                            Some(format!("{lbl} ok"))
                        }
                    } else if q.status == "error" {
                        Some(format!("{lbl} (err)"))
                    } else {
                        None
                    }
                })
                .take(5)
                .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        };
        let peers = cluster
            .as_ref()
            .map(|c| {
                c.peers
                    .iter()
                    .map(|p| {
                        let cap = find_cap(p.node_id.as_str(), &p.label);
                        anvil_iso::DaemonPeerViz {
                            node_id: p.node_id.to_string(),
                            label: p.label.clone(),
                            role: p.role.clone(),
                            mesh_provider: c.mesh.provider.to_string(),
                            online: p.online,
                            os: p.platform.os.clone(),
                            environment: p.platform.environment.clone(),
                            capabilities: p.platform.capabilities.clone(),
                            harnesses: p.harnesses.clone(),
                            cpu_pct: cap.and_then(|m| m.cpu_usage_percent.map(|v| v.round() as u32)),
                            mem_pct: cap.and_then(|m| m.mem_used_percent.map(|v| v.round() as u32)),
                            disk_pct: cap.and_then(|m| m.disk_used_percent.map(|v| v.round() as u32)),
                            active_builders: cap.map(|m| m.active_agents.len()).unwrap_or(0),
                            active_builders_known: Some(
                                cap.is_some_and(|m| m.active_builders_known),
                            ),
                            waiting_agents: cap.map(|m| m.waiting_agents_count).unwrap_or(0),
                            pressure_level: cap.map(|m| format!("{:?}", m.pressure_level).to_lowercase()),
                            availability_label: cap.map(|m| m.estimated_availability.clone()),
                            quota_summary: summarize_quotas(cap),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let self_plat = cluster
            .as_ref()
            .map(|c| c.self_platform.clone())
            .unwrap_or_else(|| health.platform.clone());
        let self_harnesses = cluster
            .as_ref()
            .map(|c| c.self_harnesses.clone())
            .unwrap_or_default();
        let self_cap = find_cap(health.node.node_id.as_str(), &health.node.label);
        Some(anvil_iso::DaemonTopologyViz {
            attached: true,
            role: health.role.as_str().to_string(),
            term: health.role.term(),
            node_id: health.node.node_id.to_string(),
            node_label: health.node.label,
            mesh_provider: health.mesh_provider,
            self_os: self_plat.os,
            self_environment: self_plat.environment,
            self_capabilities: self_plat.capabilities,
            self_harnesses,
            self_cpu_pct: self_cap.and_then(|m| m.cpu_usage_percent.map(|v| v.round() as u32)),
            self_mem_pct: self_cap.and_then(|m| m.mem_used_percent.map(|v| v.round() as u32)),
            self_disk_pct: self_cap.and_then(|m| m.disk_used_percent.map(|v| v.round() as u32)),
            self_active_builders: self_cap.map(|m| m.active_agents.len()).unwrap_or(0),
            self_active_builders_known: Some(self_cap.is_some_and(|m| m.active_builders_known)),
            self_waiting_agents: self_cap.map(|m| m.waiting_agents_count).unwrap_or(0),
            self_pressure_level: self_cap.map(|m| format!("{:?}", m.pressure_level).to_lowercase()),
            self_availability_label: self_cap.map(|m| m.estimated_availability.clone()),
            self_quota_summary: summarize_quotas(self_cap),
            peers,
        })
    }

    /// Export the current live session as a genuine timestamped recording (`GET /api/recording`).
    pub async fn export_recording(&self) -> RecordedSimulationDto {
        let (events, event_offsets_ms) = self.event_log.read().await.non_tick_events_and_offsets();
        let duration_ms = event_offsets_ms.last().copied().unwrap_or(0);
        let burst_config = self.inner.read().await.burst_config;
        let (global_context, global_context_prompt) = self.current_global_context().await;
        let daemon_topology = self.current_daemon_topology().await;
        let now_ms = unix_now_ms();
        let id = format!("run-{now_ms}");
        let mut tags = vec!["live".to_string()];
        if let Some(ref topo) = daemon_topology {
            if !topo.peers.is_empty() {
                tags.push("peer-cluster".to_string());
            }
            if !topo.node_label.is_empty() {
                tags.push(topo.node_label.clone());
            }
        }
        RecordedSimulationDto {
            id,
            name: format!("Live Run ({} events)", events.len()),
            description: "Captured Anvil Iso Studio run recording with full event trace and cluster topology.".to_string(),
            source: "live_capture".to_string(),
            tags,
            recorded_at_unix_ms: now_ms,
            duration_ms,
            event_count: events.len(),
            llm_status: self.llm_status.clone(),
            burst_config,
            global_context_prompt,
            global_context,
            daemon_topology,
            events,
            event_offsets_ms,
        }
    }

    /// List all persistently saved run recordings on disk (newest-first).
    pub async fn list_saved_recordings(
        &self,
    ) -> Result<Vec<crate::recordings::SavedRecordingMetaDto>, String> {
        let store = self.recordings.clone();
        tokio::task::spawn_blocking(move || store.list())
            .await
            .map_err(|e| format!("list recordings join error: {e}"))?
    }

    /// Load a single persistently saved recording by ID for replay in Studio.
    pub async fn get_saved_recording(&self, id: String) -> Result<RecordedSimulationDto, String> {
        let store = self.recordings.clone();
        tokio::task::spawn_blocking(move || store.load(&id))
            .await
            .map_err(|e| format!("load recording join error: {e}"))?
    }

    /// Save the current live session to the persistent Recordings library on disk.
    pub async fn save_current_recording(
        &self,
        name: Option<String>,
        description: Option<String>,
        source: Option<String>,
        extra_tags: Vec<String>,
    ) -> Result<crate::recordings::SavedRecordingMetaDto, String> {
        let mut rec = self.export_recording().await;
        if let Some(n) = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            let slug = crate::recordings::sanitize_recording_id(&n);
            let ts_suffix = rec.recorded_at_unix_ms % 100_000;
            rec.id = format!("{slug}-{ts_suffix}");
            rec.name = n;
        }
        if let Some(d) = description
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            rec.description = d;
        }
        if let Some(src) = source
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            rec.source = src;
        }
        for t in extra_tags {
            let clean = t.trim().to_string();
            if !clean.is_empty() && !rec.tags.contains(&clean) {
                rec.tags.push(clean);
            }
        }
        let store = self.recordings.clone();
        tokio::task::spawn_blocking(move || store.save(&rec))
            .await
            .map_err(|e| format!("save recording join error: {e}"))?
    }

    /// Save a fresh Remote Machine Worker (`ubuntu-wsl` Leader ⇄ `archlinux-wsl` Worker)
    /// architectural walkthrough recording into the persistent library so the operator can inspect
    /// remote worker dispatch, Mesh RPC, diff verification, and `HOST OFFLINE` recovery in Viz.
    pub async fn save_remote_worker_walkthrough_recording(
        &self,
    ) -> Result<crate::recordings::SavedRecordingMetaDto, String> {
        let rec = crate::recordings::build_remote_machine_worker_walkthrough_recording();
        let store = self.recordings.clone();
        tokio::task::spawn_blocking(move || store.save(&rec))
            .await
            .map_err(|e| format!("save remote worker walkthrough join error: {e}"))?
    }

    /// Permanently delete a saved recording file from disk.
    pub async fn delete_saved_recording(&self, id: String) -> Result<bool, String> {
        let store = self.recordings.clone();
        tokio::task::spawn_blocking(move || store.delete_permanently(&id))
            .await
            .map_err(|e| format!("delete recording join error: {e}"))?
    }

    async fn active_archive_profile_context(&self) -> (String, String, u64, u64) {
        if let Some(ref cli) = self.daemon_client
            && let Ok(cat) = cli.list_profiles().await
        {
            let pid = if cat.active_profile_id.trim().is_empty() {
                anvil_protocol::DEFAULT_PROFILE_ID.to_string()
            } else {
                cat.active_profile_id.trim().to_string()
            };
            let pname = if cat.active_profile_name.trim().is_empty() {
                anvil_protocol::DEFAULT_PROFILE_NAME.to_string()
            } else {
                cat.active_profile_name.trim().to_string()
            };
            let log_max = self.event_log.read().await.max_daemon_seq;
            let head_seq = self.latest_pump_seq.load(Ordering::SeqCst).max(log_max);
            return (pid, pname, cat.state_epoch, head_seq);
        }
        (
            "standalone".to_string(),
            "Standalone".to_string(),
            0,
            0,
        )
    }

    /// Return current live event-stream metrics, active archive watermark, and saved archive bundles.
    pub async fn archive_overview(&self) -> Result<EventArchiveOverviewDto, String> {
        let (profile_id, profile_name, state_epoch, head_seq) =
            self.active_archive_profile_context().await;
        let (active_event_count, baseline_event_count, active_approx_bytes) = {
            let guard = self.event_log.read().await;
            let approx = serde_json::to_vec(&guard.events)
                .map(|b| b.len())
                .unwrap_or(0);
            (guard.events.len(), guard.baseline_count, approx)
        };
        let active_new_event_count = active_event_count.saturating_sub(baseline_event_count);
        let archive_state = match self.archive_state.read().await.clone() {
            Some(st) => Some(st),
            None => {
                let store = self.archives.clone();
                let pid = profile_id.clone();
                tokio::task::spawn_blocking(move || store.load_profile_state(&pid))
                    .await
                    .ok()
                    .flatten()
                    .filter(|st| st.state_epoch == state_epoch)
            }
        };
        let archives = self.list_event_archives().await?;
        Ok(EventArchiveOverviewDto {
            active_event_count,
            baseline_event_count,
            active_new_event_count,
            active_approx_bytes,
            daemon_attached: self.daemon_client.is_some(),
            profile_id,
            profile_name,
            state_epoch,
            head_seq,
            archive_state,
            archives,
        })
    }

    /// List all persistently saved Event Archive bundles (newest-first, fast sidecar metadata read).
    pub async fn list_event_archives(
        &self,
    ) -> Result<Vec<crate::archives::EventArchiveMetaDto>, String> {
        let store = self.archives.clone();
        tokio::task::spawn_blocking(move || store.list_archives())
            .await
            .map_err(|e| format!("list event archives join error: {e}"))?
    }

    /// Load & decompress one archived event bundle by ID for read-only Iso Replay or JSON download.
    pub async fn get_event_archive(&self, id: String) -> Result<RecordedSimulationDto, String> {
        let store = self.archives.clone();
        tokio::task::spawn_blocking(move || store.load_archive(&id))
            .await
            .map_err(|e| format!("load event archive join error: {e}"))?
    }

    /// Permanently delete a saved Event Archive bundle file from disk.
    pub async fn delete_event_archive(&self, id: String) -> Result<bool, String> {
        let store = self.archives.clone();
        tokio::task::spawn_blocking(move || store.delete_archive(&id))
            .await
            .map_err(|e| format!("delete event archive join error: {e}"))?
    }

    /// Archive older Iso events into a compressed replayable bundle on disk, compact the live
    /// timeline down to a minimal state baseline (plus optional `keep_recent` tail events),
    /// persist the daemon sequence watermark so restarts & refreshes skip archived history, and
    /// broadcast the fresh lightweight snapshot to all connected Studio tabs.
    pub async fn archive_events(
        &self,
        name: Option<String>,
        note: Option<String>,
        keep_recent: usize,
    ) -> Result<ArchiveEventsResultDto, String> {
        Box::pin(self.archive_events_inner(name, note, keep_recent)).await
    }

    async fn archive_events_inner(
        &self,
        name: Option<String>,
        note: Option<String>,
        keep_recent: usize,
    ) -> Result<ArchiveEventsResultDto, String> {
        let (profile_id, profile_name, state_epoch, _daemon_head_seq) =
            self.active_archive_profile_context().await;
        let pump_seq_before_snapshot = self.latest_pump_seq.load(Ordering::SeqCst);

        let (
            orig_len,
            prev_baseline_count,
            max_seen_seq,
            split_idx,
            archived_events,
            archived_offsets,
            from_seq,
            max_archived_seq,
        ) = {
            let guard = self.event_log.read().await;
            let orig_len = guard.events.len();
            let prev_baseline = guard.baseline_count.min(orig_len);
            if orig_len == 0 {
                return Err("No live events available to archive yet.".to_string());
            }
            let mut split = if keep_recent == 0 {
                orig_len
            } else {
                orig_len.saturating_sub(keep_recent)
            };
            // Never split two VizEvents produced from the same durable daemon sequence number.
            while split > 0
                && split < orig_len
                && guard.daemon_seqs[split - 1].is_some()
                && guard.daemon_seqs[split - 1] == guard.daemon_seqs[split]
            {
                split -= 1;
            }
            if split == 0 {
                return Err(format!(
                    "Only {orig_len} live event(s) exist — fewer than keep_recent ({keep_recent})."
                ));
            }
            if split <= prev_baseline {
                return Err(if keep_recent == 0 {
                    "Live timeline is already compacted to its baseline with 0 new events to archive."
                        .to_string()
                } else {
                    format!(
                        "Only {} new event(s) beyond the current baseline — fewer than keep_recent ({keep_recent}).",
                        orig_len.saturating_sub(prev_baseline)
                    )
                });
            }

            let mut evs = Vec::with_capacity(split);
            let mut offs = Vec::with_capacity(split);
            for i in 0..split {
                if !matches!(guard.events[i], VizEvent::BurstWindowTick { .. }) {
                    evs.push(guard.events[i].clone());
                    offs.push(guard.offsets_ms.get(i).copied().unwrap_or(0));
                }
            }
            let mut first_seq: Option<u64> = None;
            let mut last_seq: u64 = 0;
            for i in prev_baseline..split {
                if let Some(s) = guard.daemon_seqs.get(i).copied().flatten() {
                    if first_seq.is_none() {
                        first_seq = Some(s);
                    }
                    last_seq = last_seq.max(s);
                }
            }
            (
                orig_len,
                prev_baseline,
                guard.max_daemon_seq,
                split,
                evs,
                offs,
                first_seq.unwrap_or(0),
                last_seq,
            )
        };

        let archived_new_count = split_idx.saturating_sub(prev_baseline_count);
        let cutoff_seq = if keep_recent == 0 {
            pump_seq_before_snapshot
                .max(max_seen_seq)
                .max(max_archived_seq)
        } else {
            max_archived_seq
        };
        let to_seq = cutoff_seq.max(max_archived_seq);

        let now_ms = unix_now_ms();
        let duration_ms = archived_offsets.last().copied().unwrap_or(0);
        let burst_config = self.inner.read().await.burst_config;
        let (global_context, global_context_prompt) = self.current_global_context().await;
        let daemon_topology = self.current_daemon_topology().await;

        let resolved_name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                if from_seq > 0 && to_seq >= from_seq {
                    format!(
                        "{profile_name} Archive · {archived_new_count} events (#{from_seq}–#{to_seq})"
                    )
                } else {
                    format!("{profile_name} Archive · {archived_new_count} events")
                }
            });
        let slug = crate::recordings::sanitize_recording_id(&resolved_name);
        let id = format!("arch-{}-{}", &slug[..slug.len().min(52)], now_ms % 1_000_000);
        let resolved_note = note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                format!(
                    "Archived {archived_new_count} Iso event(s) from profile '{profile_name}' so refreshes stay fast."
                )
            });

        let mut tags = vec!["archive".to_string(), profile_id.clone()];
        if let Some(ref topo) = daemon_topology
            && !topo.node_label.trim().is_empty()
        {
            tags.push(topo.node_label.clone());
        }

        let rec = RecordedSimulationDto {
            id: id.clone(),
            name: resolved_name,
            description: resolved_note.clone(),
            source: "event_archive".to_string(),
            tags,
            recorded_at_unix_ms: now_ms,
            duration_ms,
            event_count: archived_events.len(),
            llm_status: self.llm_status.clone(),
            burst_config,
            global_context_prompt,
            global_context,
            daemon_topology,
            events: archived_events,
            event_offsets_ms: archived_offsets,
        };

        let prev_state = match self.archive_state.read().await.clone() {
            Some(st) => Some(st),
            None => {
                let store = self.archives.clone();
                let pid = profile_id.clone();
                tokio::task::spawn_blocking(move || store.load_profile_state(&pid))
                    .await
                    .ok()
                    .flatten()
            }
        }
        .filter(|s| s.state_epoch == state_epoch);

        let store = self.archives.clone();
        let pid_clone = profile_id.clone();
        let pname_clone = profile_name.clone();
        let (meta, next_state, baseline_events) = tokio::task::spawn_blocking(move || {
            let baseline_events = anvil_iso::compact_viz_events_baseline(
                &rec.events,
                &anvil_iso::BaselineCompactOptions::default(),
            );
            let meta = store.save_archive(
                &rec,
                crate::archives::ArchiveBuildMeta {
                    note: resolved_note,
                    profile_id: pid_clone.clone(),
                    profile_name: pname_clone,
                    state_epoch,
                    from_seq,
                    to_seq,
                    archived_event_count: archived_new_count,
                    baseline_event_count: baseline_events.len(),
                },
            )?;
            let next_state = crate::archives::ProfileArchiveStateDto {
                profile_id: pid_clone,
                state_epoch,
                cutoff_seq,
                total_archived_events: prev_state
                    .as_ref()
                    .map(|p| p.total_archived_events)
                    .unwrap_or(0)
                    .saturating_add(archived_new_count),
                archive_count: prev_state
                    .as_ref()
                    .map(|p| p.archive_count)
                    .unwrap_or(0)
                    .saturating_add(1),
                baseline_event_count: baseline_events.len(),
                last_archived_at_unix_ms: meta.archived_at_unix_ms,
                last_archive_id: Some(meta.id.clone()),
            };
            store.save_profile_checkpoint(&next_state, &baseline_events)?;
            Ok::<_, String>((meta, next_state, baseline_events))
        })
        .await
        .map_err(|e| format!("archive events join error: {e}"))??;

        let baseline_event_count = baseline_events.len();
        let (active_event_count, kept_recent_count) = {
            let mut guard = self.event_log.write().await;
            let cur_len = guard.events.len();
            let mut tail: Vec<(VizEvent, Option<u64>)> = Vec::with_capacity(
                cur_len.saturating_sub(split_idx),
            );
            for i in split_idx..cur_len {
                let ev = guard.events[i].clone();
                let seq = guard.daemon_seqs.get(i).copied().flatten();
                // Keep both the requested recent tail (`split_idx..orig_len`) AND any new live
                // events (`orig_len..cur_len`) that arrived while disk compression ran!
                if i < orig_len || seq.is_none_or(|s| s > cutoff_seq) {
                    tail.push((ev, seq));
                }
            }
            let kept = tail.len();
            guard.replace_with_baseline_and_events(baseline_events, tail, cutoff_seq);
            (guard.events.len(), kept)
        };
        *self.archive_state.write().await = Some(next_state.clone());

        let snap = self.snapshot().await;
        let _ = self.wire_tx.send(snap);

        Ok(ArchiveEventsResultDto {
            archive: meta,
            archive_state: next_state,
            active_event_count,
            baseline_event_count,
            kept_recent_count,
        })
    }

    /// Clear the active profile's Event Archive watermark and reload full durable daemon history
    /// (batched cleanly, without touching saved archive files on disk).
    pub async fn clear_event_archive_watermark(&self) -> Result<bool, String> {
        let (profile_id, _, _, _) = self.active_archive_profile_context().await;
        let store = self.archives.clone();
        let pid_clone = profile_id.clone();
        let cleared = tokio::task::spawn_blocking(move || store.clear_profile_checkpoint(&pid_clone))
            .await
            .map_err(|e| format!("clear archive watermark join error: {e}"))??;
        *self.archive_state.write().await = None;

        if self.daemon_client.is_some() {
            let mut state_rx = self.daemon_state_loaded_tx.subscribe();
            let prev_gen = *state_rx.borrow_and_update();
            self.archive_reload_notify.notify_one();
            let _ = tokio::time::timeout(
                Duration::from_secs(20),
                state_rx.wait_for(|&g| g > prev_gen),
            )
            .await;
            return Ok(true);
        }
        let snap = self.snapshot().await;
        let _ = self.wire_tx.send(snap);
        Ok(cleared)
    }

    pub async fn runtime_mode(&self) -> StudioRuntimeModeDto {
        self.runtime_mode.read().await.clone()
    }

    /// ANV-01: Automatically isolate any simulation run from production by creating & switching to
    /// a dedicated blank simulation profile on the daemon instead of wiping `main`.
    async fn isolate_simulation_profile(
        &self,
        slug: &str,
        display_name: &str,
    ) -> Result<StudioRuntimeModeDto, String> {
        if let Some(ref cli) = self.daemon_client {
            let existing_prev = match self.runtime_mode.read().await.clone() {
                StudioRuntimeModeDto::Simulation {
                    previous_profile_id,
                    previous_profile_name,
                    ..
                } => (previous_profile_id, previous_profile_name),
                StudioRuntimeModeDto::Live => {
                    let cat = cli.list_profiles().await?;
                    (Some(cat.active_profile_id), Some(cat.active_profile_name))
                }
            };
            let ts = unix_now_ms() % 1_000_000;
            let profile_name = format!("Sim: {display_name} ({ts})");
            let mut state_rx = self.daemon_state_loaded_tx.subscribe();
            let prev_gen = *state_rx.borrow_and_update();
            let catalog = cli
                .create_profile(
                    profile_name,
                    Some(format!(
                        "Auto-isolated simulation profile for '{display_name}' (preserves production profile untouched)."
                    )),
                    vec![
                        "simulation".to_string(),
                        "isolated".to_string(),
                        slug.to_string(),
                    ],
                    anvil_protocol::ProfileSeedMode::Blank,
                    None,
                    None,
                    true,
                )
                .await?;
            let _ = tokio::time::timeout(
                Duration::from_millis(2500),
                state_rx.wait_for(|&g| g > prev_gen),
            )
            .await;
            let mode = StudioRuntimeModeDto::Simulation {
                simulation_name: display_name.to_string(),
                isolated_profile_id: Some(catalog.active_profile_id.clone()),
                previous_profile_id: existing_prev.0,
                previous_profile_name: existing_prev.1,
            };
            *self.runtime_mode.write().await = mode.clone();
            let _ = self.wire_tx.send(ServerWireMsg::RuntimeModeUpdated {
                runtime_mode: mode.clone(),
            });
            return Ok(mode);
        }

        // Standalone in-memory Studio: reset standalone shell and mark simulation mode.
        let _ = self.reset().await?;
        let mode = StudioRuntimeModeDto::Simulation {
            simulation_name: display_name.to_string(),
            isolated_profile_id: None,
            previous_profile_id: None,
            previous_profile_name: None,
        };
        *self.runtime_mode.write().await = mode.clone();
        let _ = self.wire_tx.send(ServerWireMsg::RuntimeModeUpdated {
            runtime_mode: mode.clone(),
        });
        Ok(mode)
    }

    /// Exit isolated simulation mode and switch back to the operator's prior production profile.
    pub async fn exit_simulation_isolation(
        &self,
        delete_sim_profile: bool,
    ) -> Result<StudioRuntimeModeDto, String> {
        if let Some(handle) = self.sim_task.lock().await.take() {
            handle.abort();
        }
        {
            let mut st = self.sim_status.write().await;
            if st.running {
                st.running = false;
                st.state = "stopped".to_string();
                st.phase = "Stopped and exited simulation isolation".to_string();
                st.finished_at_unix_ms = Some(unix_now_ms());
            }
        }
        let current = self.runtime_mode.read().await.clone();
        if let StudioRuntimeModeDto::Simulation {
            isolated_profile_id,
            previous_profile_id,
            ..
        } = current
            && let Some(ref cli) = self.daemon_client
        {
            let target_profile = previous_profile_id
                .unwrap_or_else(|| anvil_protocol::DEFAULT_PROFILE_ID.to_string());
            let mut state_rx = self.daemon_state_loaded_tx.subscribe();
            let prev_gen = *state_rx.borrow_and_update();
            let _ = cli.switch_profile(&target_profile).await?;
            let _ = tokio::time::timeout(
                Duration::from_millis(2500),
                state_rx.wait_for(|&g| g > prev_gen),
            )
            .await;
            if delete_sim_profile
                && let Some(sim_pid) = isolated_profile_id
                && sim_pid != target_profile
                && sim_pid != anvil_protocol::DEFAULT_PROFILE_ID
            {
                let _ = cli.delete_profile(&sim_pid).await;
            }
            if let Ok(catalog) = cli.list_profiles().await {
                let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated { catalog });
            }
        }
        *self.runtime_mode.write().await = StudioRuntimeModeDto::Live;
        let _ = self.wire_tx.send(ServerWireMsg::RuntimeModeUpdated {
            runtime_mode: StudioRuntimeModeDto::Live,
        });
        Ok(StudioRuntimeModeDto::Live)
    }

    /// Verify completion evidence on one project's authoritative stack (ANV-12).
    async fn verify_project_completion_expectations(
        &self,
        project_id: &str,
        min_completed: usize,
        dispatched: bool,
    ) -> Vec<SimulationExpectationDto> {
        let mut out = Vec::new();
        out.push(SimulationExpectationDto {
            id: format!("{project_id}:dispatched"),
            label: format!("{project_id} builder dispatched"),
            passed: dispatched,
            detail: if dispatched {
                "Observed FeederDispatched / WorkCompleted".to_string()
            } else {
                "Builder was never dispatched before deadline".to_string()
            },
        });
        match self.project_stack_live(&ProjectId::new(project_id)).await {
            Some(stack) => {
                let completed = stack
                    .recent_terminal
                    .iter()
                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                    .count();
                let failed = stack
                    .recent_terminal
                    .iter()
                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                    .count();
                let cancelled = stack
                    .recent_terminal
                    .iter()
                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Cancelled)
                    .count();
                let drained = stack.active.is_none() && stack.queued.is_empty();
                out.push(SimulationExpectationDto {
                    id: format!("{project_id}:completed"),
                    label: format!("{project_id} completed >= {min_completed} task(s)"),
                    passed: completed >= min_completed && failed == 0,
                    detail: format!(
                        "completed={completed}, failed={failed}, cancelled={cancelled}"
                    ),
                });
                out.push(SimulationExpectationDto {
                    id: format!("{project_id}:drained"),
                    label: format!("{project_id} stack drained"),
                    passed: drained && completed >= min_completed,
                    detail: if drained {
                        format!("active=none, queued=0, completed={completed}")
                    } else {
                        format!(
                            "active={}, queued={} remaining",
                            stack
                                .active
                                .as_ref()
                                .map(|w| w.id.as_str())
                                .unwrap_or("none"),
                            stack.queued.len()
                        )
                    },
                });
            }
            None => {
                out.push(SimulationExpectationDto {
                    id: format!("{project_id}:exists"),
                    label: format!("{project_id} registered on daemon"),
                    passed: false,
                    detail: format!("Project `{project_id}` was not found in authoritative state"),
                });
            }
        }
        out
    }

    async fn finish_simulation_task(
        &self,
        title: &str,
        slug: &str,
        extra_tags: Vec<String>,
        outcome: SimulationRunOutcome,
    ) {
        let event_count = self.event_log.read().await.events.len();
        let failed_expectations = outcome.failed_expectations();
        let saved_recording_id = if event_count > 0 {
            let rec_name = match outcome.state.as_str() {
                "completed" => title.to_string(),
                "timed_out" => format!("[TIMED OUT] {title}"),
                "partial" => format!("[PARTIAL] {title}"),
                _ => format!("[FAILED] {title}"),
            };
            let mut tags = vec![
                "simulation".to_string(),
                slug.to_string(),
                outcome.state.clone(),
            ];
            if outcome.state != "completed" {
                tags.push("diagnostic".to_string());
            }
            for t in extra_tags {
                if !tags.contains(&t) {
                    tags.push(t);
                }
            }
            let desc = if failed_expectations.is_empty() {
                outcome.summary.clone()
            } else {
                format!(
                    "{}\nFailed expectations:\n- {}",
                    outcome.summary,
                    failed_expectations.join("\n- ")
                )
            };
            self.save_current_recording(
                Some(rec_name),
                Some(desc),
                Some("simulation".to_string()),
                tags,
            )
            .await
            .ok()
            .map(|meta| meta.id)
        } else {
            None
        };

        let mut st = self.sim_status.write().await;
        st.running = false;
        st.state = outcome.state;
        st.act = outcome.act;
        st.phase = outcome.summary;
        st.finished_at_unix_ms = Some(unix_now_ms());
        st.event_count = event_count;
        st.error = outcome.error;
        st.expectations = outcome.expectations;
        st.failed_expectations = failed_expectations;
        st.recording_id = saved_recording_id;
    }

    pub async fn simulation_status(&self) -> SimulationStatusDto {
        let mut status = self.sim_status.read().await.clone();
        status.event_count = self.event_log.read().await.events.len();
        status
    }

    pub async fn stop_simulation(&self) -> SimulationStatusDto {
        if let Some(handle) = self.sim_task.lock().await.take() {
            handle.abort();
        }
        let mut st = self.sim_status.write().await;
        if st.running {
            st.running = false;
            st.state = "stopped".to_string();
            st.phase = "Stopped by operator".to_string();
            st.finished_at_unix_ms = Some(unix_now_ms());
        }
        st.event_count = self.event_log.read().await.events.len();
        st.clone()
    }

    /// Start a 100% real, zero-skip 4-act full-lifecycle simulation inside an auto-isolated
    /// simulation profile (ANV-01) driving the live LLM Categorizer, `? Lookback AI`, `Q AI`,
    /// `Project Manager`, `Codex` builder, `Outbound Chat Bus` Composer, and `agent_settled` checkpoints.
    pub async fn start_full_lifecycle_simulation(&self) -> Result<SimulationStatusDto, String> {
        if !self.llm_status.configured {
            return Err("Cannot run live simulation: no real LLM provider is configured.".to_string());
        }

        if let Some(prev) = self.sim_task.lock().await.take() {
            prev.abort();
        }

        // ANV-01: Auto-isolate in a fresh simulation profile instead of wiping production.
        self.isolate_simulation_profile("full-lifecycle", "Full Lifecycle")
            .await?;
        {
            let workers = self.inner.read().await.workers.clone();
            for slug in ["pulsecheck", "notes-cli"] {
                let path = workers.scratch_workspace_path(&ProjectId::new(slug));
                if std::path::Path::new(&path).exists() {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }

        let started_ms = unix_now_ms();
        {
            let mut st = self.sim_status.write().await;
            *st = SimulationStatusDto {
                running: true,
                state: "running".to_string(),
                act: 1,
                total_acts: 4,
                phase: "Act 1/4 · Unnamed idea from zero → ? Clarify".to_string(),
                started_at_unix_ms: Some(started_ms),
                finished_at_unix_ms: None,
                event_count: 0,
                error: None,
                expectations: Vec::new(),
                failed_expectations: Vec::new(),
                recording_id: None,
            };
        }

        let bridge = self.clone();
        let handle = tokio::spawn(async move {
            let outcome = bridge.run_full_lifecycle_acts().await;
            bridge
                .finish_simulation_task(
                    "Full Lifecycle Simulation",
                    "full-lifecycle",
                    vec![],
                    outcome,
                )
                .await;
        });

        *self.sim_task.lock().await = Some(handle);
        Ok(self.simulation_status().await)
    }

    async fn set_sim_phase(&self, act: u8, phase: impl Into<String>) {
        let mut st = self.sim_status.write().await;
        st.act = act;
        st.phase = phase.into();
    }

    async fn run_full_lifecycle_acts(&self) -> SimulationRunOutcome {
        // Subscribe BEFORE Act 1 so we never miss an event.
        let mut rx = self.subscribe();
        let mut expectations: Vec<SimulationExpectationDto> = Vec::new();

        // ── ACT 1: Clean Slate (0 projects, 0 history) → Unnamed Idea → ? Clarify ──
        self.set_sim_phase(
            1,
            "Act 1/4 · Unnamed idea from zero → waiting for ? Clarify reply",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "I want to build a tiny zero-dependency Rust CLI that parses simple `service=ok|down` lines and prints an aligned health table, with unit tests."
                    .to_string(),
                None,
            )
            .await
        {
            expectations.push(SimulationExpectationDto {
                id: "act1:ingest".into(),
                label: "Act 1 message accepted".into(),
                passed: false,
                detail: err.clone(),
            });
            return evaluate_simulation_outcome(1, false, Some(err), expectations, String::new());
        }
        let act1_ok = wait_for_wire_event(&mut rx, Duration::from_secs(90), |ev| {
            matches!(ev, VizEvent::OutboundDelivered { .. })
        })
        .await
        .is_some();
        expectations.push(SimulationExpectationDto {
            id: "act1:clarify_reply".into(),
            label: "Act 1 (? Clarify) outbound reply delivered".into(),
            passed: act1_ok,
            detail: if act1_ok {
                "Delivered clarification reply".into()
            } else {
                "Timed out after 90s waiting for ? Clarify reply".into()
            },
        });
        if !act1_ok {
            return evaluate_simulation_outcome(1, true, None, expectations, String::new());
        }

        tokio::time::sleep(Duration::from_millis(900)).await;

        // ── ACT 2: Rapid 2-Message Voice Self-Correction Burst → Project + Git + KB + Stack + Live Codex Builder ──
        self.set_sim_phase(
            2,
            "Act 2/4 · Rapid self-correction burst → creating pulsecheck, git init, KB & live Codex builder",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "Call it pulsecheck — actually let's write it as a quick Python script first with two small tasks: scaffold the parser and table printer, then add a --json flag."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(2, false, Some(err), expectations, String::new());
        }
        tokio::time::sleep(Duration::from_millis(450)).await;
        if let Err(err) = self
            .ingest_message(
                "Wait scratch Python, definitely stick to zero-dependency Rust 2024 with cargo test. Put the `name=ok|down` parser + aligned table CLI with unit tests as task 1, and the `--json` output flag with unit tests as task 2 — keep both small and focused. Record the Rust-only decision in the KB, initialize a scratch git repo, switch the builder harness to codex, and start building task 1 now."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(2, false, Some(err), expectations, String::new());
        }

        // Wait until pulsecheck actually dispatches the builder AND we observe real builder activity (mid-run!).
        let act2_deadline = Instant::now() + Duration::from_secs(180);
        let mut dispatched = false;
        let mut tool_activities = 0usize;
        let mut completed_count = 0usize;
        let mut saw_act2_reply_at: Option<Instant> = None;
        let mut nudged_start = false;

        while Instant::now() < act2_deadline {
            let remaining = act2_deadline.saturating_duration_since(Instant::now());
            let step_wait = remaining.min(Duration::from_secs(2));
            match tokio::time::timeout(step_wait, rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                        if project_id == "pulsecheck" =>
                    {
                        dispatched = true;
                        self.set_sim_phase(
                            2,
                            "Act 2/4 · pulsecheck dispatched to Codex — waiting for live builder activity",
                        )
                        .await;
                    }
                    VizEvent::BuilderToolActivity { project_id, .. }
                        if project_id == "pulsecheck" =>
                    {
                        tool_activities += 1;
                    }
                    VizEvent::WorkCompleted { project_id, .. }
                        if project_id == "pulsecheck" =>
                    {
                        completed_count += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if saw_act2_reply_at.is_none() => {
                        saw_act2_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        2,
                        false,
                        Some("Event stream closed during Act 2".to_string()),
                        expectations,
                        String::new(),
                    );
                }
                _ => {}
            }

            if (dispatched && tool_activities >= 2) || completed_count >= 1 {
                break;
            }

            if !dispatched
                && !nudged_start
                && saw_act2_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(12))
            {
                nudged_start = true;
                self.set_sim_phase(
                    2,
                    "Act 2/4 · Follow-up turn to initialize scratch git and start Codex builder",
                )
                .await;
                let _ = self
                    .ingest_message(
                        "Go ahead and initialize the scratch git repo for pulsecheck, set the builder harness to codex, and start building wi-1 right now."
                            .to_string(),
                        None,
                    )
                    .await;
            }
        }

        if !dispatched && completed_count == 0 {
            expectations.extend(
                self.verify_project_completion_expectations("pulsecheck", 1, false)
                    .await,
            );
            return evaluate_simulation_outcome(2, true, None, expectations, String::new());
        }

        // ── ACT 3: Mid-Build Multi-Intent (General Q + 2nd Project `notes-cli` + Non-Interrupting Queue → Composer) ──
        self.set_sim_phase(
            3,
            "Act 3/4 · Mid-build multi-intent (General Q + notes-cli + queued pulsecheck item → Outbound Composer)",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "Quick question: what projects and tasks are on our stacks right now? Also create a second project called notes-cli for local markdown notes with one queued task to design its CLI flags — don't initialize git or start building notes-cli yet. And on pulsecheck, queue one low-priority follow-up task after the current stack to return exit code 2 on malformed input lines with a unit test."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(3, false, Some(err), expectations, String::new());
        }

        let saw_act3_burst = wait_for_wire_event(&mut rx, Duration::from_secs(30), |ev| {
            matches!(
                ev,
                VizEvent::BurstFlushed { coalesced_preview, .. }
                    if coalesced_preview.contains("notes-cli")
            )
        })
        .await
        .is_some();
        let mut saw_act3_reply = false;
        if saw_act3_burst {
            let act3_deadline = Instant::now() + Duration::from_secs(120);
            while Instant::now() < act3_deadline {
                let remaining = act3_deadline.saturating_duration_since(Instant::now());
                match tokio::time::timeout(remaining, rx.recv()).await {
                    Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                        VizEvent::WorkCompleted { project_id, .. }
                            if project_id == "pulsecheck" =>
                        {
                            completed_count += 1;
                        }
                        VizEvent::OutboundDelivered {
                            composed, items, ..
                        } => {
                            let mentions_act3 = *composed
                                || items.iter().any(|it| {
                                    it.project_id.as_deref() == Some("notes-cli")
                                        || it.source_component.contains("general")
                                });
                            if mentions_act3 {
                                saw_act3_reply = true;
                                break;
                            }
                        }
                        _ => {}
                    },
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    _ => break,
                }
            }
        }
        expectations.push(SimulationExpectationDto {
            id: "act3:multi_intent_reply".into(),
            label: "Act 3 multi-intent composed reply delivered".into(),
            passed: saw_act3_burst && saw_act3_reply,
            detail: if saw_act3_burst && saw_act3_reply {
                "Burst flushed and composed reply delivered".into()
            } else if !saw_act3_burst {
                "Timed out waiting for Act 3 burst flush".into()
            } else {
                "Timed out waiting for Act 3 composed reply".into()
            },
        });
        let notes_created = self
            .get_project_live(&ProjectId::new("notes-cli"))
            .await
            .ok()
            .flatten()
            .is_some();
        expectations.push(SimulationExpectationDto {
            id: "act3:notes_cli_created".into(),
            label: "Act 3 registered notes-cli project".into(),
            passed: notes_created,
            detail: if notes_created {
                "notes-cli present on authoritative daemon".into()
            } else {
                "notes-cli project was not registered".into()
            },
        });
        if !saw_act3_burst || !saw_act3_reply {
            expectations.extend(
                self.verify_project_completion_expectations("pulsecheck", 1, dispatched)
                    .await,
            );
            return evaluate_simulation_outcome(3, true, None, expectations, String::new());
        }

        // ── ACT 4: Real Builder Completion → Real `agent_settled` Checkpoints → Stack Drain ──
        self.set_sim_phase(
            4,
            "Act 4/4 · Codex completing pulsecheck stack via real agent_settled checkpoints",
        )
        .await;
        let act4_deadline = Instant::now() + Duration::from_secs(420);
        let mut drained_at: Option<Instant> = None;
        let mut timed_out = true;

        while Instant::now() < act4_deadline {
            if let Some(stack) = self.project_stack_live(&ProjectId::new("pulsecheck")).await {
                let done_on_stack = stack
                    .recent_terminal
                    .iter()
                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                    .count();
                let failed_on_stack = stack
                    .recent_terminal
                    .iter()
                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                    .count();
                completed_count = done_on_stack;
                if failed_on_stack > 0 && stack.active.is_none() && stack.queued.is_empty() {
                    timed_out = false;
                    break;
                }
                if completed_count >= 1 && stack.active.is_none() && stack.queued.is_empty() {
                    if drained_at.is_none() {
                        drained_at = Some(Instant::now());
                        self.set_sim_phase(
                            4,
                            format!(
                                "Act 4/4 · All {completed_count} pulsecheck tasks completed — letting final reply settle"
                            ),
                        )
                        .await;
                    }
                } else {
                    drained_at = None;
                }
            }

            if drained_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                timed_out = false;
                break;
            }

            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match event {
                    VizEvent::WorkCompleted {
                        project_id,
                        work_id,
                        ..
                    } if project_id == "pulsecheck" => {
                        let done_now = self
                            .project_stack_live(&ProjectId::new("pulsecheck"))
                            .await
                            .map(|s| {
                                s.recent_terminal
                                    .iter()
                                    .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                                    .count()
                            })
                            .unwrap_or(completed_count + 1);
                        completed_count = done_now;
                        self.set_sim_phase(
                            4,
                            format!(
                                "Act 4/4 · pulsecheck finished {work_id} ({completed_count} completed) — advancing stack"
                            ),
                        )
                        .await;
                    }
                    VizEvent::OutboundDelivered { .. } if drained_at.is_some() => {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        timed_out = false;
                        break;
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {}
            }
        }

        expectations.extend(
            self.verify_project_completion_expectations("pulsecheck", 1, dispatched)
                .await,
        );
        let total_events = self.event_log.read().await.events.len();
        evaluate_simulation_outcome(
            4,
            timed_out,
            None,
            expectations,
            format!(
                "Completed real 4-act simulation ({completed_count} pulsecheck tasks built & tested, {total_events} real events recorded)"
            ),
        )
    }

    /// Start a compact, 100% real 2-project parallel simulation (`slugify-cli` ∥ `wordcount-cli`)
    /// inside an auto-isolated simulation profile (ANV-01) with strict evidence checks (ANV-12).
    pub async fn start_parallel_two_simulation(&self) -> Result<SimulationStatusDto, String> {
        if !self.llm_status.configured {
            return Err("Cannot run live simulation: no real LLM provider is configured.".to_string());
        }
        if let Some(prev) = self.sim_task.lock().await.take() {
            prev.abort();
        }

        self.isolate_simulation_profile("parallel-two", "Parallel Two-Project")
            .await?;
        {
            let workers = self.inner.read().await.workers.clone();
            for slug in ["slugify-cli", "wordcount-cli"] {
                let path = workers.scratch_workspace_path(&ProjectId::new(slug));
                if std::path::Path::new(&path).exists() {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }

        let started_ms = unix_now_ms();
        {
            let mut st = self.sim_status.write().await;
            *st = SimulationStatusDto {
                running: true,
                state: "running".to_string(),
                act: 1,
                total_acts: 2,
                phase: "Act 1/2 · Launching slugify-cli & wordcount-cli in parallel".to_string(),
                started_at_unix_ms: Some(started_ms),
                finished_at_unix_ms: None,
                event_count: 0,
                error: None,
                expectations: Vec::new(),
                failed_expectations: Vec::new(),
                recording_id: None,
            };
        }

        let bridge = self.clone();
        let handle = tokio::spawn(async move {
            let outcome = bridge.run_parallel_two_acts().await;
            bridge
                .finish_simulation_task(
                    "Parallel Two-Project Simulation",
                    "parallel-two",
                    vec![],
                    outcome,
                )
                .await;
        });

        *self.sim_task.lock().await = Some(handle);
        Ok(self.simulation_status().await)
    }

    async fn run_parallel_two_acts(&self) -> SimulationRunOutcome {
        let mut rx = self.subscribe();

        // Act 1: Launch TWO independent Rust CLI projects simultaneously in one multi-project burst!
        self.set_sim_phase(
            1,
            "Act 1/2 · Creating slugify-cli & wordcount-cli and dispatching both builders in parallel",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "Create two tiny zero-dependency Rust 2024 CLI projects and start building both in parallel right now: 1) `slugify-cli` — reads text from stdin and prints a lowercase hyphenated URL slug, with 2 unit tests; 2) `wordcount-cli` — reads text from stdin and prints `lines=N words=M bytes=K`, with 2 unit tests. For BOTH projects: initialize a scratch git repo, switch the builder harness to codex, keep each implementation under 60 lines of Rust with `cargo test` passing, and dispatch `wi-1` immediately."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), Vec::new(), String::new());
        }

        let launch_deadline = Instant::now() + Duration::from_secs(150);
        let mut slugify_dispatched = false;
        let mut wordcount_dispatched = false;
        let mut saw_first_reply_at: Option<Instant> = None;
        let mut nudged_missing = false;

        while Instant::now() < launch_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                    | VizEvent::WorkCompleted { project_id, .. } => {
                        if project_id == "slugify-cli" {
                            slugify_dispatched = true;
                        } else if project_id == "wordcount-cli" {
                            wordcount_dispatched = true;
                        }
                        if slugify_dispatched && wordcount_dispatched {
                            break;
                        }
                    }
                    VizEvent::OutboundDelivered { .. } if saw_first_reply_at.is_none() => {
                        saw_first_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        1,
                        false,
                        Some("Event stream closed during parallel launch".to_string()),
                        Vec::new(),
                        String::new(),
                    );
                }
                _ => {}
            }

            if !(slugify_dispatched && wordcount_dispatched)
                && !nudged_missing
                && saw_first_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(14))
            {
                nudged_missing = true;
                let missing: Vec<&str> = [
                    (!slugify_dispatched).then_some("slugify-cli"),
                    (!wordcount_dispatched).then_some("wordcount-cli"),
                ]
                .into_iter()
                .flatten()
                .collect();
                if !missing.is_empty() {
                    self.set_sim_phase(
                        1,
                        format!(
                            "Act 1/2 · Nudging {} to initialize git & start builder in parallel",
                            missing.join(" & ")
                        ),
                    )
                    .await;
                    let _ = self
                        .ingest_message(
                            format!(
                                "Go ahead and initialize the scratch git repo and start building wi-1 with codex right now for {}.",
                                missing.join(" and ")
                            ),
                            None,
                        )
                        .await;
                }
            }
        }

        let launch_timed_out = !(slugify_dispatched && wordcount_dispatched);

        // Act 2: Ask non-blocking Q while waiting for both to complete.
        self.set_sim_phase(
            2,
            "Act 2/2 · slugify-cli ∥ wordcount-cli building concurrently — asking live Q status & waiting for both checkpoints",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _ = self
            .ingest_message(
                "Quick non-blocking status check: which projects are actively building right now?"
                    .to_string(),
                None,
            )
            .await;

        let done_deadline = Instant::now() + Duration::from_secs(300);
        let mut both_drained_at: Option<Instant> = None;
        let mut done_timed_out = true;

        while Instant::now() < done_deadline {
            let s_stack = self.project_stack_live(&ProjectId::new("slugify-cli")).await;
            let w_stack = self
                .project_stack_live(&ProjectId::new("wordcount-cli"))
                .await;
            let s_done = s_stack.as_ref().is_some_and(|s| {
                s.active.is_none()
                    && s.queued.is_empty()
                    && s.recent_terminal
                        .iter()
                        .any(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                    && !s
                        .recent_terminal
                        .iter()
                        .any(|w| w.status == anvil_projects::WorkItemStatus::Failed)
            });
            let w_done = w_stack.as_ref().is_some_and(|s| {
                s.active.is_none()
                    && s.queued.is_empty()
                    && s.recent_terminal
                        .iter()
                        .any(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                    && !s
                        .recent_terminal
                        .iter()
                        .any(|w| w.status == anvil_projects::WorkItemStatus::Failed)
            });
            let any_terminal_failed = [&s_stack, &w_stack].iter().any(|st| {
                st.as_ref().is_some_and(|s| {
                    s.active.is_none()
                        && s.queued.is_empty()
                        && s.recent_terminal
                            .iter()
                            .any(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                })
            });
            if any_terminal_failed {
                done_timed_out = false;
                break;
            }

            if s_done && w_done {
                if both_drained_at.is_none() {
                    both_drained_at = Some(Instant::now());
                    self.set_sim_phase(
                        2,
                        "Act 2/2 · Both slugify-cli & wordcount-cli completed — letting final reply settle",
                    )
                    .await;
                }
            } else {
                both_drained_at = None;
            }

            if both_drained_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                done_timed_out = false;
                break;
            }

            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { .. },
                    ..
                })) if both_drained_at.is_some() => {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    done_timed_out = false;
                    break;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {}
            }
        }

        let mut expectations = self
            .verify_project_completion_expectations("slugify-cli", 1, slugify_dispatched)
            .await;
        expectations.extend(
            self.verify_project_completion_expectations("wordcount-cli", 1, wordcount_dispatched)
                .await,
        );
        let total_events = self.event_log.read().await.events.len();
        evaluate_simulation_outcome(
            2,
            launch_timed_out || done_timed_out,
            None,
            expectations,
            format!(
                "Completed parallel 2-project simulation (slugify-cli ∥ wordcount-cli built & tested concurrently, {total_events} real events recorded)"
            ),
        )
    }

    /// Start a 100% real, multi-turn 5-act live chat simulation juggling TWO projects in parallel
    /// (`cronparse` ∥ `csvpeek`) inside an auto-isolated simulation profile (ANV-01, ANV-12).
    pub async fn start_parallel_chats_simulation(&self) -> Result<SimulationStatusDto, String> {
        if !self.llm_status.configured {
            return Err("Cannot run live simulation: no real LLM provider is configured.".to_string());
        }
        if let Some(prev) = self.sim_task.lock().await.take() {
            prev.abort();
        }

        self.isolate_simulation_profile("parallel-chats", "Parallel Chats")
            .await?;
        {
            let workers = self.inner.read().await.workers.clone();
            for slug in ["cronparse", "csvpeek"] {
                let path = workers.scratch_workspace_path(&ProjectId::new(slug));
                if std::path::Path::new(&path).exists() {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }

        let started_ms = unix_now_ms();
        {
            let mut st = self.sim_status.write().await;
            *st = SimulationStatusDto {
                running: true,
                state: "running".to_string(),
                act: 1,
                total_acts: 5,
                phase: "Act 1/5 · Chat 1–2: rapid burst kicking off cronparse".to_string(),
                started_at_unix_ms: Some(started_ms),
                finished_at_unix_ms: None,
                event_count: 0,
                error: None,
                expectations: Vec::new(),
                failed_expectations: Vec::new(),
                recording_id: None,
            };
        }

        let bridge = self.clone();
        let handle = tokio::spawn(async move {
            let outcome = bridge.run_parallel_chats_acts().await;
            bridge
                .finish_simulation_task(
                    "Parallel Chats Simulation",
                    "parallel-chats",
                    vec![],
                    outcome,
                )
                .await;
        });

        *self.sim_task.lock().await = Some(handle);
        Ok(self.simulation_status().await)
    }

    async fn run_parallel_chats_acts(&self) -> SimulationRunOutcome {
        let mut rx = self.subscribe();

        // ── ACT 1: Rapid 2-message human chat burst launching Project A (`cronparse`) ──
        self.set_sim_phase(
            1,
            "Act 1/5 · Chat 1–2: rapid burst creating cronparse & starting Codex",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "Hey let's start a tiny zero-dependency Rust 2024 CLI called `cronparse` that parses a 5-field cron expression like `*/15 9-17 * * 1-5` from stdin or args and prints a crisp human-readable schedule summary."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), Vec::new(), String::new());
        }
        tokio::time::sleep(Duration::from_millis(550)).await;
        if let Err(err) = self
            .ingest_message(
                "Init a scratch git repo for `cronparse`, switch its builder harness to codex, keep the implementation compact (under 80 lines of Rust) with 2 passing `cargo test` unit tests, and start building wi-1 right now."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), Vec::new(), String::new());
        }

        let act1_deadline = Instant::now() + Duration::from_secs(150);
        let mut cron_dispatched = false;
        let mut cron_tools = 0usize;
        let mut cron_reply_at: Option<Instant> = None;
        let mut nudged_cron = false;

        while Instant::now() < act1_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                    | VizEvent::WorkCompleted { project_id, .. }
                        if project_id == "cronparse" =>
                    {
                        cron_dispatched = true;
                        self.set_sim_phase(
                            1,
                            "Act 1/5 · cronparse dispatched to Codex — waiting for live builder activity",
                        )
                        .await;
                    }
                    VizEvent::BuilderToolActivity { project_id, .. }
                        if project_id == "cronparse" =>
                    {
                        cron_tools += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if cron_reply_at.is_none() => {
                        cron_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        1,
                        false,
                        Some("Event stream closed during Act 1".to_string()),
                        Vec::new(),
                        String::new(),
                    );
                }
                _ => {}
            }
            if cron_dispatched && cron_tools >= 1 {
                break;
            }
            if !cron_dispatched
                && !nudged_cron
                && cron_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(14))
            {
                nudged_cron = true;
                let _ = self
                    .ingest_message(
                        "Go ahead and initialize the scratch git repo for cronparse, set harness to codex, and dispatch wi-1 now."
                            .to_string(),
                        None,
                    )
                    .await;
            }
        }

        // ── ACT 2: While `cronparse` is building, pivot in chat to launch Project B (`csvpeek`) in parallel! ──
        self.set_sim_phase(
            2,
            "Act 2/5 · Chat 3: while cronparse runs, launching csvpeek in parallel",
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                "While cronparse is cooking, let's also spin up a second tiny zero-dependency Rust 2024 CLI called `csvpeek` that reads CSV from stdin and prints the header columns plus row count, with 2 passing `cargo test` unit tests (keep it under 70 lines of Rust). Initialize a scratch git repo for `csvpeek`, switch its builder harness to codex, and start building wi-1 in parallel right now."
                    .to_string(),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(2, false, Some(err), Vec::new(), String::new());
        }

        let act2_deadline = Instant::now() + Duration::from_secs(150);
        let mut csv_dispatched = false;
        let mut csv_tools = 0usize;
        let mut csv_reply_at: Option<Instant> = None;
        let mut nudged_csv = false;

        while Instant::now() < act2_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                    | VizEvent::WorkCompleted { project_id, .. }
                        if project_id == "csvpeek" =>
                    {
                        csv_dispatched = true;
                        self.set_sim_phase(
                            2,
                            "Act 2/5 · cronparse ∥ csvpeek BOTH live on Codex in parallel!",
                        )
                        .await;
                    }
                    VizEvent::BuilderToolActivity { project_id, .. }
                        if project_id == "csvpeek" =>
                    {
                        csv_tools += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if csv_reply_at.is_none() => {
                        csv_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        2,
                        false,
                        Some("Event stream closed during Act 2".to_string()),
                        Vec::new(),
                        String::new(),
                    );
                }
                _ => {}
            }
            if csv_dispatched && csv_tools >= 1 {
                break;
            }
            if !csv_dispatched
                && !nudged_csv
                && csv_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(14))
            {
                nudged_csv = true;
                let _ = self
                    .ingest_message(
                        "Go ahead and initialize the scratch git repo for csvpeek, set harness to codex, and dispatch wi-1 in parallel right now."
                            .to_string(),
                        None,
                    )
                    .await;
            }
        }

        // ── ACT 3: Mid-flight cross-project chat turn ──
        self.set_sim_phase(
            3,
            "Act 3/5 · Chat 4: mid-flight Q check + queueing follow-up tasks on cronparse & csvpeek",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _ = self
            .ingest_message(
                "Quick status check while both run — what's active and queued across my projects right now? Also on `cronparse`, queue a small follow-up task after wi-1 to add a `--json` flag with 1 unit test. And on `csvpeek`, queue a small follow-up task after wi-1 to add a `--delimiter` flag for TSV input with 1 unit test — don't interrupt either running builder."
                    .to_string(),
                None,
            )
            .await;

        let act3_deadline = Instant::now() + Duration::from_secs(120);
        let mut saw_act3_reply = false;
        while Instant::now() < act3_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { composed, items, .. },
                    ..
                })) => {
                    let relevant = composed
                        || items.iter().any(|it| {
                            it.source_component.contains("general")
                                || matches!(
                                    it.project_id.as_deref(),
                                    Some("cronparse") | Some("csvpeek")
                                )
                        });
                    if relevant {
                        saw_act3_reply = true;
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                _ => {}
            }
        }

        // ── ACT 4: Natural operator follow-up chat while parallel builders advance ──
        self.set_sim_phase(
            4,
            "Act 4/5 · Chat 5: natural operator check-in while parallel stacks advance",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let _ = self
            .ingest_message(
                "Awesome, looks great so far! Which project looks closer to finishing its first task right now?"
                    .to_string(),
                None,
            )
            .await;

        // ── ACT 5: Wait for BOTH `cronparse` and `csvpeek` stacks to drain cleanly via real checkpoints ──
        self.set_sim_phase(
            5,
            "Act 5/5 · Draining cronparse ∥ csvpeek stacks in parallel through real checkpoints",
        )
        .await;
        let done_deadline = Instant::now() + Duration::from_secs(420);
        let mut both_drained_at: Option<Instant> = None;
        let mut done_timed_out = true;

        while Instant::now() < done_deadline {
            let (cron_done, cron_completed, cron_failed) = self
                .project_stack_live(&ProjectId::new("cronparse"))
                .await
                .map(|s| {
                    let c = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                        .count();
                    let f = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                        .count();
                    (s.active.is_none() && s.queued.is_empty() && c >= 1 && f == 0, c, f)
                })
                .unwrap_or((false, 0, 0));
            let (csv_done, csv_completed, csv_failed) = self
                .project_stack_live(&ProjectId::new("csvpeek"))
                .await
                .map(|s| {
                    let c = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                        .count();
                    let f = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                        .count();
                    (s.active.is_none() && s.queued.is_empty() && c >= 1 && f == 0, c, f)
                })
                .unwrap_or((false, 0, 0));

            if cron_failed > 0 || csv_failed > 0 {
                done_timed_out = false;
                break;
            }

            if cron_done && csv_done {
                if both_drained_at.is_none() {
                    both_drained_at = Some(Instant::now());
                    self.set_sim_phase(
                        5,
                        format!(
                            "Act 5/5 · cronparse ({cron_completed} done) ∥ csvpeek ({csv_completed} done) finished — settling final reply"
                        ),
                    )
                    .await;
                }
            } else {
                both_drained_at = None;
                self.set_sim_phase(
                    5,
                    format!(
                        "Act 5/5 · Parallel run: cronparse ({cron_completed} done) ∥ csvpeek ({csv_completed} done)"
                    ),
                )
                .await;
            }

            if both_drained_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                done_timed_out = false;
                break;
            }

            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { .. },
                    ..
                })) if both_drained_at.is_some() => {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    done_timed_out = false;
                    break;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {}
            }
        }

        let mut expectations = vec![SimulationExpectationDto {
            id: "act3:multi_project_reply".into(),
            label: "Act 3 cross-project reply delivered".into(),
            passed: saw_act3_reply,
            detail: if saw_act3_reply {
                "Delivered mid-flight composed reply".into()
            } else {
                "Timed out waiting for Act 3 reply".into()
            },
        }];
        expectations.extend(
            self.verify_project_completion_expectations("cronparse", 1, cron_dispatched)
                .await,
        );
        expectations.extend(
            self.verify_project_completion_expectations("csvpeek", 1, csv_dispatched)
                .await,
        );
        let total_events = self.event_log.read().await.events.len();
        evaluate_simulation_outcome(
            5,
            !cron_dispatched || !csv_dispatched || !saw_act3_reply || done_timed_out,
            None,
            expectations,
            format!(
                "Completed 5-act live parallel chat simulation (cronparse ∥ csvpeek built & tested across multi-turn chats, {total_events} real events)"
            ),
        )
    }

    /// Start a 100% real 5-act live parallel chat simulation using terse, vague, typo-ish "caveman"
    /// voice/chat bursts (`countr` ∥ `logz`) inside an auto-isolated simulation profile (ANV-01, ANV-12).
    pub async fn start_caveman_parallel_simulation(&self) -> Result<SimulationStatusDto, String> {
        if !self.llm_status.configured {
            return Err("Cannot run live simulation: no real LLM provider is configured.".to_string());
        }
        if let Some(prev) = self.sim_task.lock().await.take() {
            prev.abort();
        }

        self.isolate_simulation_profile("caveman-parallel", "Caveman Parallel")
            .await?;
        {
            let workers = self.inner.read().await.workers.clone();
            for slug in ["countr", "logz"] {
                let path = workers.scratch_workspace_path(&ProjectId::new(slug));
                if std::path::Path::new(&path).exists() {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }

        let started_ms = unix_now_ms();
        {
            let mut st = self.sim_status.write().await;
            *st = SimulationStatusDto {
                running: true,
                state: "running".to_string(),
                act: 1,
                total_acts: 5,
                phase: "Act 1/5 · Caveman burst 1: vague unnamed idea → ? Clarify".to_string(),
                started_at_unix_ms: Some(started_ms),
                finished_at_unix_ms: None,
                event_count: 0,
                error: None,
                expectations: Vec::new(),
                failed_expectations: Vec::new(),
                recording_id: None,
            };
        }

        let bridge = self.clone();
        let handle = tokio::spawn(async move {
            let outcome = bridge.run_caveman_parallel_acts().await;
            bridge
                .finish_simulation_task(
                    "Caveman Parallel Simulation",
                    "caveman-parallel",
                    vec![],
                    outcome,
                )
                .await;
        });

        *self.sim_task.lock().await = Some(handle);
        Ok(self.simulation_status().await)
    }

    async fn run_caveman_parallel_acts(&self) -> SimulationRunOutcome {
        let mut rx = self.subscribe();
        let mut expectations: Vec<SimulationExpectationDto> = Vec::new();

        // ── ACT 1: Vague unnamed caveman burst → ? Lookback Clarify ──
        self.set_sim_phase(
            1,
            "Act 1/5 · Vague unnamed caveman burst → waiting for ? Clarify",
        )
        .await;
        if let Err(err) = self
            .ingest_message("yo need tiny rust thing".to_string(), None)
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), expectations, String::new());
        }
        tokio::time::sleep(Duration::from_millis(450)).await;
        if let Err(err) = self
            .ingest_message("counts words n lines from stdin idk".to_string(), None)
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), expectations, String::new());
        }

        let act1_ok = wait_for_wire_event(&mut rx, Duration::from_secs(90), |ev| {
            matches!(ev, VizEvent::OutboundDelivered { .. })
        })
        .await
        .is_some();
        expectations.push(SimulationExpectationDto {
            id: "act1:clarify_reply".into(),
            label: "Act 1 (? Clarify) reply delivered".into(),
            passed: act1_ok,
            detail: if act1_ok {
                "Delivered ? Clarify reply".into()
            } else {
                "Timed out waiting for Act 1 (? Clarify) reply".into()
            },
        });
        if !act1_ok {
            return evaluate_simulation_outcome(1, true, None, expectations, String::new());
        }

        tokio::time::sleep(Duration::from_millis(800)).await;

        // ── ACT 2: Terse caveman naming + "just go" → creates `countr` & launches Codex ──
        self.set_sim_phase(
            2,
            "Act 2/5 · Terse caveman reply naming countr & starting Codex",
        )
        .await;
        let _ = self
            .ingest_message("oh call it countr".to_string(), None)
            .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = self
            .ingest_message(
                "rust only no deps, scratch git, codex, couple tests, go".to_string(),
                None,
            )
            .await;

        let act2_deadline = Instant::now() + Duration::from_secs(150);
        let mut countr_dispatched = false;
        let mut countr_tools = 0usize;
        let mut countr_reply_at: Option<Instant> = None;
        let mut nudged_countr = false;

        while Instant::now() < act2_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                    | VizEvent::WorkCompleted { project_id, .. }
                        if project_id == "countr" =>
                    {
                        countr_dispatched = true;
                        self.set_sim_phase(
                            2,
                            "Act 2/5 · countr dispatched to Codex — waiting for builder activity",
                        )
                        .await;
                    }
                    VizEvent::BuilderToolActivity { project_id, .. }
                        if project_id == "countr" =>
                    {
                        countr_tools += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if countr_reply_at.is_none() => {
                        countr_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        2,
                        false,
                        Some("Event stream closed during Act 2".to_string()),
                        expectations,
                        String::new(),
                    );
                }
                _ => {}
            }
            if countr_dispatched && countr_tools >= 1 {
                break;
            }
            if !countr_dispatched
                && !nudged_countr
                && countr_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(14))
            {
                nudged_countr = true;
                let _ = self
                    .ingest_message(
                        "just pick simple defaults, init scratch git + codex, start countr now"
                            .to_string(),
                        None,
                    )
                    .await;
            }
        }

        // ── ACT 3: While `countr` cooks, fire a 3-fragment caveman burst launching `logz` in parallel! ──
        self.set_sim_phase(
            3,
            "Act 3/5 · 3-fragment caveman burst spinning up logz in parallel",
        )
        .await;
        let _ = self.ingest_message("also start logz".to_string(), None).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = self
            .ingest_message("tiny rust cli filters error lines from stdin".to_string(), None)
            .await;
        tokio::time::sleep(Duration::from_millis(380)).await;
        let _ = self
            .ingest_message("same deal scratch git codex couple tests go".to_string(), None)
            .await;

        let act3_deadline = Instant::now() + Duration::from_secs(150);
        let mut logz_dispatched = false;
        let mut logz_tools = 0usize;
        let mut logz_reply_at: Option<Instant> = None;
        let mut nudged_logz = false;

        while Instant::now() < act3_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched { project_id, .. }
                    | VizEvent::WorkCompleted { project_id, .. }
                        if project_id == "logz" =>
                    {
                        logz_dispatched = true;
                        self.set_sim_phase(
                            3,
                            "Act 3/5 · countr ∥ logz BOTH cooking on Codex in parallel!",
                        )
                        .await;
                    }
                    VizEvent::BuilderToolActivity { project_id, .. }
                        if project_id == "logz" =>
                    {
                        logz_tools += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if logz_reply_at.is_none() => {
                        logz_reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        3,
                        false,
                        Some("Event stream closed during Act 3".to_string()),
                        expectations,
                        String::new(),
                    );
                }
                _ => {}
            }
            if logz_dispatched && logz_tools >= 1 {
                break;
            }
            if !logz_dispatched
                && !nudged_logz
                && logz_reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(14))
            {
                nudged_logz = true;
                let _ = self
                    .ingest_message(
                        "yeah keep it super simple, scratch git + codex, start logz now".to_string(),
                        None,
                    )
                    .await;
            }
        }

        // ── ACT 4: Messy multi-intent caveman burst (`Q` + queue both) + pure fluff + casual follow-up ──
        self.set_sim_phase(
            4,
            "Act 4/5 · Messy multi-intent caveman burst + fluff drop + casual follow-up",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _ = self
            .ingest_message("wait how both doin?".to_string(), None)
            .await;
        tokio::time::sleep(Duration::from_millis(450)).await;
        let _ = self
            .ingest_message("add json flag to countr after".to_string(), None)
            .await;
        tokio::time::sleep(Duration::from_millis(420)).await;
        let _ = self
            .ingest_message(
                "and ignore case flag on logz after dont stop em".to_string(),
                None,
            )
            .await;

        let act4_deadline = Instant::now() + Duration::from_secs(120);
        let mut saw_act4_reply = false;
        while Instant::now() < act4_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { composed, items, .. },
                    ..
                })) => {
                    let relevant = composed
                        || items.iter().any(|it| {
                            it.source_component.contains("general")
                                || matches!(
                                    it.project_id.as_deref(),
                                    Some("countr") | Some("logz")
                                )
                        });
                    if relevant {
                        saw_act4_reply = true;
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                _ => {}
            }
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = self.ingest_message("nice thx".to_string(), None).await;
        let _ = wait_for_wire_event(&mut rx, Duration::from_secs(45), |ev| {
            matches!(ev, VizEvent::ClauseRouted { .. })
        })
        .await;

        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = self
            .ingest_message(
                "oh make logz show line nums too when u get to it".to_string(),
                None,
            )
            .await;

        // ── ACT 5: Drain BOTH `countr` ∥ `logz` stacks cleanly via real checkpoints ──
        self.set_sim_phase(
            5,
            "Act 5/5 · Draining countr ∥ logz in parallel via real checkpoints",
        )
        .await;
        let done_deadline = Instant::now() + Duration::from_secs(420);
        let mut both_drained_at: Option<Instant> = None;
        let mut done_timed_out = true;

        while Instant::now() < done_deadline {
            let (countr_done, countr_completed, countr_failed) = self
                .project_stack_live(&ProjectId::new("countr"))
                .await
                .map(|s| {
                    let c = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                        .count();
                    let f = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                        .count();
                    (s.active.is_none() && s.queued.is_empty() && c >= 1 && f == 0, c, f)
                })
                .unwrap_or((false, 0, 0));
            let (logz_done, logz_completed, logz_failed) = self
                .project_stack_live(&ProjectId::new("logz"))
                .await
                .map(|s| {
                    let c = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                        .count();
                    let f = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                        .count();
                    (s.active.is_none() && s.queued.is_empty() && c >= 1 && f == 0, c, f)
                })
                .unwrap_or((false, 0, 0));

            if countr_failed > 0 || logz_failed > 0 {
                done_timed_out = false;
                break;
            }

            if countr_done && logz_done {
                if both_drained_at.is_none() {
                    both_drained_at = Some(Instant::now());
                    self.set_sim_phase(
                        5,
                        format!(
                            "Act 5/5 · countr ({countr_completed} done) ∥ logz ({logz_completed} done) finished — settling"
                        ),
                    )
                    .await;
                }
            } else {
                both_drained_at = None;
                self.set_sim_phase(
                    5,
                    format!(
                        "Act 5/5 · Caveman parallel: countr ({countr_completed} done) ∥ logz ({logz_completed} done)"
                    ),
                )
                .await;
            }

            if both_drained_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                done_timed_out = false;
                break;
            }

            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { .. },
                    ..
                })) if both_drained_at.is_some() => {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    done_timed_out = false;
                    break;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {}
            }
        }

        expectations.push(SimulationExpectationDto {
            id: "act4:multi_intent_reply".into(),
            label: "Act 4 messy multi-intent reply delivered".into(),
            passed: saw_act4_reply,
            detail: if saw_act4_reply {
                "Delivered multi-intent reply".into()
            } else {
                "Timed out waiting for Act 4 reply".into()
            },
        });
        expectations.extend(
            self.verify_project_completion_expectations("countr", 1, countr_dispatched)
                .await,
        );
        expectations.extend(
            self.verify_project_completion_expectations("logz", 1, logz_dispatched)
                .await,
        );
        let total_events = self.event_log.read().await.events.len();
        evaluate_simulation_outcome(
            5,
            !countr_dispatched || !logz_dispatched || !saw_act4_reply || done_timed_out,
            None,
            expectations,
            format!(
                "Completed 5-act caveman parallel chat simulation (countr ∥ logz built & tested from vague bursts, {total_events} real events)"
            ),
        )
    }

    /// Resolve and verify the real local WSL Ubuntu `hazy-sites` repository path without mutating it.
    fn resolve_hazy_sites_repo_path() -> Result<String, String> {
        let candidate = std::env::var("ANVIL_HAZY_SITES_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| format!("{h}/CodingFiles/HAZYFORGE/hazy-sites"))
            })
            .ok_or_else(|| {
                "Set ANVIL_HAZY_SITES_PATH to a local hazy-sites git repository".to_string()
            })?;
        let report = crate::fs_tree::inspect_and_adopt_local_repo(&candidate).map_err(|e| {
            format!(
                "Real hazy-sites repo not accessible at `{candidate}` (override with ANVIL_HAZY_SITES_PATH): {e}"
            )
        })?;
        if !report.verified_git {
            return Err(format!(
                "Directory `{}` exists but is not a verified git repository.",
                report.canonical_path
            ));
        }
        Ok(report.canonical_path)
    }

    /// Live 4-act REAL REPO scenario inside an auto-isolated simulation profile (ANV-01, ANV-12).
    pub async fn start_hazy_sites_redesign_simulation(&self) -> Result<SimulationStatusDto, String> {
        if !self.llm_status.configured {
            return Err("Cannot run live simulation: no real LLM provider is configured.".to_string());
        }
        let repo_path = Self::resolve_hazy_sites_repo_path()?;

        if let Some(prev) = self.sim_task.lock().await.take() {
            prev.abort();
        }

        // ANV-01: Auto-isolate in a fresh simulation profile instead of wiping production.
        self.isolate_simulation_profile("hazy-sites-redesign", "Hazy Sites Redesign")
            .await?;

        let started_ms = unix_now_ms();
        {
            let mut st = self.sim_status.write().await;
            *st = SimulationStatusDto {
                running: true,
                state: "running".to_string(),
                act: 1,
                total_acts: 4,
                phase: format!("Act 1/4 · Adopting real local repo {repo_path} via Burst Belt"),
                started_at_unix_ms: Some(started_ms),
                finished_at_unix_ms: None,
                event_count: 0,
                error: None,
                expectations: Vec::new(),
                failed_expectations: Vec::new(),
                recording_id: None,
            };
        }

        let bridge = self.clone();
        let handle = tokio::spawn(async move {
            let outcome = bridge.run_hazy_sites_redesign_acts(repo_path).await;
            bridge
                .finish_simulation_task(
                    "Hazy Sites Redesign Simulation",
                    "hazy-sites-redesign",
                    vec!["hazy-sites".into(), "claude".into()],
                    outcome,
                )
                .await;
        });

        *self.sim_task.lock().await = Some(handle);
        Ok(self.simulation_status().await)
    }

    async fn run_hazy_sites_redesign_acts(&self, repo_path: String) -> SimulationRunOutcome {
        let mut rx = self.subscribe();
        let mut expectations: Vec<SimulationExpectationDto> = Vec::new();

        // ── ACT 1: Adopt real local `hazy-sites` git repo from the Burst Belt (read-only first) ──
        self.set_sim_phase(
            1,
            format!("Act 1/4 · Burst Belt adopting real local repo {repo_path}"),
        )
        .await;
        if let Err(err) = self
            .ingest_message(
                format!(
                    "Adopt my existing local git repo at {repo_path} as project hazy-sites (read-only adoption first, no tasks yet)."
                ),
                None,
            )
            .await
        {
            return evaluate_simulation_outcome(1, false, Some(err), expectations, String::new());
        }

        let act1_reply = wait_for_wire_event(&mut rx, Duration::from_secs(90), |ev| {
            matches!(ev, VizEvent::OutboundDelivered { .. })
        })
        .await
        .is_some();
        if !act1_reply {
            expectations.push(SimulationExpectationDto {
                id: "act1:adopt_reply".into(),
                label: "Act 1 hazy-sites adoption reply".into(),
                passed: false,
                detail: "Timed out waiting for Act 1 (hazy-sites adoption) reply".into(),
            });
            return evaluate_simulation_outcome(1, true, None, expectations, String::new());
        }

        let target_pid = {
            let (ctx, _) = self.current_global_context().await;
            ctx.projects
                .iter()
                .find(|p| {
                    p.project.id.as_str() == "hazy-sites"
                        || p.project
                            .properties
                            .git_repo
                            .as_acquired()
                            .is_some_and(|b| b.path == repo_path)
                })
                .map(|p| p.project.id.as_str().to_string())
        };
        let Some(target_pid) = target_pid else {
            expectations.push(SimulationExpectationDto {
                id: "act1:project_adopted".into(),
                label: "Act 1 registered hazy-sites project".into(),
                passed: false,
                detail: format!("No project bound to `{repo_path}` was registered"),
            });
            return evaluate_simulation_outcome(1, false, None, expectations, String::new());
        };
        expectations.push(SimulationExpectationDto {
            id: "act1:project_adopted".into(),
            label: format!("Act 1 adopted `{target_pid}`"),
            passed: true,
            detail: format!("Bound to `{repo_path}`"),
        });

        self.set_sim_phase(
            1,
            format!("Act 1/4 · Adopted `{target_pid}` ({repo_path}) with live 3D FS Tree"),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(1200)).await;

        // ── ACT 2: Kick off new `apps/anvil-agents` site design on Claude Opus 5.5 (`claude`) ──
        self.set_sim_phase(
            2,
            format!(
                "Act 2/4 · Requesting new apps/anvil-agents design in `{target_pid}` via Claude Opus 5.5"
            ),
        )
        .await;
        let _ = self
            .ingest_message(
                format!(
                    "Inside {target_pid}, let's start a fresh site design for apps/anvil-agents — it still pitches the legacy Kubernetes operator, whereas Anvil Agents is now a local-first Rust agent harness with a Burst Belt Cutter/Categorizer, Outside Project Stack + single-lease StackLease control, multi-harness local builders (Pi, Codex, Claude Opus 5.5), and a 3D isometric control room."
                ),
                None,
            )
            .await;
        tokio::time::sleep(Duration::from_millis(450)).await;
        let _ = self
            .ingest_message(
                format!(
                    "Switch {target_pid} to claude (claude-opus-5-5) since this is UI/visual design! Work directly in the real repo on branch feat/anvil-agents-rust-redesign (create or switch to it first so main stays clean, do NOT push or deploy). Read AGENTS.md and apps/anvil-agents first, then redesign apps/anvil-agents/src/site.ts, apps/anvil-agents/src/components/HomePage.tsx, and apps/anvil-agents/src/styles/globals.css for the new local-first Rust Anvil Agents visual identity (keep TanStack Start SSR, self-hosted fonts, strict CSP nonce, /healthz, /readyz, and /docs working) and verify with `pnpm --filter @hazyforge/site-anvil-agents lint && pnpm --filter @hazyforge/site-anvil-agents build`."
                ),
                None,
            )
            .await;

        let act2_deadline = Instant::now() + Duration::from_secs(180);
        let mut dispatched = false;
        let mut active_harness = String::from("claude");
        let mut tool_hits = 0usize;
        let mut reply_at: Option<Instant> = None;
        let mut nudged = false;

        while Instant::now() < act2_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::FeederDispatched {
                        project_id,
                        harness,
                        ..
                    } if project_id == &target_pid => {
                        dispatched = true;
                        active_harness = harness.clone();
                        self.set_sim_phase(
                            2,
                            format!(
                                "Act 2/4 · `{target_pid}` dispatched to {active_harness} — redesigning apps/anvil-agents in real repo"
                            ),
                        )
                        .await;
                    }
                    VizEvent::WorkCompleted { project_id, .. } if project_id == &target_pid => {
                        dispatched = true;
                        tool_hits = tool_hits.max(2);
                    }
                    VizEvent::BuilderToolActivity {
                        project_id,
                        tool_name,
                        ..
                    } if project_id == &target_pid => {
                        tool_hits += 1;
                        if !tool_name.is_empty() {
                            self.set_sim_phase(
                                2,
                                format!(
                                    "Act 2/4 · {active_harness} active in real `hazy-sites` ({tool_name}, {tool_hits} tool events)"
                                ),
                            )
                            .await;
                        }
                    }
                    VizEvent::OutboundDelivered { .. } if reply_at.is_none() => {
                        reply_at = Some(Instant::now());
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return evaluate_simulation_outcome(
                        2,
                        false,
                        Some("Event stream closed during Act 2".to_string()),
                        expectations,
                        String::new(),
                    );
                }
                _ => {}
            }
            if dispatched && tool_hits >= 2 {
                break;
            }
            if !dispatched
                && !nudged
                && reply_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(16))
            {
                nudged = true;
                let _ = self
                    .ingest_message(
                        format!(
                            "Go ahead now — switch {target_pid} to claude (claude-opus-5-5), create/checkout branch feat/anvil-agents-rust-redesign in the real repo, and begin redesigning apps/anvil-agents."
                        ),
                        None,
                    )
                    .await;
            }
        }

        // ── ACT 3: Mid-build General Q + non-interrupting SiteHeader/SiteFooter polish queue ──
        self.set_sim_phase(
            3,
            format!(
                "Act 3/4 · Mid-build Q check + queueing SiteHeader/SiteFooter polish without interrupting {active_harness}"
            ),
        )
        .await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let _ = self
            .ingest_message(
                format!(
                    "Quick check: what's the current status and harness on {target_pid}? Also once Claude finishes the homepage redesign (don't interrupt mid-turn), queue a quick polish pass on apps/anvil-agents/src/components/SiteHeader.tsx and apps/anvil-agents/src/components/SiteFooter.tsx so nav labels, badges, and footer metadata match the new local-first Rust harness cleanly and re-run `pnpm --filter @hazyforge/site-anvil-agents lint && pnpm --filter @hazyforge/site-anvil-agents build`."
                ),
                None,
            )
            .await;

        let act3_deadline = Instant::now() + Duration::from_secs(120);
        let mut saw_act3_reply = false;
        while Instant::now() < act3_deadline {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event {
                    event: VizEvent::OutboundDelivered { composed, items, .. },
                    ..
                })) => {
                    let relevant = composed
                        || items.iter().any(|it| {
                            it.source_component.contains("general")
                                || it.project_id.as_deref() == Some(target_pid.as_str())
                        });
                    if relevant {
                        saw_act3_reply = true;
                        break;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                _ => {}
            }
        }

        // ── ACT 4: Drain all redesign + polish items via real checkpoints & live 3D FS diffs ──
        self.set_sim_phase(
            4,
            format!(
                "Act 4/4 · {active_harness} redesigning & building apps/anvil-agents in real hazy-sites"
            ),
        )
        .await;
        let done_deadline = Instant::now() + Duration::from_secs(720);
        let mut drained_at: Option<Instant> = None;
        let mut fs_edits_seen = 0usize;
        let mut done_timed_out = true;
        let target_id = ProjectId::new(target_pid.clone());

        while Instant::now() < done_deadline {
            let (stack_done, completed_count, failed_count, queued_count, has_active) = self
                .project_stack_live(&target_id)
                .await
                .map(|s| {
                    let c = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Completed)
                        .count();
                    let f = s
                        .recent_terminal
                        .iter()
                        .filter(|w| w.status == anvil_projects::WorkItemStatus::Failed)
                        .count();
                    (
                        s.active.is_none() && s.queued.is_empty() && c >= 1 && f == 0,
                        c,
                        f,
                        s.queued.len(),
                        s.active.is_some(),
                    )
                })
                .unwrap_or((false, 0, 0, 0, false));

            if failed_count > 0 && !has_active && queued_count == 0 {
                done_timed_out = false;
                break;
            }

            if stack_done {
                if drained_at.is_none() {
                    drained_at = Some(Instant::now());
                    self.set_sim_phase(
                        4,
                        format!(
                            "Act 4/4 · `{target_pid}` finished ({completed_count} done, {fs_edits_seen} live FS edit waves) — settling"
                        ),
                    )
                    .await;
                }
            } else {
                drained_at = None;
                self.set_sim_phase(
                    4,
                    format!(
                        "Act 4/4 · {active_harness} editing real hazy-sites ({completed_count} done, active={}, queued={queued_count}, {fs_edits_seen} FS diffs)",
                        if has_active { "yes" } else { "no" }
                    ),
                )
                .await;
            }

            if drained_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                done_timed_out = false;
                break;
            }

            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(ServerWireMsg::Event { event, .. })) => match &event {
                    VizEvent::WorkspaceFileEdited { project_id, .. }
                        if project_id == &target_pid =>
                    {
                        fs_edits_seen += 1;
                    }
                    VizEvent::OutboundDelivered { .. } if drained_at.is_some() => {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        done_timed_out = false;
                        break;
                    }
                    _ => {}
                },
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {}
            }
        }

        expectations.push(SimulationExpectationDto {
            id: "act3:polish_reply".into(),
            label: "Act 3 mid-build status & polish reply delivered".into(),
            passed: saw_act3_reply,
            detail: if saw_act3_reply {
                "Delivered mid-build reply".into()
            } else {
                "Timed out waiting for Act 3 reply".into()
            },
        });
        expectations.extend(
            self.verify_project_completion_expectations(&target_pid, 1, dispatched)
                .await,
        );
        let total_events = self.event_log.read().await.events.len();
        evaluate_simulation_outcome(
            4,
            !dispatched || !saw_act3_reply || done_timed_out,
            None,
            expectations,
            format!(
                "Completed 4-act real-repo hazy-sites redesign ({active_harness} edited apps/anvil-agents in {repo_path}, {fs_edits_seen} FS edit waves, {total_events} real events — preview with `pnpm dev:anvil-agents`)"
            ),
        )
    }

    pub async fn ingress(&self) -> MessageIngress {
        self.inner.read().await.ingress.clone()
    }

    pub async fn registry(&self) -> ProjectRegistry {
        self.inner.read().await.registry.clone()
    }

    pub async fn outbound_bus(&self) -> OutboundChatBus {
        self.inner.read().await.outbound_bus.clone()
    }

    /// Publish a typed outbound update from any component (including independent background work)
    /// directly onto the shared Outbound Chat Bus.
    pub async fn publish_outbound(&self, item: OutboundItem) -> Result<String, String> {
        if let Some(ref cli) = self.daemon_client {
            let id_copy = item.id.clone();
            let dest = item.destination.key();
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::PublishOutbound {
                        source: item.source_component,
                        kind: item.kind.as_str().to_string(),
                        content: item.content,
                        title: item.title,
                        project_id: item.project_id,
                        lane: Some(item.lane),
                        destination: Some(dest),
                        requires_reply: item.requires_reply,
                        question: item.facts.question,
                        choices: item.facts.choices,
                    },
                    None,
                )
                .await?;
            parse_daemon_response_json(resp, "PublishOutbound")?;
            return Ok(id_copy);
        }
        let bus = self.outbound_bus().await;
        bus.publish(item).await.map_err(|e| e.to_string())
    }

    pub async fn flush_outbound(&self) -> Result<Vec<OutboundDelivery>, String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(anvil_protocol::ClientRequest::FlushOutbound, None)
                .await?;
            parse_daemon_response_json(resp, "FlushOutbound")?;
            return Ok(Vec::new());
        }
        let bus = self.outbound_bus().await;
        Ok(bus.flush_now().await)
    }

    async fn emit_demo_user_turn(
        &self,
        content: &str,
        project_id: Option<&str>,
    ) -> Result<(), String> {
        let history = self.inner.read().await.history.clone();
        let stored = history
            .append(InboundMessage::user(content))
            .await
            .map_err(|e| format!("append demo user turn: {e}"))?;
        let viz = VizEvent::HistoryMessageSeeded {
            seq: stored.seq,
            id: stored.id.to_string(),
            sender: "user".to_string(),
            project_id: project_id.map(str::to_string),
            content: stored.content,
        };
        self.event_log.write().await.push(viz.clone());
        let reg = self.registry().await;
        let (global_context, global_context_prompt) = read_global(&reg).await;
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: viz,
            global_context_prompt,
            global_context,
        });
        Ok(())
    }

    /// Live end-to-end showcase of the single-path Output Bus AI Factory & Verified Queue Receipts:
    /// runs real `ProjectRegistry` commits, real `OutboundChatBus` verification/dedup, and real
    /// `HarnessOutboundComposer` LLM calls across 5 distinct turns:
    /// 1. Polished solo clarification (`lookback_ai` structured facts) STILL invokes the Output Bus composer (`Composed`, 0 widgets)
    /// 2. Multi-item queued goal (`wi-1` + `wi-2` folded into 1 verified receipt via `Composed`)
    /// 3. Follow-up amendment on same goal (`Updated` / dedup — never duplicates `Queued`)
    /// 4. Independent worker blocker with structured facts (`Composed`, preserves blocker & choices, 0 widgets)
    /// 5. Two related updates + multi-project grouped turn (`Composed` 3→1, strict source attribution, never implies other work is done, 2 selective verified cards)
    pub async fn run_queue_receipts_demo(&self) -> Result<Vec<OutboundDelivery>, String> {
        // ANV-01: Never call `ResetRuntime` against the production daemon for a local demo;
        // isolate into a dedicated simulation profile first when attached.
        if self.daemon_client.is_some() {
            self.isolate_simulation_profile("queue-receipts-demo", "Queue Receipts Demo")
                .await?;
        } else {
            let _ = self.reset().await?;
        }
        let reg = self.registry().await;
        let bus = self.outbound_bus().await;

        reg.register_project(
            Project::new("pulsecheck", "Pulsecheck")
                .with_aliases(["pulse check"])
                .with_summary("Zero-dependency Rust CLI for parsing service=ok|down health tables")
                .with_workspace(
                    WorkspaceBinding::local("/workspace/pulsecheck")
                        .with_git_verified(true)
                        .with_branch("main"),
                ),
        )
        .await
        .map_err(|e| e.to_string())?;

        reg.register_project(
            Project::new("hazy-trade", "Hazy Trade")
                .with_aliases(["hazy trade"])
                .with_summary("Rust trading engine and paper-trading price feed monitor")
                .with_workspace(
                    WorkspaceBinding::local("/workspace/hazy-trade")
                        .with_git_verified(true)
                        .with_branch("main"),
                ),
        )
        .await
        .map_err(|e| e.to_string())?;
        let _ = reg
            .enqueue(
                &ProjectId::new("hazy-trade"),
                NewWorkItem::new(
                    "Verify paper-trading price feed",
                    "Check live Binance testnet feed connectivity and reconnect behavior",
                ),
            )
            .await
            .map_err(|e| e.to_string())?;
        let _ = reg.claim_next(&ProjectId::new("hazy-trade")).await;

        // `notes-cli` intentionally has `git_repo: Missing` to show verified `WaitingToStart`.
        reg.register_project(
            Project::new("notes-cli", "Notes CLI")
                .with_aliases(["notes cli"])
                .with_summary("Local markdown notes CLI"),
        )
        .await
        .map_err(|e| e.to_string())?;

        let mut all_deliveries = Vec::new();

        // ── TURN 1: Polished solo clarification STILL invokes the Output Bus composer (zero fast-path bypass!)
        self.emit_demo_user_turn(
            "I want to build a tiny Rust CLI that parses `service=ok|down` lines and prints an aligned health table with unit tests.",
            None,
        )
        .await?;
        bus.publish(
            OutboundItem::from_facts(
                "lookback_ai",
                OutboundKind::Question,
                OutboundFacts::default()
                    .with_subject("Project target clarification")
                    .with_facts([
                        "Understood goal: Rust CLI parsing `service=ok|down` lines into an aligned health table with unit tests",
                        "Nothing has been queued yet",
                    ])
                    .with_question("Should I put this on Pulsecheck or create a new project?")
                    .with_choices(["Add to Pulsecheck", "Create a new project"]),
            )
            .with_lane("unsure")
            .with_burst("demo-b1")
            .with_requires_reply(true),
        )
        .await
        .map_err(|e| e.to_string())?;
        all_deliveries.extend(bus.flush_now().await);

        // ── TURN 2: Multi-item queued goal (wi-1 + wi-2 folded into ONE verified receipt via Composed)
        self.emit_demo_user_turn(
            "Put it on Pulsecheck — build the `service=ok|down` parser + aligned health table, and also add a `--json` flag, both with unit tests.",
            Some("pulsecheck"),
        )
        .await?;
        let pc_w1 = reg
            .enqueue(
                &ProjectId::new("pulsecheck"),
                NewWorkItem::new(
                    "Build service=ok|down parser and aligned table CLI",
                    "Parse service=ok|down lines, render aligned table, add unit tests",
                )
                .with_priority(5),
            )
            .await
            .map_err(|e| e.to_string())?;
        let pc_w2 = reg
            .enqueue(
                &ProjectId::new("pulsecheck"),
                NewWorkItem::new(
                    "Add --json output flag with unit tests",
                    "Support --json structured output matching parsed rows, add unit tests",
                )
                .with_priority(3),
            )
            .await
            .map_err(|e| e.to_string())?;
        bus.publish(
            OutboundItem::from_facts(
                "project:pulsecheck",
                OutboundKind::ProgressReport,
                OutboundFacts::default()
                    .with_subject("Health parser, table CLI, and --json output")
                    .with_facts([
                        "Accepted onto Pulsecheck stack: `service=ok|down` parser + aligned health table with unit tests",
                        "Accepted onto Pulsecheck stack: `--json` output flag with unit tests",
                    ]),
            )
            .with_lane("project")
            .with_project("pulsecheck")
            .with_burst("demo-b2")
            .with_receipt_hint(StackReceiptHint {
                project_id: "pulsecheck".to_string(),
                work_ids: vec![pc_w1.id.to_string(), pc_w2.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
        all_deliveries.extend(bus.flush_now().await);

        // ── TURN 3: Follow-up amendment on same goal (Updated / dedup — never duplicates `Queued`)
        self.emit_demo_user_turn(
            "Actually pretty-print the `--json` output too.",
            Some("pulsecheck"),
        )
        .await?;
        let _ = reg
            .amend_queued(
                &ProjectId::new("pulsecheck"),
                &pc_w2.id,
                "Support pretty-printed --json structured output with unit tests",
                Some("Add pretty-printed --json flag with unit tests".to_string()),
            )
            .await
            .map_err(|e| e.to_string())?;
        bus.publish(
            OutboundItem::from_facts(
                "project:pulsecheck",
                OutboundKind::ProgressReport,
                OutboundFacts::default()
                    .with_subject("JSON output formatting")
                    .with_fact("Updated queued `--json` output goal to use pretty-printed JSON"),
            )
            .with_lane("project")
            .with_project("pulsecheck")
            .with_burst("demo-b3")
            .with_receipt_hint(StackReceiptHint {
                project_id: "pulsecheck".to_string(),
                work_ids: vec![pc_w2.id.to_string()],
                action: ReceiptActionKind::Updated,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
        all_deliveries.extend(bus.flush_now().await);

        // ── TURN 4: Independent worker blocker with structured facts -> Composed (plain text, 0 widgets)
        bus.publish(
            OutboundItem::from_facts(
                "worker:hazy-trade",
                OutboundKind::Blocker,
                OutboundFacts::default()
                    .with_subject("Paper-trading price feed verification")
                    .with_blocker("Binance testnet rejected authentication with HTTP 401 (expired API token)")
                    .with_fact("Execution paused waiting for user decision; local replay mode is available")
                    .with_question("Should I wait for refreshed credentials or switch to replay mode?")
                    .with_choices(["Refresh credentials", "Switch to replay mode"]),
            )
            .with_lane("background")
            .with_project("hazy-trade")
            .with_requires_reply(true),
        )
        .await
        .map_err(|e| e.to_string())?;
        all_deliveries.extend(bus.flush_now().await);

        // ── TURN 5: Two related updates + multi-project grouped turn -> Composed (strict attribution + 2 selective cards)
        self.emit_demo_user_turn(
            "Also on Notes CLI queue designing its markdown CLI flags (don't start building yet), and on Pulsecheck queue returning exit code 2 on malformed lines.",
            None,
        )
        .await?;
        let _ = reg.claim_next(&ProjectId::new("pulsecheck")).await;
        let pc_w3 = reg
            .enqueue(
                &ProjectId::new("pulsecheck"),
                NewWorkItem::new(
                    "Return exit code 2 on malformed lines",
                    "Return exit code 2 on malformed service=ok|down input lines with unit tests",
                )
                .with_priority(0),
            )
            .await
            .map_err(|e| e.to_string())?;
        let nc_w1 = reg
            .enqueue(
                &ProjectId::new("notes-cli"),
                NewWorkItem::new(
                    "Design markdown notes CLI flags",
                    "Draft the CLI flag structure for local markdown notes without starting implementation yet",
                )
                .with_priority(0),
            )
            .await
            .map_err(|e| e.to_string())?;

        bus.publish(
            OutboundItem::from_facts(
                "worker:pulsecheck",
                OutboundKind::ProgressReport,
                OutboundFacts::default()
                    .with_subject("Health table formatter step")
                    .with_facts([
                        "Health table formatter implemented with 14/14 unit tests passing",
                        "Pretty-printed `--json` flag is NOT finished yet and starts next",
                    ])
                    .with_scope_completed(false),
            )
            .with_lane("background")
            .with_project("pulsecheck"),
        )
        .await
        .map_err(|e| e.to_string())?;
        bus.publish(
            OutboundItem::from_facts(
                "project:pulsecheck",
                OutboundKind::ProgressReport,
                OutboundFacts::default()
                    .with_subject("Exit code 2 on malformed lines")
                    .with_fact("Queued malformed-line exit code 2 + unit test behind current Pulsecheck work"),
            )
            .with_lane("project")
            .with_project("pulsecheck")
            .with_burst("demo-b5")
            .with_receipt_hint(StackReceiptHint {
                project_id: "pulsecheck".to_string(),
                work_ids: vec![pc_w3.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
        bus.publish(
            OutboundItem::from_facts(
                "project:notes-cli",
                OutboundKind::Question,
                OutboundFacts::default()
                    .with_subject("Design markdown CLI flags")
                    .with_facts([
                        "Queued designing local markdown CLI flags without starting implementation",
                        "No repository folder is linked to Notes CLI yet",
                    ])
                    .with_question("When you are ready to build Notes CLI, should I link an existing folder or create a scratch workspace?")
                    .with_choices(["Link existing folder", "Create scratch workspace"]),
            )
            .with_lane("project")
            .with_project("notes-cli")
            .with_burst("demo-b5")
            .with_requires_reply(true)
            .with_receipt_hint(StackReceiptHint {
                project_id: "notes-cli".to_string(),
                work_ids: vec![nc_w1.id.to_string()],
                action: ReceiptActionKind::Enqueued,
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
        all_deliveries.extend(bus.flush_now().await);

        Ok(all_deliveries)
    }

    pub async fn burst_config(&self) -> BurstConfigDto {
        self.inner.read().await.burst_config
    }

    pub async fn ingest_message(&self, content: String, sender: Option<String>) -> Result<(), String> {
        self.ingest_message_with_origin(content, sender, None, None, None, None, None, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ingest_message_with_origin(
        &self,
        content: String,
        sender: Option<String>,
        source_surface: Option<String>,
        origin_node: Option<String>,
        target_worker: Option<String>,
        destination: Option<String>,
        idempotency_key: Option<String>,
        reply_context: Option<anvil_protocol::ReplyContextDto>,
    ) -> Result<(), String> {
        let surface = match source_surface.as_deref().map(str::trim) {
            None | Some("") => anvil_protocol::ClientSurface::Studio,
            Some(raw) => anvil_protocol::ClientSurface::parse_loose(raw),
        };
        let clean_target = target_worker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(ToString::to_string);
        let clean_destination = destination
            .as_deref()
            .map(|d| anvil_messages::normalize_destination(Some(d)));
        let clean_reply_context = reply_context.and_then(|rc| rc.normalized());
        if let Some(ref cli) = self.daemon_client {
            if sender.as_deref() == Some("assistant") {
                return Err(
                    "Direct assistant chat delivery is forbidden; publish structured facts onto OutboundChatBus instead."
                        .to_string(),
                );
            }
            cli.send_message_with_reply(
                content,
                clean_destination,
                surface,
                idempotency_key,
                clean_target,
                clean_reply_context,
            )
            .await?;
            return Ok(());
        }
        let ingress = self.ingress().await;
        let mut msg = match sender.as_deref() {
            // ENFORCED IN CODE: producers cannot bypass OutboundChatBus by posting `sender="assistant"`.
            Some("assistant") => {
                return Err(
                    "Direct assistant chat delivery is forbidden; publish structured facts onto OutboundChatBus instead."
                        .to_string(),
                );
            }
            Some("system") => InboundMessage::new(Sender::System, content),
            Some(other) if !other.is_empty() && other != "user" => {
                InboundMessage::new(Sender::External(other.to_string()), content)
            }
            _ => InboundMessage::user(content),
        };
        msg.metadata.insert(
            "source_surface".to_string(),
            serde_json::json!(surface.as_label()),
        );
        if let Some(dest) = clean_destination {
            msg.metadata
                .insert("destination".to_string(), serde_json::json!(dest));
        }
        if let Some(node) = origin_node.filter(|n| !n.trim().is_empty()) {
            msg.metadata
                .insert("origin_node".to_string(), serde_json::json!(node));
        }
        if let Some(host) = clean_target {
            msg.metadata
                .insert("target_worker".to_string(), serde_json::json!(host));
        }
        if let Some(rc) = clean_reply_context {
            if let Ok(val) = serde_json::to_value(&rc) {
                msg.metadata.insert("reply_context".to_string(), val);
            }
            if let Some(ref mid) = rc.reply_to_message_id {
                msg.metadata
                    .insert("reply_to_message_id".to_string(), serde_json::json!(mid));
            }
            if let Some(ref pid) = rc.project_id {
                msg.metadata
                    .insert("reply_to_project_id".to_string(), serde_json::json!(pid));
            }
            if let Some(ref qid) = rc.prompt_id {
                msg.metadata
                    .insert("answered_prompt_id".to_string(), serde_json::json!(qid));
            }
            if let Some(ref title) = rc.question_title {
                msg.metadata
                    .insert("reply_to_question_title".to_string(), serde_json::json!(title));
            }
            if let Some(ref preview) = rc.question_preview {
                msg.metadata.insert(
                    "reply_to_question_preview".to_string(),
                    serde_json::json!(preview),
                );
            }
        }
        ingress.ingest(msg).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn list_chats(
        &self,
        limit: usize,
    ) -> Result<Vec<anvil_protocol::ChatStackSummaryDto>, String> {
        let clamped = limit.clamp(1, 200);
        if let Some(ref cli) = self.daemon_client {
            return cli.list_chats(clamped).await;
        }
        let history = Arc::clone(&self.inner.read().await.history);
        let stacks = history
            .list_chat_stacks(clamped)
            .await
            .map_err(|e| e.to_string())?;
        Ok(stacks
            .into_iter()
            .map(|s| anvil_protocol::ChatStackSummaryDto {
                destination: s.destination,
                title: s.title,
                message_count: s.message_count,
                first_seq: s.first_seq,
                last_seq: s.last_seq,
                last_preview: s.last_preview,
                created_at: s.created_at,
                updated_at: s.updated_at,
            })
            .collect())
    }

    pub async fn create_chat(
        &self,
        title: Option<String>,
    ) -> Result<anvil_protocol::ChatStackSummaryDto, String> {
        if let Some(ref cli) = self.daemon_client {
            return cli.create_chat(title).await;
        }
        let history = Arc::clone(&self.inner.read().await.history);
        let short_id = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect::<String>();
        let destination = format!("chat:{short_id}");
        let s = history
            .register_chat_stack(&destination, title.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        Ok(anvil_protocol::ChatStackSummaryDto {
            destination: s.destination,
            title: s.title,
            message_count: s.message_count,
            first_seq: s.first_seq,
            last_seq: s.last_seq,
            last_preview: s.last_preview,
            created_at: s.created_at,
            updated_at: s.updated_at,
        })
    }

    pub async fn search_chat_archive(
        &self,
        query: String,
        destination: Option<String>,
        exclude_destination: Option<String>,
        limit: usize,
    ) -> Result<(String, Vec<anvil_protocol::ChatArchiveSearchHitDto>), String> {
        let clamped = limit.clamp(1, 50);
        if let Some(ref cli) = self.daemon_client {
            return cli
                .search_chat_archive(query, destination, exclude_destination, clamped)
                .await;
        }
        let history = Arc::clone(&self.inner.read().await.history);
        let hits = history
            .search_archive(
                &query,
                destination.as_deref(),
                exclude_destination.as_deref(),
                clamped,
            )
            .await
            .map_err(|e| e.to_string())?;
        let dtos = hits
            .into_iter()
            .map(|h| anvil_protocol::ChatArchiveSearchHitDto {
                seq: h.seq,
                message_id: h.id.to_string(),
                destination: h.destination,
                sender: h.sender.to_string(),
                content: h.content,
                snippet: h.snippet,
                created_at: h.created_at,
                score: h.score,
            })
            .collect();
        Ok((query, dtos))
    }

    pub async fn connect_daemon_peer(&self, addr: String) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("Not attached to a live anvil-agentd daemon.".to_string());
        };
        match cli
            .call(anvil_protocol::ClientRequest::ConnectPeer { addr }, None)
            .await?
        {
            anvil_protocol::DaemonWireFrame::Response {
                ok: true,
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } => Ok(val),
            anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } => Err(anvil_agentd::client::format_wire_error(&err)),
            other => Err(format!("unexpected connect_peer response: {other:?}")),
        }
    }

    pub async fn flush_burst(&self) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(anvil_protocol::ClientRequest::FlushBurst, None)
                .await?;
            parse_daemon_response_json(resp, "FlushBurst")?;
            return Ok(());
        }
        let ingress = self.ingress().await;
        let _ = ingress.flush_now().await;
        Ok(())
    }

    /// Register realistic baseline workspace projects (empty stacks — zero fake tasks!)
    /// so real LLM categorization can immediately route and build their todo lists.
    pub async fn seed_tracked_projects(&self) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let seeds = [
                (
                    "hazy-trade",
                    "Hazy Trade",
                    vec!["hazy trade".to_string(), "hazy-trade-next".to_string()],
                    "Rust trading engine, price markers, and charting UI",
                ),
                (
                    "hazy-chat",
                    "Hazy Chat",
                    vec!["hazy chat".to_string()],
                    "Local-first encrypted chat app with distinct icon & brand style",
                ),
                (
                    "scout",
                    "HazyForge Scout",
                    vec!["hazyforge scout".to_string()],
                    "Lead discovery scraper, lead marking UI, and Facebook comment runner",
                ),
            ];
            for (id, name, aliases, summary) in seeds {
                let resp = cli
                    .call(
                        anvil_protocol::ClientRequest::RegisterProject {
                            id: id.to_string(),
                            name: Some(name.to_string()),
                            summary: Some(summary.to_string()),
                            aliases,
                        },
                        None,
                    )
                    .await?;
                parse_daemon_response_json(resp, "RegisterProject")?;
                let h_resp = cli
                    .call(
                        anvil_protocol::ClientRequest::SetBuilderHarness {
                            project_id: id.to_string(),
                            harness: "pi".to_string(),
                            model: Some(anvil_projects::DEFAULT_BUILDER_MODEL.to_string()),
                            strict_model_lock: None,
                            coding_min_tier: None,
                            non_coding_flexible: None,
                            temporary_ttl_mins: None,
                            revert_on_pool_reset: None,
                            temporary_reason: None,
                            clear_temporary_override: false,
                        },
                        None,
                    )
                    .await?;
                parse_daemon_response_json(h_resp, "SetBuilderHarness")?;
            }
            return Ok(());
        }
        let reg = self.registry().await;
        let projects = [
            Project::new("hazy-trade", "Hazy Trade")
                .with_aliases(["hazy trade", "hazy-trade-next"])
                .with_summary("Rust trading engine, price markers, and charting UI")
                .with_preferred_harness(HarnessKind::Pi, anvil_projects::DEFAULT_BUILDER_MODEL),
            Project::new("hazy-chat", "Hazy Chat")
                .with_aliases(["hazy chat"])
                .with_summary("Local-first encrypted chat app with distinct icon & brand style")
                .with_preferred_harness(HarnessKind::Pi, anvil_projects::DEFAULT_BUILDER_MODEL),
            Project::new("scout", "HazyForge Scout")
                .with_aliases(["hazyforge scout"])
                .with_summary("Lead discovery scraper, lead marking UI, and Facebook comment runner")
                .with_preferred_harness(HarnessKind::Pi, anvil_projects::DEFAULT_BUILDER_MODEL),
        ];
        for p in projects {
            reg.register_project(p).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub async fn update_burst_config(&self, cfg: BurstConfigDto) -> Result<BurstConfigDto, String> {
        cfg.to_burst_config()
            .validate()
            .map_err(|e| e.to_string())?;

        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::UpdateBurstConfig {
                        quiet_window_ms: cfg.quiet_window_ms,
                        max_window_ms: cfg.max_window_ms,
                        max_messages: cfg.max_messages,
                        checkpoint_interval_secs: Some(cfg.checkpoint_interval_secs),
                    },
                    None,
                )
                .await?;
            parse_daemon_response_json(resp, "UpdateBurstConfig")?;
            self.inner.write().await.burst_config = cfg;
            let _ = self
                .wire_tx
                .send(ServerWireMsg::ConfigUpdated { burst_config: cfg });
            return Ok(cfg);
        }

        let mut guard = self.inner.write().await;
        let _ = guard.ingress.shutdown().await;
        for handle in guard.tasks.drain(..) {
            handle.abort();
        }
        {
            let mut t = self.tracker.lock().await;
            *t = OpenBurstTracker::default();
        }

        let history = Arc::clone(guard.ingress.history());
        let (new_ingress, burst_rx) =
            MessageIngress::spawn(history, cfg.to_burst_config()).map_err(|e| e.to_string())?;

        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let tasks = spawn_wiring_tasks(
            &new_ingress,
            burst_rx,
            &guard.registry,
            &guard.outbound_bus,
            &guard.workers,
            guard.pipeline.as_ref(),
            guard.project_organizer.clone(),
            floor_tx.clone(),
            floor_rx,
            cfg,
            Arc::clone(&self.event_log),
            Arc::clone(&self.tracker),
            Arc::clone(&self.burst_seq),
            Arc::clone(&self.fs_fingerprints),
            self.wire_tx.clone(),
        );

        guard.ingress = new_ingress;
        guard.floor_tx = floor_tx;
        guard.burst_config = cfg;
        guard.tasks = tasks;
        let _ = self
            .wire_tx
            .send(ServerWireMsg::ConfigUpdated { burst_config: cfg });
        Ok(cfg)
    }

    /// Reset all runtime state to a fresh empty slate and notify connected browsers.
    /// When attached to `anvil-agentd`, executes a native `ResetRuntime` RPC on the Leader
    /// (which automatically creates a pre-reset recovery snapshot and returns its ID — ANV-01).
    pub async fn reset(&self) -> Result<Option<String>, String> {
        if let Some(sim_handle) = self.sim_task.lock().await.take() {
            sim_handle.abort();
        }
        *self.sim_status.write().await = SimulationStatusDto::default();
        let burst_config = self.burst_config().await;

        if let Some(ref cli) = self.daemon_client {
            let notified = self.daemon_reset_notify.notified();
            let resp = cli
                .call(anvil_protocol::ClientRequest::ResetRuntime, None)
                .await?;
            let val = parse_daemon_response_json(resp, "ResetRuntime")?;
            let recovery_snapshot_id = val
                .get("recovery_snapshot_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    val.get("message")
                        .and_then(|v| v.as_str())
                        .and_then(|msg| msg.split("(recovery snapshot saved: ").nth(1))
                        .and_then(|rest| rest.split(')').next())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
            // Wait briefly for the ordered subscription pump to process `DaemonEvent::RuntimeReset`
            // so `event_log` and all connected Studio tabs reset cleanly before subsequent actions.
            if tokio::time::timeout(Duration::from_millis(750), notified)
                .await
                .is_err()
            {
                self.event_log.write().await.clear();
                self.fs_fingerprints.lock().await.clear();
                self.chat_processing_failures.write().await.clear();
                *self.tracker.lock().await = OpenBurstTracker::default();
                self.burst_seq.store(0, Ordering::SeqCst);
                let _ = self.wire_tx.send(ServerWireMsg::Reset {
                    burst_config,
                    llm_status: self.llm_status.clone(),
                });
            }
            if let Ok(catalog) = cli.list_profiles().await {
                let _ = self.wire_tx.send(ServerWireMsg::ProfilesUpdated { catalog });
            }
            return Ok(recovery_snapshot_id);
        }
        {
            let mut guard = self.inner.write().await;
            let _ = guard.ingress.shutdown().await;
            let _ = guard.outbound_bus.shutdown().await;
            if let Ok(projects) = guard.registry.list_projects().await {
                for p in projects {
                    guard.workers.shutdown_all_for_project(&p.id).await;
                }
            }
            for h in guard.tasks.drain(..) {
                h.abort();
            }
        }
        self.event_log.write().await.clear();
        self.fs_fingerprints.lock().await.clear();
        self.chat_processing_failures.write().await.clear();
        *self.tracker.lock().await = OpenBurstTracker::default();
        self.burst_seq.store(0, Ordering::SeqCst);

        let fresh = Self::build_inner(
            self.data_dir.as_ref(),
            burst_config,
            self.categorizer.clone(),
            self.responder_factory.clone(),
            self.organizer_factory.clone(),
            self.composer.clone(),
            self.project_discoverer.clone(),
            Arc::clone(&self.event_log),
            Arc::clone(&self.tracker),
            Arc::clone(&self.burst_seq),
            Arc::clone(&self.fs_fingerprints),
            self.wire_tx.clone(),
        )
        .await?;
        *self.inner.write().await = fresh;
        let _ = self.wire_tx.send(ServerWireMsg::Reset {
            burst_config,
            llm_status: self.llm_status.clone(),
        });
        Ok(None)
    }

    pub async fn register_project(
        &self,
        id: String,
        name: String,
        summary: String,
        default_agent: Option<String>,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::RegisterProject {
                        id: id.clone(),
                        name: Some(name),
                        summary: if summary.is_empty() { None } else { Some(summary) },
                        aliases: Vec::new(),
                    },
                    None,
                )
                .await?;
            parse_daemon_response_json(resp, "RegisterProject")?;
            // ANV-05: Verify the project is present in authoritative daemon state before reporting success.
            let verified = self
                .get_project_live(&ProjectId::new(&id))
                .await?
                .is_some();
            if !verified {
                return Err(format!(
                    "daemon accepted RegisterProject for `{id}`, but verification did not find it in authoritative state"
                ));
            }
            return Ok(());
        }
        let reg = self.registry().await;
        let mut proj = Project::new(id, name).with_summary(summary);
        if let Some(a) = default_agent
            && !a.trim().is_empty()
        {
            proj = proj.with_default_agent(a);
        }
        reg.register_project(proj)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn enqueue_work(
        &self,
        project_id: String,
        title: String,
        prompt: String,
        priority: i32,
    ) -> Result<String, String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::EnqueueWork {
                        project_id: project_id.clone(),
                        title,
                        prompt,
                        priority,
                    },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(resp, "EnqueueWork")?;
            let work_id = val
                .get("id")
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .ok_or_else(|| "daemon EnqueueWork response missing work item `id`".to_string())?;
            // ANV-05: Verify the newly queued item exists on the authoritative daemon stack.
            let present = self
                .project_stack_live(&ProjectId::new(&project_id))
                .await
                .is_some_and(|s| {
                    s.queued.iter().any(|w| w.id.as_str() == work_id)
                        || s.active.as_ref().is_some_and(|w| w.id.as_str() == work_id)
                        || s.recent_terminal.iter().any(|w| w.id.as_str() == work_id)
                });
            if !present {
                return Err(format!(
                    "daemon accepted EnqueueWork `{work_id}` on `{project_id}`, but post-action verification did not find it"
                ));
            }
            return Ok(work_id);
        }
        let reg = self.registry().await;
        let item = reg
            .enqueue(
                &ProjectId::new(project_id),
                NewWorkItem::new(title, prompt).with_priority(priority),
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(item.id.to_string())
    }

    pub async fn claim_next(&self, project_id: String) -> Result<Option<String>, String> {
        if let Some(ref cli) = self.daemon_client {
            let val = cli.claim_next_work(&project_id).await?;
            return Ok(extract_claimed_work_id(&val));
        }
        let reg = self.registry().await;
        let claimed = reg
            .agent_handle(project_id)
            .claim_next()
            .await
            .map_err(|e| e.to_string())?;
        Ok(claimed.map(|w| w.id.to_string()))
    }

    pub async fn update_progress(
        &self,
        project_id: String,
        work_id: String,
        progress: String,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.update_work_progress(&project_id, Some(work_id), progress)
                .await?;
            return Ok(());
        }
        let reg = self.registry().await;
        reg.agent_handle(project_id.clone())
            .update_progress(&WorkItemId::new(work_id.clone()), progress.clone())
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .publish_outbound(
                OutboundItem::progress_report(
                    format!("worker:{project_id}"),
                    format!("[{project_id}/{work_id}] Progress: {progress}"),
                )
                .with_lane("project")
                .with_project(project_id)
                .with_work(work_id.clone())
                .with_title(format!("Progress on {work_id}")),
            )
            .await;
        Ok(())
    }

    pub async fn steer(
        &self,
        project_id: String,
        work_id: Option<String>,
        directive: String,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.steer_work(&project_id, work_id, directive).await?;
            return Ok(());
        }
        let reg = self.registry().await;
        let wid = work_id.map(WorkItemId::new);
        reg.steer(&ProjectId::new(project_id), wid.as_ref(), directive, vec![])
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn complete(
        &self,
        project_id: String,
        work_id: String,
        result_summary: String,
        updated_project_summary: Option<String>,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.complete_work(&project_id, Some(work_id), result_summary)
                .await?;
            return Ok(());
        }
        let reg = self.registry().await;
        reg.agent_handle(project_id.clone())
            .complete(
                &WorkItemId::new(work_id.clone()),
                result_summary.clone(),
                updated_project_summary,
            )
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .publish_outbound(
                OutboundItem::result(
                    format!("worker:{project_id}"),
                    format!("[{project_id}/{work_id}] Completed: {result_summary}"),
                )
                .with_lane("project")
                .with_project(project_id)
                .with_work(work_id.clone())
                .with_title(format!("Completed {work_id}")),
            )
            .await;
        Ok(())
    }

    pub async fn fail(
        &self,
        project_id: String,
        work_id: String,
        error: String,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.fail_work(&project_id, Some(work_id), error).await?;
            return Ok(());
        }
        let reg = self.registry().await;
        reg.agent_handle(project_id.clone())
            .fail(&WorkItemId::new(work_id.clone()), error.clone())
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .publish_outbound(
                OutboundItem::blocker(
                    format!("worker:{project_id}"),
                    format!("[{project_id}/{work_id}] Blocked / Failed: {error}"),
                )
                .with_lane("project")
                .with_project(project_id)
                .with_work(work_id.clone())
                .with_title(format!("Blocker on {work_id}")),
            )
            .await;
        Ok(())
    }

    pub async fn cancel(
        &self,
        project_id: String,
        work_id: Option<String>,
        reason: String,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.cancel_work(&project_id, work_id, reason).await?;
            return Ok(());
        }
        let reg = self.registry().await;
        let wid = work_id.map(WorkItemId::new);
        reg.cancel(&ProjectId::new(project_id), wid.as_ref(), reason)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Interactively reroute an open work item from one tracked project to another via real
    /// `ProjectRegistry` cancel + enqueue, and emit a live `ClauseRouted` trace to the new target.
    pub async fn reroute_work(
        &self,
        from_project_id: String,
        work_id: String,
        to_project_id: String,
    ) -> Result<String, String> {
        if from_project_id == to_project_id {
            return Err("source and destination project are identical".to_string());
        }
        if let Some(ref cli) = self.daemon_client {
            let val = cli
                .reroute_work(
                    &from_project_id,
                    Some(work_id),
                    &to_project_id,
                    Some(format!("Rerouted interactively to {to_project_id}")),
                )
                .await?;
            let new_id = val
                .get("work_id")
                .or_else(|| val.get("id"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| "daemon RerouteWork response missing new work_id".to_string())?;
            return Ok(new_id.to_string());
        }
        let reg = self.registry().await;
        let from_pid = ProjectId::new(from_project_id.clone());
        let to_pid = ProjectId::new(to_project_id.clone());
        let wid = WorkItemId::new(work_id.clone());

        let stack = reg.project_stack(&from_pid).await.map_err(|e| e.to_string())?;
        let item = stack
            .active
            .into_iter()
            .chain(stack.queued)
            .find(|w| w.id == wid)
            .ok_or_else(|| format!("work item `{work_id}` is not open on `{from_project_id}`"))?;

        reg.cancel(
            &from_pid,
            Some(&wid),
            format!("Rerouted interactively to {to_project_id}"),
        )
        .await
        .map_err(|e| e.to_string())?;

        let new_work = NewWorkItem::new(item.title.clone(), item.prompt.clone())
            .with_priority(item.priority)
            .with_source_messages(item.source_message_ids.clone());
        let created = reg
            .enqueue(&to_pid, new_work)
            .await
            .map_err(|e| e.to_string())?;

        let viz = VizEvent::ClauseRouted {
            burst_id: format!("reroute-{work_id}-{}", created.id),
            clause_index: 0,
            lane: "project".to_string(),
            project_id: Some(to_project_id.clone()),
            work_id: Some(created.id.to_string()),
            priority: created.priority,
            intent: "rerouted".to_string(),
            title: created.title.clone(),
            directive: created.prompt.clone(),
            reasoning: format!(
                "Interactively rerouted by user from `{from_project_id}` ({work_id}) to `{to_project_id}` ({}).",
                created.id
            ),
            action_summary: format!(
                "Rerouted {} -> {} on {} (p={})",
                work_id, created.id, to_project_id, created.priority
            ),
        };
        self.event_log.write().await.push(viz.clone());
        let (global_context, global_context_prompt) = read_global(&reg).await;
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: viz,
            global_context_prompt,
            global_context,
        });

        Ok(created.id.to_string())
    }

    pub async fn write_kb(
        &self,
        project_id: String,
        slug: String,
        title: String,
        content: String,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::WriteKbDoc {
                        project_id,
                        slug,
                        title,
                        content,
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } = resp
            {
                return Err(anvil_agentd::client::format_wire_error(&err));
            }
            return Ok(());
        }
        let reg = self.registry().await;
        reg.agent_handle(project_id)
            .write_kb(&slug, &title, &content)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Bind an explicit worker-addressed workspace path (`git_repo` -> `Acquired`), discover read-only
    /// external sessions, and wake the unified Project Floor Agent if queued work is waiting.
    pub async fn bind_workspace(
        &self,
        project_id: String,
        worker_id: Option<String>,
        path: String,
    ) -> Result<WorkspaceBinding, String> {
        if let Some(ref cli) = self.daemon_client {
            let trimmed = path.trim().to_string();
            if trimmed.is_empty() {
                return Err("workspace path must not be empty".to_string());
            }
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::BindWorkspace {
                        project_id: project_id.clone(),
                        path: trimmed.clone(),
                        worker_id: worker_id.clone(),
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } = resp
            {
                return Err(anvil_agentd::client::format_wire_error(&err));
            }
            if let Ok(Some(proj)) = self.get_project_live(&ProjectId::new(&project_id)).await
                && let Some(b) = proj.properties.git_repo.as_acquired()
            {
                return Ok(b.clone());
            }
            return Ok(WorkspaceBinding::on_worker(
                WorkerId::new(worker_id.unwrap_or_else(|| "local".to_string())),
                trimmed,
            ));
        }
        let (reg, workers, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone(), g.floor_tx.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project `{pid}` not found"))?;
        let wid = WorkerId::new(worker_id.unwrap_or_else(|| "local".to_string()));
        let harness = proj.properties.preferred_harness;
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            return Err("workspace path must not be empty".to_string());
        }

        let check = workers
            .verify_workspace(&wid, harness, &trimmed)
            .await
            .map_err(|e| e.to_string())?;
        if !check.exists {
            return Err(format!(
                "workspace `{trimmed}` does not exist on worker `{wid}` (use init-scratch to create & git init)"
            ));
        }

        let mut binding = WorkspaceBinding::on_worker(wid, trimmed).with_git_verified(check.is_git_repo);
        if let Some(b) = check.default_branch {
            binding = binding.with_branch(b);
        }
        if let Some(r) = check.git_remote {
            binding = binding.with_remote(r);
        }
        reg.bind_workspace(&pid, binding.clone())
            .await
            .map_err(|e| e.to_string())?;

        // Discover read-only external sessions in the newly bound workspace (never hijacked!).
        if let Ok(ext_list) = workers
            .discover_external_sessions(&pid, &binding, harness, 5)
            .await
        {
            for ext in ext_list {
                let mut t = TrackedThread::new_external(
                    format!("ext-{}", ext.session_id),
                    pid.clone(),
                    ext.worker_id,
                    ext.harness_kind,
                    ext.session_ref,
                    ext.model,
                );
                t.cursor = ext.cursor;
                t.rolling_summary = ext.summary;
                t.updated_at = ext.updated_at;
                let _ = reg.upsert_thread(t).await;
            }
        }

        let _ = floor_tx.send(ProjectFloorTrigger::OutsideStackChanged {
            project_id: pid,
            reason: format!("workspace bound ({})", binding.compact_label()),
        });
        Ok(binding)
    }

    /// Create and `git init` an isolated scratch (or explicit) git workspace and bind `git_repo`.
    pub async fn init_scratch_workspace(
        &self,
        project_id: String,
        worker_id: Option<String>,
        path: Option<String>,
    ) -> Result<WorkspaceBinding, String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::InitScratchWorkspace {
                        project_id: project_id.clone(),
                        path: path.clone(),
                        worker_id: worker_id.clone(),
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } = resp
            {
                return Err(anvil_agentd::client::format_wire_error(&err));
            }
            if let Ok(Some(proj)) = self.get_project_live(&ProjectId::new(&project_id)).await
                && let Some(b) = proj.properties.git_repo.as_acquired()
            {
                return Ok(b.clone());
            }
            return Ok(WorkspaceBinding::local(path.unwrap_or_default()));
        }
        let (reg, workers, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone(), g.floor_tx.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project `{pid}` not found"))?;
        let wid = WorkerId::new(worker_id.unwrap_or_else(|| "local".to_string()));
        let target_path = path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| workers.scratch_workspace_path(&pid));

        let binding = workers
            .init_git_workspace(&wid, proj.properties.preferred_harness, &target_path)
            .await
            .map_err(|e| e.to_string())?;
        reg.bind_workspace(&pid, binding.clone())
            .await
            .map_err(|e| e.to_string())?;

        let _ = reg.set_builder_paused(&pid, false).await;
        let _ = floor_tx.send(ProjectFloorTrigger::OutsideStackChanged {
            project_id: pid,
            reason: format!(
                "operator explicitly clicked + Scratch Git to initialize workspace ({}) and start building (overrides any prior hold)",
                binding.compact_label()
            ),
        });
        Ok(binding)
    }

    /// Replicate a project's git repository + dirty edits Just-In-Time to another online cluster node.
    pub async fn sync_workspace(
        &self,
        project_id: String,
        target_worker: String,
        source_worker: Option<String>,
        target_path: Option<String>,
        promote_primary: bool,
    ) -> Result<serde_json::Value, String> {
        self.sync_workspace_with_options(
            project_id,
            target_worker,
            source_worker,
            target_path,
            promote_primary,
            false,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn sync_workspace_with_options(
        &self,
        project_id: String,
        target_worker: String,
        source_worker: Option<String>,
        target_path: Option<String>,
        promote_primary: bool,
        force_overwrite: bool,
        create_backup_ref: bool,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("cross-node workspace sync requires Studio attached to anvil-agentd".into());
        };
        let report = cli
            .sync_project_workspace_with_options(
                &project_id,
                &target_worker,
                source_worker,
                target_path,
                promote_primary,
                force_overwrite,
                create_backup_ref,
            )
            .await?;
        if let Ok(fresh) = cli.list_workspace_sync_conflicts(None).await {
            *self.workspace_sync_conflicts.write().await = fresh.clone();
            let _ = self
                .wire_tx
                .send(ServerWireMsg::WorkspaceSyncConflictsUpdated { conflicts: fresh });
        }
        Ok(report)
    }

    /// Permanently dismiss the `git_repo` Property Steward check ("shut up permanently").
    pub async fn dismiss_git_repo(&self, project_id: String) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            cli.dismiss_git_repo(&project_id).await?;
            return Ok(());
        }
        let reg = self.registry().await;
        reg.dismiss_git_repo_property(&ProjectId::new(project_id))
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Pause or resume autonomous builder feeding on a project floor.
    pub async fn set_builder_paused(
        &self,
        project_id: String,
        paused: bool,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::SetBuilderPaused { project_id, paused },
                    None,
                )
                .await?;
            parse_daemon_response_json(resp, "SetBuilderPaused")?;
            return Ok(());
        }
        let (reg, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.floor_tx.clone())
        };
        let pid = ProjectId::new(project_id);
        reg.set_builder_paused(&pid, paused)
            .await
            .map_err(|e| e.to_string())?;
        if !paused {
            let _ = floor_tx.send(ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid,
                reason: "builder resumed by operator".to_string(),
            });
        }
        Ok(())
    }

    /// Return current daemon-wide global pause state (`wi-56`).
    pub async fn get_global_pause(&self) -> Result<anvil_protocol::GlobalPauseStateDto, String> {
        if let Some(ref cli) = self.daemon_client {
            let st = cli.get_global_pause().await?;
            *self.global_pause_cache.write().await = st.clone();
            return Ok(st);
        }
        Ok(self.global_pause_cache.read().await.clone())
    }

    /// Activate daemon-wide Pause All (`wi-56`).
    pub async fn pause_all(
        &self,
        reason: Option<String>,
        abort_active: bool,
    ) -> Result<anvil_protocol::GlobalPauseActionResultDto, String> {
        if let Some(ref cli) = self.daemon_client {
            let res = cli.pause_all(reason, abort_active).await?;
            *self.global_pause_cache.write().await = res.state.clone();
            let _ = self.wire_tx.send(ServerWireMsg::GlobalPauseUpdated {
                state: res.state.clone(),
            });
            return Ok(res);
        }
        // Standalone non-attached fallback: pause all projects in the embedded registry.
        let reg = self.inner.read().await.registry.clone();
        let projects = reg.list_projects().await.map_err(|e| e.to_string())?;
        let mut gp = self.global_pause_cache.read().await.clone();
        let mut projects_affected = 0usize;
        let changed = !gp.global_paused;
        if !gp.global_paused {
            gp.global_paused = true;
            gp.paused_at = Some(chrono::Utc::now());
            gp.reason = reason.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            gp.prior_project_paused = projects
                .iter()
                .map(|p| (p.id.to_string(), p.properties.builder_paused))
                .collect();
        }
        for p in &projects {
            if !p.properties.builder_paused {
                let _ = reg.set_builder_paused(&p.id, true).await;
                projects_affected += 1;
            }
        }
        *self.global_pause_cache.write().await = gp.clone();
        let _ = self.wire_tx.send(ServerWireMsg::GlobalPauseUpdated {
            state: gp.clone(),
        });
        Ok(anvil_protocol::GlobalPauseActionResultDto {
            state: gp,
            changed,
            projects_affected,
            active_builders_aborted: 0,
            active_builders_abort_attempted: 0,
            active_builders_abort_confirmed: 0,
            agent_hall_tasks_aborted: 0,
            leases_released: 0,
            leases_fenced: 0,
            work_items_requeued: 0,
            termination_errors: Vec::new(),
            projects_resumed: 0,
            projects_kept_paused: 0,
            projects_woken: 0,
        })
    }

    /// Lift daemon-wide Global Pause All (`wi-56`).
    pub async fn resume_all(&self) -> Result<anvil_protocol::GlobalPauseActionResultDto, String> {
        if let Some(ref cli) = self.daemon_client {
            let res = cli.resume_all().await?;
            *self.global_pause_cache.write().await = res.state.clone();
            let _ = self.wire_tx.send(ServerWireMsg::GlobalPauseUpdated {
                state: res.state.clone(),
            });
            return Ok(res);
        }
        let (reg, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.floor_tx.clone())
        };
        let prev = self.global_pause_cache.read().await.clone();
        if !prev.global_paused {
            return Ok(anvil_protocol::GlobalPauseActionResultDto {
                state: prev,
                changed: false,
                projects_affected: 0,
                active_builders_aborted: 0,
                active_builders_abort_attempted: 0,
                active_builders_abort_confirmed: 0,
                agent_hall_tasks_aborted: 0,
                leases_released: 0,
                leases_fenced: 0,
                work_items_requeued: 0,
                termination_errors: Vec::new(),
                projects_resumed: 0,
                projects_kept_paused: 0,
                projects_woken: 0,
            });
        }
        let cleared = anvil_protocol::GlobalPauseStateDto::default();
        *self.global_pause_cache.write().await = cleared.clone();
        let projects = reg.list_projects().await.map_err(|e| e.to_string())?;
        let mut projects_affected = 0usize;
        let mut projects_resumed = 0usize;
        let mut projects_kept_paused = 0usize;
        let mut projects_woken = 0usize;
        for p in projects {
            let was_paused = prev
                .prior_project_paused
                .get(p.id.as_str())
                .copied()
                .unwrap_or(false);
            if was_paused {
                projects_kept_paused += 1;
            } else {
                if p.properties.builder_paused {
                    let _ = reg.set_builder_paused(&p.id, false).await;
                    projects_affected += 1;
                }
                projects_resumed += 1;
                let _ = floor_tx.send(ProjectFloorTrigger::OutsideStackChanged {
                    project_id: p.id.clone(),
                    reason: "global_resume_all".to_string(),
                });
                projects_woken += 1;
            }
        }
        let _ = self.wire_tx.send(ServerWireMsg::GlobalPauseUpdated {
            state: cleared.clone(),
        });
        Ok(anvil_protocol::GlobalPauseActionResultDto {
            state: cleared,
            changed: true,
            projects_affected,
            active_builders_aborted: 0,
            active_builders_abort_attempted: 0,
            active_builders_abort_confirmed: 0,
            agent_hall_tasks_aborted: 0,
            leases_released: 0,
            leases_fenced: 0,
            work_items_requeued: 0,
            termination_errors: Vec::new(),
            projects_resumed,
            projects_kept_paused,
            projects_woken,
        })
    }

    /// Lock or unlock a project to its bound primary machine (`machine_locked = true` by default).
    pub async fn set_project_machine_lock(
        &self,
        project_id: String,
        locked: bool,
    ) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::SetProjectMachineLock { project_id, locked },
                    None,
                )
                .await?;
            return parse_daemon_response_json(resp, "SetProjectMachineLock");
        }
        let reg = self.inner.read().await.registry.clone();
        let pid = ProjectId::new(project_id);
        let saved = reg
            .set_machine_locked(&pid, locked)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "project_id": saved.id.as_str(),
            "machine_locked": saved.properties.machine_locked,
            "focus_rank": saved.properties.focus_rank,
        }))
    }

    /// Atomically update operator focus importance ordering (`#1..#N`) across projects.
    pub async fn set_project_focus_order(
        &self,
        project_ids: Vec<String>,
    ) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::SetProjectFocusOrder { project_ids },
                    None,
                )
                .await?;
            return parse_daemon_response_json(resp, "SetProjectFocusOrder");
        }
        let reg = self.inner.read().await.registry.clone();
        let saved = reg
            .set_project_focus_order(&project_ids)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "projects": saved.iter().map(|p| serde_json::json!({
                "project_id": p.id.as_str(),
                "focus_rank": p.properties.focus_rank,
                "machine_locked": p.properties.machine_locked,
            })).collect::<Vec<_>>()
        }))
    }

    /// Abort the currently running turn on a project's managed builder thread (`pi --mode rpc`)
    /// and pause autonomous feeding so background checkpoints cannot restart it.
    pub async fn abort_builder(&self, project_id: String) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(anvil_protocol::ClientRequest::AbortBuilder { project_id }, None)
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } = resp
            {
                return Err(anvil_agentd::client::format_wire_error(&err));
            }
            return Ok(());
        }
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project `{pid}` not found"))?;
        reg.set_builder_paused(&pid, true).await.map_err(|e| e.to_string())?;
        let lease = reg.get_active_lease(&pid).await.map_err(|e| e.to_string())?;
        let (wid, harness) = lease.as_ref()
            .map(|l| (l.worker_id.clone(), l.harness_kind))
            .unwrap_or_else(|| (
                proj.properties.git_repo.as_acquired()
                    .map(|b| b.worker_id.clone()).unwrap_or_default(),
                proj.properties.preferred_harness,
            ));
        let stop = workers.abort_confirmed(&pid, &wid, harness).await;
        if !stop.confirmed {
            let error = stop.error.unwrap_or_else(|| "worker termination unconfirmed".into());
            if let Some(mut lease) = lease {
                lease.transition(LeaseState::Fenced, Some(error.clone()));
                reg.upsert_lease(lease).await.map_err(|e| e.to_string())?;
            }
            return Err(error);
        }
        if let Some(mut lease) = lease {
            lease.transition(LeaseState::Released, Some("Aborted by operator".to_string()));
            reg.release_terminated_lease(lease).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Manually wake the Project Floor Agent (`OutsideStackChanged`) for a project (resuming if paused).
    pub async fn trigger_feeder(
        &self,
        project_id: String,
        reason: Option<String>,
    ) -> Result<(), String> {
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(anvil_protocol::ClientRequest::TriggerFeeder { project_id }, None)
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                ok: false,
                error: Some(err),
                ..
            } = resp
            {
                return Err(anvil_agentd::client::format_wire_error(&err));
            }
            return Ok(());
        }
        let (reg, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.floor_tx.clone())
        };
        let pid = ProjectId::new(project_id);
        let _ = reg.set_builder_paused(&pid, false).await;
        floor_tx
            .send(ProjectFloorTrigger::OutsideStackChanged {
                project_id: pid,
                reason: reason.unwrap_or_else(|| {
                    "operator explicitly clicked Feed Now to proceed (overrides any prior hold)"
                        .to_string()
                }),
            })
            .map_err(|e| e.to_string())
    }

    /// Return declared capabilities for all builder harnesses registered on the local worker (`pi`, `codex`, `claude`, `agy`, ...).
    pub async fn list_harnesses(&self) -> Vec<HarnessCapabilities> {
        if let Some(ref cli) = self.daemon_client
            && let Ok(anvil_protocol::DaemonWireFrame::Response {
                ok: true,
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            }) = cli.call(anvil_protocol::ClientRequest::ListHarnesses, None).await
            && let Some(raw_list) = val.get("harnesses")
            && let Ok(caps) = serde_json::from_value::<Vec<HarnessCapabilities>>(raw_list.clone())
        {
            return caps;
        }
        let workers = self.inner.read().await.workers.clone();
        workers.list_capabilities(&WorkerId::local()).await
    }

    /// Toggle whether `harness` (e.g. `codex`) persists Anvil-managed threads into its external
    /// app/CLI session list (`ephemeral: !persist`). Defaults to `true` (visible in Codex).
    pub async fn set_harness_persist_sessions(
        &self,
        harness: String,
        persist: bool,
    ) -> Result<Vec<HarnessCapabilities>, String> {
        let kind = HarnessKind::parse_loose(&harness).ok_or_else(|| {
            format!("unsupported harness '{harness}' (supported: pi, codex, claude, agy, master)")
        })?;
        // Always mirror locally too so standalone/fallback state stays in sync.
        let local_workers = self.inner.read().await.workers.clone();
        let local_supported = local_workers
            .set_persist_external_sessions(&WorkerId::local(), kind, persist)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::SetHarnessPersistSessions {
                        harness: kind.as_str().to_string(),
                        persist,
                    },
                    None,
                )
                .await?;
            match resp {
                anvil_protocol::DaemonWireFrame::Response {
                    ok: true,
                    payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                    ..
                } => {
                    if let Some(raw_list) = val.get("harnesses")
                        && let Ok(caps) =
                            serde_json::from_value::<Vec<HarnessCapabilities>>(raw_list.clone())
                    {
                        return Ok(caps);
                    }
                }
                anvil_protocol::DaemonWireFrame::Response {
                    ok: false,
                    error: Some(err),
                    ..
                } => return Err(anvil_agentd::client::format_wire_error(&err)),
                _ => {}
            }
            return Ok(self.list_harnesses().await);
        }
        if !local_supported {
            return Err(format!(
                "harness '{}' does not support toggling external session persistence",
                kind.as_str()
            ));
        }
        Ok(local_workers.list_capabilities(&WorkerId::local()).await)
    }

    /// Switch a project's builder harness (`pi`, `codex`, `claude`, ...) and optional model, shutting down
    /// any previous harness subprocess cleanly before updating `ProjectProperties`.
    pub async fn set_builder_harness(
        &self,
        project_id: String,
        harness: String,
        model: Option<String>,
    ) -> Result<ProjectProperties, String> {
        self.set_builder_harness_with_policy(
            project_id,
            Some(harness),
            model,
            SetBuilderPolicyOpts::default(),
        )
        .await
    }

    /// Switch a project's coding builder harness/model and/or update its tier-floor lock & temporary
    /// override policy cleanly.
    pub async fn set_builder_harness_with_policy(
        &self,
        project_id: String,
        harness: Option<String>,
        model: Option<String>,
        opts: SetBuilderPolicyOpts,
    ) -> Result<ProjectProperties, String> {
        let validated_ttl = anvil_protocol::validate_temporary_override_request(
            opts.temporary_ttl_mins,
            opts.clear_temporary_override,
        )?;
        let validated_revert_pool =
            anvil_protocol::validate_revert_on_pool_reset(opts.revert_on_pool_reset.as_deref())?;
        let harness_trimmed = harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parsed_kind = match harness_trimmed {
            Some(raw) => Some(HarnessKind::parse_loose(raw).ok_or_else(|| {
                format!("unsupported harness '{raw}' (supported: pi, codex, claude, agy, master)")
            })?),
            None => None,
        };
        let has_model = model.as_deref().is_some_and(|m| !m.trim().is_empty());
        let has_policy_change = opts.strict_model_lock.is_some()
            || opts.coding_min_tier.is_some()
            || opts.non_coding_flexible.is_some()
            || validated_ttl.is_some()
            || opts.clear_temporary_override;
        if parsed_kind.is_none() && !has_model && !has_policy_change {
            return Err(
                "provide `harness` or policy fields (`strict_model_lock`, `coding_min_tier`, `non_coding_flexible`, `clear_temporary_override`)".to_string(),
            );
        }

        if let Some(ref cli) = self.daemon_client {
            let resp = cli
                .call(
                    anvil_protocol::ClientRequest::SetBuilderHarness {
                        project_id: project_id.clone(),
                        harness: harness_trimmed.unwrap_or_default().to_string(),
                        model: model.clone(),
                        strict_model_lock: opts.strict_model_lock,
                        coding_min_tier: opts.coding_min_tier.clone(),
                        non_coding_flexible: opts.non_coding_flexible,
                        temporary_ttl_mins: validated_ttl,
                        revert_on_pool_reset: validated_revert_pool.clone(),
                        temporary_reason: opts.temporary_reason.clone(),
                        clear_temporary_override: opts.clear_temporary_override,
                    },
                    None,
                )
                .await?;
            parse_daemon_response_json(resp, "SetBuilderHarness")?;
            if let Ok(Some(proj)) = self.get_project_live(&ProjectId::new(&project_id)).await {
                return Ok(proj.properties);
            }
            let mut props = ProjectProperties::default();
            if let Some(kind) = parsed_kind
                && !opts.clear_temporary_override
                && validated_ttl.is_none()
            {
                props.preferred_harness = kind;
                props.preferred_model = model.unwrap_or_else(|| kind.default_model().to_string());
            }
            if let Some(lock) = opts.strict_model_lock {
                props.strict_model_lock = lock;
            }
            props.coding_min_tier = opts.coding_min_tier;
            if let Some(flex) = opts.non_coding_flexible {
                props.non_coding_flexible = flex;
            }
            return Ok(props);
        }
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project `{pid}` not found"))?;
        let wid = proj
            .properties
            .git_repo
            .as_acquired()
            .map(|b| b.worker_id.clone())
            .unwrap_or_default();
        let target_kind = parsed_kind.unwrap_or(proj.properties.preferred_harness);

        // Verify the requested adapter is actually registered on this worker when changing or
        // temporarily overriding the builder target (not for policy-only or override-clear updates).
        if !opts.clear_temporary_override && (parsed_kind.is_some() || validated_ttl.is_some()) {
            workers
                .adapter_for(&wid, target_kind)
                .await
                .map_err(|e| e.to_string())?;
        }

        let normalized_model = match model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(raw) => Some(match target_kind {
                HarnessKind::Pi => normalize_pi_model(raw),
                HarnessKind::Codex => normalize_codex_model(raw),
                HarnessKind::Claude => normalize_claude_model(raw),
                HarnessKind::Agy => normalize_agy_model(raw),
                HarnessKind::OpenCode => raw.to_string(),
                HarnessKind::Master => {
                    anvil_projects::MasterHarnessSpec::parse(raw)?.canonical_spec()
                }
            }),
            None => None,
        };
        let coding_min_tier_update = match opts.coding_min_tier.as_deref().map(str::trim) {
            None => None,
            Some("") | Some("none") | Some("clear") | Some("any") => Some(None),
            Some(raw) => {
                let tier = anvil_protocol::ModelIntelligenceTier::parse_loose(raw)
                    .ok_or_else(|| {
                        format!(
                            "unsupported coding_min_tier '{raw}' (use frontier_xhigh, frontier_high, balanced, fast_router, or none)"
                        )
                    })?;
                Some(Some(tier.as_str().to_string()))
            }
        };
        let resulting_floor = anvil_protocol::resolve_effective_coding_min_tier(
            proj.properties.coding_min_tier.as_deref(),
            coding_min_tier_update
                .as_ref()
                .map(|opt| opt.as_deref()),
        );
        let mut policy = anvil_projects::BuilderPolicyUpdate {
            harness: None,
            model: None,
            strict_model_lock: opts.strict_model_lock,
            coding_min_tier: coding_min_tier_update,
            non_coding_flexible: opts.non_coding_flexible,
            temporary_model_override: None,
        };
        let effective_target_changed = if opts.clear_temporary_override {
            // Clearing a temporary override MUST ONLY drop `temporary_model_override` without
            // mutating `preferred_harness`/`preferred_model` and without killing running builders.
            policy.temporary_model_override = Some(None);
            false
        } else if let Some(ttl_mins) = validated_ttl {
            if parsed_kind.is_none() && normalized_model.is_none() {
                return Err(
                    "temporary_ttl_mins requires `harness` or `model` to specify the temporary builder target"
                        .to_string(),
                );
            }
            let now = chrono::Utc::now();
            let resolved = normalized_model.clone().unwrap_or_else(|| {
                if parsed_kind.is_some() {
                    target_kind.default_model().to_string()
                } else {
                    proj.properties.preferred_model.clone()
                }
            });
            anvil_protocol::validate_coding_model_against_min_tier(
                pid.as_str(),
                target_kind.as_str(),
                &resolved,
                resulting_floor,
            )?;
            policy.temporary_model_override = Some(Some(anvil_projects::TemporaryModelOverride {
                harness: target_kind,
                model: resolved,
                reason: opts
                    .temporary_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Operator temporary builder override")
                    .to_string(),
                created_at: now,
                expires_at: now + chrono::Duration::minutes(ttl_mins.min(10_080) as i64),
                revert_on_pool_reset: validated_revert_pool,
                approved_by: "operator".to_string(),
            }));
            true
        } else {
            let resolved_model = normalized_model
                .clone()
                .or_else(|| parsed_kind.map(|k| k.default_model().to_string()));
            policy.harness = parsed_kind;
            policy.model = resolved_model.clone();
            let same_baseline =
                parsed_kind.is_none_or(|k| k == proj.properties.preferred_harness)
                    && resolved_model
                        .as_deref()
                        .is_none_or(|rm| proj.properties.preferred_model.eq_ignore_ascii_case(rm));
            !same_baseline
        };
        let updated = reg
            .set_preferred_builder_policy(&pid, policy)
            .await
            .map_err(|e| e.to_string())?;
        if effective_target_changed {
            workers.shutdown_all_for_project(&pid).await;

            if let Some(binding) = updated.properties.git_repo.as_acquired()
                && let Ok(ext_list) = workers
                    .discover_external_sessions(&pid, binding, target_kind, 5)
                    .await
            {
                for ext in ext_list {
                    let mut t = TrackedThread::new_external(
                        format!("ext-{}", ext.session_id),
                        pid.clone(),
                        ext.worker_id,
                        ext.harness_kind,
                        ext.session_ref,
                        ext.model,
                    );
                    t.cursor = ext.cursor;
                    t.rolling_summary = ext.summary;
                    t.updated_at = ext.updated_at;
                    let _ = reg.upsert_thread(t).await;
                }
            }
        }
        Ok(updated.properties)
    }

    /// Return persisted managed + read-only external threads plus live snapshot for a project.
    pub async fn project_threads(
        &self,
        project_id: String,
    ) -> Result<(Vec<TrackedThread>, Option<ThreadSnapshot>), String> {
        if let Some(ref cli) = self.daemon_client {
            let val = cli.get_project_threads(&project_id).await?;
            let threads: Vec<TrackedThread> =
                serde_json::from_value(val["threads"].clone()).unwrap_or_default();
            let snap: Option<ThreadSnapshot> =
                serde_json::from_value(val["live_snapshot"].clone()).ok();
            return Ok((threads, snap));
        }
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let threads = reg.list_threads(&pid).await.map_err(|e| e.to_string())?;
        let snap = if let Ok(Some(proj)) = reg.get_project(&pid).await
            && let Some(binding) = proj.properties.git_repo.as_acquired()
        {
            workers
                .thread_snapshot(&pid, &binding.worker_id, proj.properties.preferred_harness)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        Ok((threads, snap))
    }

    /// Return stored verbatim harness events (`seq > after_seq`, ascending) for a project.
    pub async fn project_harness_events(
        &self,
        project_id: String,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<HarnessEventRecord>, String> {
        let clamped = limit.clamp(1, 500);
        if let Some(ref cli) = self.daemon_client {
            let val = cli
                .get_project_harness_events(&project_id, clamped)
                .await?;
            let mut events: Vec<HarnessEventRecord> =
                serde_json::from_value(val["events"].clone()).unwrap_or_default();
            if after_seq > 0 {
                events.retain(|ev| ev.seq > after_seq);
            }
            return Ok(events);
        }
        let reg = self.registry().await;
        reg.list_harness_events(&ProjectId::new(project_id), after_seq, clamped)
            .await
            .map_err(|e| e.to_string())
    }

    /// Gather real `git status`, `git diff --stat`, changed files, and commits for a project's bound workspace.
    pub async fn project_evidence(
        &self,
        project_id: String,
    ) -> Result<Option<WorkspaceEvidence>, String> {
        if let Some(ref cli) = self.daemon_client {
            let val = cli.get_project_evidence(&project_id).await?;
            let evidence = val
                .get("evidence")
                .ok_or("daemon omitted workspace evidence")?;
            return serde_json::from_value(evidence.clone()).map_err(|e| e.to_string());
        }
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let Some(proj) = reg.get_project(&pid).await.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(binding) = proj.properties.git_repo.as_acquired() else {
            return Ok(None);
        };
        let ev = workers
            .inspect_workspace_diff(
                &binding.worker_id,
                proj.properties.preferred_harness,
                &binding.path,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(Some(ev))
    }

    /// Return the active `StackLease`, recent lease history, and current `stack_revision` for a project.
    pub async fn project_leases(
        &self,
        project_id: String,
        limit: usize,
    ) -> Result<(Option<StackLease>, Vec<StackLease>, u64), String> {
        if let Some(ref cli) = self.daemon_client {
            let val = cli
                .get_project_leases(&project_id, limit.clamp(1, 50))
                .await?;
            let active: Option<StackLease> =
                serde_json::from_value(val["active_lease"].clone()).unwrap_or(None);
            let history: Vec<StackLease> =
                serde_json::from_value(val["leases"].clone()).unwrap_or_default();
            let rev = val["stack_revision"].as_u64().unwrap_or(0);
            return Ok((active, history, rev));
        }
        let reg = self.registry().await;
        let pid = ProjectId::new(project_id);
        let stack_revision = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .map(|p| p.stack_revision)
            .unwrap_or(0);
        let active = reg
            .get_active_lease(&pid)
            .await
            .map_err(|e| e.to_string())?;
        let history = reg
            .list_leases(&pid, limit.clamp(1, 50))
            .await
            .map_err(|e| e.to_string())?;
        Ok((active, history, stack_revision))
    }

    /// List configured Floor / Specialist [`AgentProfile`]s for a project.
    pub async fn list_agent_profiles(&self, project_id: String) -> Result<Vec<AgentProfile>, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::ListAgentProfiles { project_id },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "ListAgentProfiles")?;
            let profiles = serde_json::from_value(val["profiles"].clone())
                .map_err(|e| format!("failed to parse agent profiles: {e}"))?;
            return Ok(profiles);
        }
        let reg = self.registry().await;
        reg.list_agent_profiles(&ProjectId::new(project_id))
            .await
            .map_err(|e| e.to_string())
    }

    /// Create or update a Floor / Specialist [`AgentProfile`] on a project.
    pub async fn upsert_agent_profile(
        &self,
        profile_json: serde_json::Value,
    ) -> Result<AgentProfile, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::UpsertAgentProfile {
                        profile: profile_json,
                    },
                    None,
                )
                .await?;
            match frame {
                anvil_protocol::DaemonWireFrame::Response {
                    payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                    ..
                } => {
                    let saved: AgentProfile = serde_json::from_value(val["profile"].clone())
                        .map_err(|e| format!("failed to parse saved agent profile: {e}"))?;
                    return Ok(saved);
                }
                anvil_protocol::DaemonWireFrame::Response {
                    error: Some(err), ..
                } => {
                    return Err(anvil_agentd::client::format_wire_error(&err));
                }
                _ => {
                    return Err("unexpected response payload from UpsertAgentProfile".into());
                }
            }
        }
        let mut parsed: AgentProfile = serde_json::from_value(profile_json)
            .map_err(|e| format!("InvalidRequest: invalid agent profile JSON: {e}"))?;
        parsed.id = validate_and_sanitize_profile_id(&parsed.id)
            .map_err(|e| format!("InvalidRequest: {e}"))?;
        parsed.name = parsed.name.trim().to_string();
        parsed.description = parsed.description.trim().to_string();
        parsed.job_instructions = parsed.job_instructions.trim().to_string();
        if parsed.name.is_empty() || parsed.job_instructions.is_empty() {
            return Err(
                "InvalidRequest: agent profile requires non-empty `name` and `job_instructions`"
                    .into(),
            );
        }
        parsed
            .validate()
            .map_err(|e| format!("InvalidRequest: {e}"))?;
        let reg = self.registry().await;
        reg.upsert_agent_profile(parsed)
            .await
            .map_err(|e| e.to_string())
    }

    /// Delete a Floor / Specialist [`AgentProfile`] by ID.
    pub async fn delete_agent_profile(
        &self,
        project_id: String,
        profile_id: String,
    ) -> Result<bool, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::DeleteAgentProfile {
                        project_id,
                        profile_id,
                    },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "DeleteAgentProfile")?;
            return Ok(val["deleted"].as_bool().unwrap_or(false));
        }
        let reg = self.registry().await;
        reg.delete_agent_profile(&ProjectId::new(project_id), &profile_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Immediately invoke an Agent Hall profile (Specialist or Human Trier persona) against a
    /// project, optionally overriding harness/model/URL for testing across any model tier.
    #[allow(clippy::too_many_arguments)]
    pub async fn invoke_agent_profile(
        &self,
        project_id: String,
        profile_id: String,
        directive: Option<String>,
        harness_override: Option<String>,
        model_override: Option<String>,
        target_url: Option<String>,
        launch_hint: Option<String>,
        target_node: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached (cannot invoke live Agent Hall profile)".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::InvokeAgentProfile {
                    project_id,
                    profile_id,
                    directive,
                    harness_override,
                    model_override,
                    target_url,
                    launch_hint,
                    target_node,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "InvokeAgentProfile")
    }

    /// List persisted native project artifacts (images, videos, audio, documents) with retention metadata.
    pub async fn list_project_artifacts(
        &self,
        project_id: Option<String>,
        include_purged: bool,
        limit: Option<usize>,
    ) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::ListProjectArtifacts {
                        project_id,
                        include_purged,
                        limit,
                    },
                    None,
                )
                .await?;
            return parse_daemon_response_json(frame, "ListProjectArtifacts");
        }
        let reg = self.registry().await;
        let lim = limit.unwrap_or(100).clamp(1, 500);
        let pid_filter = project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new);
        let list = reg
            .list_artifacts(pid_filter.as_ref(), include_purged, lim)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "artifacts": list }))
    }

    /// Fetch metadata and resolved file path for one project artifact.
    pub async fn get_project_artifact(
        &self,
        project_id: String,
        artifact_id: String,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::GetProjectArtifact {
                    project_id,
                    artifact_id,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "GetProjectArtifact")
    }

    /// Record that an operator opened/viewed a project artifact ("marked read").
    pub async fn mark_project_artifact_viewed(
        &self,
        project_id: String,
        artifact_id: String,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::MarkProjectArtifactViewed {
                    project_id,
                    artifact_id,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "MarkProjectArtifactViewed")
    }

    /// Update retention policy (`"pinned"`, `"retained"`, `"ephemeral"`) on a project artifact.
    pub async fn set_artifact_retention(
        &self,
        project_id: String,
        artifact_id: String,
        retention: String,
        ttl_secs: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::SetArtifactRetention {
                    project_id,
                    artifact_id,
                    retention,
                    ttl_secs,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "SetArtifactRetention")
    }

    /// Permanently delete a project artifact.
    pub async fn delete_project_artifact(
        &self,
        project_id: String,
        artifact_id: String,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::DeleteProjectArtifact {
                    project_id,
                    artifact_id,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "DeleteProjectArtifact")
    }

    /// Trigger the expired / over-quota artifact retention sweeper now.
    pub async fn purge_expired_artifacts(
        &self,
        project_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::PurgeExpiredArtifacts { project_id },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "PurgeExpiredArtifacts")
    }

    pub async fn submit_artifact_feedback(
        &self,
        project_id: String,
        artifact_id: String,
        rating: String,
        notes: Option<String>,
        backing_project_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let Some(ref cli) = self.daemon_client else {
            return Err("daemon client not attached".into());
        };
        let frame = cli
            .call(
                anvil_protocol::ClientRequest::SubmitArtifactFeedback {
                    project_id,
                    artifact_id,
                    rating,
                    notes,
                    backing_project_id,
                },
                None,
            )
            .await?;
        parse_daemon_response_json(frame, "SubmitArtifactFeedback")
    }

    /// Return all persisted per-building LLM model overrides plus the control-plane default model.
    pub async fn get_building_models(&self) -> Result<(BTreeMap<String, String>, String), String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(anvil_protocol::ClientRequest::GetBuildingModels, None)
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                let models = val
                    .get("models")
                    .and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v.clone()).ok())
                    .unwrap_or_default();
                let default_model = val
                    .get("default_model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.llm_status.model)
                    .to_string();
                *self.building_models_cache.write().await = models.clone();
                return Ok((models, default_model));
            }
        }
        let models = if let Some(ref bm) = self.building_models {
            bm.snapshot()
        } else {
            self.building_models_cache.read().await.clone()
        };
        Ok((models, self.llm_status.model.clone()))
    }

    /// Update (or reset to default when `model` is `None`/empty) a control-plane AI building's model.
    pub async fn set_building_model(
        &self,
        slot: String,
        model: Option<String>,
    ) -> Result<(BTreeMap<String, String>, String), String> {
        let clean_slot = normalize_building_model_slot(&slot)
            .ok_or_else(|| "building model slot must not be empty".to_string())?;
        let clean_model = model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::SetBuildingModel {
                        slot: clean_slot,
                        model: clean_model,
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                let models = val
                    .get("models")
                    .and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v.clone()).ok())
                    .unwrap_or_default();
                let default_model = val
                    .get("default_model")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.llm_status.model)
                    .to_string();
                *self.building_models_cache.write().await = models.clone();
                let _ = self.wire_tx.send(ServerWireMsg::BuildingModelsUpdated {
                    models: models.clone(),
                    default_model: default_model.clone(),
                });
                return Ok((models, default_model));
            }
            return Err("unexpected daemon response for SetBuildingModel".to_string());
        }
        let updated = if let Some(ref bm) = self.building_models {
            bm.set_override(&clean_slot, clean_model.as_deref())
        } else {
            let mut guard = self.building_models_cache.write().await;
            match clean_model {
                Some(m) => {
                    guard.insert(clean_slot, m);
                }
                None => {
                    guard.remove(&clean_slot);
                }
            }
            guard.clone()
        };
        *self.building_models_cache.write().await = updated.clone();
        let default_model = self.llm_status.model.clone();
        let _ = self.wire_tx.send(ServerWireMsg::BuildingModelsUpdated {
            models: updated.clone(),
            default_model: default_model.clone(),
        });
        Ok((updated, default_model))
    }

    /// List built-in Process Contexts, user-authored application-level Composable Contexts,
    /// and editable starter templates.
    pub async fn list_composable_contexts(&self) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(anvil_protocol::ClientRequest::ListComposableContexts, None)
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                return Ok(val);
            }
        }
        let reg = self.registry().await;
        let contexts = reg
            .list_composable_contexts()
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "process_contexts": anvil_tools::builtin_process_contexts(),
            "contexts": contexts,
            "templates": anvil_tools::starter_context_templates(),
            "driving_playbooks": anvil_tools::builtin_model_driving_contexts(),
        }))
    }

    /// Create or update one application-level [`ComposableContext`].
    pub async fn upsert_composable_context(
        &self,
        context_json: serde_json::Value,
    ) -> Result<ComposableContext, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::UpsertComposableContext {
                        context: context_json,
                    },
                    None,
                )
                .await?;
            match frame {
                anvil_protocol::DaemonWireFrame::Response {
                    payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                    ..
                } => {
                    let saved: ComposableContext = serde_json::from_value(val["context"].clone())
                        .map_err(|e| format!("failed to parse saved composable context: {e}"))?;
                    let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
                    return Ok(saved);
                }
                anvil_protocol::DaemonWireFrame::Response {
                    error: Some(err), ..
                } => return Err(anvil_agentd::client::format_wire_error(&err)),
                _ => return Err("unexpected response from UpsertComposableContext".into()),
            }
        }
        let parsed: ComposableContext = serde_json::from_value(context_json)
            .map_err(|e| format!("invalid composable context JSON: {e}"))?;
        let reg = self.registry().await;
        let saved = reg
            .upsert_composable_context(parsed)
            .await
            .map_err(|e| e.to_string())?;
        let workers = self.inner.read().await.workers.clone();
        sync_all_projects_stack_contracts(&reg, &workers).await;
        let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
        Ok(saved)
    }

    /// Delete one application-level [`ComposableContext`] by ID.
    pub async fn delete_composable_context(&self, context_id: String) -> Result<bool, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::DeleteComposableContext { context_id },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "DeleteComposableContext")?;
            let deleted = val["deleted"].as_bool().unwrap_or(false);
            if deleted {
                let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
            }
            return Ok(deleted);
        }
        let reg = self.registry().await;
        let deleted = reg
            .delete_composable_context(&context_id)
            .await
            .map_err(|e| e.to_string())?;
        if deleted {
            let workers = self.inner.read().await.workers.clone();
            sync_all_projects_stack_contracts(&reg, &workers).await;
            let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
        }
        Ok(deleted)
    }

    /// Render the exact effective composed prompt, skill list, and isolation summary for a `(project, target, harness, model, profile_id)`.
    pub async fn preview_composed_contexts(
        &self,
        project_id: Option<String>,
        target: String,
        harness: Option<String>,
        model: Option<String>,
        profile_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::PreviewComposedContexts {
                        project_id: project_id.clone(),
                        target: target.clone(),
                        harness: harness.clone(),
                        model: model.clone(),
                        profile_id: profile_id.clone(),
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                return Ok(val);
            }
        }
        let reg = self.registry().await;
        let role = anvil_tools::CompositionRole::parse_loose(&target)
            .unwrap_or(anvil_tools::CompositionRole::Builder);
        let pid = project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ProjectId::new);
        let project = match pid.as_ref() {
            Some(p) => reg.get_project(p).await.ok().flatten(),
            None => None,
        };
        let effective_harness = harness
            .as_deref()
            .and_then(HarnessKind::parse_loose)
            .or_else(|| project.as_ref().map(|p| p.properties.preferred_harness))
            .unwrap_or(HarnessKind::Codex);
        let (harness_arg, model_arg): (Option<String>, Option<String>) = match role {
            anvil_tools::CompositionRole::Builder => (
                Some(effective_harness.as_str().to_string()),
                model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            ),
            anvil_tools::CompositionRole::MasterDriver => {
                let project_spec = project
                    .as_ref()
                    .filter(|p| p.properties.preferred_harness.is_master())
                    .map(|p| {
                        anvil_projects::MasterHarnessSpec::parse_or_default(
                            &p.properties.preferred_model,
                        )
                    })
                    .unwrap_or_default();
                let sub_h = harness
                    .as_deref()
                    .and_then(HarnessKind::parse_loose)
                    .filter(|h| !h.is_master())
                    .unwrap_or(project_spec.subordinate_harness);
                let sub_m = model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if sub_h == project_spec.subordinate_harness {
                            project_spec.subordinate_model.clone()
                        } else if sub_h == HarnessKind::Codex {
                            "gpt-6.3-astra".to_string()
                        } else {
                            sub_h.default_model().to_string()
                        }
                    });
                (Some(sub_h.as_str().to_string()), Some(sub_m))
            }
            _ => (
                None,
                model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            ),
        };
        let profile_arg = profile_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let bundle = anvil_project_manager::compose_project_contexts_for_agent(
            &reg,
            pid.as_ref(),
            &[],
            &[],
            role,
            harness_arg.as_deref(),
            model_arg.as_deref(),
            profile_arg,
        )
        .await;
        let effective_policy = project
            .as_ref()
            .map(|p| p.properties.default_context_policy)
            .unwrap_or(ContextPolicy::Strict);
        let isolation_summary = if role == anvil_tools::CompositionRole::Builder {
            Some(describe_harness_isolation(
                effective_harness,
                effective_policy,
            ))
        } else {
            None
        };
        let repo_root_instructions = if role == anvil_tools::CompositionRole::Builder
            && effective_policy == ContextPolicy::ProjectOnly
        {
            project
                .as_ref()
                .and_then(|p| p.local_repo_path())
                .and_then(|ws| read_project_root_instructions(&ws))
        } else {
            None
        };
        let agent_tuning = project.as_ref().and_then(|p| {
            profile_arg.and_then(|prof| p.properties.tuning_for_agent(prof).cloned())
        });
        Ok(serde_json::json!({
            "bundle": bundle,
            "context_policy": effective_policy.as_str(),
            "isolation_summary": isolation_summary,
            "repo_root_instructions_present": repo_root_instructions.is_some(),
            "repo_root_instructions_preview": repo_root_instructions,
            "project_preview_url": project.as_ref().and_then(|p| p.properties.preview_url.clone()),
            "project_launch_hint": project.as_ref().and_then(|p| p.properties.launch_hint.clone()),
            "agent_tuning": agent_tuning,
        }))
    }

    /// Update per-project context isolation policy, attached/disabled contexts, default skills,
    /// shared preview/launch defaults, and strictly per-project Shared Agent Hall tunings.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_project_context_config(
        &self,
        project_id: String,
        default_context_policy: Option<String>,
        attached_contexts: Option<Vec<String>>,
        disabled_contexts: Option<Vec<String>>,
        default_skills: Option<Vec<String>>,
        preview_url: Option<String>,
        launch_hint: Option<String>,
        agent_tunings: Option<BTreeMap<String, anvil_projects::ProjectAgentTuning>>,
    ) -> Result<Project, String> {
        if let Some(ref cli) = self.daemon_client {
            let tunings_val = agent_tunings
                .as_ref()
                .map(serde_json::to_value)
                .transpose()
                .map_err(|e| format!("failed to serialize agent_tunings: {e}"))?;
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::UpdateProjectContextConfig {
                        project_id,
                        default_context_policy,
                        attached_contexts,
                        disabled_contexts,
                        default_skills,
                        preview_url,
                        launch_hint,
                        agent_tunings: tunings_val,
                    },
                    None,
                )
                .await?;
            match frame {
                anvil_protocol::DaemonWireFrame::Response {
                    payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                    ..
                } => {
                    let updated: Project = serde_json::from_value(val["project"].clone())
                        .map_err(|e| format!("failed to parse updated project: {e}"))?;
                    let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
                    return Ok(updated);
                }
                anvil_protocol::DaemonWireFrame::Response {
                    error: Some(err), ..
                } => return Err(anvil_agentd::client::format_wire_error(&err)),
                _ => return Err("unexpected response from UpdateProjectContextConfig".into()),
            }
        }
        let parsed_policy = match default_context_policy.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(
                ContextPolicy::parse_loose(raw)
                    .ok_or_else(|| format!("unsupported context policy '{raw}'"))?,
            ),
            _ => None,
        };
        let reg = self.registry().await;
        let updated = reg
            .update_project_context_config(
                &ProjectId::new(project_id),
                parsed_policy,
                attached_contexts,
                disabled_contexts,
                default_skills,
                preview_url,
                launch_hint,
                agent_tunings,
            )
            .await
            .map_err(|e| e.to_string())?;
        let workers = self.inner.read().await.workers.clone();
        sync_all_projects_stack_contracts(&reg, &workers).await;
        let _ = self.wire_tx.send(ServerWireMsg::ContextsUpdated);
        Ok(updated)
    }

    /// Discover available local & project skills (read-only catalog for UI pickers; never auto-loaded).
    pub async fn list_available_skills(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<AvailableSkillInfo>, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::ListAvailableSkills {
                        project_id: project_id.clone(),
                    },
                    None,
                )
                .await?;
            if let anvil_protocol::DaemonWireFrame::Response {
                payload: Some(anvil_protocol::ClientResponsePayload::Json(val)),
                ..
            } = frame
            {
                let skills: Vec<AvailableSkillInfo> = serde_json::from_value(val["skills"].clone())
                    .map_err(|e| format!("failed to parse skills list: {e}"))?;
                return Ok(skills);
            }
        }
        let reg = self.registry().await;
        let ws_path = match project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(pid) => reg
                .get_project(&ProjectId::new(pid))
                .await
                .ok()
                .flatten()
                .and_then(|p| p.local_repo_path()),
            None => None,
        };
        Ok(discover_available_skills(ws_path.as_deref()))
    }

    /// Manually fire a Listener, Timer, or Agent internal signal packet directly into a project's `SIG` port.
    pub async fn fire_project_signal(
        &self,
        project_id: String,
        source_kind: String,
        source_id: String,
        summary: Option<String>,
        profile_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::FireProjectSignal {
                        project_id,
                        source_kind,
                        source_id,
                        summary,
                        profile_id,
                    },
                    None,
                )
                .await?;
            return parse_daemon_response_json(frame, "FireProjectSignal");
        }
        let raw_pid = project_id.trim();
        if raw_pid.is_empty() {
            return Err("InvalidRequest: FireProjectSignal requires non-empty `project_id`".into());
        }
        let clean_source_id = source_id.trim().to_string();
        if clean_source_id.is_empty() {
            return Err("InvalidRequest: FireProjectSignal requires non-empty `source_id`".into());
        }
        let pid = ProjectId::new(raw_pid);
        let reg = self.registry().await;
        match reg.get_project(&pid).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(format!("NotFound: project `{pid}` is not registered in Anvil"));
            }
            Err(err) => return Err(format!("Internal: {err}")),
        }
        let kind = match source_kind.trim().to_ascii_lowercase().as_str() {
            "listener" => anvil_projects::ProjectSignalSourceKind::Listener,
            "timer" => anvil_projects::ProjectSignalSourceKind::Timer,
            "scheduler" => anvil_projects::ProjectSignalSourceKind::Scheduler,
            "agent" => anvil_projects::ProjectSignalSourceKind::Agent,
            "system_ops" => anvil_projects::ProjectSignalSourceKind::SystemOps,
            "goal_director" => anvil_projects::ProjectSignalSourceKind::GoalDirector,
            "quota_strategist" => anvil_projects::ProjectSignalSourceKind::QuotaStrategist,
            "human_trier" => anvil_projects::ProjectSignalSourceKind::HumanTrier,
            "artifact_producer" => anvil_projects::ProjectSignalSourceKind::ArtifactProducer,
            other => {
                return Err(format!(
                    "InvalidRequest: unsupported FireProjectSignal source_kind `{other}`"
                ));
            }
        };
        let (resolved_profile, profile_label) = if let Some(explicit_prof) =
            profile_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            match reg.get_agent_profile(&pid, explicit_prof).await {
                Ok(Some(p)) => (Some(p.id), p.name),
                Ok(None) => {
                    return Err(format!(
                        "NotFound: agent profile `{explicit_prof}` not found on project `{pid}`"
                    ));
                }
                Err(err) => return Err(format!("Internal: {err}")),
            }
        } else {
            match reg.get_agent_profile(&pid, &clean_source_id).await {
                Ok(Some(p)) => (Some(p.id), p.name),
                Ok(None) => (None, clean_source_id.clone()),
                Err(err) => return Err(format!("Internal: {err}")),
            }
        };
        let completed_ids: Vec<String> = reg
            .completed_work_history(&pid, 10)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id.to_string())
            .collect();
        let signal_id = format!("sig-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut packet = anvil_projects::ProjectSignalPacket::new(
            signal_id.clone(),
            pid.clone(),
            kind,
            clean_source_id.clone(),
            profile_label,
            if kind == anvil_projects::ProjectSignalSourceKind::Timer {
                "timer_manual_fire"
            } else {
                "manual_signal"
            },
            summary.unwrap_or_else(|| format!("Manual {} signal", kind.as_str())),
        );
        packet.completed_work_ids = completed_ids;
        packet.profile_id = resolved_profile;
        let tx = { self.inner.read().await.floor_tx.clone() };
        let _ = tx.send(ProjectFloorTrigger::InternalSignal {
            project_id: pid,
            signal: Box::new(packet),
        });
        Ok(serde_json::json!({
            "signal_id": signal_id,
            "project_id": raw_pid,
            "source_kind": kind.as_str(),
            "source_id": clean_source_id,
        }))
    }

    /// List durable tasks on the Global Scheduler (all projects or filtered to one `project_id`).
    pub async fn list_scheduled_tasks(
        &self,
        project_id: Option<String>,
    ) -> Result<Vec<anvil_projects::ScheduledTask>, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::ListScheduledTasks { project_id },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "ListScheduledTasks")?;
            let tasks: Vec<anvil_projects::ScheduledTask> =
                serde_json::from_value(val["tasks"].clone()).unwrap_or_default();
            return Ok(tasks);
        }
        let pid = project_id.map(ProjectId::new);
        self.registry()
            .await
            .list_scheduled_tasks(pid.as_ref())
            .await
            .map_err(|e| e.to_string())
    }

    /// Create or update a durable task on the Global Scheduler.
    pub async fn upsert_scheduled_task(
        &self,
        task_json: serde_json::Value,
    ) -> Result<anvil_projects::ScheduledTask, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::UpsertScheduledTask { task: task_json },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "UpsertScheduledTask")?;
            let saved: anvil_projects::ScheduledTask =
                serde_json::from_value(val["task"].clone())
                    .map_err(|e| format!("failed to parse scheduled task: {e}"))?;
            return Ok(saved);
        }
        let parsed: anvil_projects::ScheduledTask = serde_json::from_value(task_json)
            .map_err(|e| format!("invalid scheduled task JSON: {e}"))?;
        self.registry()
            .await
            .upsert_scheduled_task(parsed)
            .await
            .map_err(|e| e.to_string())
    }

    /// Delete a durable task from the Global Scheduler.
    pub async fn delete_scheduled_task(&self, task_id: String) -> Result<bool, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::DeleteScheduledTask { task_id },
                    None,
                )
                .await?;
            let val = parse_daemon_response_json(frame, "DeleteScheduledTask")?;
            return Ok(val["deleted"].as_bool().unwrap_or(false));
        }
        self.registry()
            .await
            .delete_scheduled_task(&task_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Manually fire a durable scheduled task now (sending a Courier to its project Docking Pad or waking its read-only Specialist Agent).
    pub async fn fire_scheduled_task(&self, task_id: String) -> Result<serde_json::Value, String> {
        if let Some(ref cli) = self.daemon_client {
            let frame = cli
                .call(
                    anvil_protocol::ClientRequest::FireScheduledTask { task_id },
                    None,
                )
                .await?;
            return parse_daemon_response_json(frame, "FireScheduledTask");
        }
        let reg = self.registry().await;
        let Some(mut task) = reg
            .get_scheduled_task(&task_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Err(format!("scheduled task `{task_id}` not found"));
        };
        if task.is_system_ops() {
            return Err(
                "System Ops scheduled tasks require an attached anvil-agentd daemon runtime".into(),
            );
        }
        let target_projects: Vec<ProjectId> = if task.is_global() {
            reg.list_projects()
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|p| !p.properties.builder_paused && task.applies_to_project(p.id.as_str()))
                .map(|p| p.id)
                .collect()
        } else {
            match reg.get_project(&task.project_id).await {
                Ok(Some(proj)) if !proj.properties.builder_paused => vec![proj.id],
                _ => Vec::new(),
            }
        };
        if target_projects.is_empty() {
            return Err(if task.is_global() {
                "no active non-paused tracked projects match this global (*) schedule".into()
            } else {
                format!("target project `{}` is paused or not found", task.project_id)
            });
        }
        task.advance_after_fire(chrono::Utc::now());
        let _ = reg.upsert_scheduled_task(task.clone()).await;
        let tx = { self.inner.read().await.floor_tx.clone() };
        let mut signal_ids = Vec::with_capacity(target_projects.len());
        let mut dispatched_projects = Vec::with_capacity(target_projects.len());
        for target_pid in target_projects {
            let completed_ids: Vec<String> = reg
                .completed_work_history(&target_pid, 10)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|w| w.id.to_string())
                .collect();
            let signal_id = format!("sig-sch-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let mut packet = anvil_projects::ProjectSignalPacket::new(
                signal_id.clone(),
                target_pid.clone(),
                anvil_projects::ProjectSignalSourceKind::Scheduler,
                task.id.clone(),
                task.title.clone(),
                "manual_fire",
                task.prompt.clone(),
            );
            packet.completed_work_ids = completed_ids;
            packet.profile_id = match &task.target {
                anvil_projects::ScheduleTarget::PingProject
                | anvil_projects::ScheduleTarget::AskProjectQuestion { .. } => None,
                anvil_projects::ScheduleTarget::RunAgent { profile_id, .. } => {
                    Some(profile_id.clone())
                }
                anvil_projects::ScheduleTarget::RunSystemOps { target_node } => {
                    target_node.clone().or_else(|| Some("system_ops".to_string()))
                }
            };
            packet.required_harness = task.required_harness.clone();
            packet.required_model = task.required_model.clone();
            let _ = tx.send(ProjectFloorTrigger::InternalSignal {
                project_id: target_pid.clone(),
                signal: Box::new(packet),
            });
            signal_ids.push(signal_id);
            dispatched_projects.push(target_pid.to_string());
        }
        Ok(serde_json::json!({
            "fired": true,
            "task_id": task.id,
            "signal_id": signal_ids.first().cloned().unwrap_or_default(),
            "signal_ids": signal_ids,
            "project_id": task.project_id.as_str(),
            "dispatched_projects": dispatched_projects,
        }))
    }

    /// Rescan a project's bound workspace on a specific node (or its primary node / requested git
    /// worktree), emit `WorkspaceTreeSnapshot` + `WorkspaceWorktreesSnapshot`, and return
    /// `(resolved_worker_id, resolved_workspace_path, entries, worktrees)`.
    pub async fn refresh_project_fs_tree(
        &self,
        project_id: &str,
        worker_id: Option<&str>,
        workspace_path: Option<&str>,
        worktree_path: Option<&str>,
    ) -> Result<(String, String, Vec<FsTreeEntryViz>, Vec<WorktreeViz>), String> {
        let req_wid = worker_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                self.daemon_self_node_id
                    .as_deref()
                    .map(|sn| canonicalize_attached_worker_id(raw, sn))
                    .unwrap_or_else(|| raw.to_string())
            });
        let mut req_ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if req_ws.is_none()
            && let Some(ref wid) = req_wid
        {
            req_ws = self
                .daemon_workspaces
                .lock()
                .await
                .get(&(project_id.to_string(), wid.clone()))
                .cloned();
        }

        if let Some(cli) = &self.daemon_client {
            let resp = cli
                .inspect_workspace_fs_tree(
                    project_id,
                    req_wid.clone(),
                    req_ws.clone(),
                    worktree_path.map(ToString::to_string),
                    true,
                )
                .await?;
            if !resp.ok {
                return Err(resp
                    .error
                    .unwrap_or_else(|| format!("failed to inspect workspace for '{project_id}'")));
            }
            let resolved_wid = req_wid.unwrap_or_else(|| "local".to_string());
            let entries: Vec<FsTreeEntryViz> = resp
                .entries
                .into_iter()
                .map(crate::fs_tree::peer_tree_entry_to_viz)
                .collect();
            let worktrees: Vec<WorktreeViz> = resp
                .worktrees
                .into_iter()
                .map(crate::fs_tree::peer_worktree_to_viz)
                .collect();
            if worktree_path.is_none() || resp.resolved_path == resp.active_workspace_path {
                self.fs_fingerprints
                    .lock()
                    .await
                    .insert(format!("{project_id}@{resolved_wid}"), resp.fingerprint);
            }
            let (global_context, global_context_prompt) = self.current_global_context().await;
            let snap_viz = VizEvent::WorkspaceTreeSnapshot {
                project_id: project_id.to_string(),
                worker_id: Some(resolved_wid.clone()),
                workspace_path: resp.resolved_path.clone(),
                entries: entries.clone(),
            };
            self.event_log.write().await.push(snap_viz.clone());
            let _ = self.wire_tx.send(ServerWireMsg::Event {
                event: snap_viz,
                global_context_prompt: global_context_prompt.clone(),
                global_context: global_context.clone(),
            });
            if !worktrees.is_empty() {
                let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                    project_id: project_id.to_string(),
                    worker_id: Some(resolved_wid.clone()),
                    active_workspace_path: resp.active_workspace_path,
                    staged_worktree_path: worktree_path.map(|_| resp.resolved_path.clone()),
                    worktrees: worktrees.clone(),
                    desired_worktree_limit: anvil_projects::DEFAULT_DESIRED_WORKTREE_LIMIT,
                };
                self.event_log.write().await.push(wt_viz.clone());
                let _ = self.wire_tx.send(ServerWireMsg::Event {
                    event: wt_viz,
                    global_context_prompt,
                    global_context,
                });
            }
            return Ok((resolved_wid, resp.resolved_path, entries, worktrees));
        }

        let pid = ProjectId::new(project_id);
        let proj = self
            .get_project_live(&pid)
            .await?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        let binding = proj
            .properties
            .git_repo
            .as_acquired()
            .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?;
        let resolved_wid = req_wid.unwrap_or_else(|| binding.worker_id.to_string());
        // H10: Strictly restrict standalone `workspace_path` to paths registered on this project
        // (`git_repo` or `workspace_replicas`); NEVER allow arbitrary caller-supplied paths.
        let active_ws = resolve_registered_project_workspace_path(&proj, req_ws.as_deref())?;
        let active_ws_bg = PathBuf::from(&active_ws);
        let req_wt = worktree_path.map(str::to_string);
        let active_ws_str_bg = active_ws.clone();

        let (resolved_str, entries, fp, worktrees, is_active_target) =
            tokio::task::spawn_blocking(move || -> Result<_, String> {
                let target_pb = crate::fs_tree::resolve_project_worktree_path(
                    &active_ws_bg,
                    req_wt.as_deref(),
                )?;
                let target_str = target_pb.to_string_lossy().to_string();
                let active_canon = std::fs::canonicalize(&active_ws_bg)
                    .unwrap_or_else(|_| active_ws_bg.clone())
                    .to_string_lossy()
                    .to_string();
                let (entries, fp) = crate::fs_tree::scan_workspace_tree(&target_pb);
                let worktrees =
                    crate::fs_tree::list_git_worktrees(&active_ws_bg, &active_ws_str_bg);
                Ok((target_str.clone(), entries, fp, worktrees, target_str == active_canon))
            })
            .await
            .map_err(|e| format!("scan workspace task failed: {e}"))??;

        if is_active_target {
            self.fs_fingerprints
                .lock()
                .await
                .insert(format!("{project_id}@{resolved_wid}"), fp);
        }

        let (global_context, global_context_prompt) = self.current_global_context().await;
        let snap_viz = VizEvent::WorkspaceTreeSnapshot {
            project_id: project_id.to_string(),
            worker_id: Some(resolved_wid.clone()),
            workspace_path: resolved_str.clone(),
            entries: entries.clone(),
        };
        self.event_log.write().await.push(snap_viz.clone());
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: snap_viz,
            global_context_prompt: global_context_prompt.clone(),
            global_context: global_context.clone(),
        });

        if !worktrees.is_empty() {
            let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                project_id: project_id.to_string(),
                worker_id: Some(resolved_wid.clone()),
                active_workspace_path: active_ws,
                staged_worktree_path: worktree_path.map(|_| resolved_str.clone()),
                worktrees: worktrees.clone(),
                desired_worktree_limit: proj.properties.desired_worktree_limit,
            };
            self.event_log.write().await.push(wt_viz.clone());
            let _ = self.wire_tx.send(ServerWireMsg::Event {
                event: wt_viz,
                global_context_prompt,
                global_context,
            });
        }

        Ok((resolved_wid, resolved_str, entries, worktrees))
    }

    /// List and broadcast all real git worktrees belonging to a project's bound repository.
    pub async fn list_project_worktrees(
        &self,
        project_id: &str,
    ) -> Result<(String, Vec<WorktreeViz>, u8), String> {
        let pid = ProjectId::new(project_id);
        let proj = self
            .get_project_live(&pid)
            .await?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        let binding = proj
            .properties
            .git_repo
            .as_acquired()
            .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?;
        let desired_limit = proj.properties.desired_worktree_limit;
        let active_ws = binding.path.clone();
        let active_ws_bg = PathBuf::from(&active_ws);
        let active_str_bg = active_ws.clone();
        let worktrees = tokio::task::spawn_blocking(move || {
            crate::fs_tree::list_git_worktrees(&active_ws_bg, &active_str_bg)
        })
        .await
        .map_err(|e| format!("list worktrees task failed: {e}"))?;

        if !worktrees.is_empty() {
            let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                project_id: project_id.to_string(),
                worker_id: Some(binding.worker_id.to_string()),
                active_workspace_path: active_ws.clone(),
                staged_worktree_path: None,
                worktrees: worktrees.clone(),
                desired_worktree_limit: desired_limit,
            };
            self.event_log.write().await.push(wt_viz.clone());
            let (global_context, global_context_prompt) = self.current_global_context().await;
            let _ = self.wire_tx.send(ServerWireMsg::Event {
                event: wt_viz,
                global_context_prompt,
                global_context,
            });
        }

        Ok((active_ws, worktrees, desired_limit))
    }

    /// Update a project's soft `desired_worktree_limit` (`1..=12`), broadcast updated properties
    /// + worktrees snapshot, and return `(updated_properties, live_worktrees)`.
    pub async fn set_worktree_policy(
        &self,
        project_id: &str,
        desired_worktree_limit: u8,
    ) -> Result<(ProjectProperties, Vec<WorktreeViz>), String> {
        let reg = self.registry().await;
        let pid = ProjectId::new(project_id);
        let updated = reg
            .set_desired_worktree_limit(&pid, desired_worktree_limit)
            .await
            .map_err(|e| e.to_string())?;

        let mut worktrees = Vec::new();
        if let Some(binding) = updated.properties.git_repo.as_acquired() {
            let active_ws = binding.path.clone();
            let active_ws_bg = PathBuf::from(&active_ws);
            let active_str_bg = active_ws.clone();
            worktrees = tokio::task::spawn_blocking(move || {
                crate::fs_tree::list_git_worktrees(&active_ws_bg, &active_str_bg)
            })
            .await
            .map_err(|e| format!("list worktrees task failed: {e}"))?;

            if worktrees.len() <= updated.properties.desired_worktree_limit as usize
                && updated.properties.consecutive_worktree_overrides > 0
            {
                let _ = reg.set_worktree_override_state(&pid, 0, None).await;
            }
        }

        Ok((updated.properties, worktrees))
    }

    /// Enqueue a high-priority consolidation task and immediately wake the Project Manager LLM
    /// to land a linked worktree back onto the repository's target branch (`master` / main) using
    /// the pre-authorized backup-ref -> merge/rebase -> verify -> remove playbook.
    pub async fn consolidate_project_worktree(
        &self,
        project_id: &str,
        worktree_path: &str,
    ) -> Result<(String, String, String), String> {
        let (reg, floor_tx) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.floor_tx.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        let binding = proj
            .properties
            .git_repo
            .as_acquired()
            .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?;
        let active_ws = binding.path.clone();
        let active_ws_bg = PathBuf::from(&active_ws);
        let active_str_bg = active_ws.clone();
        let req_wt = worktree_path.trim().to_string();
        if req_wt.is_empty() {
            return Err("worktree_path must not be empty".to_string());
        }

        let worktrees = tokio::task::spawn_blocking(move || {
            crate::fs_tree::list_git_worktrees(&active_ws_bg, &active_str_bg)
        })
        .await
        .map_err(|e| format!("list worktrees task failed: {e}"))?;

        let req_canon = std::fs::canonicalize(&req_wt)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| req_wt.clone());
        let target = worktrees
            .iter()
            .find(|w| w.path == req_canon || w.path == req_wt)
            .cloned()
            .ok_or_else(|| {
                format!("worktree '{req_wt}' does not belong to project '{project_id}' repository")
            })?;
        if target.is_main {
            return Err(
                "Cannot consolidate the primary (main) worktree into itself; pick a linked worktree."
                    .to_string(),
            );
        }
        if target.is_prunable {
            return Err(
                "Worktree directory is missing on disk (prunable); delete/prune it instead."
                    .to_string(),
            );
        }

        let target_branch = worktrees
            .iter()
            .find(|w| w.is_main)
            .and_then(|w| w.branch.clone())
            .unwrap_or_else(|| "master".to_string());
        let source_label = target
            .branch
            .clone()
            .unwrap_or_else(|| target.name.clone());
        let slug = anvil_workers::sanitize_worktree_slug(&source_label);
        let areas_note = if target.touched_areas.is_empty() {
            "none detected".to_string()
        } else {
            target.touched_areas.join(", ")
        };

        let prompt = format!(
            "Consolidate linked git worktree `{source_label}` (path: `{}`) back into `{target_branch}` using the pre-authorized non-timid consolidation playbook:\n\
             - Current worktree state: +{} / -{} vs `{target_branch}`, dirty_files={}, touched_areas=[{areas_note}].\n\
             - Steps (do NOT ask permission unless a genuine semantic conflict or unresolvable test failure occurs):\n\
               1. Create a local safety backup ref in that worktree first: `git update-ref refs/anvil-backup/{slug}-$(date +%s) HEAD`.\n\
               2. Inspect and cleanly commit any intended uncommitted changes in that worktree.\n\
               3. Rebase or merge `{source_label}` cleanly onto `{target_branch}`, resolving straightforward conflicts, and run build/test verification.\n\
               4. Switch the project's active workspace to the main worktree via `coordinate_worktrees(action=\"checkout\")` and remove the merged linked worktree + local branch via `coordinate_worktrees(action=\"remove\", worktree_path=\"{}\", delete_branch=true)`.\n\
               5. Publish a concise result summary once consolidated.",
            target.path,
            target.ahead_count,
            target.behind_count,
            target.dirty_count,
            target.path,
        );

        let item = reg
            .enqueue(
                &pid,
                anvil_projects::NewWorkItem::new(
                    format!("Consolidate {source_label} → {target_branch}"),
                    prompt,
                )
                .with_priority(10),
            )
            .await
            .map_err(|e| e.to_string())?;

        let _ = reg.set_builder_paused(&pid, false).await;
        let _ = floor_tx.send(ProjectFloorTrigger::OutsideStackChanged {
            project_id: pid,
            reason: format!(
                "operator clicked Consolidate for linked worktree `{source_label}` -> `{target_branch}` ({})",
                item.id
            ),
        });

        Ok((item.id.to_string(), source_label, target_branch))
    }

    /// Switch (checkout) a project's active bound workspace (`git ws`) to a verified git worktree
    /// belonging to the same repository, updating `ProjectRegistry`, FS tree, and 3D worktrees board.
    pub async fn checkout_project_worktree(
        &self,
        project_id: &str,
        worktree_path: &str,
    ) -> Result<(WorkspaceBinding, Vec<WorktreeViz>, Vec<FsTreeEntryViz>), String> {
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        let current_binding = proj
            .properties
            .git_repo
            .as_acquired()
            .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?;
        let current_ws_pb = PathBuf::from(&current_binding.path);
        let req_wt = worktree_path.trim().to_string();

        let target_pb = tokio::task::spawn_blocking(move || {
            crate::fs_tree::resolve_project_worktree_path(&current_ws_pb, Some(&req_wt))
        })
        .await
        .map_err(|e| format!("resolve worktree task failed: {e}"))??;
        let target_str = target_pb.to_string_lossy().to_string();

        let wid = current_binding.worker_id.clone();
        let harness = proj.properties.preferred_harness;
        let check = workers
            .verify_workspace(&wid, harness, &target_str)
            .await
            .map_err(|e| e.to_string())?;
        if !check.exists {
            return Err(format!("worktree '{target_str}' does not exist on disk"));
        }

        let mut new_binding =
            WorkspaceBinding::on_worker(wid, target_str.clone()).with_git_verified(check.is_git_repo);
        if let Some(b) = check.default_branch {
            new_binding = new_binding.with_branch(b);
        }
        if let Some(r) = check.git_remote {
            new_binding = new_binding.with_remote(r);
        }
        reg.bind_workspace(&pid, new_binding.clone())
            .await
            .map_err(|e| e.to_string())?;

        let target_bg = target_pb.clone();
        let target_str_bg = target_str.clone();
        let (entries, fp, worktrees) = tokio::task::spawn_blocking(move || {
            let (entries, fp) = crate::fs_tree::scan_workspace_tree(&target_bg);
            let worktrees = crate::fs_tree::list_git_worktrees(&target_bg, &target_str_bg);
            (entries, fp, worktrees)
        })
        .await
        .map_err(|e| format!("scan checked-out worktree failed: {e}"))?;

        self.fs_fingerprints
            .lock()
            .await
            .insert(project_id.to_string(), fp);

        let (global_context, global_context_prompt) = read_global(&reg).await;
        let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
            project_id: project_id.to_string(),
            worker_id: Some(new_binding.worker_id.to_string()),
            active_workspace_path: target_str.clone(),
            staged_worktree_path: Some(target_str.clone()),
            worktrees: worktrees.clone(),
            desired_worktree_limit: proj.properties.desired_worktree_limit,
        };
        self.event_log.write().await.push(wt_viz.clone());
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: wt_viz,
            global_context_prompt: global_context_prompt.clone(),
            global_context: global_context.clone(),
        });

        let snap_viz = VizEvent::WorkspaceTreeSnapshot {
            project_id: project_id.to_string(),
            worker_id: Some(new_binding.worker_id.to_string()),
            workspace_path: target_str,
            entries: entries.clone(),
        };
        self.event_log.write().await.push(snap_viz.clone());
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: snap_viz,
            global_context_prompt,
            global_context,
        });

        Ok((new_binding, worktrees, entries))
    }

    /// Safely delete a linked git worktree belonging to a project's repository.
    /// If the deleted worktree was the currently checked-out workspace, switches `git_repo` back to
    /// the primary (main) worktree cleanly. Never deletes the main worktree.
    pub async fn delete_project_worktree(
        &self,
        project_id: &str,
        worktree_path: &str,
        force: bool,
    ) -> Result<(String, Vec<WorktreeViz>, Vec<FsTreeEntryViz>), String> {
        let (reg, workers) = {
            let g = self.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        let pid = ProjectId::new(project_id);
        let proj = reg
            .get_project(&pid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        let current_binding = proj
            .properties
            .git_repo
            .as_acquired()
            .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?;
        let current_ws = current_binding.path.clone();
        let current_ws_pb = PathBuf::from(&current_ws);
        let req_wt = worktree_path.trim().to_string();

        let (main_path, was_active) = tokio::task::spawn_blocking(move || {
            crate::fs_tree::remove_git_worktree(&current_ws_pb, &req_wt, force)
        })
        .await
        .map_err(|e| format!("delete worktree task failed: {e}"))??;

        let active_after = if was_active {
            let wid = current_binding.worker_id.clone();
            let harness = proj.properties.preferred_harness;
            let check = workers
                .verify_workspace(&wid, harness, &main_path)
                .await
                .map_err(|e| e.to_string())?;
            let mut new_binding =
                WorkspaceBinding::on_worker(wid, main_path.clone()).with_git_verified(check.is_git_repo);
            if let Some(b) = check.default_branch {
                new_binding = new_binding.with_branch(b);
            }
            if let Some(r) = check.git_remote {
                new_binding = new_binding.with_remote(r);
            }
            reg.bind_workspace(&pid, new_binding)
                .await
                .map_err(|e| e.to_string())?;
            main_path
        } else {
            current_ws
        };

        let active_pb = PathBuf::from(&active_after);
        let active_str_bg = active_after.clone();
        let (entries, fp, worktrees) = tokio::task::spawn_blocking(move || {
            let (entries, fp) = crate::fs_tree::scan_workspace_tree(&active_pb);
            let worktrees = crate::fs_tree::list_git_worktrees(&active_pb, &active_str_bg);
            (entries, fp, worktrees)
        })
        .await
        .map_err(|e| format!("rescan after delete worktree failed: {e}"))?;

        self.fs_fingerprints
            .lock()
            .await
            .insert(project_id.to_string(), fp);

        let (global_context, global_context_prompt) = read_global(&reg).await;
        let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
            project_id: project_id.to_string(),
            worker_id: Some(current_binding.worker_id.to_string()),
            active_workspace_path: active_after.clone(),
            staged_worktree_path: Some(active_after.clone()),
            worktrees: worktrees.clone(),
            desired_worktree_limit: proj.properties.desired_worktree_limit,
        };
        self.event_log.write().await.push(wt_viz.clone());
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: wt_viz,
            global_context_prompt: global_context_prompt.clone(),
            global_context: global_context.clone(),
        });

        let snap_viz = VizEvent::WorkspaceTreeSnapshot {
            project_id: project_id.to_string(),
            worker_id: Some(current_binding.worker_id.to_string()),
            workspace_path: active_after.clone(),
            entries: entries.clone(),
        };
        self.event_log.write().await.push(snap_viz.clone());
        let _ = self.wire_tx.send(ServerWireMsg::Event {
            event: snap_viz,
            global_context_prompt,
            global_context,
        });

        Ok((active_after, worktrees, entries))
    }

    /// Compute a real visual diff (`unified_diff`, `old_content`, `new_content`, line counts) for a file
    /// inside a project's bound workspace on any cluster node (or an explicitly requested sibling git worktree).
    pub async fn file_visual_diff(
        &self,
        project_id: &str,
        worker_id: Option<&str>,
        workspace_path: Option<&str>,
        rel_path: &str,
        worktree_path: Option<&str>,
    ) -> Result<crate::fs_tree::FileVisualDiffDto, String> {
        let req_wid = worker_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                self.daemon_self_node_id
                    .as_deref()
                    .map(|sn| canonicalize_attached_worker_id(raw, sn))
                    .unwrap_or_else(|| raw.to_string())
            });
        let mut req_ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if req_ws.is_none()
            && let Some(ref wid) = req_wid
        {
            req_ws = self
                .daemon_workspaces
                .lock()
                .await
                .get(&(project_id.to_string(), wid.clone()))
                .cloned();
        }

        if let Some(cli) = &self.daemon_client {
            let resp = cli
                .inspect_workspace_file_diff(
                    project_id,
                    req_wid,
                    req_ws,
                    worktree_path.map(ToString::to_string),
                    rel_path,
                )
                .await?;
            if !resp.ok {
                return Err(resp
                    .error
                    .unwrap_or_else(|| format!("failed to compute visual diff for '{rel_path}'")));
            }
            let diff = resp
                .diff
                .ok_or_else(|| "daemon returned empty diff response".to_string())?;
            return Ok(crate::fs_tree::peer_diff_to_dto(diff));
        }

        let pid = ProjectId::new(project_id);
        let proj = self
            .get_project_live(&pid)
            .await?
            .ok_or_else(|| format!("project '{project_id}' not found"))?;
        // H10: Strictly restrict standalone `workspace_path` to registered project workspace paths.
        let registered_ws = resolve_registered_project_workspace_path(&proj, req_ws.as_deref())?;
        let ws_root = PathBuf::from(registered_ws);
        let req_wt = worktree_path.map(str::to_string);
        let pid_str = project_id.to_string();
        let rel = rel_path.to_string();
        tokio::task::spawn_blocking(move || {
            let target_root =
                crate::fs_tree::resolve_project_worktree_path(&ws_root, req_wt.as_deref())?;
            crate::fs_tree::read_file_visual_diff(&pid_str, &target_root, &rel)
        })
        .await
        .map_err(|e| format!("diff task failed: {e}"))?
    }

    pub fn list_available_editors(&self) -> Vec<crate::fs_tree::EditorOptionDto> {
        crate::fs_tree::detect_available_editors()
    }

    /// Open a project's workspace (or verified sibling git worktree) folder or file in the user's chosen local editor.
    pub async fn open_in_editor(
        &self,
        project_id: &str,
        rel_path: &str,
        editor: Option<String>,
        worktree_path: Option<&str>,
    ) -> Result<crate::fs_tree::OpenInEditorResultDto, String> {
        let pid = ProjectId::new(project_id);
        let ws_path = match self.get_project_live(&pid).await? {
            Some(proj) => proj
                .properties
                .git_repo
                .as_acquired()
                .map(|b| PathBuf::from(&b.path))
                .ok_or_else(|| format!("project '{project_id}' has no bound workspace"))?,
            None => {
                // Fallback for recorded replay if the project's scratch workspace still exists on disk
                if project_id.is_empty()
                    || project_id.contains('/')
                    || project_id.contains('\\')
                    || project_id.contains("..")
                {
                    return Err(format!("project '{project_id}' not found"));
                }
                let fallback = PathBuf::from(
                    self.inner
                        .read()
                        .await
                        .workers
                        .scratch_workspace_path(&pid),
                );
                if fallback.exists() {
                    fallback
                } else {
                    return Err(format!("project '{project_id}' has no workspace on disk"));
                }
            }
        };
        let req_wt = worktree_path.map(str::to_string);
        let rel = rel_path.to_string();
        tokio::task::spawn_blocking(move || {
            let target_root =
                crate::fs_tree::resolve_project_worktree_path(&ws_path, req_wt.as_deref())?;
            crate::fs_tree::open_path_in_editor(&target_root, &rel, editor.as_deref())
        })
        .await
        .map_err(|e| format!("open-in-editor task failed: {e}"))?
    }
}

/// Validate that an optional caller-supplied `workspace_path` in standalone `anvil-viz-server`
/// mode strictly matches one of the project's registered workspace paths (`git_repo` or
/// `workspace_replicas`), preventing arbitrary host filesystem inspection (`H10`).
fn resolve_registered_project_workspace_path(
    proj: &Project,
    requested_workspace_path: Option<&str>,
) -> Result<String, String> {
    let binding = proj
        .properties
        .git_repo
        .as_acquired()
        .ok_or_else(|| format!("NotFound: project '{}' has no bound workspace", proj.id))?;
    let mut registered: Vec<String> = Vec::new();
    if !binding.path.trim().is_empty() {
        registered.push(binding.path.clone());
    }
    for rep in &proj.properties.workspace_replicas {
        if !rep.path.trim().is_empty() && !registered.contains(&rep.path) {
            registered.push(rep.path.clone());
        }
    }
    let Some(explicit) = requested_workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(binding.path.clone());
    };
    let explicit_expanded = crate::fs_tree::expand_tilde(explicit);
    let explicit_canon = std::fs::canonicalize(&explicit_expanded).ok();
    for reg in &registered {
        if reg == explicit {
            return Ok(reg.clone());
        }
        let reg_expanded = crate::fs_tree::expand_tilde(reg);
        if reg_expanded == explicit_expanded {
            return Ok(reg.clone());
        }
        if let (Some(ec), Ok(rc)) = (&explicit_canon, std::fs::canonicalize(&reg_expanded))
            && ec == &rc
        {
            return Ok(reg.clone());
        }
    }
    Err(format!(
        "Unauthorized: workspace_path '{explicit}' is not a registered workspace for project '{}'",
        proj.id
    ))
}

#[allow(clippy::too_many_arguments)]
fn spawn_wiring_tasks(
    ingress: &MessageIngress,
    burst_rx: tokio::sync::mpsc::UnboundedReceiver<anvil_messages::MessageBurst>,
    registry: &ProjectRegistry,
    outbound_bus: &OutboundChatBus,
    workers: &WorkerRegistry,
    pipeline: Option<&BurstPipeline>,
    project_organizer: Option<Arc<dyn ProjectStackOrganizer>>,
    floor_tx: mpsc::UnboundedSender<ProjectFloorTrigger>,
    mut floor_rx: mpsc::UnboundedReceiver<ProjectFloorTrigger>,
    burst_config: BurstConfigDto,
    event_log: Arc<RwLock<EventRecorder>>,
    tracker: Arc<Mutex<OpenBurstTracker>>,
    burst_seq: Arc<AtomicU64>,
    fs_fingerprints: Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
    wire_tx: broadcast::Sender<ServerWireMsg>,
) -> Vec<JoinHandle<()>> {
    let mut tasks = Vec::new();
    let (floor_events_tx, mut floor_events_rx) = broadcast::channel::<CategorizerEvent>(256);
    let checkpoint_debounce = Arc::new(Mutex::new(CheckpointDebounceState::default()));

    // 0a. Unified Project Floor trigger runner with per-project auto-dispatch circuit breaker,
    //     per-project checkpoint debounce tracking, and stale-checkpoint short-circuit.
    //     Lets any in-flight `scheduled_tick` finish atomically, then skips a queued
    //     `agent_settled` iff the project is already completely reconciled (idle, no active work,
    //     no active lease, no queued work). If `scheduled_tick` stopped in between (e.g. lease
    //     still open or next task still queued), `agent_settled` still runs to finish cleanly!
    if let Some(org) = project_organizer {
        let reg = registry.clone();
        let w = workers.clone();
        let ev_tx = floor_events_tx.clone();
        let out_bus = outbound_bus.clone();
        let debounce = Arc::clone(&checkpoint_debounce);
        tasks.push(tokio::spawn(async move {
            let mut loop_guard = anvil_project_manager::AutoDispatchLoopGuard::default();
            while let Some(trigger) = floor_rx.recv().await {
                let pid = trigger.project_id().clone();
                match &trigger {
                    ProjectFloorTrigger::OutsideStackChanged { .. }
                    | ProjectFloorTrigger::UserDirective(_) => {
                        loop_guard.record_operator_reset(&pid);
                    }
                    ProjectFloorTrigger::ThreadCheckpoint {
                        reason, delta_text, ..
                    } => {
                        if let Ok(Some(proj)) = reg.get_project(&pid).await
                            && proj.properties.builder_paused
                        {
                            // Floor is paused — never run automated checkpoint triggers while paused!
                            continue;
                        }
                        if let Ok(Some(lease)) = reg.get_active_lease(&pid).await
                            && lease.state.blocks_auto_dispatch()
                        {
                            // Lease is WaitingForUser — wait for user reply before running automated checkpoints!
                            continue;
                        }
                        if (anvil_project_manager::is_agent_settled_reason(reason)
                            || reason == "scheduled_tick")
                            && is_settled_checkpoint_already_reconciled(&reg, &w, &pid).await
                        {
                            // Earlier run (e.g. overlapping `scheduled_tick`) already marked the
                            // work complete, settled the lease, and left no queued work: skip this
                            // stale checkpoint so we save the LLM call and never double-report!
                            debounce.lock().await.touch(&pid, Instant::now());
                            continue;
                        }
                        // Loop protection ONLY counts consecutive autonomous `agent_settled` turn
                        // completions (or `builder_error:*` failures), NEVER read-only `scheduled_tick`
                        // progress peeks while a single builder turn is legitimately still running!
                        let guard_decision = if reason.starts_with("builder_error:") {
                            loop_guard.record_builder_error(&pid, delta_text)
                        } else if anvil_project_manager::is_agent_settled_reason(reason) {
                            let active_work_ids: Vec<String> = reg
                                .project_stack(&pid)
                                .await
                                .map(|stack| {
                                    stack
                                        .all_active()
                                        .into_iter()
                                        .map(|wi| wi.id.to_string())
                                        .collect()
                                })
                                .unwrap_or_default();
                            loop_guard.record_agent_settled(&pid, &active_work_ids, Instant::now())
                        } else {
                            anvil_project_manager::LoopGuardDecision::Allow
                        };
                        if let anvil_project_manager::LoopGuardDecision::Trip(trip) = guard_decision
                        {
                            let _ = reg.set_builder_paused(&pid, true).await;
                            let _ = out_bus
                                .publish(
                                    OutboundItem::blocker(
                                        format!("project:{pid}"),
                                        trip.message(&pid),
                                    )
                                    .with_lane("project")
                                    .with_project(pid.to_string())
                                    .with_requires_reply(true)
                                    .with_title(trip.title()),
                                )
                                .await;
                            continue;
                        }
                    }
                    ProjectFloorTrigger::PropertyMissing { .. } => {}
                    ProjectFloorTrigger::BuilderQuestionRequested { .. } => {}
                    ProjectFloorTrigger::InternalSignal { signal, .. } => {
                        if let Ok(Some(proj)) = reg.get_project(&pid).await
                            && proj.properties.builder_paused
                        {
                            continue;
                        }
                        let stack_is_idle = reg
                            .project_stack(&pid)
                            .await
                            .map(|stack| stack.is_idle())
                            .unwrap_or(false);
                        loop_guard.record_internal_signal(
                            &pid,
                            signal.source_kind,
                            stack_is_idle,
                        );
                    }
                }
                let org_clone = org.clone();
                let reg_clone = reg.clone();
                let ev_tx_clone = ev_tx.clone();
                let debounce_clone = Arc::clone(&debounce);
                let pid_clone = pid.clone();
                tokio::spawn(async move {
                    debounce_clone.lock().await.mark_started(&pid_clone, Instant::now());
                    let _ = org_clone.handle_trigger(trigger, &reg_clone, &ev_tx_clone).await;
                    debounce_clone.lock().await.mark_finished(&pid_clone, Instant::now());
                });
            }
        }));
    }

    // 0b. `floor_events_rx` is consumed inside the unified causal event multiplexer below so
    //     floor-triggered CategorizerEvents never race against Ingress/Categorizer/Project events.

    // 0c. Live zero-LLM-cost Builder Harness event forwarder (CanonicalThreadEvent -> VizEvent + AgentSettled trigger + live FS edit hook!).
    {
        let mut worker_rx = workers.subscribe();
        let reg = registry.clone();
        let w = workers.clone();
        let ftx = floor_tx.clone();
        let log = Arc::clone(&event_log);
        let fps = Arc::clone(&fs_fingerprints);
        let debounce = Arc::clone(&checkpoint_debounce);
        let tx = wire_tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Ok(ev) = worker_rx.recv().await {
                let mut fs_check_after: Option<(ProjectId, String, String, bool)> = None;
                let maybe_viz = match ev {
                    CanonicalThreadEvent::ThreadStarted {
                        project_id,
                        thread_id,
                        worker_id,
                        harness_kind,
                        model,
                        requested_model,
                        session_ref,
                    } => {
                        debounce.lock().await.touch(&project_id, Instant::now());
                        let mut t = TrackedThread::new_managed(
                            thread_id.clone(),
                            project_id.clone(),
                            worker_id.clone(),
                            harness_kind,
                            session_ref,
                            model.clone(),
                        );
                        t.requested_model = requested_model.clone();
                        let _ = reg.upsert_thread(t).await;
                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: worker_id.to_string(),
                            harness: harness_kind.to_string(),
                            model,
                            requested_model,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "idle".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: None,
                            backoff_attempt: None,
                            backoff_max_attempts: None,
                            backoff_next_retry_at: None,
                            paired_state: None,
                            rolling_summary: String::new(),
                        })
                    }
                    CanonicalThreadEvent::TurnStarted {
                        project_id,
                        thread_id,
                    } => {
                        debounce.lock().await.touch(&project_id, Instant::now());
                        let (wid, harness) = project_worker_and_harness(&reg, &project_id).await;
                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: wid.to_string(),
                            harness: harness.to_string(),
                            model: String::new(),
                            requested_model: None,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "busy".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: None,
                            backoff_attempt: None,
                            backoff_max_attempts: None,
                            backoff_next_retry_at: None,
                            paired_state: None,
                            rolling_summary: String::new(),
                        })
                    }
                    CanonicalThreadEvent::ProviderBackoff {
                        project_id,
                        thread_id,
                        backoff,
                    } => {
                        let (wid, harness) = project_worker_and_harness(&reg, &project_id).await;
                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: wid.to_string(),
                            harness: harness.to_string(),
                            model: String::new(),
                            requested_model: None,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "waiting".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: Some(backoff.reason),
                            backoff_attempt: backoff.attempt,
                            backoff_max_attempts: backoff.max_attempts,
                            backoff_next_retry_at: backoff.next_retry_at.map(|ts| ts.to_rfc3339()),
                            paired_state: None,
                            rolling_summary: String::new(),
                        })
                    }
                    CanonicalThreadEvent::ProviderBackoffCleared {
                        project_id,
                        thread_id,
                    } => {
                        let (wid, harness) = project_worker_and_harness(&reg, &project_id).await;
                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: wid.to_string(),
                            harness: harness.to_string(),
                            model: String::new(),
                            requested_model: None,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "busy".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: None,
                            backoff_attempt: None,
                            backoff_max_attempts: None,
                            backoff_next_retry_at: None,
                            paired_state: None,
                            rolling_summary: String::new(),
                        })
                    }
                    CanonicalThreadEvent::PlanUpdated {
                        project_id,
                        thread_id,
                        items,
                    } => Some(VizEvent::BuilderToolActivity {
                        project_id: project_id.to_string(),
                        thread_id,
                        tool_call_id: format!("plan-{}", items.len()),
                        tool_name: "plan".to_string(),
                        phase: "finished".to_string(),
                        is_error: false,
                        summary: items.join(" | "),
                    }),
                    CanonicalThreadEvent::ToolStarted {
                        project_id,
                        thread_id,
                        tool_call_id,
                        tool_name,
                        args_summary,
                    } => Some(VizEvent::BuilderToolActivity {
                        project_id: project_id.to_string(),
                        thread_id,
                        tool_call_id,
                        tool_name,
                        phase: "started".to_string(),
                        is_error: false,
                        summary: args_summary,
                    }),
                    CanonicalThreadEvent::ToolFinished {
                        project_id,
                        thread_id,
                        tool_call_id,
                        tool_name,
                        is_error,
                        result_summary,
                    } => {
                        if !is_error && crate::fs_tree::should_check_workspace_after_tool(&tool_name)
                        {
                            fs_check_after = Some((
                                project_id.clone(),
                                tool_name.clone(),
                                result_summary.clone(),
                                crate::fs_tree::is_file_edit_tool(&tool_name),
                            ));
                        }
                        Some(VizEvent::BuilderToolActivity {
                            project_id: project_id.to_string(),
                            thread_id,
                            tool_call_id,
                            tool_name,
                            phase: "finished".to_string(),
                            is_error,
                            summary: result_summary,
                        })
                    }
                    CanonicalThreadEvent::AgentSettled {
                        project_id,
                        thread_id,
                        aborted,
                        last_assistant_text,
                    } => {
                        let (wid, harness) = reg
                            .get_project(&project_id)
                            .await
                            .ok()
                            .flatten()
                            .map(|p| {
                                (
                                    p.properties
                                        .git_repo
                                        .as_acquired()
                                        .map(|b| b.worker_id.clone())
                                        .unwrap_or_default(),
                                    p.properties.preferred_harness,
                                )
                            })
                            .unwrap_or((WorkerId::local(), HarnessKind::Pi));

                        let delta_text = match w.take_delta_since_last_check(&project_id, &wid, harness).await {
                            Ok(Some((delta, snap))) => {
                                let mut t = TrackedThread::new_managed(
                                    snap.thread_id,
                                    project_id.clone(),
                                    snap.worker_id,
                                    snap.harness_kind,
                                    snap.session_ref,
                                    snap.model,
                                );
                                t.status = ThreadStatus::Idle;
                                t.rolling_summary = snap.rolling_summary;
                                let _ = reg.upsert_thread(t).await;
                                delta
                            }
                            _ => last_assistant_text.clone().unwrap_or_default(),
                        };

                        // CRITICAL: NEVER trigger an automated ThreadCheckpoint when a turn was aborted!
                        // Aborts are already initiated by the operator or Floor Agent; re-waking causes ping-pong loops.
                        if !aborted {
                            let is_paused = reg
                                .get_project(&project_id)
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|p| p.properties.builder_paused);
                            let blocks_auto = reg
                                .get_active_lease(&project_id)
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|l| l.state.blocks_auto_dispatch());
                            if !is_paused && !blocks_auto {
                                let _ = ftx.send(ProjectFloorTrigger::ThreadCheckpoint {
                                    project_id: project_id.clone(),
                                    reason: "agent_settled".to_string(),
                                    delta_text,
                                });
                            }
                        }

                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: wid.to_string(),
                            harness: harness.to_string(),
                            model: String::new(),
                            requested_model: None,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "idle".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: None,
                            backoff_attempt: None,
                            backoff_max_attempts: None,
                            backoff_next_retry_at: None,
                            paired_state: None,
                            rolling_summary: last_assistant_text.unwrap_or_default(),
                        })
                    }
                    CanonicalThreadEvent::TokenUsageReported {
                        project_id,
                        thread_id,
                        worker_id,
                        harness_kind,
                        model,
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                    } => Some(VizEvent::BuilderTokenUsage {
                        project_id: project_id.to_string(),
                        thread_id,
                        worker_id: worker_id.to_string(),
                        harness: harness_kind.to_string(),
                        model,
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                    }),
                    CanonicalThreadEvent::Error {
                        project_id,
                        thread_id,
                        message,
                    } => {
                        let (wid, harness) = project_worker_and_harness(&reg, &project_id).await;
                        Some(VizEvent::BuilderThreadUpdated {
                            project_id: project_id.to_string(),
                            thread_id,
                            worker_id: wid.to_string(),
                            harness: harness.to_string(),
                            model: String::new(),
                            requested_model: None,
                            effective_access: None,
                            effective_sandbox: None,
                            ownership: "managed".to_string(),
                            status: "error".to_string(),
                            active_tool: None,
                            active_turn_id: None,
                            backoff_reason: None,
                            backoff_attempt: None,
                            backoff_max_attempts: None,
                            backoff_next_retry_at: None,
                            paired_state: None,
                            rolling_summary: message,
                        })
                    }
                    _ => None,
                };

                if let Some(viz) = maybe_viz {
                    log.write().await.push(viz.clone());
                    let (global_context, global_context_prompt) = read_global(&reg).await;
                    let _ = tx.send(ServerWireMsg::Event {
                        event: viz,
                        global_context_prompt,
                        global_context,
                    });
                }

                // React immediately when a builder harness tool finishes and modified workspace files!
                if let Some((pid, tool_name, summary, explicit_edit)) = fs_check_after
                    && let Ok(Some(proj)) = reg.get_project(&pid).await
                    && let Some(binding) = proj.properties.git_repo.as_acquired()
                {
                    let pid_str = pid.to_string();
                    let ws_path = binding.path.clone();
                    let harness = proj.properties.preferred_harness.to_string();
                    let prev_fp = fps.lock().await.get(&pid_str).cloned();
                    let ws_bg = PathBuf::from(&ws_path);
                    let ws_str_bg = ws_path.clone();
                    let sum_bg = summary.clone();
                    if let Ok((delta, worktrees)) = tokio::task::spawn_blocking(move || {
                        let delta = crate::fs_tree::scan_workspace_delta(
                            &ws_bg,
                            prev_fp.as_ref(),
                            Some(&sum_bg),
                            explicit_edit,
                        );
                        let worktrees =
                            crate::fs_tree::list_git_worktrees(&ws_bg, &ws_str_bg);
                        (delta, worktrees)
                    })
                    .await
                    {
                        fps.lock().await.insert(pid_str.clone(), delta.fingerprint);
                        let binding_wid = Some(binding.worker_id.to_string());
                        if !delta.changed_paths.is_empty() {
                            let (global_context, global_context_prompt) = read_global(&reg).await;
                            let snap_viz = VizEvent::WorkspaceTreeSnapshot {
                                project_id: pid_str.clone(),
                                worker_id: binding_wid.clone(),
                                workspace_path: ws_path.clone(),
                                entries: delta.entries,
                            };
                            log.write().await.push(snap_viz.clone());
                            let _ = tx.send(ServerWireMsg::Event {
                                event: snap_viz,
                                global_context_prompt: global_context_prompt.clone(),
                                global_context: global_context.clone(),
                            });

                            let edit_viz = VizEvent::WorkspaceFileEdited {
                                project_id: pid_str.clone(),
                                worker_id: binding_wid.clone(),
                                harness,
                                tool_name,
                                paths: delta.changed_paths,
                                statuses: delta.changed_statuses,
                                added_lines: delta.total_added,
                                removed_lines: delta.total_removed,
                                diff_previews: delta.diff_previews,
                            };
                            log.write().await.push(edit_viz.clone());
                            let _ = tx.send(ServerWireMsg::Event {
                                event: edit_viz,
                                global_context_prompt: global_context_prompt.clone(),
                                global_context: global_context.clone(),
                            });

                            if !worktrees.is_empty() {
                                let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                                    project_id: pid_str,
                                    worker_id: binding_wid,
                                    active_workspace_path: ws_path,
                                    staged_worktree_path: None,
                                    worktrees,
                                    desired_worktree_limit: proj.properties.desired_worktree_limit,
                                };
                                log.write().await.push(wt_viz.clone());
                                let _ = tx.send(ServerWireMsg::Event {
                                    event: wt_viz,
                                    global_context_prompt,
                                    global_context,
                                });
                            }
                        } else if !explicit_edit && !worktrees.is_empty() {
                            // Shell / bash commands may have added, removed, or switched git worktrees!
                            let (global_context, global_context_prompt) = read_global(&reg).await;
                            let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                                project_id: pid_str,
                                worker_id: binding_wid,
                                active_workspace_path: ws_path,
                                staged_worktree_path: None,
                                worktrees,
                                desired_worktree_limit: proj.properties.desired_worktree_limit,
                            };
                            log.write().await.push(wt_viz.clone());
                            let _ = tx.send(ServerWireMsg::Event {
                                event: wt_viz,
                                global_context_prompt,
                                global_context,
                            });
                        }
                    }
                }
            }
        }));
    }

    // 0d. Configurable per-project debounced progress-checkpoint tick (default 90s; 0 = disabled).
    // Resets per project on TurnStarted, FeederDispatched, UserDirective, and any floor checkpoint
    // so short builds never get interrupted mid-flight by a global startup-aligned timer.
    if burst_config.checkpoint_interval_secs > 0 {
        let reg = registry.clone();
        let w = workers.clone();
        let ftx = floor_tx;
        let debounce = Arc::clone(&checkpoint_debounce);
        let check_interval = Duration::from_secs(burst_config.checkpoint_interval_secs);
        let poll_cadence = Duration::from_secs(burst_config.checkpoint_interval_secs.min(5).max(1));
        tasks.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(poll_cadence);
            interval.tick().await;
            loop {
                interval.tick().await;
                let Ok(projects) = reg.list_projects().await else {
                    continue;
                };
                let now = Instant::now();
                for proj in projects {
                    if proj.properties.builder_paused {
                        continue;
                    }
                    if let Ok(Some(lease)) = reg.get_active_lease(&proj.id).await
                        && lease.state.blocks_auto_dispatch()
                    {
                        continue;
                    }
                    let Some(binding) = proj.properties.git_repo.as_acquired() else {
                        continue;
                    };
                    if let Ok(Some(snap)) = w
                        .thread_snapshot(&proj.id, &binding.worker_id, proj.properties.preferred_harness)
                        .await
                        && snap.is_busy
                    {
                        let due = debounce.lock().await.should_fire_scheduled_tick(
                            &proj.id,
                            now,
                            check_interval,
                        );
                        if !due {
                            continue;
                        }
                        if let Ok(Some((delta, _))) = w
                            .take_delta_since_last_check(
                                &proj.id,
                                &binding.worker_id,
                                proj.properties.preferred_harness,
                            )
                            .await
                            && anvil_project_manager::should_wake_pm_for_periodic_delta(&delta)
                        {
                            let _ = ftx.send(ProjectFloorTrigger::ThreadCheckpoint {
                                project_id: proj.id,
                                reason: "scheduled_tick".to_string(),
                                delta_text: delta,
                            });
                        }
                    }
                }
            }
        }));
    }

    // 0e. Durable Verbatim Harness Event Store: persist 100% of substantive raw JSONL records
    //     emitted by builder harnesses (`pi`, `codex`, `claude`, `opencode`) tagged with live
    //     `lease_id` and `stack_revision` for Stage 1/2 inspection and the verbatim `Pi` Inspector.
    {
        let mut raw_rx = workers.subscribe_raw();
        let reg = registry.clone();
        tasks.push(tokio::spawn(async move {
            while let Ok(raw) = raw_rx.recv().await {
                let stack_revision = reg
                    .get_project(&raw.project_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.stack_revision)
                    .unwrap_or(0);
                let lease_id = reg
                    .get_active_lease(&raw.project_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|l| l.lease_id);
                let _ = reg
                    .append_harness_event(NewHarnessEvent {
                        project_id: raw.project_id,
                        thread_id: raw.thread_id,
                        worker_id: raw.worker_id,
                        harness_kind: raw.harness_kind,
                        lease_id,
                        stack_revision,
                        event_type: raw.event_type,
                        summary: raw.summary,
                        raw_json: raw.raw_json,
                    })
                    .await;
            }
        }));
    }

    // 1. REAL Pipeline consumer: feeds every flushed MessageBurst into the REAL LLM Categorizer
    //    and Deterministic Router / ProjectStack Builder!
    let (mut cat_rx, mut burst_rx_fallback) = if let Some(pipe) = pipeline {
        tasks.push(pipe.spawn_consumer(burst_rx));
        (Some(pipe.subscribe()), None)
    } else {
        (None, Some(burst_rx))
    };

    // 2. Unified causally-ordered event multiplexer for Ingress, BurstPipeline, Floor Triggers,
    //    ProjectRegistry, background FS/worktree snapshots, and OutboundChatBus.
    //    Eliminates cross-task races (e.g., `ProjectUpserted` jumping ahead of `BurstCategorized` /
    //    `ClauseRouted(new_project)` while `cat_rx` awaits `read_global`, or `WorkItemQueued` racing
    //    ahead of `ProjectToolCallStarted`).
    {
        let mut ingress_rx = ingress.subscribe();
        let mut proj_rx = registry.subscribe();
        let mut out_rx = outbound_bus.subscribe();
        let (aux_tx, mut aux_rx) = mpsc::unbounded_channel::<VizEvent>();
        let reg = registry.clone();
        let log = Arc::clone(&event_log);
        let trk = Arc::clone(&tracker);
        let bseq = Arc::clone(&burst_seq);
        let fps = Arc::clone(&fs_fingerprints);
        let debounce = Arc::clone(&checkpoint_debounce);
        let tx = wire_tx.clone();
        tasks.push(tokio::spawn(async move {
            let mut ingress_open = true;
            let mut cat_open = cat_rx.is_some();
            let mut burst_fallback_open = burst_rx_fallback.is_some();
            let mut floor_open = true;
            let mut proj_open = true;
            let mut out_open = true;
            let mut deferred_proj: Option<ProjectEvent> = None;

            loop {
                if !ingress_open
                    && !cat_open
                    && !burst_fallback_open
                    && !floor_open
                    && !proj_open
                    && deferred_proj.is_none()
                    && !out_open
                {
                    break;
                }

                tokio::select! {
                    biased;

                    // Stage 1: Raw ingress (`MessageStored`, `BurstFlushed`) — always first.
                    maybe_ev = recv_broadcast(&mut ingress_rx), if ingress_open => {
                        match maybe_ev {
                            Some(ev) => {
                                let viz = map_ingress_event(ev, &trk, &bseq).await;
                                emit_viz_event(&log, &reg, &tx, viz).await;
                            }
                            None => ingress_open = false,
                        }
                    }

                    // Stage 2a: BurstPipeline (`CategorizationStarted`, categorizer hooks,
                    // `BurstCategorized`, `ClauseRouted`, responders, tool calls).
                    // - Categorizer/routing events drain strictly BEFORE `proj_rx`.
                    // - `ResponderStarted` flushes any already-queued `ProjectUpserted` (and
                    //   an immediately-following `ProjectPropertiesUpdated` for that newly
                    //   registered/adopted project) without stealing downstream tool mutations.
                    // - `ProjectToolCallCompleted` / `ResponderCompleted` / `ResponderFailed`
                    //   flush all ready `proj_rx` mutations produced during the tool/turn.
                    maybe_ev = async {
                        match cat_rx.as_mut() {
                            Some(rx) => recv_broadcast(rx).await,
                            None => None,
                        }
                    }, if cat_open => {
                        match maybe_ev {
                            Some(ev) => {
                                match &ev {
                                    CategorizerEvent::FeederDispatched { project_id, .. } => {
                                        debounce
                                            .lock()
                                            .await
                                            .touch(&ProjectId::new(project_id), Instant::now());
                                    }
                                    CategorizerEvent::ResponderStarted {
                                        project_id: Some(pid),
                                        ..
                                    } => {
                                        debounce
                                            .lock()
                                            .await
                                            .mark_started(&ProjectId::new(pid), Instant::now());
                                    }
                                    CategorizerEvent::ResponderCompleted {
                                        project_id: Some(pid),
                                        ..
                                    }
                                    | CategorizerEvent::ResponderFailed {
                                        project_id: Some(pid),
                                        ..
                                    } => {
                                        debounce
                                            .lock()
                                            .await
                                            .mark_finished(&ProjectId::new(pid), Instant::now());
                                    }
                                    _ => {}
                                }
                                drain_causal_project_events_before_cat(
                                    &ev,
                                    &mut proj_rx,
                                    &mut proj_open,
                                    &mut deferred_proj,
                                    &reg,
                                    &log,
                                    &fps,
                                    &tx,
                                    &aux_tx,
                                )
                                .await;
                                handle_categorizer_event_viz(ev, &reg, &log, &tx, &aux_tx).await;
                            }
                            None => cat_open = false,
                        }
                    }

                    // Stage 2b: No-LLM fallback when `pipeline` is None.
                    maybe_burst = async {
                        match burst_rx_fallback.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => None,
                        }
                    }, if burst_fallback_open => {
                        match maybe_burst {
                            Some(burst) => {
                                let viz = VizEvent::CategorizationFailed {
                                    burst_id: burst.id.to_string(),
                                    model: None,
                                    error: "No real LLM provider configured (set OPENAI_API_KEY or sign in via ~/.codex/auth.json)".to_string(),
                                };
                                emit_viz_event(&log, &reg, &tx, viz).await;
                            }
                            None => burst_fallback_open = false,
                        }
                    }

                    // Stage 3: Project Floor Trigger CategorizerEvents (flush tool/turn-induced
                    // registry events before tool/responder completion).
                    maybe_ev = recv_broadcast(&mut floor_events_rx), if floor_open => {
                        match maybe_ev {
                            Some(ev) => {
                                match &ev {
                                    CategorizerEvent::FeederDispatched { project_id, .. } => {
                                        debounce
                                            .lock()
                                            .await
                                            .touch(&ProjectId::new(project_id), Instant::now());
                                    }
                                    CategorizerEvent::ResponderStarted {
                                        project_id: Some(pid),
                                        ..
                                    } => {
                                        debounce
                                            .lock()
                                            .await
                                            .mark_started(&ProjectId::new(pid), Instant::now());
                                    }
                                    CategorizerEvent::ResponderCompleted {
                                        project_id: Some(pid),
                                        ..
                                    }
                                    | CategorizerEvent::ResponderFailed {
                                        project_id: Some(pid),
                                        ..
                                    } => {
                                        debounce
                                            .lock()
                                            .await
                                            .mark_finished(&ProjectId::new(pid), Instant::now());
                                    }
                                    _ => {}
                                }
                                drain_causal_project_events_before_cat(
                                    &ev,
                                    &mut proj_rx,
                                    &mut proj_open,
                                    &mut deferred_proj,
                                    &reg,
                                    &log,
                                    &fps,
                                    &tx,
                                    &aux_tx,
                                )
                                .await;
                                handle_categorizer_event_viz(ev, &reg, &log, &tx, &aux_tx).await;
                            }
                            None => floor_open = false,
                        }
                    }

                    // Stage 4: ProjectRegistry mutations (`ProjectUpserted`, `WorkItemQueued`,
                    // `ProjectPropertiesUpdated`, etc.) — always recorded after categorization/routing.
                    maybe_ev = async {
                        if let Some(ev) = deferred_proj.take() {
                            Some(ev)
                        } else {
                            recv_broadcast(&mut proj_rx).await
                        }
                    }, if proj_open || deferred_proj.is_some() => {
                        match maybe_ev {
                            Some(ev) => {
                                handle_project_event_viz(ev, &reg, &log, &fps, &tx, &aux_tx).await;
                            }
                            None => proj_open = false,
                        }
                    }

                    // Stage 5: Non-blocking async FS tree / git worktree snapshots triggered by Stage 2/4.
                    Some(aux_viz) = aux_rx.recv() => {
                        emit_viz_event(&log, &reg, &tx, aux_viz).await;
                    }

                    // Stage 6: OutboundChatBus lifecycle (`OutboundQueued` -> `OutboundDelivered`).
                    maybe_ev = recv_broadcast(&mut out_rx), if out_open => {
                        match maybe_ev {
                            Some(ev) => {
                                let viz = map_outbound_event(ev);
                                emit_viz_event(&log, &reg, &tx, viz).await;
                            }
                            None => out_open = false,
                        }
                    }

                    else => break,
                }
            }
        }));
    }

    // 4. Live 100ms burst countdown ticker while messages sit in the open burst crate.
    {
        let trk = Arc::clone(&tracker);
        let reg = registry.clone();
        let tx = wire_tx;
        tasks.push(tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            loop {
                interval.tick().await;
                let snapshot = {
                    let t = trk.lock().await;
                    (t.buffered_count, t.first_at, t.last_at)
                };
                if let (count, Some(first), Some(last)) = snapshot
                    && count > 0
                {
                    let now = Instant::now();
                    let quiet_elapsed = now.saturating_duration_since(last).as_millis() as u64;
                    let max_elapsed = now.saturating_duration_since(first).as_millis() as u64;
                    let viz = VizEvent::BurstWindowTick {
                        buffered_count: count,
                        max_messages: burst_config.max_messages,
                        quiet_remaining_ms: burst_config
                            .quiet_window_ms
                            .saturating_sub(quiet_elapsed),
                        quiet_window_ms: burst_config.quiet_window_ms,
                        max_remaining_ms: burst_config.max_window_ms.saturating_sub(max_elapsed),
                        max_window_ms: burst_config.max_window_ms,
                    };
                    let (global_context, global_context_prompt) = read_global(&reg).await;
                    let _ = tx.send(ServerWireMsg::Event {
                        event: viz,
                        global_context_prompt,
                        global_context,
                    });
                }
            }
        }));
    }

    tasks
}

/// Per-project debounce & in-flight state for periodic `scheduled_tick` checkpoints.
#[derive(Default)]
struct CheckpointDebounceState {
    last_activity: std::collections::HashMap<ProjectId, Instant>,
    in_flight: std::collections::HashSet<ProjectId>,
}

impl CheckpointDebounceState {
    fn touch(&mut self, project_id: &ProjectId, now: Instant) {
        self.last_activity.insert(project_id.clone(), now);
    }

    fn mark_started(&mut self, project_id: &ProjectId, now: Instant) {
        self.in_flight.insert(project_id.clone());
        self.last_activity.insert(project_id.clone(), now);
    }

    fn mark_finished(&mut self, project_id: &ProjectId, now: Instant) {
        self.in_flight.remove(project_id);
        self.last_activity.insert(project_id.clone(), now);
    }

    /// Fires a periodic `scheduled_tick` only when `interval > 0`, no floor run is currently
    /// in flight for `project_id`, and at least `interval` has elapsed since the project's
    /// last dispatch/checkpoint activity. First observation of a busy project seeds its clock
    /// at `now` so a brand-new build gets a full `interval` before any periodic peek.
    fn should_fire_scheduled_tick(
        &mut self,
        project_id: &ProjectId,
        now: Instant,
        interval: Duration,
    ) -> bool {
        if interval.is_zero() || self.in_flight.contains(project_id) {
            return false;
        }
        match self.last_activity.get(project_id).copied() {
            Some(last) if now.saturating_duration_since(last) >= interval => {
                self.last_activity.insert(project_id.clone(), now);
                true
            }
            Some(_) => false,
            None => {
                self.last_activity.insert(project_id.clone(), now);
                false
            }
        }
    }
}

/// Returns `true` iff a queued `ThreadCheckpoint` is already completely reconciled (builder idle,
/// no active work item, no queued work waiting for dispatch, and no unsettled `StackLease`).
///
/// If an earlier `scheduled_tick` stopped in between (e.g. marked `wi-1` completed without
/// settling the lease, left `wi-1` active, or left `wi-2` queued), this returns `false` so
/// `agent_settled` STILL runs to finish reconciliation!
async fn is_settled_checkpoint_already_reconciled(
    reg: &ProjectRegistry,
    workers: &WorkerRegistry,
    project_id: &ProjectId,
) -> bool {
    let Ok(Some(proj)) = reg.get_project(project_id).await else {
        return true;
    };
    if let Ok(Some(_lease)) = reg.get_active_lease(project_id).await {
        return false;
    }
    let Ok(stack) = reg.project_stack(project_id).await else {
        return false;
    };
    if stack.active.is_some() || !stack.queued.is_empty() {
        return false;
    }
    if let Some(binding) = proj.properties.git_repo.as_acquired()
        && let Ok(Some(snap)) = workers
            .thread_snapshot(
                project_id,
                &binding.worker_id,
                proj.properties.preferred_harness,
            )
            .await
        && snap.is_busy
    {
        return false;
    }
    true
}

fn try_pop_proj_if(
    proj_rx: &mut broadcast::Receiver<ProjectEvent>,
    proj_open: &mut bool,
    deferred_proj: &mut Option<ProjectEvent>,
    pred: impl Fn(&ProjectEvent) -> bool,
) -> Option<ProjectEvent> {
    if let Some(ev) = deferred_proj.take() {
        if pred(&ev) {
            return Some(ev);
        }
        *deferred_proj = Some(ev);
        return None;
    }
    if let Some(ev) = try_recv_broadcast(proj_rx, proj_open) {
        if pred(&ev) {
            return Some(ev);
        }
        *deferred_proj = Some(ev);
    }
    None
}

/// Flush causally-preceding `ProjectEvent`s right before emitting a `CategorizerEvent`:
/// - Categorizer/routing events (`BurstCategorized`, `ClauseRouted`, categorizer hooks) never
///   yield to `proj_rx`.
/// - `ResponderStarted` flushes any `ProjectUpserted` (and immediately-following adoption
///   `ProjectPropertiesUpdated` for that same newly registered project) while leaving
///   tool-induced mutations (`WorkQueued`, etc.) parked for after `ProjectToolCallStarted`.
/// - `ProjectToolCallCompleted`, `ResponderCompleted`, `ResponderFailed`, and `AssistantReplied`
///   flush all ready `proj_rx` mutations produced during that tool call / turn.
#[allow(clippy::too_many_arguments)]
async fn drain_causal_project_events_before_cat(
    ev: &CategorizerEvent,
    proj_rx: &mut broadcast::Receiver<ProjectEvent>,
    proj_open: &mut bool,
    deferred_proj: &mut Option<ProjectEvent>,
    reg: &ProjectRegistry,
    log: &Arc<RwLock<EventRecorder>>,
    fps: &Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
    tx: &broadcast::Sender<ServerWireMsg>,
    aux_tx: &mpsc::UnboundedSender<VizEvent>,
) {
    match ev {
        CategorizerEvent::ResponderStarted { .. } => {
            let mut newly_upserted = std::collections::HashSet::<ProjectId>::new();
            while let Some(pev) = try_pop_proj_if(proj_rx, proj_open, deferred_proj, |p| match p {
                ProjectEvent::ProjectUpserted { .. } => true,
                ProjectEvent::ProjectPropertiesUpdated { project_id, .. } => {
                    newly_upserted.contains(project_id)
                }
                _ => false,
            }) {
                if let ProjectEvent::ProjectUpserted { ref project } = pev {
                    newly_upserted.insert(project.id.clone());
                }
                handle_project_event_viz(pev, reg, log, fps, tx, aux_tx).await;
            }
        }
        CategorizerEvent::ProjectToolCallCompleted { .. }
        | CategorizerEvent::ResponderCompleted { .. }
        | CategorizerEvent::ResponderFailed { .. }
        | CategorizerEvent::AssistantReplied { .. } => {
            while let Some(pev) = try_pop_proj_if(proj_rx, proj_open, deferred_proj, |_| true) {
                handle_project_event_viz(pev, reg, log, fps, tx, aux_tx).await;
            }
        }
        _ => {}
    }
}

async fn recv_broadcast<T: Clone>(rx: &mut broadcast::Receiver<T>) -> Option<T> {
    loop {
        match rx.recv().await {
            Ok(v) => return Some(v),
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

fn try_recv_broadcast<T: Clone>(rx: &mut broadcast::Receiver<T>, open: &mut bool) -> Option<T> {
    if !*open {
        return None;
    }
    loop {
        match rx.try_recv() {
            Ok(v) => return Some(v),
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(broadcast::error::TryRecvError::Empty) => return None,
            Err(broadcast::error::TryRecvError::Closed) => {
                *open = false;
                return None;
            }
        }
    }
}

async fn emit_viz_event(
    log: &Arc<RwLock<EventRecorder>>,
    reg: &ProjectRegistry,
    tx: &broadcast::Sender<ServerWireMsg>,
    viz: VizEvent,
) {
    log.write().await.push(viz.clone());
    let (global_context, global_context_prompt) = read_global(reg).await;
    let _ = tx.send(ServerWireMsg::Event {
        event: viz,
        global_context_prompt,
        global_context,
    });
}

async fn map_ingress_event(
    ev: IngressEvent,
    trk: &Arc<Mutex<OpenBurstTracker>>,
    bseq: &Arc<AtomicU64>,
) -> VizEvent {
    match ev {
        IngressEvent::MessageStored { message } => {
            {
                let mut t = trk.lock().await;
                let now = Instant::now();
                if t.first_at.is_none() {
                    t.first_at = Some(now);
                }
                t.last_at = Some(now);
                t.buffered_count += 1;
            }
            let source_surface = message
                .metadata
                .get("source_surface")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| Some("studio".to_string()));
            let origin_node = message
                .metadata
                .get("origin_node")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| Some("local".to_string()));
            let destination = Some(message.destination().to_string());
            let reply_context = message
                .metadata
                .get("reply_context")
                .and_then(|v| serde_json::from_value::<anvil_iso::ReplyContextViz>(v.clone()).ok());
            VizEvent::MessageStored {
                seq: message.seq,
                id: message.id.to_string(),
                sender: message.sender.to_string(),
                content: message.content,
                source_surface,
                origin_node,
                destination,
                bypasses_burst_crate: false,
                already_flushed: false,
                reply_context,
            }
        }
        IngressEvent::BurstFlushed { burst } => {
            {
                let mut t = trk.lock().await;
                t.buffered_count = 0;
                t.first_at = None;
                t.last_at = None;
            }
            let seq_num = bseq.fetch_add(1, Ordering::SeqCst) + 1;
            let (first_seq, last_seq) = burst.seq_range().unwrap_or((0, 0));
            let message_seqs = burst.messages.iter().map(|m| m.seq).collect();
            VizEvent::BurstFlushed {
                burst_id: burst.id.to_string(),
                burst_seq: seq_num,
                first_seq,
                last_seq,
                message_seqs,
                flush_reason: map_flush_reason(burst.flush_reason),
                coalesced_preview: burst.coalesced_text(),
            }
        }
    }
}

async fn handle_categorizer_event_viz(
    ev: CategorizerEvent,
    reg: &ProjectRegistry,
    log: &Arc<RwLock<EventRecorder>>,
    tx: &broadcast::Sender<ServerWireMsg>,
    aux_tx: &mpsc::UnboundedSender<VizEvent>,
) {
    let Some(viz) = map_categorizer_event(ev) else {
        return;
    };
    let maybe_wt_refresh = match &viz {
        VizEvent::ProjectToolCallCompleted {
            project_id,
            tool_name,
            success: true,
            ..
        } if tool_name == "coordinate_worktrees" => Some(project_id.clone()),
        _ => None,
    };
    emit_viz_event(log, reg, tx, viz).await;

    if let Some(pid_str) = maybe_wt_refresh {
        let reg_bg = reg.clone();
        let aux_bg = aux_tx.clone();
        tokio::spawn(async move {
            if let Ok(Some(proj)) = reg_bg.get_project(&ProjectId::new(&pid_str)).await
                && let Some(binding) = proj.properties.git_repo.as_acquired()
            {
                let ws_path = binding.path.clone();
                let binding_wid = Some(binding.worker_id.to_string());
                let ws_bg = PathBuf::from(&ws_path);
                let ws_str_bg = ws_path.clone();
                let desired_limit = proj.properties.desired_worktree_limit;
                if let Ok(worktrees) = tokio::task::spawn_blocking(move || {
                    crate::fs_tree::list_git_worktrees(&ws_bg, &ws_str_bg)
                })
                .await
                    && !worktrees.is_empty()
                {
                    let _ = aux_bg.send(VizEvent::WorkspaceWorktreesSnapshot {
                        project_id: pid_str,
                        worker_id: binding_wid,
                        active_workspace_path: ws_path,
                        staged_worktree_path: None,
                        worktrees,
                        desired_worktree_limit: desired_limit,
                    });
                }
            }
        });
    }
}

fn canonicalize_attached_worker_id(raw: &str, self_node_id: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        self_node_id.to_string()
    } else {
        trimmed.to_string()
    }
}

type AttachedContext = Arc<RwLock<Option<(GlobalProjectContext, String, Instant)>>>;

// A scan can outlive a work transition. Publish with the latest stack, keeping
// the read guard through broadcast so a newer context cannot overtake it.
async fn publish_workspace_event(
    log: &RwLock<EventRecorder>,
    tx: &broadcast::Sender<ServerWireMsg>,
    cache: &AttachedContext,
    event: VizEvent,
) {
    let mut recorder = log.write().await;
    let current = cache.read().await;
    if let Some((context, prompt, _)) = current.as_ref() {
        recorder.push(event.clone());
        let _ = tx.send(ServerWireMsg::Event {
            event,
            global_context_prompt: prompt.clone(),
            global_context: context.clone(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn spawn_attached_node_fs_scan(
    cli: anvil_agentd::DaemonClient,
    fs_fp: Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
    fs_inflight: Arc<Mutex<std::collections::HashSet<String>>>,
    log: Arc<RwLock<EventRecorder>>,
    tx: broadcast::Sender<ServerWireMsg>,
    cache: AttachedContext,
    pid_str: String,
    wid_str: String,
    ws_path: String,
    harness: String,
    tool_name: String,
    summary: String,
    explicit_edit: bool,
    is_initial_bind: bool,
) {
    let inflight_key = format!("{pid_str}@{wid_str}");
    if !fs_inflight.lock().await.insert(inflight_key.clone()) {
        return;
    }
    tokio::spawn(async move {
        let prev_fp = fs_fp.lock().await.get(&inflight_key).cloned();
        let resp = cli
            .inspect_workspace_fs_tree(
                &pid_str,
                Some(wid_str.clone()),
                Some(ws_path.clone()),
                None,
                true,
            )
            .await;
        fs_inflight.lock().await.remove(&inflight_key);
        let Ok(resp) = resp else {
            return;
        };
        if !resp.ok {
            return;
        }
        let entries: Vec<FsTreeEntryViz> = resp
            .entries
            .into_iter()
            .map(crate::fs_tree::peer_tree_entry_to_viz)
            .collect();
        let worktrees: Vec<WorktreeViz> = resp
            .worktrees
            .into_iter()
            .map(crate::fs_tree::peer_worktree_to_viz)
            .collect();
        let resolved_ws = if resp.resolved_path.is_empty() {
            ws_path.clone()
        } else {
            resp.resolved_path.clone()
        };
        let active_ws = if resp.active_workspace_path.is_empty() {
            resolved_ws.clone()
        } else {
            resp.active_workspace_path.clone()
        };
        let (changed_paths, changed_statuses, mut total_added, mut total_removed) =
            crate::fs_tree::compute_changed_paths_from_fingerprint(
                &entries,
                &resp.fingerprint,
                prev_fp.as_ref(),
                &resolved_ws,
                if summary.is_empty() {
                    None
                } else {
                    Some(summary.as_str())
                },
                explicit_edit,
            );
        fs_fp.lock().await.insert(inflight_key, resp.fingerprint);

        if is_initial_bind || !changed_paths.is_empty() {
            let snap_viz = VizEvent::WorkspaceTreeSnapshot {
                project_id: pid_str.clone(),
                worker_id: Some(wid_str.clone()),
                workspace_path: resolved_ws.clone(),
                entries,
            };
            publish_workspace_event(&log, &tx, &cache, snap_viz).await;

            if !is_initial_bind && !changed_paths.is_empty() {
                let mut diff_previews = Vec::new();
                let mut fetched_added = 0u32;
                let mut fetched_removed = 0u32;
                for (idx, rel) in changed_paths.iter().take(4).enumerate() {
                    let fallback_status = changed_statuses
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| "modified".to_string());
                    if let Ok(diff_resp) = cli
                        .inspect_workspace_file_diff(
                            &pid_str,
                            Some(wid_str.clone()),
                            Some(resolved_ws.clone()),
                            None,
                            rel,
                        )
                        .await
                        && diff_resp.ok
                        && let Some(diff) = diff_resp.diff
                    {
                        fetched_added = fetched_added.saturating_add(diff.added_lines);
                        fetched_removed = fetched_removed.saturating_add(diff.removed_lines);
                        diff_previews.push(FileDiffPreviewViz {
                            path: rel.clone(),
                            status: if diff.status == "clean" {
                                fallback_status
                            } else {
                                diff.status
                            },
                            added_lines: diff.added_lines,
                            removed_lines: diff.removed_lines,
                            unified_diff: anvil_workers::truncate_utf8(
                                &diff.unified_diff,
                                anvil_workers::MAX_DIFF_PREVIEW_BYTES,
                            ),
                        });
                    }
                }
                if !diff_previews.is_empty() {
                    total_added = total_added.max(fetched_added);
                    total_removed = total_removed.max(fetched_removed);
                }
                let edit_viz = VizEvent::WorkspaceFileEdited {
                    project_id: pid_str.clone(),
                    worker_id: Some(wid_str.clone()),
                    harness,
                    tool_name,
                    paths: changed_paths,
                    statuses: changed_statuses,
                    added_lines: total_added,
                    removed_lines: total_removed,
                    diff_previews,
                };
                publish_workspace_event(&log, &tx, &cache, edit_viz).await;
            }

            if !worktrees.is_empty() {
                let wt_viz = VizEvent::WorkspaceWorktreesSnapshot {
                    project_id: pid_str,
                    worker_id: Some(wid_str),
                    active_workspace_path: active_ws,
                    staged_worktree_path: None,
                    worktrees,
                    desired_worktree_limit: anvil_projects::DEFAULT_DESIRED_WORKTREE_LIMIT,
                };
                publish_workspace_event(&log, &tx, &cache, wt_viz).await;
            }
        }
    });
}

async fn handle_project_event_viz(
    ev: ProjectEvent,
    reg: &ProjectRegistry,
    log: &Arc<RwLock<EventRecorder>>,
    fps: &Arc<Mutex<std::collections::HashMap<String, crate::fs_tree::WorkspaceFingerprint>>>,
    tx: &broadcast::Sender<ServerWireMsg>,
    aux_tx: &mpsc::UnboundedSender<VizEvent>,
) {
    let Some(viz) = map_project_event(ev) else {
        let _ = tx.send(ServerWireMsg::ContextsUpdated);
        return;
    };
    let maybe_ws_scan = match &viz {
        VizEvent::ProjectPropertiesUpdated {
            project_id,
            worker_id,
            git_repo_state,
            workspace_path: Some(ws_path),
            desired_worktree_limit,
            ..
        } if git_repo_state == "acquired" => Some((
            project_id.clone(),
            worker_id.clone(),
            ws_path.clone(),
            *desired_worktree_limit,
        )),
        _ => None,
    };
    emit_viz_event(log, reg, tx, viz).await;

    if let Some((pid_str, wid_str, ws_path, desired_limit)) = maybe_ws_scan {
        let fps_bg = Arc::clone(fps);
        let aux_bg = aux_tx.clone();
        tokio::spawn(async move {
            let ws_bg = PathBuf::from(&ws_path);
            let ws_str_bg = ws_path.clone();
            if let Ok((entries, fp, worktrees)) = tokio::task::spawn_blocking(move || {
                let (entries, fp) = crate::fs_tree::scan_workspace_tree(&ws_bg);
                let worktrees = crate::fs_tree::list_git_worktrees(&ws_bg, &ws_str_bg);
                (entries, fp, worktrees)
            })
            .await
            {
                fps_bg.lock().await.insert(pid_str.clone(), fp);
                let _ = aux_bg.send(VizEvent::WorkspaceTreeSnapshot {
                    project_id: pid_str.clone(),
                    worker_id: Some(wid_str.clone()),
                    workspace_path: ws_path.clone(),
                    entries,
                });

                if !worktrees.is_empty() {
                    let _ = aux_bg.send(VizEvent::WorkspaceWorktreesSnapshot {
                        project_id: pid_str,
                        worker_id: Some(wid_str),
                        active_workspace_path: ws_path,
                        staged_worktree_path: None,
                        worktrees,
                        desired_worktree_limit: desired_limit,
                    });
                }
            }
        });
    }
}

async fn project_worker_and_harness(
    reg: &ProjectRegistry,
    project_id: &ProjectId,
) -> (WorkerId, HarnessKind) {
    reg.get_project(project_id)
        .await
        .ok()
        .flatten()
        .map(|p| {
            (
                p.properties
                    .git_repo
                    .as_acquired()
                    .map(|b| b.worker_id.clone())
                    .unwrap_or_default(),
                p.properties.preferred_harness,
            )
        })
        .unwrap_or((WorkerId::local(), HarnessKind::Pi))
}

async fn read_global(reg: &ProjectRegistry) -> (GlobalProjectContext, String) {
    match reg.global_context().await {
        Ok(ctx) => {
            let prompt = ctx.render_for_prompt();
            (ctx, prompt)
        }
        Err(_) => (GlobalProjectContext::default(), String::new()),
    }
}

fn map_flush_reason(reason: FlushReason) -> BurstFlushReason {
    match reason {
        FlushReason::QuietWindow => BurstFlushReason::QuietWindow,
        FlushReason::MaxWindow => BurstFlushReason::MaxWindow,
        FlushReason::MaxMessages => BurstFlushReason::MaxMessages,
        FlushReason::ManualFlush => BurstFlushReason::ManualFlush,
        FlushReason::Shutdown => BurstFlushReason::Shutdown,
    }
}

pub(crate) fn map_categorizer_event(ev: CategorizerEvent) -> Option<VizEvent> {
    Some(match ev {
        CategorizerEvent::CategorizationStarted {
            burst_id,
            model,
            message_count,
            preview,
            ..
        } => VizEvent::CategorizationStarted {
            burst_id: burst_id.to_string(),
            model,
            message_count,
            preview,
        },
        CategorizerEvent::BurstCategorized { cut_burst } => VizEvent::BurstCategorized {
            burst_id: cut_burst.burst_id.to_string(),
            model: cut_burst.model,
            clause_count: cut_burst.clauses.len(),
            input_tokens: cut_burst.input_tokens,
            output_tokens: cut_burst.output_tokens,
        },
        CategorizerEvent::ClauseRouted {
            burst_id,
            clause,
            action,
        } => {
            let (lane, project_id, work_id, priority, action_summary) = match *action {
                RouteAction::RegisteredProject {
                    project_id,
                    name,
                    adopted_repo_path,
                    verified_git,
                    branch,
                    initialized_host_label,
                    host_init_warning,
                    ..
                } => (
                    "new_project".to_string(),
                    Some(project_id.to_string()),
                    None,
                    clause.priority,
                    if let Some(path) = adopted_repo_path {
                        let git_tag = if verified_git {
                            branch
                                .as_deref()
                                .map(|b| format!(" [git:{b}]"))
                                .unwrap_or_else(|| " [git]".to_string())
                        } else {
                            " [folder]".to_string()
                        };
                        format!("Adopted local repo '{name}' ({project_id}){git_tag} @ {path}")
                    } else if let Some(host) = initialized_host_label {
                        format!("Created project '{name}' ({project_id}) on {host}")
                    } else if host_init_warning.is_some() {
                        format!("Registered cluster project '{name}' ({project_id}) [unbound]")
                    } else {
                        format!("Registered cluster project '{name}' ({project_id})")
                    },
                ),
                RouteAction::DiscoveredProjectCandidates {
                    query,
                    source,
                    candidates,
                    ..
                } => (
                    "discovery".to_string(),
                    None,
                    None,
                    0,
                    format!(
                        "Discovered {} candidate(s) for '{query}' in {source} (awaiting confirmation)",
                        candidates.len()
                    ),
                ),
                RouteAction::DelegatedToProjectAgent {
                    project_id,
                    intent,
                    title,
                    priority,
                    ..
                } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    None,
                    priority,
                    format!(
                        "Routed {} to `{project_id}` AI Agent to organize stack: \"{title}\"",
                        intent.as_str()
                    ),
                ),
                RouteAction::QueuedWork {
                    project_id,
                    work_item,
                } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    Some(work_item.id.to_string()),
                    work_item.priority,
                    format!(
                        "Queued {} (p={}) on {}: \"{}\"",
                        work_item.id, work_item.priority, project_id, work_item.title
                    ),
                ),
                RouteAction::SteeredWork {
                    project_id,
                    work_item,
                    ..
                } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    Some(work_item.id.to_string()),
                    work_item.priority,
                    format!("Steered {} on {}", work_item.id, project_id),
                ),
                RouteAction::AmendedWork {
                    project_id,
                    work_item,
                } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    Some(work_item.id.to_string()),
                    work_item.priority,
                    format!("Amended queued {} on {}", work_item.id, project_id),
                ),
                RouteAction::CancelledWork {
                    project_id,
                    work_item,
                    reason,
                } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    Some(work_item.id.to_string()),
                    work_item.priority,
                    format!("Cancelled {} on {} ({reason})", work_item.id, project_id),
                ),
                RouteAction::StatusAnswered { project_id, .. } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    None,
                    0,
                    format!("Answered live status check for {project_id}"),
                ),
                RouteAction::RoutedProjectQuestion { project_id, .. } => (
                    "project".to_string(),
                    Some(project_id.to_string()),
                    None,
                    0,
                    format!("Non-mutating question for {project_id}"),
                ),
                RouteAction::HandledSystemOps { topic, .. } => (
                    "system_ops".to_string(),
                    None,
                    None,
                    0,
                    format!("Routed internal ops ({topic}) to System Ops gate"),
                ),
                RouteAction::HandledGoalDirector { topic, .. } => (
                    "goal_director".to_string(),
                    None,
                    None,
                    0,
                    format!("Routed Global Goals request ({topic}) to Goal Director"),
                ),
                RouteAction::HandledQuotaStrategist { topic, .. } => (
                    "quota_strategist".to_string(),
                    None,
                    None,
                    0,
                    format!("Routed quota strategy request ({topic}) to Quota Strategist"),
                ),
                RouteAction::HandledHumanTrier {
                    project_id, topic, ..
                } => (
                    "human_trier".to_string(),
                    project_id.as_ref().map(ToString::to_string),
                    None,
                    0,
                    format!("Routed Human Trier QA session ({topic}) to Human Trier"),
                ),
                RouteAction::RoutedGeneral { .. } => (
                    "general".to_string(),
                    None,
                    None,
                    0,
                    "Routed decoupled question to Q lane".to_string(),
                ),
                RouteAction::RoutedUnsure { reason, .. } => (
                    "unsure".to_string(),
                    None,
                    None,
                    0,
                    format!("Routed to ? lane: {reason}"),
                ),
                RouteAction::DroppedFluff { .. } => (
                    "fluff".to_string(),
                    match &clause.subject {
                        ClauseSubject::Project { label } => Some(label.clone()),
                        _ => None,
                    },
                    None,
                    0,
                    "Dropped conversational fluff into bin".to_string(),
                ),
            };

            VizEvent::ClauseRouted {
                burst_id: burst_id.to_string(),
                clause_index: clause.index,
                lane,
                project_id,
                work_id,
                priority,
                intent: clause.intent.as_str().to_string(),
                title: clause.title,
                directive: clause.directive,
                reasoning: clause.reasoning,
                action_summary,
            }
        }
        CategorizerEvent::ResponderStarted {
            call_id,
            burst_id,
            lane,
            project_id,
            model,
            uses_global_context,
            input_preview,
            context_preview,
        } => VizEvent::ResponderStarted {
            call_id,
            burst_id: burst_id.to_string(),
            lane,
            project_id,
            model,
            uses_global_context,
            input_preview,
            context_preview,
        },
        CategorizerEvent::ResponderCompleted {
            call_id,
            burst_id,
            lane,
            project_id,
            model,
            input_tokens,
            output_tokens,
            output_preview,
        } => VizEvent::ResponderCompleted {
            call_id,
            burst_id: burst_id.to_string(),
            lane,
            project_id,
            model,
            input_tokens,
            output_tokens,
            output_preview,
        },
        CategorizerEvent::ResponderFailed {
            call_id,
            burst_id,
            lane,
            project_id,
            model,
            error,
            ..
        } => VizEvent::ResponderFailed {
            call_id,
            burst_id: burst_id.to_string(),
            lane,
            project_id,
            model,
            error,
        },
        CategorizerEvent::ProjectToolCallStarted {
            call_id,
            tool_call_id,
            burst_id,
            project_id,
            tool_name,
            arguments_summary,
        } => VizEvent::ProjectToolCallStarted {
            call_id,
            tool_call_id,
            burst_id: burst_id.to_string(),
            project_id,
            tool_name,
            arguments_summary,
        },
        CategorizerEvent::ProjectToolCallCompleted {
            call_id,
            tool_call_id,
            burst_id,
            project_id,
            tool_name,
            success,
            result_summary,
        } => VizEvent::ProjectToolCallCompleted {
            call_id,
            tool_call_id,
            burst_id: burst_id.to_string(),
            project_id,
            tool_name,
            success,
            result_summary,
        },
        CategorizerEvent::FactoryCapabilityStarted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            arguments_summary,
        } => VizEvent::FactoryCapabilityStarted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            arguments_summary,
        },
        CategorizerEvent::FactoryCapabilityCompleted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            success,
            result_summary,
        } => VizEvent::FactoryCapabilityCompleted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            success,
            result_summary,
        },
        CategorizerEvent::FeederDispatched {
            project_id,
            worker_id,
            harness,
            model,
            requested_model,
            mode,
            work_ids,
            prompt_preview,
            disposition,
        } => VizEvent::FeederDispatched {
            project_id,
            worker_id,
            harness,
            model,
            requested_model,
            mode,
            work_ids,
            prompt_preview,
            disposition,
        },
        CategorizerEvent::BuilderCheckpointReceived {
            project_id,
            worker_id,
            harness,
            reason,
            delta_preview,
        } => VizEvent::BuilderCheckpointReceived {
            project_id,
            worker_id,
            harness,
            reason,
            delta_preview,
        },
        CategorizerEvent::NegotiationStarted {
            project_id,
            lease_id,
            round,
            message_preview,
        } => VizEvent::FeederDispatched {
            project_id,
            worker_id: "local".to_string(),
            harness: "builder".to_string(),
            model: String::new(),
            requested_model: None,
            mode: format!("negotiate #{round}"),
            work_ids: Vec::new(),
            prompt_preview: message_preview,
            disposition: format!("lease:{lease_id}"),
        },
        CategorizerEvent::AssistantReplied {
            burst_id,
            message_id,
            seq,
            lane,
            project_id,
            content,
        } => VizEvent::AssistantReplied {
            burst_id: burst_id.to_string(),
            message_id,
            seq,
            lane,
            project_id,
            content,
        },
        CategorizerEvent::CategorizationFailed {
            burst_id,
            model,
            error,
            ..
        } => VizEvent::CategorizationFailed {
            burst_id: burst_id.to_string(),
            model,
            error,
        },
        CategorizerEvent::SpecialistAgentUpdated {
            project_id,
            profile_id,
            profile_name,
            trigger,
            access,
            status,
            target_harness,
            skills,
            summary,
            findings,
            model,
            input_tokens,
            output_tokens,
            ..
        } => VizEvent::SpecialistAgentUpdated {
            project_id,
            profile_id,
            profile_name,
            trigger,
            access,
            status,
            target_harness,
            skills,
            summary,
            findings,
            model,
            input_tokens,
            output_tokens,
        },
        CategorizerEvent::SchedulerPingedAgent {
            wake_id,
            source_kind,
            source_id,
            source_label,
            project_id,
            profile_id,
            trigger_reason,
            summary,
            required_harness,
            required_model,
        } => VizEvent::SchedulerPingedAgent {
            wake_id,
            source_kind,
            source_id,
            source_label,
            project_id,
            profile_id,
            trigger_reason,
            summary,
            required_harness,
            required_model,
        },
        CategorizerEvent::ProjectSignalEmitted {
            signal_id,
            project_id,
            source_kind,
            source_id,
            source_label,
            trigger_reason,
            summary,
            completed_work_ids,
            proposed_work_titles,
        } => VizEvent::ProjectSignalEmitted {
            signal_id,
            project_id,
            source_kind,
            source_id,
            source_label,
            trigger_reason,
            summary,
            completed_work_ids,
            proposed_work_titles,
        },
        CategorizerEvent::PmInboxUpdated {
            project_id,
            active,
            queued,
        } => VizEvent::PmInboxUpdated {
            project_id,
            active: active.map(|item| PmInboxItemViz {
                id: item.id,
                source_kind: item.source_kind,
                label: item.label,
                active: item.active,
            }),
            queued: queued
                .into_iter()
                .map(|item| PmInboxItemViz {
                    id: item.id,
                    source_kind: item.source_kind,
                    label: item.label,
                    active: item.active,
                })
                .collect(),
        },
        CategorizerEvent::ReadOnlyPmConsultUpdated {
            consult_id,
            project_id,
            requester_profile_id,
            status,
            question_preview,
            answer_preview,
            model,
            input_tokens,
            output_tokens,
        } => VizEvent::ReadOnlyPmConsultUpdated {
            consult_id,
            project_id,
            requester_profile_id,
            status,
            question_preview,
            answer_preview,
            model,
            input_tokens,
            output_tokens,
        },
        CategorizerEvent::ContextMeasured { .. } => return None,
    })
}

fn map_project_event(ev: ProjectEvent) -> Option<VizEvent> {
    let mapped = match ev {
        ProjectEvent::ComposableContextChanged { context, action } => {
            VizEvent::ComposableContextUpdated {
                context_id: context.id,
                name: context.name,
                kind: format!("{:?}", context.kind).to_ascii_lowercase(),
                scope: format!("{:?}", context.scope),
                enabled: context.enabled && action != "deleted",
                action,
                directive_preview: context.directive.chars().take(220).collect(),
            }
        }
        ProjectEvent::ProjectUpserted { project } => VizEvent::ProjectUpserted {
            project_id: project.id.to_string(),
            name: project.name,
            summary: project.summary,
            default_agent: project.default_agent,
        },
        ProjectEvent::ProjectSummaryUpdated {
            project_id,
            summary,
        } => VizEvent::ProjectSummaryUpdated {
            project_id: project_id.to_string(),
            summary,
        },
        ProjectEvent::ProjectPropertiesUpdated {
            project_id,
            properties,
        } => {
            let (worker_id, workspace_path, verified_git) = match &properties.git_repo {
                anvil_projects::PropertyState::Acquired(b) => (
                    b.worker_id.to_string(),
                    Some(b.path.clone()),
                    b.verified_git,
                ),
                _ => ("local".to_string(), None, false),
            };
            VizEvent::ProjectPropertiesUpdated {
                project_id: project_id.to_string(),
                git_repo_state: properties.git_repo.state_label().to_string(),
                worker_id,
                workspace_path,
                verified_git,
                preferred_harness: properties.preferred_harness.to_string(),
                preferred_model: properties.preferred_model,
                builder_paused: properties.builder_paused,
                desired_worktree_limit: properties.desired_worktree_limit,
            }
        }
        ProjectEvent::ThreadUpdated { thread } => VizEvent::BuilderThreadUpdated {
            project_id: thread.project_id.to_string(),
            thread_id: thread.thread_id,
            worker_id: thread.worker_id.to_string(),
            harness: thread.harness_kind.to_string(),
            model: thread.model,
            requested_model: thread.requested_model,
            effective_access: thread
                .effective_permissions
                .as_ref()
                .map(|p| p.effective_access.as_str().to_string()),
            effective_sandbox: thread
                .effective_permissions
                .as_ref()
                .map(|p| p.sandbox_mode.clone())
                .filter(|s| !s.is_empty()),
            ownership: thread.ownership.as_str().to_string(),
            status: thread.status.as_str().to_string(),
            active_tool: thread.active_tool,
            active_turn_id: thread.active_turn_id,
            backoff_reason: thread.provider_backoff.as_ref().map(|b| b.reason.clone()),
            backoff_attempt: thread.provider_backoff.as_ref().and_then(|b| b.attempt),
            backoff_max_attempts: thread
                .provider_backoff
                .as_ref()
                .and_then(|b| b.max_attempts),
            backoff_next_retry_at: thread
                .provider_backoff
                .as_ref()
                .and_then(|b| b.next_retry_at.map(|ts| ts.to_rfc3339())),
            paired_state: thread
                .paired_state
                .as_ref()
                .and_then(|ps| serde_json::to_value(ps).ok())
                .and_then(|v| serde_json::from_value(v).ok()),
            rolling_summary: thread.rolling_summary,
        },
        ProjectEvent::WorkQueued {
            project_id,
            work_item,
        } => VizEvent::WorkQueued {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            priority: work_item.priority,
            agent_name: work_item.agent_name,
        },
        ProjectEvent::WorkActivated {
            project_id,
            work_item,
        } => VizEvent::WorkActivated {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            agent_name: work_item.agent_name,
        },
        ProjectEvent::WorkProgressUpdated {
            project_id,
            work_item_id,
            progress,
        } => VizEvent::WorkProgressUpdated {
            project_id: project_id.to_string(),
            work_id: work_item_id.to_string(),
            progress,
        },
        ProjectEvent::WorkSteered {
            project_id,
            work_item_id,
            note,
        } => VizEvent::WorkSteered {
            project_id: project_id.to_string(),
            work_id: work_item_id.to_string(),
            directive: note.directive,
        },
        ProjectEvent::WorkAmended {
            project_id,
            work_item,
        } => VizEvent::WorkAmended {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            priority: Some(work_item.priority),
        },
        ProjectEvent::WorkCompleted {
            project_id,
            work_item,
        } => VizEvent::WorkCompleted {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            result_summary: work_item.result_summary.unwrap_or_default(),
        },
        ProjectEvent::WorkCancelled {
            project_id,
            work_item,
            reason,
        } => VizEvent::WorkCancelled {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            reason,
        },
        ProjectEvent::WorkFailed {
            project_id,
            work_item,
            error,
        } => VizEvent::WorkFailed {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            error,
        },
        ProjectEvent::WorkReopened {
            project_id,
            work_item,
            ..
        } => VizEvent::WorkAmended {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            title: work_item.title,
            priority: Some(work_item.priority),
        },
        ProjectEvent::WorkEvidenceRecorded {
            project_id,
            work_item_id,
            evidence,
        } => VizEvent::WorkProgressUpdated {
            project_id: project_id.to_string(),
            work_id: work_item_id.to_string(),
            progress: format!("Evidence [{}]: {}", evidence.status, evidence.title),
        },
        ProjectEvent::WorkReviewUpdated {
            project_id,
            work_item_id,
            review_status,
            note,
        } => VizEvent::WorkProgressUpdated {
            project_id: project_id.to_string(),
            work_id: work_item_id.to_string(),
            progress: note.unwrap_or_else(|| format!("Review: {}", review_status.as_str())),
        },
        ProjectEvent::WorkAssignmentUpdated {
            project_id,
            work_item,
        } => VizEvent::WorkProgressUpdated {
            project_id: project_id.to_string(),
            work_id: work_item.id.to_string(),
            progress: format!(
                "Assigned: {} ({} file(s) modified)",
                work_item.assigned_machine.as_deref().unwrap_or("unassigned"),
                work_item.files_modified.len()
            ),
        },
        ProjectEvent::KbUpdated { project_id, slug } => VizEvent::KbUpdated {
            project_id: project_id.to_string(),
            title: slug.clone(),
            slug,
            content: String::new(),
        },
        ProjectEvent::AgentProfileChanged { profile, action } => {
            let has_stack_drained = profile.stack_drained_trigger().is_some();
            let has_agent_settled = profile
                .triggers
                .iter()
                .any(|t| matches!(t, anvil_projects::AgentTrigger::OnAgentSettled { .. }));
            let timer_secs = profile.timer_trigger().map(|(s, _)| s);
            VizEvent::AgentProfileChanged {
                project_id: profile.project_id.to_string(),
                profile_id: profile.id,
                profile_name: profile.name,
                enabled: profile.enabled,
                action,
                has_stack_drained_listener: has_stack_drained,
                has_agent_settled_listener: has_agent_settled,
                timer_interval_secs: timer_secs,
                description: profile.description,
                access: profile.access.as_str().to_string(),
                skills: profile.skills,
                process_contexts: profile.process_contexts,
                allowed_tools: profile.allowed_tools,
                model: profile.model,
                agent_kind: profile.agent_kind.as_str().to_string(),
                origin: profile.origin.as_str().to_string(),
                backing_project_id: profile.backing_project_id,
            }
        }
        ProjectEvent::ScheduledTaskChanged { task, action } => {
            let (schedule_kind, interval_secs, next_run_at) = match task.schedule {
                anvil_projects::ScheduleKind::OneShot { run_at } => {
                    ("one_shot".to_string(), None, run_at.to_rfc3339())
                }
                anvil_projects::ScheduleKind::Interval {
                    interval_secs,
                    next_run_at,
                } => (
                    "interval".to_string(),
                    Some(interval_secs),
                    next_run_at.to_rfc3339(),
                ),
            };
            let (target_kind, target_agent_id) = match task.target {
                anvil_projects::ScheduleTarget::PingProject => ("ping_project".to_string(), None),
                anvil_projects::ScheduleTarget::RunAgent { profile_id, .. } => {
                    ("run_agent".to_string(), Some(profile_id))
                }
                anvil_projects::ScheduleTarget::AskProjectQuestion { .. } => {
                    ("ask_question".to_string(), None)
                }
                anvil_projects::ScheduleTarget::RunSystemOps { target_node } => (
                    "run_system_ops".to_string(),
                    target_node
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| Some("system_ops".to_string())),
                ),
            };
            VizEvent::ScheduledTaskChanged {
                task_id: task.id,
                project_id: task.project_id.to_string(),
                title: task.title,
                prompt: task.prompt,
                schedule_kind,
                interval_secs,
                next_run_at,
                target_kind,
                target_agent_id,
                required_harness: task.required_harness,
                required_model: task.required_model,
                enabled: task.enabled,
                fire_count: task.fire_count,
                action,
            }
        }
        ProjectEvent::LeaseUpdated { lease } => VizEvent::LeaseUpdated {
            project_id: lease.project_id.to_string(),
            lease_id: lease.lease_id,
            harness: lease.harness_kind.to_string(),
            worker_id: lease.worker_id.to_string(),
            thread_id: lease.thread_id,
            stack_revision: lease.stack_revision,
            claimed_work_ids: lease
                .claimed_work_ids
                .into_iter()
                .map(|w| w.to_string())
                .collect(),
            state: lease.state.as_str().to_string(),
            negotiation_round: lease.negotiation_round,
            role: lease.role,
            owned_paths: lease.owned_paths,
            worktree_path: lease.worktree_path,
            access: lease.access.as_str().to_string(),
            skills: lease.skills,
            context_policy: lease.context_policy.as_str().to_string(),
            note: lease.note,
        },
    };
    Some(mapped)
}

fn map_outbound_item(item: OutboundItem) -> OutboundItemViz {
    OutboundItemViz {
        id: item.id,
        source_component: item.source_component,
        lane: item.lane,
        project_id: item.project_id,
        burst_id: item.burst_id,
        work_id: item.work_id,
        kind: item.kind.as_str().to_string(),
        title: item.title,
        content: item.content,
        requires_reply: item.requires_reply,
    }
}

pub(crate) fn map_outbound_event(ev: OutboundBusEvent) -> VizEvent {
    match ev {
        OutboundBusEvent::ItemQueued {
            item,
            pending_count,
            quiet_window_ms,
            max_window_ms,
        } => VizEvent::OutboundQueued {
            item: map_outbound_item(item),
            pending_count,
            quiet_window_ms,
            max_window_ms,
        },
        OutboundBusEvent::ComposeStarted {
            batch_id,
            call_id,
            model,
            items,
        } => VizEvent::OutboundComposeStarted {
            batch_id,
            call_id,
            model,
            items: items.into_iter().map(map_outbound_item).collect(),
        },
        OutboundBusEvent::ComposeCompleted {
            batch_id,
            call_id,
            model,
            input_tokens,
            output_tokens,
            cached_input_tokens: _,
            item_count,
            output_preview,
        } => VizEvent::OutboundComposeCompleted {
            batch_id,
            call_id,
            model,
            input_tokens,
            output_tokens,
            item_count,
            output_preview,
        },
        OutboundBusEvent::ComposeFailed {
            batch_id,
            call_id,
            model,
            error,
            item_count,
        } => VizEvent::OutboundComposeFailed {
            batch_id,
            call_id,
            model,
            error,
            item_count,
        },
        OutboundBusEvent::BatchDelivered(d) => VizEvent::OutboundDelivered {
            batch_id: d.batch_id,
            mode: d.mode.as_str().to_string(),
            items: d.items.into_iter().map(map_outbound_item).collect(),
            composed: d.composed,
            fallback_used: d.fallback_used,
            fallback_error: d.fallback_error,
            model: d.model,
            input_tokens: d.input_tokens,
            output_tokens: d.output_tokens,
            message_id: d.message_id,
            seq: d.seq,
            lane: d.lane,
            project_id: d.project_id,
            burst_id: d.burst_id,
            content: d.content,
            widgets: d
                .widgets
                .into_iter()
                .map(|w| match w {
                    ChatWidget::ProjectQueueReceipt(r) => {
                        ChatWidgetViz::ProjectQueueReceipt(ProjectQueueReceiptViz {
                            version: r.version,
                            receipt_key: r.receipt_key,
                            supersedes_key: r.supersedes_key,
                            project_id: r.project_id,
                            project_name: r.project_name,
                            status: r.status.as_str().to_string(),
                            goal: r.goal,
                            understood: r.understood,
                            next_step: r.next_step,
                            stack_revision: r.stack_revision,
                            items: r
                                .items
                                .into_iter()
                                .map(|it| QueueReceiptItemViz {
                                    title: it.title,
                                    status: it.status.as_str().to_string(),
                                })
                                .collect(),
                            work_item_ids: r.work_item_ids,
                            active_work_item_id: r.active_work_item_id,
                            executing_node: r.executing_node,
                            project_remaining_active: r.project_remaining_active,
                            project_remaining_queued: r.project_remaining_queued,
                            cluster_remaining_active: r.cluster_remaining_active,
                            cluster_remaining_queued: r.cluster_remaining_queued,
                            cluster_active_projects: r.cluster_active_projects,
                            warnings: r.warnings,
                            dependency_issues: r.dependency_issues,
                            technical_caveats: r.technical_caveats,
                            files_modified: r.files_modified,
                            verification_evidence: r.verification_evidence,
                            artifact_paths: r.artifact_paths,
                        })
                    }
                    ChatWidget::GoalDispatchNotice(n) => {
                        ChatWidgetViz::GoalDispatchNotice(GoalDispatchNoticeViz {
                            dispatch_id: n.dispatch_id,
                            goal_id: n.goal_id,
                            goal_title: n.goal_title,
                            project_id: n.project_id,
                            title: n.title,
                            provider: n.provider,
                            required_harness: n.required_harness,
                            required_model: n.required_model,
                            rationale: n.rationale,
                            status: n.status,
                            execute_at: n.execute_at.map(|t| t.to_rfc3339()),
                            remaining_percent_label: n.remaining_percent_label,
                            reset_countdown_label: n.reset_countdown_label,
                        })
                    }
                    ChatWidget::QuestionPrompt(p) => {
                        ChatWidgetViz::QuestionPrompt(QuestionPromptViz {
                            prompt_id: p.prompt_id,
                            source: p.source,
                            title: p.title,
                            summary: p.summary,
                            project_id: p.project_id,
                            harness: p.harness,
                            worker_id: p.worker_id,
                            thread_id: p.thread_id,
                            destination: p.destination,
                            questions: p
                                .questions
                                .into_iter()
                                .map(|q| StructuredQuestionViz {
                                    id: q.id,
                                    header: q.header,
                                    question: q.question,
                                    options: q
                                        .options
                                        .into_iter()
                                        .map(|o| QuestionOptionViz {
                                            label: o.label,
                                            description: o.description,
                                            recommended: o.recommended,
                                        })
                                        .collect(),
                                    multi_select: q.multi_select,
                                    allow_other: q.allow_other,
                                    is_secret: q.is_secret,
                                })
                                .collect(),
                            status: p.status,
                            answers: p
                                .answers
                                .into_iter()
                                .map(|a| QuestionAnswerViz {
                                    question_id: a.question_id,
                                    selected: a.selected,
                                    other_text: a.other_text,
                                })
                                .collect(),
                            resolved_by: p.resolved_by,
                            created_at: p.created_at.to_rfc3339(),
                            resolved_at: p.resolved_at.map(|t| t.to_rfc3339()),
                        })
                    }
                    ChatWidget::ArtifactGallery(g) => {
                        ChatWidgetViz::ArtifactGallery(ArtifactGalleryViz {
                            project_id: g.project_id,
                            title: g.title,
                            summary: g.summary,
                            artifacts: g
                                .artifacts
                                .into_iter()
                                .map(|a| ArtifactGalleryItemViz {
                                    artifact_id: a.artifact_id,
                                    project_id: a.project_id,
                                    title: a.title,
                                    caption: a.caption,
                                    artifact_kind: a.artifact_kind,
                                    mime_type: a.mime_type,
                                    url: a.url,
                                    size_bytes: a.size_bytes,
                                    source_kind: a.source_kind,
                                    retention: a.retention,
                                    expires_at: a.expires_at,
                                    duration_ms: a.duration_ms,
                                    viewed_at: a.viewed_at,
                                    view_count: a.view_count,
                                })
                                .collect(),
                        })
                    }
                })
                .collect(),
            telemetry: Some(OutboundDeliveryTelemetryViz {
                queue_wait_ms: d.telemetry.queue_wait_ms,
                verify_ms: d.telemetry.verify_ms,
                model_ms: d.telemetry.model_ms,
                end_to_end_ms: d.telemetry.end_to_end_ms,
                fast_path_downgraded: d.telemetry.fast_path_downgraded,
                downgrade_reason: d.telemetry.downgrade_reason,
                anchors_offered: d.telemetry.anchors_offered,
                anchors_rejected: d.telemetry.anchors_rejected,
                widgets_emitted: d.telemetry.widgets_emitted,
                requires_reply_preserved: d.telemetry.requires_reply_preserved,
            }),
            destination: Some(d.destination.key()),
        },
        OutboundBusEvent::FactoryCapabilityStarted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            arguments_summary,
        } => VizEvent::FactoryCapabilityStarted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            arguments_summary,
        },
        OutboundBusEvent::FactoryCapabilityCompleted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            success,
            result_summary,
        } => VizEvent::FactoryCapabilityCompleted {
            factory_id,
            call_id,
            invocation_id,
            capability_name,
            capability_kind,
            success,
            result_summary,
        },
    }
}

fn extract_claimed_work_id(val: &serde_json::Value) -> Option<String> {
    val.get("claimed_work_id")
        .or_else(|| val.pointer("/work_item/id"))
        .or_else(|| val.get("work_id"))
        .or_else(|| val.get("id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_categorizer::{
        BurstCategorizer, CategorizerError, ClauseConfidence, ClauseIntent, ClauseSubject,
        CutBurst, CutClause, OutboundBatchConfig, OutboundChatBus, ProjectOrganizeRequest,
        ProjectOrganizerOutput, ProjectStackOrganizer,
    };
    use anvil_messages::{InboundMessage, MessageBurst};
    use anvil_projects::{GlobalProjectContext, NewWorkItem};
    use async_trait::async_trait;

    #[tokio::test]
    async fn delayed_workspace_scan_uses_latest_stack_context() {
        let log = RwLock::new(EventRecorder::new());
        let (tx, mut rx) = broadcast::channel(2);
        let cache = Arc::new(RwLock::new(Some((
            GlobalProjectContext::default(),
            "queued".into(),
            Instant::now(),
        ))));
        let scan_cache = Arc::clone(&cache);
        *cache.write().await = Some((
            GlobalProjectContext::default(),
            "active".into(),
            Instant::now(),
        ));
        let event = VizEvent::WorkspaceTreeSnapshot {
            project_id: "demo".into(),
            worker_id: None,
            workspace_path: "/repo".into(),
            entries: vec![],
        };
        publish_workspace_event(&log, &tx, &scan_cache, event).await;
        assert!(
            matches!(rx.try_recv(), Ok(ServerWireMsg::Event { global_context_prompt, .. })
            if global_context_prompt == "active")
        );
    }

    struct MultiHookNewProjectCategorizer;

    #[async_trait]
    impl BurstCategorizer for MultiHookNewProjectCategorizer {
        fn model_name(&self) -> Option<&str> {
            Some("test-cat-model")
        }

        async fn categorize(
            &self,
            burst: &MessageBurst,
            _history_tail: &[anvil_messages::StoredMessage],
            _global_context: &GlobalProjectContext,
        ) -> Result<CutBurst, CategorizerError> {
            self.categorize_with_events(burst, _history_tail, _global_context, None)
                .await
        }

        async fn categorize_with_events(
            &self,
            burst: &MessageBurst,
            _history_tail: &[anvil_messages::StoredMessage],
            _global_context: &GlobalProjectContext,
            events: Option<&broadcast::Sender<CategorizerEvent>>,
        ) -> Result<CutBurst, CategorizerError> {
            // Emit multiple categorizer capability hooks right before `BurstCategorized` to stress
            // `cat_rx` backlog against `proj_rx` (the exact race that caused `ProjectUpserted` to
            // appear before `CAT DONE` and `ROUTE NEW_PROJECT`).
            if let Some(tx) = events {
                for hook in ["ctx+hist", "schema", "parse"] {
                    let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                        factory_id: "categorizer".to_string(),
                        call_id: format!("cat-{}", burst.id),
                        invocation_id: format!("inv-{hook}-{}", burst.id),
                        capability_name: hook.to_string(),
                        capability_kind: "hook".to_string(),
                        arguments_summary: String::new(),
                    });
                    let _ = tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                        factory_id: "categorizer".to_string(),
                        call_id: format!("cat-{}", burst.id),
                        invocation_id: format!("inv-{hook}-{}", burst.id),
                        capability_name: hook.to_string(),
                        capability_kind: "hook".to_string(),
                        success: true,
                        result_summary: "ok".to_string(),
                    });
                }
            }

            let pid = burst.coalesced_text().trim().to_string();
            Ok(CutBurst {
                burst_id: burst.id.clone(),
                model: "test-cat-model".to_string(),
                input_tokens: 42,
                output_tokens: 18,
                cached_input_tokens: 0,
                clauses: vec![
                    CutClause {
                        index: 0,
                        subject: ClauseSubject::NewProject {
                            suggested_name: pid.clone(),
                            summary: format!("Project {pid}"),
                            repo_path: None,
                        },
                        intent: ClauseIntent::NewWork,
                        confidence: ClauseConfidence::Clear,
                        title: format!("Create {pid}"),
                        directive: format!("Create {pid}"),
                        priority: 0,
                        target_work_id: None,
                        source_message_ids: vec![burst.messages[0].id.to_string()],
                        clarification_question: None,
                        reasoning: "explicit name".to_string(),
                    },
                    CutClause {
                        index: 1,
                        subject: ClauseSubject::Project { label: pid.clone() },
                        intent: ClauseIntent::NewWork,
                        confidence: ClauseConfidence::Clear,
                        title: format!("Initial task for {pid}"),
                        directive: format!("Queue first task on {pid}"),
                        priority: 0,
                        target_work_id: None,
                        source_message_ids: vec![burst.messages[0].id.to_string()],
                        clarification_question: None,
                        reasoning: "follow-up work on brand-new project".to_string(),
                    },
                ],
            })
        }
    }

    struct StubOrganizer;

    #[async_trait]
    impl ProjectStackOrganizer for StubOrganizer {
        fn model_name(&self) -> Option<&str> {
            Some("test-org-model")
        }

        async fn organize(
            &self,
            req: ProjectOrganizeRequest,
            registry: &ProjectRegistry,
            events: &broadcast::Sender<CategorizerEvent>,
        ) -> Result<ProjectOrganizerOutput, CategorizerError> {
            let _ = events.send(CategorizerEvent::ProjectToolCallStarted {
                call_id: req.call_id.clone(),
                tool_call_id: format!("tc-{}", req.project_id),
                burst_id: req.burst_id.clone(),
                project_id: req.project_id.to_string(),
                tool_name: "add_todo".to_string(),
                arguments_summary: "title=Initial task".to_string(),
            });
            let item = registry
                .enqueue(
                    &req.project_id,
                    NewWorkItem::new("Initial task", "Queue first task"),
                )
                .await?;
            let _ = events.send(CategorizerEvent::ProjectToolCallCompleted {
                call_id: req.call_id.clone(),
                tool_call_id: format!("tc-{}", req.project_id),
                burst_id: req.burst_id.clone(),
                project_id: req.project_id.to_string(),
                tool_name: "add_todo".to_string(),
                success: true,
                result_summary: format!("Queued {}", item.id),
            });
            Ok(ProjectOrganizerOutput {
                summary: format!("Queued {} on {}", item.id, req.project_id),
                model: Some("test-org-model".to_string()),
                input_tokens: 20,
                output_tokens: 10,
                cached_input_tokens: 0,
                uncached_input_tokens: 20,
                context_report_json: None,
                tool_calls_executed: 1,
                mutated_stack: true,
                published_to_outbound: false,
                accepted_receipt_hint: None,
            })
        }
    }

    #[tokio::test]
    async fn wiring_multiplexer_always_orders_cat_done_and_route_new_project_before_project_upserted() {
        let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let burst_cfg = BurstConfigDto {
            quiet_window_ms: 5000,
            max_window_ms: 15000,
            max_messages: 5,
            checkpoint_interval_secs: DEFAULT_CHECKPOINT_INTERVAL_SECS,
        };
        let (ingress, burst_rx) =
            MessageIngress::spawn(Arc::clone(&history), burst_cfg.to_burst_config())
                .expect("spawn ingress");
        let outbound_bus = OutboundChatBus::spawn_with_verifier(
            Arc::clone(&history),
            None,
            None,
            OutboundBatchConfig::default(),
        )
        .expect("spawn outbound bus");
        let workers = WorkerRegistry::with_local_defaults(
            std::env::temp_dir().join("anvil-viz-causal-order-test"),
        )
        .await;
        let organizer: Arc<dyn ProjectStackOrganizer> = Arc::new(StubOrganizer);
        let pipeline = BurstPipeline::new(
            Arc::new(MultiHookNewProjectCategorizer),
            Arc::clone(&history),
            registry.clone(),
        )
        .with_outbound_bus(outbound_bus.clone())
        .with_project_organizer(Arc::clone(&organizer));

        let (floor_tx, floor_rx) = mpsc::unbounded_channel();
        let event_log = Arc::new(RwLock::new(EventRecorder::new()));
        let tracker = Arc::new(Mutex::new(OpenBurstTracker::default()));
        let burst_seq = Arc::new(AtomicU64::new(0));
        let fs_fingerprints = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let (wire_tx, mut wire_rx) = broadcast::channel(512);

        let tasks = spawn_wiring_tasks(
            &ingress,
            burst_rx,
            &registry,
            &outbound_bus,
            &workers,
            Some(&pipeline),
            Some(organizer),
            floor_tx,
            floor_rx,
            burst_cfg,
            Arc::clone(&event_log),
            tracker,
            burst_seq,
            fs_fingerprints,
            wire_tx,
        );

        // Stress across 15 sequential new-project bursts to ensure zero scheduling races.
        for i in 0..15 {
            let pid = format!("proj-{i}");
            ingress
                .ingest(InboundMessage::user(pid.clone()))
                .await
                .expect("ingest");
            ingress.flush_now().await.expect("flush");

            // Wait for this project's `ResponderCompleted` to land on the wire.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for responder_completed on {pid}");
                match tokio::time::timeout(rem, wire_rx.recv()).await {
                    Ok(Ok(ServerWireMsg::Event {
                        event: VizEvent::ResponderCompleted { project_id: Some(p), .. },
                        ..
                    })) if p == pid => break,
                    Ok(Ok(_)) => continue,
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    other => panic!("unexpected wire recv while waiting for {pid}: {other:?}"),
                }
            }

            let events = event_log.read().await.events_cloned();
            let pos_msg = events
                .iter()
                .position(|e| matches!(e, VizEvent::MessageStored { content, .. } if content == &pid))
                .expect("MessageStored");
            let (pos_route_new, burst_id_for_pid) = events
                .iter()
                .enumerate()
                .find_map(|(idx, e)| match e {
                    VizEvent::ClauseRouted {
                        burst_id,
                        lane,
                        project_id: Some(p),
                        ..
                    } if lane == "new_project" && p == &pid => Some((idx, burst_id.clone())),
                    _ => None,
                })
                .expect("ClauseRouted(new_project)");
            let pos_cat_done = events
                .iter()
                .position(|e| {
                    matches!(e, VizEvent::BurstCategorized { burst_id, .. }
                        if burst_id == &burst_id_for_pid)
                })
                .expect("BurstCategorized");
            let pos_project = events
                .iter()
                .position(|e| matches!(e, VizEvent::ProjectUpserted { project_id, .. } if project_id == &pid))
                .expect("ProjectUpserted");
            let pos_responder_start = events
                .iter()
                .position(|e| {
                    matches!(e, VizEvent::ResponderStarted { project_id: Some(p), .. } if p == &pid)
                })
                .expect("ResponderStarted");
            let pos_tool_start = events
                .iter()
                .position(|e| {
                    matches!(e, VizEvent::ProjectToolCallStarted { project_id, tool_name, .. }
                        if project_id == &pid && tool_name == "add_todo")
                })
                .expect("ProjectToolCallStarted");
            let pos_work_queued = events
                .iter()
                .position(|e| matches!(e, VizEvent::WorkQueued { project_id, .. } if project_id == &pid))
                .expect("WorkQueued");
            let pos_tool_done = events
                .iter()
                .position(|e| {
                    matches!(e, VizEvent::ProjectToolCallCompleted { project_id, tool_name, .. }
                        if project_id == &pid && tool_name == "add_todo")
                })
                .expect("ProjectToolCallCompleted");

            assert!(
                pos_msg < pos_cat_done,
                "iter {i}: MessageStored ({pos_msg}) must precede CAT DONE ({pos_cat_done})"
            );
            assert!(
                pos_cat_done < pos_route_new,
                "iter {i}: CAT DONE ({pos_cat_done}) must precede ROUTE NEW_PROJECT ({pos_route_new})"
            );
            assert!(
                pos_route_new < pos_project,
                "iter {i}: ROUTE NEW_PROJECT ({pos_route_new}) must precede PROJECT ({pos_project})"
            );
            assert!(
                pos_project < pos_responder_start,
                "iter {i}: PROJECT ({pos_project}) must precede ResponderStarted ({pos_responder_start})"
            );
            assert!(
                pos_tool_start < pos_work_queued && pos_work_queued < pos_tool_done,
                "iter {i}: expected AI TOOL start ({pos_tool_start}) < WorkItemQueued ({pos_work_queued}) < AI TOOL done ({pos_tool_done})"
            );
        }

        for t in tasks {
            t.abort();
        }
    }

    #[test]
    fn checkpoint_debounce_tracks_per_project_interval_and_in_flight_guard() {
        let mut st = CheckpointDebounceState::default();
        let proj_a = ProjectId::new("proj-a");
        let proj_b = ProjectId::new("proj-b");
        let t0 = Instant::now();
        let interval = Duration::from_secs(90);

        // First observation seeds the per-project clock and does NOT fire immediately.
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0, interval));
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(42), interval));

        // Resetting activity (e.g. dispatch or user directive) debounces the clock.
        st.touch(&proj_a, t0 + Duration::from_secs(50));
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(100), interval));

        // While a floor run is in flight for proj-a, scheduled_tick must never stack behind it.
        st.mark_started(&proj_a, t0 + Duration::from_secs(110));
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(250), interval));

        // Finishing resets the clock again; firing succeeds only after a full interval elapses.
        st.mark_finished(&proj_a, t0 + Duration::from_secs(120));
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(209), interval));
        assert!(st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(210), interval));
        // Firing immediately re-arms the debounce window so a back-to-back poll returns false.
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(211), interval));

        // Disabled interval (0s) never fires.
        assert!(!st.should_fire_scheduled_tick(&proj_a, t0 + Duration::from_secs(999), Duration::ZERO));

        // Projects debounce independently: proj-b starts its own clock cleanly.
        assert!(!st.should_fire_scheduled_tick(&proj_b, t0 + Duration::from_secs(10), interval));
        assert!(st.should_fire_scheduled_tick(&proj_b, t0 + Duration::from_secs(100), interval));
    }

    #[tokio::test]
    async fn settled_checkpoint_skips_when_reconciled_but_runs_if_scheduled_tick_stopped_midway() {
        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(LocalGitLogReader::new()),
        );
        let workers = WorkerRegistry::with_local_defaults(
            std::env::temp_dir().join("anvil-viz-checkpoint-reconcile-test"),
        )
        .await;
        let pid = ProjectId::new("bobba");
        registry
            .register_project(Project::new("bobba", "Bobba"))
            .await
            .unwrap();
        let wi1 = registry
            .enqueue(&pid, NewWorkItem::new("Scaffold CLI", "Build scaffold"))
            .await
            .unwrap();
        registry.claim_next(&pid).await.unwrap();
        let mut lease = StackLease::new(
            "lease-bobba-test",
            pid.clone(),
            "thread-bobba-test",
            WorkerId::local(),
            HarnessKind::Codex,
            2,
            vec![wi1.id.clone()],
        );
        lease.state = anvil_projects::LeaseState::Active;
        registry.upsert_lease(lease.clone()).await.unwrap();

        // Case 1: Active work + active lease -> NOT reconciled (agent_settled MUST run).
        assert!(
            !is_settled_checkpoint_already_reconciled(&registry, &workers, &pid).await,
            "active work + open lease must not be skipped"
        );

        // Case 2: scheduled_tick stopped IN BETWEEN (marked wi-1 completed, lease still active)
        // -> STILL NOT reconciled (agent_settled MUST run to settle the lease!).
        // Seed the partial-crash state directly in the store (bypassing `sync_work_status`'s
        // `wi-89` active-lease transition guard, which rejects live un-settled mutations).
        let mut wi1_done = registry
            .get_work_item(&pid, &wi1.id)
            .await
            .unwrap()
            .unwrap();
        wi1_done.status = anvil_projects::WorkItemStatus::Completed;
        registry.store().upsert_work_item(&wi1_done).await.unwrap();
        assert!(
            !is_settled_checkpoint_already_reconciled(&registry, &workers, &pid).await,
            "unsettled lease after partial scheduled_tick must NOT be skipped"
        );

        // Case 3: Lease settled AND another queued task wi-2 remains -> STILL NOT reconciled
        // (agent_settled MUST run to feed wi-2!).
        lease.state = anvil_projects::LeaseState::Settled;
        registry.upsert_lease(lease).await.unwrap();
        let wi2 = registry
            .enqueue(&pid, NewWorkItem::new("Add circle sim", "Implement sim"))
            .await
            .unwrap();
        assert!(
            !is_settled_checkpoint_already_reconciled(&registry, &workers, &pid).await,
            "queued wi-2 waiting for dispatch must NOT be skipped"
        );

        // Case 4: Fully reconciled (idle, no active work, no queued work, no active lease)
        // -> stale agent_settled MUST be skipped!
        registry
            .cancel(&pid, Some(&wi2.id), "test cleanup")
            .await
            .unwrap();
        assert!(
            is_settled_checkpoint_already_reconciled(&registry, &workers, &pid).await,
            "fully reconciled project must skip redundant agent_settled checkpoint"
        );
    }

    #[tokio::test]
    async fn anv12_simulation_outcome_requires_evidence_distinguishes_states_and_preserves_recordings() {
        // 1. Timed out with unmet expectations MUST classify as `timed_out` (NEVER `completed`!).
        let timed_out = evaluate_simulation_outcome(
            3,
            true,
            None,
            vec![
                SimulationExpectationDto {
                    id: "proj-a:completed".into(),
                    label: "proj-a built & tested".into(),
                    passed: true,
                    detail: "completed=1, failed=0".into(),
                },
                SimulationExpectationDto {
                    id: "proj-b:completed".into(),
                    label: "proj-b built & tested".into(),
                    passed: false,
                    detail: "completed=0, failed=0, active=wi-2".into(),
                },
            ],
            "Both projects built and tested!".into(),
        );
        assert_eq!(timed_out.state, "timed_out");
        assert!(timed_out.error.is_some());
        assert_eq!(timed_out.failed_expectations().len(), 1);
        assert!(timed_out.failed_expectations()[0].contains("proj-b built & tested"));
        assert!(!timed_out.summary.contains("Both projects built"));

        // 2. Partial completion without timeout classifies as `partial`.
        let partial = evaluate_simulation_outcome(
            3,
            false,
            None,
            vec![
                SimulationExpectationDto {
                    id: "p1".into(),
                    label: "p1 ok".into(),
                    passed: true,
                    detail: "ok".into(),
                },
                SimulationExpectationDto {
                    id: "p2".into(),
                    label: "p2 tests".into(),
                    passed: false,
                    detail: "failed=1".into(),
                },
            ],
            "All ok".into(),
        );
        assert_eq!(partial.state, "partial");
        assert_eq!(partial.failed_expectations().len(), 1);

        // 3. Fatal error with zero passing expectations classifies as `failed`.
        let failed = evaluate_simulation_outcome(
            1,
            false,
            Some("LLM provider unavailable".into()),
            vec![SimulationExpectationDto {
                id: "p1".into(),
                label: "p1 dispatched".into(),
                passed: false,
                detail: "never dispatched".into(),
            }],
            "All ok".into(),
        );
        assert_eq!(failed.state, "failed");

        // 4. Only when ALL expectations have passing evidence (and !timed_out, no fatal error) is it `completed`.
        let completed = evaluate_simulation_outcome(
            4,
            false,
            None,
            vec![SimulationExpectationDto {
                id: "p1".into(),
                label: "p1 verified".into(),
                passed: true,
                detail: "completed=1".into(),
            }],
            "Verified success".into(),
        );
        assert_eq!(completed.state, "completed");
        assert!(completed.error.is_none());
        assert!(completed.failed_expectations().is_empty());

        // 5. `finish_simulation_task` preserves diagnostic recording on timed_out runs!
        let rec_dir = std::env::temp_dir().join(format!(
            "anvil-viz-anv12-rec-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let bridge = LiveBridge::start(Some(rec_dir.clone()), BurstConfigDto::default())
            .await
            .expect("start standalone bridge");
        bridge
            .ingest_message("diagnostic event before timeout".into(), None)
            .await
            .expect("record an event");
        tokio::time::sleep(Duration::from_millis(80)).await;

        bridge
            .finish_simulation_task(
                "Parallel Two Test",
                "parallel-two",
                vec!["test".into()],
                timed_out,
            )
            .await;

        let st = bridge.simulation_status().await;
        assert_eq!(st.state, "timed_out");
        assert!(!st.running);
        assert_eq!(st.failed_expectations.len(), 1);
        let rec_id = st
            .recording_id
            .expect("ANV-12: unsuccessful/timed-out simulation MUST save a diagnostic recording");
        let listed = bridge.list_saved_recordings().await.expect("list recordings");
        let meta = listed
            .iter()
            .find(|m| m.id == rec_id)
            .expect("saved diagnostic recording metadata present");
        assert!(meta.name.contains("[TIMED OUT]"));
        assert!(meta.tags.contains(&"diagnostic".to_string()));
        let loaded = bridge
            .get_saved_recording(rec_id)
            .await
            .expect("load preserved diagnostic recording");
        assert!(!loaded.events.is_empty());

        let _ = std::fs::remove_dir_all(&rec_dir);
    }

    #[tokio::test]
    async fn standalone_bridge_temporary_override_validation_and_clear_preserve_baseline_without_shutdown()
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use anvil_workers::{
            CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, HarnessCapabilities,
            RawHarnessEmit, ThreadSnapshot, WorkerHarnessAdapter, WorkspaceCheckResult,
            WorkspaceEvidence,
        };
        use async_trait::async_trait;

        struct BridgeCountingAdapter {
            harness: HarnessKind,
            shutdown_calls: Arc<AtomicUsize>,
            ev_tx: broadcast::Sender<CanonicalThreadEvent>,
            raw_tx: broadcast::Sender<RawHarnessEmit>,
        }
        impl BridgeCountingAdapter {
            fn new(harness: HarnessKind, shutdown_calls: Arc<AtomicUsize>) -> Self {
                let (ev_tx, _) = broadcast::channel(8);
                let (raw_tx, _) = broadcast::channel(8);
                Self {
                    harness,
                    shutdown_calls,
                    ev_tx,
                    raw_tx,
                }
            }
        }
        #[async_trait]
        impl WorkerHarnessAdapter for BridgeCountingAdapter {
            fn worker_id(&self) -> &WorkerId {
                static LOCAL: std::sync::OnceLock<WorkerId> = std::sync::OnceLock::new();
                LOCAL.get_or_init(WorkerId::local)
            }
            fn harness_kind(&self) -> HarnessKind {
                self.harness
            }
            fn capabilities(&self) -> HarnessCapabilities {
                HarnessCapabilities {
                    harness_kind: self.harness,
                    transport: "stub".into(),
                    contract_injection: "stub".into(),
                    native_follow_up_queue: false,
                    supports_mid_turn_steer: true,
                    native_plan_stream: false,
                    side_thread_strategy: "stub".into(),
                    default_model: self.harness.default_model().to_string(),
                    persist_external_sessions: None,
                }
            }
            async fn verify_workspace(&self, _: &str) -> anvil_workers::Result<WorkspaceCheckResult> {
                Ok(WorkspaceCheckResult {
                    exists: true,
                    is_git_repo: true,
                    default_branch: Some("master".into()),
                    git_remote: None,
                })
            }
            async fn inspect_workspace_diff(
                &self,
                path: &str,
            ) -> anvil_workers::Result<WorkspaceEvidence> {
                Ok(WorkspaceEvidence {
                    workspace_path: path.to_string(),
                    exists: true,
                    is_git_repo: true,
                    branch: Some("master".into()),
                    head_commit: Some("abc".into()),
                    status_short: String::new(),
                    diff_stat: String::new(),
                    changed_files: Vec::new(),
                    recent_commits: Vec::new(),
                    worktrees: Vec::new(),
                })
            }
            async fn init_git_workspace(&self, path: &str) -> anvil_workers::Result<WorkspaceBinding> {
                Ok(WorkspaceBinding::local(path).with_git_verified(true))
            }
            async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn configure_launch_scope(
                &self,
                _: &ProjectId,
                _: anvil_workers::BuilderLaunchScope,
            ) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn consult_side_thread(
                &self,
                _: &WorkspaceBinding,
                _: &str,
                _: &str,
            ) -> anvil_workers::Result<String> {
                Ok("ok".into())
            }
            async fn ensure_managed_thread(
                &self,
                pid: &ProjectId,
                _: &WorkspaceBinding,
                model: &str,
            ) -> anvil_workers::Result<TrackedThread> {
                Ok(TrackedThread::new_managed(
                    format!("{}-{pid}", self.harness),
                    pid.clone(),
                    WorkerId::local(),
                    self.harness,
                    "stub://sess",
                    model,
                ))
            }
            async fn dispatch(
                &self,
                _: &ProjectId,
                _: DispatchMode,
                _: &str,
            ) -> anvil_workers::Result<String> {
                Ok("ok".into())
            }
            async fn discover_external_sessions(
                &self,
                _: &ProjectId,
                _: &WorkspaceBinding,
                _: usize,
            ) -> anvil_workers::Result<Vec<ExternalSessionSummary>> {
                Ok(Vec::new())
            }
            async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                Ok(())
            }
            async fn thread_snapshot(
                &self,
                _: &ProjectId,
            ) -> anvil_workers::Result<Option<ThreadSnapshot>> {
                Ok(None)
            }
            async fn take_delta_since_last_check(
                &self,
                _: &ProjectId,
            ) -> anvil_workers::Result<Option<(String, ThreadSnapshot)>> {
                Ok(None)
            }
            async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
                self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
                self.ev_tx.subscribe()
            }
            fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
                self.raw_tx.subscribe()
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "anvil-viz-standalone-ov-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let bridge = LiveBridge::start(Some(dir.clone()), BurstConfigDto::default())
            .await
            .expect("start standalone bridge");

        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        let (reg, workers) = {
            let g = bridge.inner.read().await;
            (g.registry.clone(), g.workers.clone())
        };
        workers
            .register(Arc::new(BridgeCountingAdapter::new(
                HarnessKind::Agy,
                Arc::clone(&shutdown_calls),
            )))
            .await;
        workers
            .register(Arc::new(BridgeCountingAdapter::new(
                HarnessKind::Codex,
                Arc::clone(&shutdown_calls),
            )))
            .await;
        workers
            .register(Arc::new(BridgeCountingAdapter::new(
                HarnessKind::Pi,
                Arc::clone(&shutdown_calls),
            )))
            .await;

        let mut p = Project::new("standalone-ov", "Standalone Ov")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        p.properties.coding_min_tier = Some("frontier_xhigh".into());
        reg.register_project(p).await.unwrap();

        // 1. Sub-floor temporary override rejected; conflict rejected; typo pool rejected.
        let sub = bridge
            .set_builder_harness_with_policy(
                "standalone-ov".into(),
                Some("pi".into()),
                Some("google-ai-ultra/gemini-3.5-flash-lite".into()),
                SetBuilderPolicyOpts {
                    temporary_ttl_mins: Some(30),
                    ..Default::default()
                },
            )
            .await;
        assert!(sub.is_err() && sub.unwrap_err().contains("CODING TIER FLOOR VIOLATION"));

        let conflict = bridge
            .set_builder_harness_with_policy(
                "standalone-ov".into(),
                Some("codex".into()),
                Some("gpt-6.3-astra:xhigh".into()),
                SetBuilderPolicyOpts {
                    temporary_ttl_mins: Some(30),
                    clear_temporary_override: true,
                    ..Default::default()
                },
            )
            .await;
        assert!(conflict.is_err() && conflict.unwrap_err().contains("conflicting"));

        let bad_pool = bridge
            .set_builder_harness_with_policy(
                "standalone-ov".into(),
                Some("codex".into()),
                Some("gpt-6.3-astra:xhigh".into()),
                SetBuilderPolicyOpts {
                    temporary_ttl_mins: Some(30),
                    revert_on_pool_reset: Some("bad-pool-name".into()),
                    ..Default::default()
                },
            )
            .await;
        assert!(bad_pool.is_err() && bad_pool.unwrap_err().contains("unknown revert_on_pool_reset"));

        // 2. Valid temporary override installs cleanly, then clear WITHOUT `harness` preserves
        // baseline and does NOT shut down workers.
        let installed = bridge
            .set_builder_harness_with_policy(
                "standalone-ov".into(),
                Some("codex".into()),
                Some("gpt-6.3-astra:xhigh".into()),
                SetBuilderPolicyOpts {
                    temporary_ttl_mins: Some(45),
                    revert_on_pool_reset: Some("agy".into()),
                    ..Default::default()
                },
            )
            .await
            .expect("install valid temp override");
        assert_eq!(installed.preferred_harness, HarnessKind::Agy);
        assert_eq!(installed.preferred_model, "gemini-4-neon-xhigh");
        assert_eq!(
            installed
                .temporary_model_override
                .as_ref()
                .and_then(|o| o.revert_on_pool_reset.as_deref()),
            Some("google-ai-ultra")
        );

        shutdown_calls.store(0, Ordering::SeqCst);
        let cleared = bridge
            .set_builder_harness_with_policy(
                "standalone-ov".into(),
                None,
                None,
                SetBuilderPolicyOpts {
                    clear_temporary_override: true,
                    ..Default::default()
                },
            )
            .await
            .expect("clear without harness");
        assert!(cleared.temporary_model_override.is_none());
        assert_eq!(cleared.preferred_harness, HarnessKind::Agy);
        assert_eq!(cleared.preferred_model, "gemini-4-neon-xhigh");
        assert_eq!(
            shutdown_calls.load(Ordering::SeqCst),
            0,
            "standalone bridge clear_temporary_override MUST NOT shut down running builders"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_claimed_work_id_handles_daemon_nested_and_legacy_shapes() {
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({
                "claimed_work_id": "wi-67",
                "work_item": { "id": "wi-67" }
            })),
            Some("wi-67".to_string())
        );
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({
                "claimed_work_id": null,
                "work_item": null
            })),
            None
        );
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({
                "work_item": { "id": "wi-68" }
            })),
            Some("wi-68".to_string())
        );
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({
                "work_id": "wi-69"
            })),
            Some("wi-69".to_string())
        );
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({
                "id": "  wi-70  "
            })),
            Some("wi-70".to_string())
        );
        assert_eq!(
            extract_claimed_work_id(&serde_json::json!({ "claimed_work_id": "   " })),
            None
        );
    }

    #[test]
    fn wi102_h6_parse_daemon_response_json_preserves_wire_error_code() {
        use anvil_protocol::{DaemonWireFrame, WireError, WireErrorCode};

        for (code, expected_prefix) in [
            (WireErrorCode::NotFound, "NotFound: "),
            (WireErrorCode::Conflict, "Conflict: "),
            (WireErrorCode::InvalidRequest, "InvalidRequest: "),
            (WireErrorCode::NotLeader, "NotLeader: "),
            (WireErrorCode::Internal, "Internal: "),
        ] {
            let frame = DaemonWireFrame::err("req-1", WireError::new(code, "boom"));
            let err = parse_daemon_response_json(frame, "TestOp").unwrap_err();
            assert_eq!(err, format!("{expected_prefix}boom"));
            let (parsed_code, clean) = anvil_agentd::client::parse_wire_error(&err);
            assert_eq!(parsed_code, Some(code));
            assert_eq!(clean, "boom");
        }
    }
}
