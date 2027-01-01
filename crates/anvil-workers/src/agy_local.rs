use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anvil_projects::{
    ContextPolicy, EffectiveLaunchPermissions, HarnessKind, LeaseAccess, ProjectId, ThreadStatus,
    TrackedThread, WorkerId, WorkspaceBinding,
};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::warn;

use crate::agy_sessions::{default_agy_summaries_db, discover_agy_external_sessions};
use crate::error::{Result, WorkerError};
use crate::pi_sessions::truncate_line;
use crate::ports::WorkerHarnessAdapter;
use crate::registry::{
    AdmittedWorkloadCategory, DeferredFollowUpRecoveryRecord, WorkloadAdmissionHandle,
    persist_deferred_follow_up_recovery, read_deferred_follow_up_recovery,
};
use crate::runtime::{
    AbortOnDrop, DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT, HarnessCapabilities, HeadTailBuffer,
    MAX_JSONL_LINE_BYTES, ManagedRuntimeState, PendingTurnStart, PersistentStderrHandle,
    PersistentStdinWriter, TrackedTasks, collect_persistent_eof_diagnostics,
    combine_diagnostic_signal_text, format_exit_status, read_line_bounded, reap_idle_eof_child,
    reap_managed_process_group, run_ephemeral_streaming_process, spawn_persistent_stderr_reader,
};
use crate::skills::{BuilderLaunchScope, apply_launch_scope_extra_env};
use crate::types::{
    CanonicalThreadEvent, DispatchMode, ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot,
    WorkspaceCheckResult, WorkspaceEvidence,
};
use crate::workspace::{
    init_local_git_workspace, inspect_local_workspace_diff, resolve_cli_binary,
    verify_local_workspace,
};

pub const DEFAULT_AGY_MODEL: &str = "gemini-4-neon-high";

struct ManagedAgyProcess {
    child: Arc<Mutex<Child>>,
    pgid: Option<u32>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    state: Arc<RwLock<ManagedRuntimeState>>,
    launch_scope: BuilderLaunchScope,
    aborted_flag: Arc<AtomicBool>,
    pending_turn_start: PendingTurnStart,
    bg_tasks: TrackedTasks,
    reader_task: tokio::task::JoinHandle<()>,
    stderr_task: Option<AbortOnDrop<()>>,
}

impl ManagedAgyProcess {
    async fn write_json_line(&self, msg: &Value) -> Result<()> {
        self.stdin.write_json_line(msg).await
    }

    async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        !self.reader_task.is_finished()
            && !self.stdin.is_closed()
            && matches!(child.try_wait(), Ok(None))
    }

    async fn shutdown(&self) -> Result<()> {
        let _ = self.pending_turn_start.cancel();
        self.reader_task.abort();
        if let Some(t) = &self.stderr_task {
            t.abort();
        }
        self.stdin.abort();
        self.bg_tasks.abort_all();
        reap_managed_process_group(
            &self.child,
            &self.pgid_guard,
            self.pgid,
            Duration::from_secs(5),
        )
        .await
    }
}

impl Drop for ManagedAgyProcess {
    fn drop(&mut self) {
        self.reader_task.abort();
        if let Some(t) = &self.stderr_task {
            t.abort();
        }
        self.stdin.abort();
        self.bg_tasks.abort_all();
        self.pgid_guard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .kill_now();
    }
}

fn agy_user_turn_json(content: &str) -> Value {
    json!({
        "event": "user",
        "message": {
            "content": content,
        }
    })
}

// agy 1.5.32 consumes the argument after -p/--print even when it is a flag.
// Keep the question exclusively in a stream-json user turn on stdin.
const SIDE_CONSULT_FLAGS: &[&str] = &[
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--mode",
    "plan",
    "--print-timeout",
    "50s",
    "--disable-slash-commands",
];

fn side_consult_command(binary: &Path, model: &str) -> Command {
    let (model, effort) = normalize_agy_model_and_effort(model);
    let mut cmd = Command::new(binary);
    cmd.args(SIDE_CONSULT_FLAGS).arg("--model").arg(model);
    if let Some(effort) = effort {
        cmd.arg("--effort").arg(effort);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    anvil_cli_runtime::configure_process_group(&mut cmd);
    cmd
}

/// Real local Antigravity CLI (`agy --input-format stream-json --output-format stream-json`)
/// builder harness adapter for `worker_id = "local"`.
///
/// Mirrors `PiLocalAdapter`, `CodexLocalAdapter`, and `ClaudeLocalAdapter` behind [`WorkerHarnessAdapter`]:
/// - Defaults to `gemini-4-neon-high`.
/// - Keeps a single persistent headless streaming session per project, sending NDJSON `user` turns
///   and injecting `stack-contract.md` via KV-cache-friendly turn-prefix contract deltas (zero extra tools).
/// - Maps live `step_update` tool calls (`edit_file`, `write_file`, `run_command`, `update_steps`, ...)
///   and `result` events into canonical `ToolStarted`/`ToolFinished`/`PlanUpdated`/`AssistantMessage`/
///   `AgentSettled` events plus verbatim `RawHarnessEmit` records.
/// - Emulates follow-up queuing (and front-of-queue steer) inside Layer 2 (`ManagedRuntimeState::queued_follow_ups`),
///   never sending unsupported `control_request` frames to `agy` stdin.
/// - Runs read-only side consultations in a separate plan-mode process using stream-json stdin.
pub struct AgyLocalAdapter {
    worker_id: WorkerId,
    agy_binary: PathBuf,
    skip_permissions: bool,
    mode: Option<String>,
    managed_contracts_root: PathBuf,
    external_summaries_db: Option<PathBuf>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    processes: RwLock<HashMap<ProjectId, Arc<ManagedAgyProcess>>>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    last_session_ids: Arc<RwLock<HashMap<ProjectId, (String, String)>>>,
    admission: Arc<std::sync::RwLock<Option<WorkloadAdmissionHandle>>>,
    ephemeral_min_timeout_secs: u64,
    stdin_write_timeout: Duration,
}

impl AgyLocalAdapter {
    pub fn new(managed_contracts_root: PathBuf) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        let skip_permissions = std::env::var("ANVIL_AGY_SKIP_PERMISSIONS")
            .ok()
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
            .unwrap_or(true);
        let mode = std::env::var("ANVIL_AGY_MODE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            worker_id: WorkerId::local(),
            agy_binary: resolve_cli_binary("ANVIL_AGY_BIN", "agy"),
            skip_permissions,
            mode,
            managed_contracts_root,
            external_summaries_db: default_agy_summaries_db(),
            events_tx,
            raw_events_tx,
            processes: RwLock::new(HashMap::new()),
            launch_scopes: RwLock::new(HashMap::new()),
            last_session_ids: Arc::new(RwLock::new(HashMap::new())),
            admission: Arc::new(std::sync::RwLock::new(None)),
            ephemeral_min_timeout_secs: 30,
            stdin_write_timeout: DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT,
        }
    }

    pub fn with_admission_handle(self, handle: WorkloadAdmissionHandle) -> Self {
        *self.admission.write().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        self
    }

    pub fn deferred_follow_up_recovery_path(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_contracts_root
            .join(project_id.as_str())
            .join("deferred-follow-ups.json")
    }

    pub fn read_deferred_follow_up_recovery(
        &self,
        project_id: &ProjectId,
    ) -> Option<DeferredFollowUpRecoveryRecord> {
        read_deferred_follow_up_recovery(&self.deferred_follow_up_recovery_path(project_id))
    }

    async fn save_pending_for_drain(
        &self,
        project_id: &ProjectId,
        process: &ManagedAgyProcess,
    ) -> Result<()> {
        let blocked = self.admission.read().unwrap_or_else(|e| e.into_inner())
            .as_ref().is_some_and(|h| h.is_draining_for_update() || h.is_globally_paused());
        if !blocked {
            return Ok(());
        }
        let st = process.state.read().await;
        if !st.queued_follow_ups.is_empty() {
            persist_deferred_follow_up_recovery(
                &self.deferred_follow_up_recovery_path(project_id),
                &DeferredFollowUpRecoveryRecord {
                    project_id: project_id.to_string(),
                    thread_id: st.thread_id.clone(),
                    worker_id: self.worker_id.to_string(),
                    harness_kind: HarnessKind::Agy.as_str().to_string(),
                    reason: "worker stopped while draining or paused".into(),
                    queued_messages: st.queued_follow_ups.iter().cloned().collect(),
                    deferred_at: Utc::now(),
                },
            ).map_err(|e| WorkerError::Process(format!("cannot preserve queued turns: {e}")))?;
        }
        Ok(())
    }

    pub fn with_agy_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.agy_binary = path.into();
        self
    }

    pub fn with_ephemeral_min_timeout_secs(mut self, min_secs: u64) -> Self {
        self.ephemeral_min_timeout_secs = min_secs.clamp(1, 900);
        self
    }

    pub fn with_stdin_write_timeout(mut self, timeout: Duration) -> Self {
        self.stdin_write_timeout = timeout.max(Duration::from_millis(50));
        self
    }

    pub fn with_skip_permissions(mut self, skip_permissions: bool) -> Self {
        self.skip_permissions = skip_permissions;
        self
    }

    pub fn with_mode(mut self, mode: impl Into<String>) -> Self {
        let trimmed = mode.into().trim().to_string();
        self.mode = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }

    pub fn with_external_summaries_db(mut self, path: PathBuf) -> Self {
        self.external_summaries_db = Some(path);
        self
    }

    pub fn agy_binary(&self) -> &Path {
        &self.agy_binary
    }

    fn project_contract_path(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_contracts_root
            .join(project_id.as_str())
            .join("stack-contract.md")
    }
}

async fn read_contract_file(path: &Path) -> Option<String> {
    tokio::fs::read_to_string(path)
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[async_trait]
impl WorkerHarnessAdapter for AgyLocalAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Agy
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Agy,
            transport: "agy-stream-json".to_string(),
            contract_injection: "turn_prefix_contract_delta".to_string(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: false,
            native_plan_stream: true,
            side_thread_strategy: format!("agy {}", SIDE_CONSULT_FLAGS.join(" ")),
            default_model: DEFAULT_AGY_MODEL.to_string(),
            persist_external_sessions: None,
        }
    }

    fn attach_admission_handle(&self, handle: WorkloadAdmissionHandle) {
        *self.admission.write().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    fn subscribe(&self) -> broadcast::Receiver<CanonicalThreadEvent> {
        self.events_tx.subscribe()
    }

    fn subscribe_raw(&self) -> broadcast::Receiver<RawHarnessEmit> {
        self.raw_events_tx.subscribe()
    }

    async fn verify_workspace(&self, path: &str) -> Result<WorkspaceCheckResult> {
        verify_local_workspace(path).await
    }

    async fn inspect_workspace_diff(&self, path: &str) -> Result<WorkspaceEvidence> {
        inspect_local_workspace_diff(path).await
    }

    async fn inspect_workspace_diff_with_baseline(
        &self,
        path: &str,
        baseline_commit: Option<&str>,
    ) -> Result<WorkspaceEvidence> {
        crate::workspace::inspect_local_workspace_diff_with_baseline(path, baseline_commit).await
    }

    async fn init_git_workspace(&self, path: &str) -> Result<WorkspaceBinding> {
        init_local_git_workspace(&self.worker_id, path).await
    }

    async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        contract_markdown: &str,
    ) -> Result<()> {
        let dir = self.managed_contracts_root.join(project_id.as_str());
        tokio::fs::create_dir_all(&dir).await?;
        let contract_path = dir.join("stack-contract.md");
        let tmp_path = dir.join(format!("stack-contract.{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&tmp_path, contract_markdown).await?;
        tokio::fs::rename(&tmp_path, &contract_path).await?;
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> Result<()> {
        validate_agy_launch_scope(&scope)?;
        self.launch_scopes
            .write()
            .await
            .insert(project_id.clone(), scope);
        Ok(())
    }

    async fn consult_side_thread(
        &self,
        binding: &WorkspaceBinding,
        model: &str,
        question: &str,
    ) -> Result<String> {
        let ws_path = PathBuf::from(&binding.path);
        if !ws_path.is_dir() {
            return Err(WorkerError::WorkspaceMissing(binding.path.clone()));
        }
        let mut turn = serde_json::to_vec(&agy_user_turn_json(question))?;
        turn.push(b'\n');
        let child = side_consult_command(&self.agy_binary, model)
            .current_dir(&ws_path)
            .spawn()
            .map_err(|e| {
                WorkerError::Process(format!(
                    "failed to spawn agy side consultation ({}): {e}",
                    self.agy_binary.display()
                ))
            })?;

        let mut saw_result = false;
        let mut result_answer: Option<String> = None;
        let mut result_err: Option<String> = None;
        let mut streamed_text_buf = String::new();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(turn),
            Duration::from_secs(60),
            |trimmed| {
                if !trimmed.starts_with('{') {
                    return false;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    return false;
                };
                match val.get("event").and_then(|v| v.as_str()) {
                    Some("step_update") => {
                        if let Some(su) = val.get("step_update") {
                            match su.get("step_type").and_then(|v| v.as_str()) {
                                Some("agent_response") => {
                                    if let Some(delta) =
                                        su.get("text_delta").and_then(|v| v.as_str())
                                    {
                                        streamed_text_buf.push_str(delta);
                                    }
                                }
                                Some("thinking" | "reasoning" | "thought") | None => {}
                                Some(_) => {
                                    streamed_text_buf.clear();
                                }
                            }
                        }
                        false
                    }
                    Some("result") => {
                        saw_result = true;
                        let res = val.get("result").unwrap_or(&val);
                        if res
                            .get("status")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS"))
                        {
                            result_err = Some(
                                res.get("error")
                                    .or_else(|| res.get("message"))
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| "agy returned non-SUCCESS status".into()),
                            );
                        } else if let Some(txt) = res
                            .get("response")
                            .or_else(|| res.get("text"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            result_answer = Some(txt.to_string());
                        }
                        true
                    }
                    _ => false,
                }
            },
        )
        .await?;

        let agy_model = normalize_agy_model(model);
        if let Some(err_msg) = result_err {
            let signal = combine_diagnostic_signal_text(&[&err_msg, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "agy",
                Some(&agy_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "agy side consultation error: {}",
                truncate_line(&err_msg, 240)
            )));
        }
        if summary.timed_out {
            return Err(WorkerError::Process(
                "agy read-only side consultation timed out after 60s".into(),
            ));
        }
        if saw_result {
            summary
                .check_result_exit("agy", result_answer.as_deref().or(Some(&streamed_text_buf)))?;
            if let Some(ans) = result_answer {
                return Ok(ans);
            }
            let joined = streamed_text_buf.trim().to_string();
            if !joined.is_empty() {
                return Ok(joined);
            }
        }
        if !saw_result
            || summary.exit_status.is_some_and(|s| !s.success())
            || !summary.stderr.trim().is_empty()
            || summary.stdin_write_err.is_some()
            || summary.stdout_read_err.is_some()
        {
            let detail = summary.failure_detail(None, "a final result event");
            if !summary.stderr.trim().is_empty()
                || summary.exit_status.is_some_and(|s| !s.success())
                || !summary.diag_stdout_excerpt.trim().is_empty()
            {
                let signal_text = combine_diagnostic_signal_text(&[
                    &summary.stderr,
                    &summary.diag_stdout_excerpt,
                    &detail,
                ]);
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "agy",
                    Some(&agy_model),
                    &signal_text,
                    Some(1),
                    Some(1),
                );
            }
            return Err(WorkerError::Process(format!(
                "agy side consultation failed: {detail}"
            )));
        }
        Ok("(agy side consultation completed with no assistant text)".to_string())
    }

    async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        spec: &crate::types::EphemeralHarnessRunSpec,
    ) -> Result<crate::types::EphemeralHarnessRunOutput> {
        let ws_path = PathBuf::from(&binding.path);
        if !ws_path.is_dir() {
            return Err(WorkerError::WorkspaceMissing(binding.path.clone()));
        }
        let (agy_model, agy_effort) = normalize_agy_model_and_effort(&spec.model);
        let timeout_secs = spec
            .timeout_secs
            .clamp(self.ephemeral_min_timeout_secs, 900);
        // Reserve grace headroom inside `--print-timeout` (even at timeout_secs == 30 -> 24s)
        // so `agy` wraps up cleanly BEFORE our outer hard timeout fires.
        let inner_timeout_secs = compute_agy_inner_timeout_secs(timeout_secs);
        let effective_prompt = format_ephemeral_budget_prompt(
            &spec.prompt,
            inner_timeout_secs,
            spec.allow_browseros || spec.allow_shell,
        );

        let mut cmd = Command::new(&self.agy_binary);
        cmd.arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json");
        if spec.allow_shell {
            // Explicitly opted-in shell/preview runs remain inside `--sandbox` while allowing
            // non-interactive command execution when permitted by adapter configuration.
            cmd.arg("--mode")
                .arg("auto")
                .arg("--sandbox")
                .arg("--disable-slash-commands");
            if self.skip_permissions {
                cmd.arg("--dangerously-skip-permissions");
            }
        } else {
            // Read-only ephemeral specialist runs MUST enforce `--mode plan --sandbox` without
            // `--dangerously-skip-permissions` (matching `ensure_managed_thread` for `ReadOnly`,
            // and omitting `--disable-slash-commands` which causes `agy` to ignore `--mode plan`).
            cmd.arg("--mode").arg("plan").arg("--sandbox");
        }
        cmd.arg("--print-timeout")
            .arg(format!("{inner_timeout_secs}s"))
            .arg("--model")
            .arg(&agy_model);
        if let Some(ref effort) = agy_effort {
            cmd.arg("--effort").arg(effort);
        }
        cmd.current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let mut turn_line = serde_json::to_string(&agy_user_turn_json(&effective_prompt))
            .map_err(|e| {
                WorkerError::Process(format!("failed encoding agy specialist turn: {e}"))
            })?;
        turn_line.push('\n');

        let started = std::time::Instant::now();
        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn agy ephemeral specialist ({}): {e}",
                self.agy_binary.display()
            ))
        })?;

        let (mut in_tok, mut out_tok, mut cached_tok) = (0u64, 0u64, 0u64);
        let mut saw_result_usage = false;
        let mut step_in_tok = 0u64;
        let mut step_out_tok = 0u64;
        let mut step_cached_tok = 0u64;
        let mut result_answer: Option<String> = None;
        let mut pre_tool_text = String::new();
        let mut structured = false;
        let mut streamed_text_buf = String::new();
        let mut result_err: Option<String> = None;
        let mut saw_result_frame = false;

        const AUX_HALF: usize = 64 * 1024;
        let mut raw_output_buf = HeadTailBuffer::new(AUX_HALF, AUX_HALF);
        let mut prior_output_buf = HeadTailBuffer::new(AUX_HALF, AUX_HALF);
        let summary = crate::runtime::run_agy_streaming_process(
            child,
            turn_line.into_bytes(),
            Duration::from_secs(timeout_secs),
            |trimmed| {
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    raw_output_buf.push_bytes(trimmed.as_bytes());
                    raw_output_buf.push_bytes(b"\n");
                    return false;
                };
                if val.get("event").is_none() {
                    raw_output_buf.push_bytes(trimmed.as_bytes());
                    raw_output_buf.push_bytes(b"\n");
                }
                if let Some((di, do_, dc)) = extract_agy_result_usage(&val) {
                    in_tok = in_tok.saturating_add(di);
                    out_tok = out_tok.saturating_add(do_);
                    cached_tok = cached_tok.saturating_add(dc);
                    saw_result_usage = true;
                }
                match val.get("event").and_then(|v| v.as_str()) {
                    Some("result") => {
                        saw_result_frame = true;
                        let res = val.get("result").unwrap_or(&val);
                        let status = res
                            .get("status")
                            .or_else(|| val.get("status"))
                            .and_then(Value::as_str)
                            .unwrap_or("SUCCESS");
                        let error = res
                            .get("error")
                            .or_else(|| val.get("error"))
                            .filter(|e| !e.is_null() && **e != false && **e != "");
                        if !status.eq_ignore_ascii_case("SUCCESS")
                            || error.is_some()
                            || res["is_error"] == true
                            || val["is_error"] == true
                        {
                            let detail = error
                                .or_else(|| res.get("message"))
                                .map(|v| {
                                    v.as_str()
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| v.to_string())
                                })
                                .unwrap_or_default();
                            result_err = Some(format!("status={status} {detail}"));
                        }
                        if let Some(obj) = res.get("structured_output").filter(|v| v.is_object()) {
                            structured = true;
                            result_answer = Some(obj.to_string());
                        } else {
                            result_answer = [
                                res.get("response"),
                                res.get("text"),
                                val.get("response"),
                                Some(res),
                            ]
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .find(|s| !s.is_empty())
                            .map(str::to_owned);
                        }
                        // Return immediately once the canonical result frame arrives — NEVER wait
                        // for background child processes holding inherited stdout FDs!
                        true
                    }
                    Some("assistant") => {
                        // Full assistant snapshots may repeat preceding deltas.
                        let message = &val["message"];
                        if let Some(snapshot) =
                            message["content"].as_str().or_else(|| val["text"].as_str())
                            && !snapshot.trim().is_empty()
                            && !streamed_text_buf.starts_with(snapshot)
                        {
                            streamed_text_buf = snapshot.to_owned();
                        }
                        false
                    }
                    Some("step_update") => {
                        if let Some(su) = val.get("step_update") {
                            if let Some(u) = su.get("usage")
                                && let Some((si, so, sc)) = parse_agy_usage_object(u)
                            {
                                step_in_tok = step_in_tok.saturating_add(si);
                                step_out_tok = step_out_tok.saturating_add(so);
                                step_cached_tok = step_cached_tok.saturating_add(sc);
                            }
                            match su.get("step_type").and_then(|v| v.as_str()) {
                                Some("agent_response") => {
                                    if let Some(delta) =
                                        su.get("text_delta").and_then(Value::as_str)
                                    {
                                        streamed_text_buf.push_str(delta);
                                    }
                                    if let Some(snapshot) = su.get("text").and_then(Value::as_str)
                                        && snapshot.starts_with(&streamed_text_buf)
                                    {
                                        streamed_text_buf = snapshot.to_owned();
                                    }
                                }
                                Some("tool" | "tool_call" | "tool_result" | "command") => {
                                    if !streamed_text_buf.is_empty() {
                                        pre_tool_text = std::mem::take(&mut streamed_text_buf);
                                        prior_output_buf.push_bytes(pre_tool_text.as_bytes());
                                        prior_output_buf.push_bytes(b"\n");
                                    }
                                }
                                _ => {} // Usage and reasoning updates are not tool boundaries.
                            }
                        }
                        false
                    }
                    _ => false,
                }
            },
        )
        .await?;

        if !saw_result_usage {
            in_tok = step_in_tok;
            out_tok = step_out_tok;
            cached_tok = step_cached_tok;
        }
        let resolved_model = match agy_effort {
            Some(ref e)
                if !agy_model
                    .to_ascii_lowercase()
                    .ends_with(&format!("-{}", e.to_ascii_lowercase())) =>
            {
                format!("{agy_model}:{e}")
            }
            _ => agy_model,
        };

        let streamed = streamed_text_buf.trim();
        let answer = result_answer.as_deref().unwrap_or_default();
        // Some result frames repeat a prefix or the pre-tool message. Keep a complete
        // post-tool stream in those cases, but never stitch together unrelated turns.
        let final_text =
            if !structured && (streamed.starts_with(answer) || answer == pre_tool_text.trim()) {
                streamed
            } else {
                answer
            };
        let raw_output = raw_output_buf.render_lossy("\n[stdout truncated]\n");
        let prior_output = prior_output_buf.render_lossy("\n[pre-tool text truncated]\n");
        let mut agy_error = false;
        let mut print_timeout = false;
        for line in summary
            .stderr
            .lines()
            .chain(raw_output.lines())
            .chain(result_err.as_deref())
        {
            let lower = line.to_ascii_lowercase();
            print_timeout |= lower.contains("print timeout") || lower.contains("print_timeout");
            if let Some((_, raw)) = line.split_once("AGY_ERROR:") {
                agy_error = true;
                // Keep the original envelope intact below, even for malformed
                // JSON or a newer CLI that uses different field names.
                let payload = serde_json::from_str::<Value>(raw.trim()).ok();
                let cause = payload
                    .as_ref()
                    .and_then(|v| v["short_error"].as_str())
                    .unwrap_or(raw)
                    .to_ascii_lowercase();
                print_timeout |= cause.contains("timeout") || cause.contains("timed out");
            }
        }
        let failure = if print_timeout {
            "timed out (agy print timeout, partial output)"
        } else if summary.timed_out {
            "timed out (Anvil deadline, partial output)"
        } else if summary.exit_status.is_some_and(|s| !s.success()) {
            "exited with failure"
        } else if agy_error || result_err.is_some() {
            "incomplete (agy error)"
        } else if !saw_result_frame {
            "incomplete (missing result frame)"
        } else if final_text.is_empty() {
            "completed with empty final result"
        } else {
            return Ok(crate::types::EphemeralHarnessRunOutput {
                final_text: final_text.to_owned(),
                resolved_model: Some(resolved_model),
                input_tokens: in_tok,
                output_tokens: out_tok,
                cached_input_tokens: cached_tok,
            });
        };
        let status = summary
            .exit_status
            .map(format_exit_status)
            .unwrap_or_else(|| "exit status unavailable (cleanup)".into());
        let mut detail = format!(
            "agy ephemeral specialist {failure} ({status}, elapsed={}ms, print limit={inner_timeout_secs}s, deadline={timeout_secs}s)",
            started.elapsed().as_millis()
        );
        for err in result_err
            .iter()
            .chain(&summary.stdin_write_err)
            .chain(&summary.stdout_read_err)
        {
            detail.push_str(&format!("\n{err}"));
        }
        for (label, text) in [
            ("stderr", summary.stderr.as_str()),
            ("stdout", raw_output.as_str()),
            ("pre-tool text", prior_output.as_str()),
            ("last assistant text", streamed),
            (
                "result",
                if streamed.starts_with(answer) {
                    ""
                } else {
                    answer
                },
            ),
        ] {
            if !text.is_empty() {
                detail.push_str(&format!("\n{label}: {text}"));
            }
        }
        if !summary.timed_out && !print_timeout {
            let signal = combine_diagnostic_signal_text(&[
                &summary.stderr,
                result_err.as_deref().unwrap_or_default(),
                &raw_output,
            ]);
            if !signal.is_empty() {
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "agy",
                    Some(&resolved_model),
                    &signal,
                    Some(1),
                    Some(1),
                );
            }
        }
        Err(WorkerError::Process(detail))
    }

    async fn discover_external_sessions(
        &self,
        _project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let Some(db_path) = self.external_summaries_db.clone() else {
            return Ok(Vec::new());
        };
        let worker_id = self.worker_id.clone();
        let path = binding.path.clone();
        tokio::task::spawn_blocking(move || {
            discover_agy_external_sessions(&db_path, &worker_id, &path, max_sessions)
        })
        .await
        .map_err(|e| WorkerError::Process(format!("agy external discovery join error: {e}")))?
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread> {
        let (agy_model, agy_effort) = normalize_agy_model_and_effort(model);
        let scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        validate_agy_launch_scope(&scope)?;

        let mut allow_conversation_resume = true;
        let existing = self.processes.read().await.get(project_id).cloned();
        if let Some(existing) = existing {
            let (same_ws, same_model, is_busy, current_model, current_requested) = {
                let st = existing.state.read().await;
                let same_ws = st.workspace_path == binding.path;
                let existing_req = st
                    .requested_model
                    .as_deref()
                    .map(normalize_agy_model)
                    .unwrap_or_else(|| normalize_agy_model(&st.model));
                let same_model = existing_req == agy_model;
                (
                    same_ws,
                    same_model,
                    st.is_busy,
                    st.model.clone(),
                    st.requested_model.clone(),
                )
            };
            let same_scope = !existing.launch_scope.requires_respawn_compared_to(&scope);
            let alive = existing.is_alive().await;
            if same_ws && same_scope && same_model && alive {
                let st = existing.state.read().await;
                let mut t = TrackedThread::new_managed(
                    st.thread_id.clone(),
                    project_id.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Agy,
                    st.session_ref.clone(),
                    st.model.clone(),
                );
                t.requested_model = st.requested_model.clone();
                t.effective_permissions = st.effective_permissions.clone();
                t.status = if st.is_busy {
                    ThreadStatus::Busy
                } else {
                    ThreadStatus::Idle
                };
                t.active_tool = st.active_tool.clone();
                t.rolling_summary = st.rolling_summary();
                t.updated_at = st.updated_at;
                return Ok(t);
            }
            if alive && is_busy {
                return Err(WorkerError::Process(format!(
                    "agy worker for project `{project_id}` is busy on model `{current_model}` (requested `{}`) with access `{}`; refusing incompatible request for model `{agy_model}` with access `{}`",
                    current_requested.as_deref().unwrap_or(current_model.as_str()),
                    existing.launch_scope.access.as_str(),
                    scope.access.as_str(),
                )));
            }
            if !same_model || !same_scope || !same_ws {
                allow_conversation_resume = false;
                self.last_session_ids.write().await.remove(project_id);
            }
            existing.shutdown().await?;
            self.processes.write().await.remove(project_id);
        }

        let ws_path = PathBuf::from(&binding.path);
        if !ws_path.is_dir() {
            return Err(WorkerError::WorkspaceMissing(binding.path.clone()));
        }

        let resume_session_id = if allow_conversation_resume {
            self.last_session_ids
                .read()
                .await
                .get(project_id)
                .and_then(|(ws, sid)| (ws == &binding.path).then(|| sid.clone()))
        } else {
            None
        };

        let mut cmd = Command::new(&self.agy_binary);
        cmd.arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--model")
            .arg(&agy_model);
        if let Some(ref effort) = agy_effort {
            cmd.arg("--effort").arg(effort);
        }
        if scope.access == LeaseAccess::ReadOnly {
            // Note: `agy` ignores `--mode plan` if `--disable-slash-commands` is also passed,
            // so read-only leases use `--mode plan --sandbox` (enforcing read-only sandbox +
            // keeping native `search_web` available for internet research).
            cmd.arg("--mode").arg("plan").arg("--sandbox");
        } else {
            if scope.context_policy != ContextPolicy::HostDefault {
                cmd.arg("--disable-slash-commands");
            }
            if let Some(ref mode) = self.mode {
                cmd.arg("--mode").arg(mode);
            }
            if self.skip_permissions {
                cmd.arg("--dangerously-skip-permissions");
            }
        }
        if let Some(ref sid) = resume_session_id {
            cmd.arg("--conversation").arg(sid);
        }
        cmd.current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        apply_launch_scope_extra_env(&mut cmd, &scope.extra_env);

        let mut child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn `{}` in `{}`: {e}",
                self.agy_binary.display(),
                ws_path.display()
            ))
        })?;
        let pgid = child.id();
        let pgid_guard = Arc::new(std::sync::Mutex::new(
            anvil_cli_runtime::ProcessGroupKillGuard::new(pgid),
        ));

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| WorkerError::Process("agy stream-json stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::Process("agy stream-json stdout unavailable".into()))?;
        let stderr = child.stderr.take();

        let stdin_writer = PersistentStdinWriter::spawn(
            "agy",
            stdin,
            Arc::clone(&pgid_guard),
            self.stdin_write_timeout,
        );
        let aborted_flag = Arc::new(AtomicBool::new(false));
        let pending_turn_start = PendingTurnStart::new();
        let bg_tasks = TrackedTasks::new();
        let child_arc = Arc::new(Mutex::new(child));
        let initial_tid = resume_session_id
            .clone()
            .unwrap_or_else(|| format!("agy-{project_id}"));

        let effective_permissions = EffectiveLaunchPermissions {
            requested_access: scope.access,
            effective_access: scope.access,
            sandbox_mode: if scope.access.is_read_only() {
                "read-only-sandbox".to_string()
            } else {
                "read-write".to_string()
            },
            permission_mode: if scope.access.is_read_only() {
                "plan".to_string()
            } else if self.skip_permissions {
                "skip-permissions".to_string()
            } else {
                self.mode.clone().unwrap_or_else(|| "default".to_string())
            },
            enforced_allowed_tools: Vec::new(),
            enforced_disallowed_tools: Vec::new(),
            enforced_context_policy: scope.context_policy,
            enforced_owned_paths: scope.owned_paths.clone(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        };

        let mut runtime_state = ManagedRuntimeState::new(
            HarnessKind::Agy,
            initial_tid.clone(),
            resume_session_id.unwrap_or_else(|| binding.path.clone()),
            agy_model.clone(),
            binding.path.clone(),
        );
        runtime_state.requested_model = Some(agy_model.clone());
        runtime_state.effective_permissions = Some(effective_permissions);
        let state = Arc::new(RwLock::new(runtime_state));

        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: initial_tid,
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Agy,
            event_type: "anvil_thread_confirmed".to_string(),
            summary: format!(
                "confirmed model={} reasoning_effort={} access={}",
                agy_model,
                agy_effort.as_deref().unwrap_or("default"),
                scope.access.as_str()
            ),
            raw_json: json!({
                "type": "anvil_thread_confirmed",
                "harness": "agy",
                "confirmed_model": agy_model,
                "confirmed_reasoning_effort": agy_effort,
                "access": scope.access.as_str(),
            })
            .to_string(),
        });

        let (stderr_task, stderr_handle) = match stderr {
            Some(err_pipe) => {
                let (task, handle) = spawn_persistent_stderr_reader(
                    err_pipe,
                    "agy",
                    project_id.clone(),
                    Arc::clone(&state),
                    self.events_tx.clone(),
                    false,
                );
                (Some(task), Some(handle))
            }
            None => (None, None),
        };

        let contract_path = self.project_contract_path(project_id);
        let recovery_path = self.deferred_follow_up_recovery_path(project_id);
        let reader_task = spawn_agy_stdout_reader(
            AgyReaderCtx {
                project_id: project_id.clone(),
                worker_id: self.worker_id.clone(),
                child: Arc::clone(&child_arc),
                pgid_guard: Arc::clone(&pgid_guard),
                stdin: stdin_writer.clone(),
                stderr: stderr_handle,
                state: Arc::clone(&state),
                aborted_flag: Arc::clone(&aborted_flag),
                pending_turn_start: pending_turn_start.clone(),
                bg_tasks: bg_tasks.clone(),
                last_session_ids: Arc::clone(&self.last_session_ids),
                contract_path,
                recovery_path,
                admission: Arc::clone(&self.admission),
                events_tx: self.events_tx.clone(),
                raw_events_tx: self.raw_events_tx.clone(),
            },
            stdout,
        );

        let proc_handle = Arc::new(ManagedAgyProcess {
            child: child_arc,
            pgid,
            pgid_guard,
            stdin: stdin_writer,
            state: Arc::clone(&state),
            launch_scope: scope,
            aborted_flag,
            pending_turn_start,
            bg_tasks,
            reader_task,
            stderr_task,
        });

        self.processes
            .write()
            .await
            .insert(project_id.clone(), Arc::clone(&proc_handle));

        let st = state.read().await;
        let _ = self.events_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: st.thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Agy,
            model: st.model.clone(),
            requested_model: st.requested_model.clone(),
            session_ref: st.session_ref.clone(),
        });

        let mut tracked = TrackedThread::new_managed(
            st.thread_id.clone(),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Agy,
            st.session_ref.clone(),
            st.model.clone(),
        );
        tracked.requested_model = st.requested_model.clone();
        tracked.effective_permissions = st.effective_permissions.clone();
        tracked.status = ThreadStatus::Idle;
        tracked.rolling_summary = st.rolling_summary();
        Ok(tracked)
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> Result<String> {
        // M2 defense-in-depth: `agy` does not support mid-turn steering (`Steer` queues a new turn),
        // so refuse ALL dispatch modes when the shared admission gate is draining or globally paused.
        let _admitted_guard = {
            let handle = self.admission.read().unwrap_or_else(|e| e.into_inner()).clone();
            match handle {
                Some(h) => Some(h.try_admit(AdmittedWorkloadCategory::BuilderTurn, true)?),
                None => None,
            }
        };

        let proc_handle = self
            .processes
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;

        let mut st = proc_handle.state.write().await;
        let thread_id = st.thread_id.clone();

        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Agy,
            event_type: "anvil_dispatch".to_string(),
            summary: format!("dispatch({}): {}", mode.as_str(), truncate_line(message, 140)),
            raw_json: json!({
                "type": "anvil_dispatch",
                "harness": "agy",
                "mode": mode.as_str(),
                "message": message,
            })
            .to_string(),
        });

        match mode {
            DispatchMode::FollowUp | DispatchMode::Prompt if st.is_busy => {
                // Adapter-emulated Layer 2 follow-up queue: never disturb an active agy turn.
                let pending = {
                    st.queued_follow_ups.push_back(message.to_string());
                    let count = st.queued_follow_ups.len();
                    st.pending_follow_up = count;
                    st.push_note(format!(
                        "queued follow_up ({count}): {}",
                        truncate_line(message, 120)
                    ));
                    count
                };
                let _ = self.events_tx.send(CanonicalThreadEvent::QueueUpdated {
                    project_id: project_id.clone(),
                    thread_id,
                    steering_count: 0,
                    follow_up_count: pending,
                });
                Ok("queued_follow_up".to_string())
            }
            DispatchMode::Steer if st.is_busy => {
                // `agy --input-format stream-json` rejects control_request frames with exit code 2,
                // so prioritize steer turns at the front of the adapter queue to run immediately on `result`.
                let pending = {
                    st.queued_follow_ups.push_front(message.to_string());
                    let count = st.queued_follow_ups.len();
                    st.pending_follow_up = count;
                    st.pending_steering = 1;
                    st.push_note(format!("steered (front of queue): {}", truncate_line(message, 140)));
                    count
                };
                let _ = self.events_tx.send(CanonicalThreadEvent::QueueUpdated {
                    project_id: project_id.clone(),
                    thread_id,
                    steering_count: 1,
                    follow_up_count: pending,
                });
                Ok("steered".to_string())
            }
            _ => {
                st.is_busy = true;
                proc_handle.aborted_flag.store(false, Ordering::SeqCst);
                drop(st);
                let effective_msg = format_turn_with_contract_delta(
                    &self.project_contract_path(project_id),
                    &proc_handle.state,
                    &self.raw_events_tx,
                    project_id,
                    &self.worker_id,
                    message,
                )
                .await;

                // Arm TurnStarted ordering BEFORE writing without holding `state.write()` across
                // stdin pipe I/O (`wi-91` C-1), so stdout/stderr readers stay completely unblocked
                // while an immediate result can never overtake TurnStarted and a failed write
                // never publishes TurnStarted (`wi-88`).
                proc_handle.pending_turn_start.arm(thread_id.clone());
                match proc_handle
                    .write_json_line(&agy_user_turn_json(&effective_msg))
                    .await
                {
                    Ok(()) => {
                        let cur_tid = {
                            let mut st = proc_handle.state.write().await;
                            st.push_note(format!(
                                "dispatched ({}): {}",
                                mode.as_str(),
                                truncate_line(message, 140)
                            ));
                            st.thread_id.clone()
                        };
                        proc_handle.pending_turn_start.flush_if_pending(
                            &self.events_tx,
                            project_id,
                            Some(&cur_tid),
                        );
                        Ok("started".to_string())
                    }
                    Err(e) => {
                        if proc_handle.pending_turn_start.cancel() {
                            proc_handle.state.write().await.is_busy = false;
                        }
                        Err(e)
                    }
                }
            }
        }
    }

    async fn abort(&self, project_id: &ProjectId) -> Result<()> {
        let proc_handle = self
            .processes
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;

        self.save_pending_for_drain(project_id, &proc_handle).await?;
        proc_handle.aborted_flag.store(true, Ordering::SeqCst);

        // H6: Confirm child & process-group termination BEFORE removing the process handle,
        // marking idle, clearing queues, or emitting `AgentSettled`.
        if let Err(err) = proc_handle.shutdown().await {
            let mut st = proc_handle.state.write().await;
            st.push_note(format!("agy abort termination unconfirmed: {err}"));
            return Err(err);
        }

        self.processes.write().await.remove(project_id);
        let (thread_id, last_text) = {
            let mut st = proc_handle.state.write().await;
            st.queued_follow_ups.clear();
            st.pending_follow_up = 0;
            st.pending_steering = 0;
            st.is_busy = false;
            st.active_tool = None;
            st.active_turn_id = None;
            st.provider_backoff = None;
            st.push_note("aborted by operator/feeder".to_string());
            (st.thread_id.clone(), st.last_assistant_text.clone())
        };

        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Agy,
            event_type: "anvil_abort".to_string(),
            summary: "aborted active agy turn".to_string(),
            raw_json: json!({"type": "anvil_abort", "harness": "agy"}).to_string(),
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::AgentSettled {
            project_id: project_id.clone(),
            thread_id,
            aborted: true,
            last_assistant_text: last_text,
        });
        Ok(())
    }

    async fn clear_queue(&self, project_id: &ProjectId) -> Result<()> {
        let proc_handle = self
            .processes
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;
        let mut st = proc_handle.state.write().await;
        st.queued_follow_ups.clear();
        st.pending_steering = 0;
        st.pending_follow_up = 0;
        Ok(())
    }

    async fn managed_thread_alive(&self, project_id: &ProjectId) -> Result<bool> {
        let process = self.processes.read().await.get(project_id).cloned();
        Ok(match process {
            Some(process) => process.is_alive().await,
            None => false,
        })
    }

    async fn thread_snapshot(&self, project_id: &ProjectId) -> Result<Option<ThreadSnapshot>> {
        let Some(proc_handle) = self.processes.read().await.get(project_id).cloned() else {
            return Ok(None);
        };
        if !proc_handle.is_alive().await {
            let mut st = proc_handle.state.write().await;
            st.is_busy = false;
            st.active_tool = None;
            st.active_turn_id = None;
            st.provider_backoff = None;
        }
        let st = proc_handle.state.read().await;
        Ok(Some(st.snapshot(project_id, &self.worker_id)))
    }

    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let entries: Vec<(ProjectId, Arc<ManagedAgyProcess>)> = self
            .processes
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let mut out = Vec::with_capacity(entries.len());
        for (pid, proc_handle) in entries {
            if !proc_handle.is_alive().await {
                let mut st = proc_handle.state.write().await;
                st.is_busy = false;
                st.active_tool = None;
                st.active_turn_id = None;
                st.provider_backoff = None;
                continue;
            }
            let st = proc_handle.state.read().await;
            out.push(st.snapshot(&pid, &self.worker_id));
        }
        out
    }

    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<(String, ThreadSnapshot)>> {
        let Some(proc_handle) = self.processes.read().await.get(project_id).cloned() else {
            return Ok(None);
        };
        let mut st = proc_handle.state.write().await;
        let delta = st.drain_delta();
        let snap = st.snapshot(project_id, &self.worker_id);
        Ok(Some((delta, snap)))
    }

    async fn shutdown_project(&self, project_id: &ProjectId) -> Result<()> {
        let proc_handle = self.processes.read().await.get(project_id).cloned();
        if let Some(proc_handle) = proc_handle {
            self.save_pending_for_drain(project_id, &proc_handle).await?;
            if let Err(err) = proc_handle.shutdown().await {
                let mut st = proc_handle.state.write().await;
                st.push_note(format!("agy shutdown termination unconfirmed: {err}"));
                return Err(err);
            }
            self.processes.write().await.remove(project_id);
            let (was_busy, thread_id, last_text) = {
                let mut st = proc_handle.state.write().await;
                let b = st.is_busy;
                st.is_busy = false;
                st.active_tool = None;
                st.active_turn_id = None;
                st.provider_backoff = None;
                (b, st.thread_id.clone(), st.last_assistant_text.clone())
            };
            if was_busy {
                let _ = self.events_tx.send(CanonicalThreadEvent::AgentSettled {
                    project_id: project_id.clone(),
                    thread_id,
                    aborted: true,
                    last_assistant_text: last_text,
                });
            }
        }
        Ok(())
    }
}

async fn format_turn_with_contract_delta(
    contract_path: &Path,
    state: &Arc<RwLock<ManagedRuntimeState>>,
    raw_events_tx: &broadcast::Sender<RawHarnessEmit>,
    project_id: &ProjectId,
    worker_id: &WorkerId,
    message: &str,
) -> String {
    let Some(latest) = read_contract_file(contract_path).await else {
        return message.to_string();
    };
    let (changed, is_first, thread_id) = {
        let st = state.read().await;
        (
            st.last_injected_contract.as_deref() != Some(latest.as_str()),
            st.last_injected_contract.is_none(),
            st.thread_id.clone(),
        )
    };
    if !changed {
        return message.to_string();
    }
    state.write().await.last_injected_contract = Some(latest.clone());
    let _ = raw_events_tx.send(RawHarnessEmit {
        project_id: project_id.clone(),
        thread_id,
        worker_id: worker_id.clone(),
        harness_kind: HarnessKind::Agy,
        event_type: "anvil_contract_injected".to_string(),
        summary: format!("attached stack contract ({} chars)", latest.len()),
        raw_json: json!({
            "type": "anvil_contract_injected",
            "method": "turn_prefix_contract_delta",
            "initial": is_first,
            "contract": latest,
        })
        .to_string(),
    });
    let header = if is_first {
        "[ANVIL STACK CONTRACT]"
    } else {
        "[ANVIL STACK CONTRACT UPDATE]"
    };
    format!("{header}\n{latest}\n---\n{message}")
}

fn validate_agy_launch_scope(scope: &BuilderLaunchScope) -> Result<()> {
    if !scope.allowed_tools.is_empty() || !scope.disallowed_tools.is_empty() {
        return Err(WorkerError::InvalidArgument(format!(
            "agy harness cannot enforce custom tool allow/deny lists (allowed={:?}, disallowed={:?}); refusing launch",
            scope.allowed_tools, scope.disallowed_tools
        )));
    }
    Ok(())
}

struct AgyReaderCtx {
    project_id: ProjectId,
    worker_id: WorkerId,
    child: Arc<Mutex<Child>>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    stderr: Option<PersistentStderrHandle>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    aborted_flag: Arc<AtomicBool>,
    pending_turn_start: PendingTurnStart,
    bg_tasks: TrackedTasks,
    last_session_ids: Arc<RwLock<HashMap<ProjectId, (String, String)>>>,
    contract_path: PathBuf,
    recovery_path: PathBuf,
    admission: Arc<std::sync::RwLock<Option<WorkloadAdmissionHandle>>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
}

/// Per-turn mutable parser state for `agy --output-format stream-json`.
#[derive(Debug, Default)]
pub struct AgyStreamParserState {
    started_tool_steps: HashSet<u64>,
    turn_text_buf: String,
    emitted_assistant_for_turn: bool,
}

impl AgyStreamParserState {
    pub fn reset_turn(&mut self) {
        self.started_tool_steps.clear();
        self.turn_text_buf.clear();
        self.emitted_assistant_for_turn = false;
    }
}

fn spawn_agy_stdout_reader(
    ctx: AgyReaderCtx,
    stdout: tokio::process::ChildStdout,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        let mut parser_state = AgyStreamParserState::default();
        let mut stdout_read_err: Option<String> = None;
        let mut eof_after_line = false;

        loop {
            if eof_after_line {
                break;
            }
            let total_read = match read_line_bounded(&mut reader, &mut buf, MAX_JSONL_LINE_BYTES)
                .await
            {
                Ok(0) => {
                    if buf.is_empty() {
                        break;
                    }
                    eof_after_line = true;
                    buf.len()
                }
                Ok(n) => n,
                Err(e) => {
                    stdout_read_err = Some(e.to_string());
                    if buf.is_empty() {
                        break;
                    }
                    eof_after_line = true;
                    buf.len()
                }
            };
            let truncated = total_read > MAX_JSONL_LINE_BYTES;
            let raw_line = String::from_utf8_lossy(&buf).trim().to_string();
            buf.clear();
            if raw_line.is_empty() {
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }
            if truncated {
                warn!(
                    project = %ctx.project_id,
                    bytes = total_read,
                    cap = MAX_JSONL_LINE_BYTES,
                    "agy stdout line exceeded bounded JSONL cap; skipping oversized line"
                );
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(&raw_line) else {
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            };

            // Update conversation_id & model whenever agy announces them;
            // re-emit `ThreadStarted` when the real conversation UUID replaces our placeholder.
            let (mut thread_id, announced_new_thread) = {
                let mut st = ctx.state.write().await;
                let mut changed_thread: Option<(String, String, String)> = None;
                if let Some(cid) = extract_agy_conversation_id(&val) {
                    let changed = st.thread_id != cid;
                    st.thread_id = cid.to_string();
                    st.session_ref = cid.to_string();
                    let ws_path = st.workspace_path.clone();
                    ctx.last_session_ids
                        .write()
                        .await
                        .insert(ctx.project_id.clone(), (ws_path, cid.to_string()));
                    if changed {
                        changed_thread = Some((
                            st.thread_id.clone(),
                            st.session_ref.clone(),
                            st.model.clone(),
                        ));
                    }
                }
                if let Some(m) = val
                    .get("init")
                    .and_then(|i| i.get("model"))
                    .and_then(|v| v.as_str())
                    && !m.trim().is_empty()
                {
                    st.model = m.to_string();
                    if let Some((_, _, ref mut model_slot)) = changed_thread {
                        *model_slot = st.model.clone();
                    }
                }
                (st.thread_id.clone(), changed_thread)
            };
            if let Some((new_tid, new_ref, new_model)) = announced_new_thread {
                let req_model = ctx.state.read().await.requested_model.clone();
                let _ = ctx.events_tx.send(CanonicalThreadEvent::ThreadStarted {
                    project_id: ctx.project_id.clone(),
                    thread_id: new_tid,
                    worker_id: ctx.worker_id.clone(),
                    harness_kind: HarnessKind::Agy,
                    model: new_model,
                    requested_model: req_model,
                    session_ref: new_ref,
                });
            }

            // Record substantive raw JSONL events verbatim (compacting giant init tool lists > 4KB)
            if let Some((ev_type, summary)) = summarize_agy_raw_event(&val) {
                let raw_json = if ev_type == "init" && raw_line.len() > 4096 {
                    let init_obj = val.get("init");
                    json!({
                        "event": "init",
                        "conversation_id": val.get("conversation_id"),
                        "init": {
                            "cwd": init_obj.and_then(|i| i.get("cwd")),
                            "model": init_obj.and_then(|i| i.get("model")),
                            "permission_mode": init_obj.and_then(|i| i.get("permission_mode")),
                            "tools_count": init_obj
                                .and_then(|i| i.get("tools"))
                                .and_then(|t| t.as_array())
                                .map(Vec::len)
                                .unwrap_or(0),
                            "truncated_original_bytes": raw_line.len(),
                        }
                    })
                    .to_string()
                } else {
                    raw_line.clone()
                };
                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                    project_id: ctx.project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: ctx.worker_id.clone(),
                    harness_kind: HarnessKind::Agy,
                    event_type: ev_type,
                    summary,
                    raw_json,
                });
            }

            let parsed_events =
                parse_agy_stream_events(&ctx.project_id, &thread_id, &val, &mut parser_state);

            if !parsed_events.is_empty() {
                ctx.pending_turn_start.flush_if_pending(
                    &ctx.events_tx,
                    &ctx.project_id,
                    Some(&thread_id),
                );
            }

            for ev in parsed_events {
                match ev {
                    CanonicalThreadEvent::TokenUsageReported {
                        project_id,
                        thread_id: ev_tid,
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                        ..
                    } => {
                        let model = {
                            let mut st = ctx.state.write().await;
                            st.record_token_delta(input_tokens, output_tokens, cached_input_tokens);
                            st.model.clone()
                        };
                        let _ = ctx.events_tx.send(CanonicalThreadEvent::TokenUsageReported {
                            project_id,
                            thread_id: ev_tid,
                            worker_id: ctx.worker_id.clone(),
                            harness_kind: HarnessKind::Agy,
                            model,
                            input_tokens,
                            output_tokens,
                            cached_input_tokens,
                        });
                    }
                    ev => match &ev {
                        CanonicalThreadEvent::ToolStarted {
                        tool_name,
                        args_summary,
                        ..
                    } => {
                        let cleared = {
                            let mut st = ctx.state.write().await;
                            st.is_busy = true;
                            st.active_tool = Some(tool_name.clone());
                            st.tool_calls_since_start += 1;
                            st.push_note(format!(
                                "tool {tool_name}: {}",
                                truncate_line(args_summary, 140)
                            ));
                            if st.provider_backoff.take().is_some() {
                                Some(st.thread_id.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(tid) = cleared {
                            let _ = ctx.events_tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
                                project_id: ctx.project_id.clone(),
                                thread_id: tid,
                            });
                        }
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::ToolFinished {
                        tool_name,
                        is_error,
                        result_summary,
                        ..
                    } => {
                        let mut st = ctx.state.write().await;
                        st.active_tool = None;
                        let tag = if *is_error { "ERR" } else { "ok" };
                        st.push_note(format!(
                            "tool {tool_name} ({tag}): {}",
                            truncate_line(result_summary, 140)
                        ));
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::PlanUpdated { items, .. } => {
                        let mut st = ctx.state.write().await;
                        st.push_note(format!("plan updated ({} steps)", items.len()));
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::ReasoningUpdated { summary, .. } => {
                        let mut st = ctx.state.write().await;
                        st.last_reasoning_summary = Some(truncate_line(summary, 320));
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::AssistantMessage { text, .. } => {
                        let cleared = {
                            let mut st = ctx.state.write().await;
                            st.last_assistant_text = Some(text.clone());
                            st.push_note(format!("agy: {}", truncate_line(text, 160)));
                            if st.provider_backoff.take().is_some() {
                                Some(st.thread_id.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(tid) = cleared {
                            let _ = ctx.events_tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
                                project_id: ctx.project_id.clone(),
                                thread_id: tid,
                            });
                        }
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::Error { message, .. } => {
                        let (cur_model, spawn_stamp) = {
                            let mut st = ctx.state.write().await;
                            st.is_busy = false;
                            st.active_turn_id = None;
                            st.active_tool = None;
                            st.pending_steering = 0;
                            st.provider_backoff = None;
                            st.push_note(format!("agy error: {}", truncate_line(message, 160)));
                            (st.model.clone(), st.spawn_credential_stamp.clone())
                        };
                        let stderr_snap = ctx
                            .stderr
                            .as_ref()
                            .map(PersistentStderrHandle::snapshot_lossy)
                            .unwrap_or_default();
                        let signal = combine_diagnostic_signal_text(&[message, &stderr_snap]);
                        if !signal.is_empty() {
                            let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
                                "agy",
                                Some(&cur_model),
                                &signal,
                                Some(1),
                                Some(1),
                                spawn_stamp.as_deref(),
                            );
                        }
                        let _ = ctx.events_tx.send(ev);
                    }
                    CanonicalThreadEvent::AgentSettled {
                        aborted,
                        last_assistant_text,
                        ..
                    } => {
                        let explicitly_aborted = ctx.aborted_flag.swap(false, Ordering::SeqCst);
                        let admission_handle = ctx
                            .admission
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        let (
                            next_queued,
                            admitted_guard,
                            deferred_record,
                            remaining_count,
                            final_text,
                            was_aborted,
                        ) = {
                            let mut st = ctx.state.write().await;
                            if let Some(txt) = last_assistant_text
                                && !txt.trim().is_empty()
                            {
                                st.last_assistant_text = Some(txt.clone());
                            }
                            let was_aborted = *aborted || explicitly_aborted;
                            st.active_tool = None;
                            st.active_turn_id = None;
                            st.provider_backoff = None;
                            st.pending_steering = 0;
                            thread_id = st.thread_id.clone();

                            if !was_aborted && !st.queued_follow_ups.is_empty() {
                                // M2 / T14: Enforce the shared workload admission & self-update
                                // drain gate BEFORE launching any queued follow-up turn. If drain
                                // or Global Pause blocks admission, preserve all queued turns and
                                // emit a durable recovery record instead of launching or dropping!
                                let admission_res = match admission_handle.as_ref() {
                                    Some(h) => h.try_admit(
                                        AdmittedWorkloadCategory::QueuedFollowUp,
                                        true,
                                    ).map(Some),
                                    None => Ok(None),
                                };
                                match admission_res {
                                    Ok(guard) => {
                                        let next_msg = st
                                            .queued_follow_ups
                                            .pop_front()
                                            .expect("queued_follow_ups checked non-empty");
                                        let rem = st.queued_follow_ups.len();
                                        st.pending_follow_up = rem;
                                        st.is_busy = true;
                                        st.push_note(format!(
                                            "draining queued follow_up ({rem} left): {}",
                                            truncate_line(&next_msg, 120)
                                        ));
                                        (
                                            Some(next_msg),
                                            guard,
                                            None,
                                            rem,
                                            st.last_assistant_text.clone(),
                                            false,
                                        )
                                    }
                                    Err(err) => {
                                        let queued_messages: Vec<String> =
                                            st.queued_follow_ups.iter().cloned().collect();
                                        let rem = queued_messages.len();
                                        // Publish idle only after the queue is durable. If the
                                        // write fails, abort must retry before clearing this queue.
                                        st.is_busy = true;
                                        st.pending_follow_up = rem;
                                        st.push_note(format!(
                                            "deferred {rem} queued follow_up(s) due to admission gate: {err}"
                                        ));
                                        let record = DeferredFollowUpRecoveryRecord {
                                            project_id: ctx.project_id.to_string(),
                                            thread_id: thread_id.clone(),
                                            worker_id: ctx.worker_id.to_string(),
                                            harness_kind: HarnessKind::Agy.as_str().to_string(),
                                            reason: err.to_string(),
                                            queued_messages,
                                            deferred_at: Utc::now(),
                                        };
                                        (
                                            None,
                                            None,
                                            Some(record),
                                            rem,
                                            st.last_assistant_text.clone(),
                                            false,
                                        )
                                    }
                                }
                            } else {
                                st.is_busy = false;
                                st.pending_follow_up = st.queued_follow_ups.len();
                                st.push_note(if was_aborted {
                                    "agy settled (aborted)".to_string()
                                } else {
                                    "agy settled (idle)".to_string()
                                });
                                (
                                    None,
                                    None,
                                    None,
                                    st.queued_follow_ups.len(),
                                    st.last_assistant_text.clone(),
                                    was_aborted,
                                )
                            }
                        };

                        if let Some(next_msg) = next_queued {
                            let _ = ctx.events_tx.send(CanonicalThreadEvent::QueueUpdated {
                                project_id: ctx.project_id.clone(),
                                thread_id: thread_id.clone(),
                                steering_count: 0,
                                follow_up_count: remaining_count,
                            });
                            // Offload follow-up stdin write onto a tracked task so the stdout
                            // reader NEVER stalls on stdin backpressure (`wi-91` C-1).
                            ctx.pending_turn_start.arm(thread_id.clone());
                            let contract_path = ctx.contract_path.clone();
                            let state = Arc::clone(&ctx.state);
                            let raw_events_tx = ctx.raw_events_tx.clone();
                            let events_tx = ctx.events_tx.clone();
                            let project_id = ctx.project_id.clone();
                            let worker_id = ctx.worker_id.clone();
                            let stdin = ctx.stdin.clone();
                            let pending_turn_start = ctx.pending_turn_start.clone();
                            let tid_c = thread_id.clone();
                            ctx.bg_tasks.spawn(async move {
                                let _admitted_guard = admitted_guard;
                                let effective = format_turn_with_contract_delta(
                                    &contract_path,
                                    &state,
                                    &raw_events_tx,
                                    &project_id,
                                    &worker_id,
                                    &next_msg,
                                )
                                .await;
                                if let Err(err) =
                                    stdin.write_json_line(&agy_user_turn_json(&effective)).await
                                {
                                    if pending_turn_start.cancel() {
                                        state.write().await.is_busy = false;
                                    }
                                    let _ = events_tx.send(CanonicalThreadEvent::Error {
                                        project_id,
                                        thread_id: tid_c,
                                        message: format!(
                                            "failed to send queued follow_up to agy: {err}"
                                        ),
                                    });
                                } else {
                                    let cur_tid = state.read().await.thread_id.clone();
                                    pending_turn_start.flush_if_pending(
                                        &events_tx,
                                        &project_id,
                                        Some(&cur_tid),
                                    );
                                }
                            });
                        } else {
                            if let Some(record) = deferred_record {
                                let persist_err =
                                    persist_deferred_follow_up_recovery(&ctx.recovery_path, &record)
                                        .err()
                                        .map(|e| e.to_string());
                                ctx.state.write().await.is_busy = persist_err.is_some();
                                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                                    project_id: ctx.project_id.clone(),
                                    thread_id: thread_id.clone(),
                                    worker_id: ctx.worker_id.clone(),
                                    harness_kind: HarnessKind::Agy,
                                    event_type: "anvil_follow_up_deferred_drain".to_string(),
                                    summary: format!(
                                        "deferred {} queued follow_up(s) during admission drain/pause",
                                        record.queued_messages.len()
                                    ),
                                    raw_json: json!({
                                        "type": "anvil_follow_up_deferred_drain",
                                        "harness": "agy",
                                        "recovery_path": ctx.recovery_path.display().to_string(),
                                        "persist_error": persist_err,
                                        "record": record,
                                    })
                                    .to_string(),
                                });
                                let _ = ctx.events_tx.send(CanonicalThreadEvent::QueueUpdated {
                                    project_id: ctx.project_id.clone(),
                                    thread_id: thread_id.clone(),
                                    steering_count: 0,
                                    follow_up_count: remaining_count,
                                });
                            }
                            let _ = ctx.events_tx.send(CanonicalThreadEvent::AgentSettled {
                                project_id: ctx.project_id.clone(),
                                thread_id: thread_id.clone(),
                                aborted: was_aborted,
                                last_assistant_text: final_text,
                            });
                        }
                    }
                    _ => {
                        let _ = ctx.events_tx.send(ev);
                    }
                }
                }
            }
            if stdout_read_err.is_some() {
                break;
            }
        }

        // Subprocess EOF: mark idle so caller isn't left stuck busy
        let (was_busy, tid, last_text, model, spawn_stamp) = {
            let mut st = ctx.state.write().await;
            let b = st.is_busy;
            st.is_busy = false;
            st.active_tool = None;
            st.active_turn_id = None;
            st.provider_backoff = None;
            (
                b,
                st.thread_id.clone(),
                st.last_assistant_text.clone(),
                st.model.clone(),
                st.spawn_credential_stamp.clone(),
            )
        };
        let _ = ctx.pending_turn_start.cancel();
        if was_busy {
            if ctx.aborted_flag.load(Ordering::SeqCst) {
                let _ = ctx.events_tx.send(CanonicalThreadEvent::AgentSettled {
                    project_id: ctx.project_id,
                    thread_id: tid,
                    aborted: true,
                    last_assistant_text: last_text,
                });
            } else {
                let message = collect_persistent_eof_diagnostics(
                    "agy",
                    &model,
                    &ctx.child,
                    &ctx.pgid_guard,
                    ctx.stderr.as_ref(),
                    stdout_read_err.as_deref(),
                    spawn_stamp.as_deref(),
                )
                .await;
                let _ = ctx.events_tx.send(CanonicalThreadEvent::Error {
                    project_id: ctx.project_id,
                    thread_id: tid,
                    message,
                });
            }
        } else {
            reap_idle_eof_child(&ctx.child, &ctx.pgid_guard).await;
        }
    })
}

fn extract_agy_conversation_id(val: &Value) -> Option<&str> {
    val.get("conversation_id")
        .or_else(|| val.get("step_update").and_then(|s| s.get("conversation_id")))
        .or_else(|| val.get("result").and_then(|r| r.get("conversation_id")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Split an Antigravity CLI model string into `(exact_agy_model_slug, optional_cli_effort)`.
pub fn normalize_agy_model_and_effort(raw: &str) -> (String, Option<String>) {
    anvil_projects::normalize_agy_model_and_effort(raw)
}

/// Normalize an Antigravity CLI model string into an exact `agy models` slug (defaults to `gemini-4-neon-high`).
pub fn normalize_agy_model(raw: &str) -> String {
    normalize_agy_model_and_effort(raw).0
}

/// Normalize Antigravity CLI tool names to match Anvil's canonical tool naming (`edit`, `write`, `bash`, ...),
/// ensuring live 3D FS Tree file-edit detection fires seamlessly on `agy` file edits.
pub fn normalize_agy_tool_name(raw: &str) -> String {
    match raw.trim() {
        "run_command" => "bash".to_string(),
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => "edit".to_string(),
        "write_file" | "write_to_file" => "write".to_string(),
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" => "read".to_string(),
        "grep_search" | "grep" => "grep".to_string(),
        "find_by_name" | "list_dir" | "glob" => "find".to_string(),
        "search_web" => "web_search".to_string(),
        other => other.to_string(),
    }
}

fn compute_agy_inner_timeout_secs(timeout_secs: u64) -> u64 {
    if timeout_secs >= 15 {
        let grace_secs = (timeout_secs / 5).clamp(5, 35);
        timeout_secs.saturating_sub(grace_secs).max(10)
    } else {
        timeout_secs.saturating_sub(1).max(1)
    }
}

fn format_ephemeral_budget_prompt(
    raw_prompt: &str,
    budget_secs: u64,
    include_dev_server_cleanup: bool,
) -> String {
    let budget_label = if budget_secs >= 60 {
        format!("~{} minutes ({budget_secs}s)", budget_secs / 60)
    } else {
        format!("{budget_secs}s")
    };
    let cleanup_bullet = if include_dev_server_cleanup {
        "\n- If you start any temporary local dev server during testing, stop it before your final response."
    } else {
        ""
    };
    format!(
        "## Execution Time Budget & Cleanup\n\
         - Hard time budget: {budget_label}. Pace yourself (aim for <= 16-20 focused tool calls), wrap up early, and ALWAYS emit your final structured report BEFORE hitting the timeout.{cleanup_bullet}\n\n\
         {raw_prompt}"
    )
}

/// Parse an Antigravity CLI `usage` object into `(total_input_tokens, output_tokens, cached_input_tokens)`.
///
/// NOTE: `agy` CLI reports `input_tokens` as **uncached** input tokens and `cache_read_tokens`
/// separately (matching Anthropic/Pi semantics; e.g., `input_tokens=383_516`,
/// `cache_read_tokens=9_527_122`). If a future CLI version reports inclusive `input_tokens`
/// (indicated by `total_tokens` matching `input_tokens + output_tokens`), we avoid double-counting.
pub fn parse_agy_usage_object(u: &Value) -> Option<(u64, u64, u64)> {
    let input = u
        .get("input_tokens")
        .or_else(|| u.get("prompt_tokens"))
        .or_else(|| u.get("inputTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_create = u
        .get("cache_creation_input_tokens")
        .or_else(|| u.get("cacheWriteInputTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached = u
        .get("cached_input_tokens")
        .or_else(|| u.get("cache_read_input_tokens"))
        .or_else(|| u.get("cache_read_tokens"))
        .or_else(|| u.get("cachedInputTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = u
        .get("output_tokens")
        .or_else(|| u.get("completion_tokens"))
        .or_else(|| u.get("outputTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_reported = u
        .get("total_tokens")
        .or_else(|| u.get("totalTokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    // If `cached > input`, `input` definitely excludes cached tokens. Otherwise check whether
    // `total_tokens` already equals `input + output` (inclusive) vs `input + cached + output` (exclusive).
    let input_already_includes_cached = cached > 0
        && input >= cached
        && total_reported > 0
        && total_reported <= input.saturating_add(output).saturating_add(cache_create).saturating_add(64);
    let total_input = if input_already_includes_cached {
        input.saturating_add(cache_create)
    } else {
        input.saturating_add(cache_create).saturating_add(cached)
    };
    let clamped_cached = cached.min(total_input);
    if total_input == 0 && output == 0 && clamped_cached == 0 {
        return None;
    }
    Some((total_input, output, clamped_cached))
}

/// Extract `(total_input_tokens, output_tokens, cached_input_tokens)` from an Antigravity CLI
/// `stream-json` `"result"` event if it includes a `usage` object.
pub fn extract_agy_result_usage(val: &Value) -> Option<(u64, u64, u64)> {
    if val.get("event").and_then(|v| v.as_str()) != Some("result") {
        return None;
    }
    let res = val.get("result").unwrap_or(val);
    let u = res.get("usage").or_else(|| val.get("usage"))?;
    parse_agy_usage_object(u)
}

/// Pure parser mapping one Antigravity CLI `stream-json` stdout object into zero or more [`CanonicalThreadEvent`]s.
pub fn parse_agy_stream_events(
    project_id: &ProjectId,
    thread_id: &str,
    val: &Value,
    parser_state: &mut AgyStreamParserState,
) -> Vec<CanonicalThreadEvent> {
    let mut out = Vec::new();
    let Some(ev_name) = val.get("event").and_then(|v| v.as_str()) else {
        return out;
    };

    match ev_name {
        "step_update" => {
            let Some(step) = val.get("step_update") else {
                return out;
            };
            let step_type = step.get("step_type").and_then(|v| v.as_str()).unwrap_or("");
            let state = step.get("state").and_then(|v| v.as_str()).unwrap_or("");
            let step_index = step.get("step_index").and_then(|v| v.as_u64()).unwrap_or(0);

            match step_type {
                "tool" => {
                    let tool_info = step.get("tool_info");
                    let raw_name = step
                        .get("tool_name")
                        .or_else(|| tool_info.and_then(|ti| ti.get("name")))
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let norm_name = normalize_agy_tool_name(raw_name);
                    let call_id = format!("agy-step-{step_index}");
                    let params = tool_info.and_then(|ti| ti.get("parameters"));

                    let emit_start = |out: &mut Vec<CanonicalThreadEvent>| {
                        if raw_name == "update_steps" {
                            let items = extract_agy_step_items(params);
                            if !items.is_empty() {
                                out.push(CanonicalThreadEvent::PlanUpdated {
                                    project_id: project_id.clone(),
                                    thread_id: thread_id.to_string(),
                                    items,
                                });
                            }
                        }
                        out.push(CanonicalThreadEvent::ToolStarted {
                            project_id: project_id.clone(),
                            thread_id: thread_id.to_string(),
                            tool_call_id: call_id.clone(),
                            tool_name: norm_name.clone(),
                            args_summary: summarize_agy_tool_params(raw_name, params),
                        });
                    };

                    if state == "ACTIVE" {
                        if parser_state.started_tool_steps.insert(step_index) {
                            emit_start(&mut out);
                        }
                    } else if state == "DONE" {
                        if !parser_state.started_tool_steps.remove(&step_index) {
                            // Fast tool completed without a prior ACTIVE event: emit start first for symmetry.
                            emit_start(&mut out);
                        }
                        let err_obj = tool_info.and_then(|ti| ti.get("error"));
                        let is_error = err_obj.is_some_and(|e| !e.is_null());
                        let result_summary = if is_error {
                            let err_msg = err_obj
                                .and_then(|e| e.get("message").or_else(|| e.get("type")))
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool error");
                            truncate_line(err_msg, 160)
                        } else {
                            let output = tool_info
                                .and_then(|ti| ti.get("output"))
                                .and_then(|v| v.as_str())
                                .map(|s| truncate_line(s, 160))
                                .unwrap_or_default();
                            if output.is_empty() {
                                "ok".to_string()
                            } else {
                                output
                            }
                        };
                        out.push(CanonicalThreadEvent::ToolFinished {
                            project_id: project_id.clone(),
                            thread_id: thread_id.to_string(),
                            tool_call_id: call_id,
                            tool_name: norm_name,
                            is_error,
                            result_summary,
                        });
                    }
                }
                "thinking" | "reasoning" | "thought" => {
                    if let Some(txt) = step
                        .get("text")
                        .or_else(|| step.get("text_delta"))
                        .or_else(|| step.get("summary"))
                        .and_then(|v| v.as_str())
                    {
                        let clean = txt.trim();
                        if !clean.is_empty() {
                            out.push(CanonicalThreadEvent::ReasoningUpdated {
                                project_id: project_id.clone(),
                                thread_id: thread_id.to_string(),
                                summary: truncate_line(clean, 320),
                                is_final: state == "DONE",
                            });
                        }
                    }
                }
                "agent_response" => {
                    if let Some(delta) = step.get("text_delta").and_then(|v| v.as_str()) {
                        parser_state.turn_text_buf.push_str(delta);
                    }
                    if state == "DONE" {
                        let text = parser_state.turn_text_buf.trim().to_string();
                        parser_state.turn_text_buf.clear();
                        if !text.is_empty() {
                            parser_state.emitted_assistant_for_turn = true;
                            out.push(CanonicalThreadEvent::AssistantMessage {
                                project_id: project_id.clone(),
                                thread_id: thread_id.to_string(),
                                text,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        "result" => {
            let res = val.get("result").unwrap_or(val);
            let status = res.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let response_text = res
                .get("response")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let buffered = parser_state.turn_text_buf.trim().to_string();
                    (!buffered.is_empty()).then_some(buffered)
                });
            let error_text = res
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if status == "ERROR" || error_text.is_some() {
                out.push(CanonicalThreadEvent::Error {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    message: error_text.unwrap_or_else(|| format!("agy result error ({status})")),
                });
                parser_state.reset_turn();
                return out;
            }

            if !parser_state.emitted_assistant_for_turn
                && let Some(ref txt) = response_text
            {
                out.push(CanonicalThreadEvent::AssistantMessage {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    text: txt.clone(),
                });
            }

            if let Some((input_tokens, output_tokens, cached_input_tokens)) =
                extract_agy_result_usage(val)
            {
                out.push(CanonicalThreadEvent::TokenUsageReported {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    worker_id: WorkerId::local(),
                    harness_kind: HarnessKind::Agy,
                    model: String::new(),
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                });
            }

            let aborted = matches!(status, "CANCELED" | "INTERRUPTED");
            out.push(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                aborted,
                last_assistant_text: response_text,
            });
            parser_state.reset_turn();
        }
        _ => {}
    }

    out
}

/// Classify substantive Antigravity CLI `stream-json` events for durable verbatim persistence.
pub fn summarize_agy_raw_event(val: &Value) -> Option<(String, String)> {
    let ev_name = val.get("event").and_then(|v| v.as_str())?;
    match ev_name {
        "init" => {
            let cid = val
                .get("conversation_id")
                .and_then(|v| v.as_str())
                .unwrap_or("init");
            Some(("init".to_string(), format!("conversation {cid} initialized")))
        }
        "step_update" => {
            let step = val.get("step_update")?;
            let step_type = step.get("step_type").and_then(|v| v.as_str()).unwrap_or("");
            let state = step.get("state").and_then(|v| v.as_str()).unwrap_or("");
            match step_type {
                "tool" => {
                    let tool_info = step.get("tool_info");
                    let raw_name = step
                        .get("tool_name")
                        .or_else(|| tool_info.and_then(|ti| ti.get("name")))
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let params = summarize_agy_tool_params(
                        raw_name,
                        tool_info.and_then(|ti| ti.get("parameters")),
                    );
                    let suffix = state.to_ascii_lowercase();
                    let summary = if params.is_empty() {
                        raw_name.to_string()
                    } else {
                        format!("{raw_name}({params})")
                    };
                    Some((format!("step.tool.{suffix}"), truncate_line(&summary, 180)))
                }
                "agent_response" if state == "DONE" => {
                    let txt = step
                        .get("text_delta")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?;
                    Some(("step.agent_response".to_string(), truncate_line(txt, 150)))
                }
                _ => None,
            }
        }
        "result" => {
            let res = val.get("result").unwrap_or(val);
            let status = res
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("done")
                .to_ascii_lowercase();
            let detail = res
                .get("error")
                .or_else(|| res.get("response"))
                .and_then(|v| v.as_str())
                .map(|s| truncate_line(s, 140))
                .unwrap_or_default();
            Some((
                format!("result.{status}"),
                if detail.is_empty() { status } else { detail },
            ))
        }
        _ => None,
    }
}

fn summarize_agy_tool_params(raw_name: &str, params: Option<&Value>) -> String {
    let Some(p) = params else {
        return String::new();
    };
    match raw_name {
        "run_command" => p
            .get("CommandLine")
            .or_else(|| p.get("command"))
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "edit_file"
        | "write_file"
        | "write_to_file"
        | "read_file"
        | "view_file"
        | "replace_file_content"
        | "multi_replace_file_content" => p
            .get("Path")
            .or_else(|| p.get("TargetFile"))
            .or_else(|| p.get("AbsolutePath"))
            .or_else(|| p.get("path"))
            .or_else(|| p.get("file_path"))
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "grep_search" | "grep" | "find_by_name" => p
            .get("Query")
            .or_else(|| p.get("Pattern"))
            .or_else(|| p.get("pattern"))
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "update_steps" => {
            let n = p
                .get("steps")
                .and_then(|v| v.as_array())
                .map(Vec::len)
                .unwrap_or(0);
            format!("{n} step(s)")
        }
        _ => truncate_line(&p.to_string(), 100),
    }
}

fn extract_agy_step_items(params: Option<&Value>) -> Vec<String> {
    let Some(steps) = params.and_then(|p| p.get("steps")).and_then(|s| s.as_array()) else {
        return Vec::new();
    };
    steps
        .iter()
        .filter_map(|item| {
            let title = item
                .get("title")
                .or_else(|| item.get("content"))
                .and_then(|v| v.as_str())?
                .trim();
            if title.is_empty() {
                return None;
            }
            let status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending");
            Some(format!("[{status}] {title}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_consult_streams_on_stdin_without_a_print_argument() {
        let cmd = side_consult_command(Path::new("agy"), "custom-model");
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(
            args,
            [
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--mode",
                "plan",
                "--print-timeout",
                "50s",
                "--disable-slash-commands",
                "--model",
                "custom-model",
            ]
        );
    }

    #[test]
    fn side_consult_keeps_model_and_effort_separate_from_stream_flags() {
        let cmd = side_consult_command(Path::new("agy"), "neon-low");
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(&args[..SIDE_CONSULT_FLAGS.len()], SIDE_CONSULT_FLAGS);
        assert_eq!(
            &args[SIDE_CONSULT_FLAGS.len()..],
            ["--model", "gemini-4-neon-low", "--effort", "low"]
        );
    }

    #[test]
    fn parse_agy_usage_object_adds_separate_cache_read_tokens_without_double_counting() {
        // Exact real production shape from `agy` CLI (`input_tokens` = uncached, `cache_read_tokens` = separate):
        let separate = serde_json::json!({
            "input_tokens": 383516,
            "output_tokens": 71487,
            "cache_read_tokens": 9527122,
            "total_tokens": 9982125
        });
        let (total_in, out_tok, cached) =
            parse_agy_usage_object(&separate).expect("must parse agy separate usage");
        assert_eq!(total_in, 383_516 + 9_527_122);
        assert_eq!(out_tok, 71_487);
        assert_eq!(cached, 9_527_122);
        assert!(cached <= total_in, "cached must never exceed total_input (no >100% cache!)");

        // Future/inclusive shape where `input_tokens` already includes `cache_read_tokens`:
        let inclusive = serde_json::json!({
            "input_tokens": 100000,
            "output_tokens": 500,
            "cache_read_tokens": 80000,
            "total_tokens": 100500
        });
        let (total_in2, out_tok2, cached2) =
            parse_agy_usage_object(&inclusive).expect("must parse inclusive usage");
        assert_eq!(total_in2, 100_000);
        assert_eq!(out_tok2, 500);
        assert_eq!(cached2, 80_000);

        // Zero-cache shape:
        let no_cache = serde_json::json!({
            "input_tokens": 18365,
            "output_tokens": 198,
            "cache_read_tokens": 0,
            "total_tokens": 18563
        });
        assert_eq!(parse_agy_usage_object(&no_cache), Some((18_365, 198, 0)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi68_t14_agy_queued_follow_up_cannot_start_during_drain_and_persists_recovery_record()
    {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi68-t14-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("ws");
        let contracts = tmp.join("contracts");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&contracts).unwrap();

        let turns_log = tmp.join("received_turns.log");
        let release_turn1 = tmp.join("release_turn1");
        let mock_bin = tmp.join("mock-agy.sh");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             turn=0\n\
             while IFS= read -r line; do\n\
               turn=$((turn + 1))\n\
               printf '%s\\n' \"$line\" >> {log_path:?}\n\
               if [ \"$turn\" -eq 1 ]; then\n\
                 printf '{{\"event\":\"init\",\"conversation_id\":\"conv-t14\",\"init\":{{\"model\":\"gemini-4-neon-high\"}}}}\\n'\n\
                 while [ ! -f {rel_path:?} ]; do sleep 0.02; done\n\
                 printf '{{\"event\":\"result\",\"conversation_id\":\"conv-t14\",\"result\":\"turn 1 done\",\"is_error\":false}}\\n'\n\
               else\n\
                 printf '{{\"event\":\"result\",\"conversation_id\":\"conv-t14\",\"result\":\"turn 2 ran unexpectedly\",\"is_error\":false}}\\n'\n\
               fi\n\
             done\n",
            log_path = turns_log.to_string_lossy(),
            rel_path = release_turn1.to_string_lossy(),
        );
        std::fs::write(&mock_bin, script).unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();

        let reg = crate::registry::WorkerRegistry::new(tmp.join("scratch"));
        let adapter = Arc::new(AgyLocalAdapter::new(contracts).with_agy_binary(mock_bin));
        reg.register(adapter.clone()).await;

        let mut canonical_rx = adapter.subscribe();
        let mut raw_rx = adapter.subscribe_raw();

        let pid = ProjectId::new("t14-proj");
        let binding = WorkspaceBinding::local(ws.to_string_lossy().to_string());
        let _tracked = reg
            .ensure_managed_thread(&pid, &binding, HarnessKind::Agy, "gemini-4-neon-high")
            .await
            .expect("start mock agy thread");

        // 1. Start turn 1 and queue a follow-up turn BEFORE self-update drain starts.
        assert_eq!(
            reg.dispatch(&pid, &WorkerId::local(), HarnessKind::Agy, DispatchMode::Prompt, "first turn")
                .await
                .unwrap(),
            "started"
        );
        assert_eq!(
            reg.dispatch(
                &pid,
                &WorkerId::local(),
                HarnessKind::Agy,
                DispatchMode::FollowUp,
                "queued follow-up turn during drain",
            )
            .await
            .unwrap(),
            "queued_follow_up"
        );
        let snap_before = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
        assert!(snap_before.is_busy);
        assert_eq!(snap_before.pending_follow_up, 1);

        // 2. Arm self-update drain gate; direct Steer on Agy must also be refused during drain.
        let drain_guard = reg.enter_draining_for_update();
        assert!(
            reg.dispatch(&pid, &WorkerId::local(), HarnessKind::Agy, DispatchMode::Steer, "steer")
                .await
                .is_err(),
            "T14: Agy Steer must not queue/launch a turn during drain"
        );

        // 3. Let turn 1 complete while drain is active.
        std::fs::write(&release_turn1, "go").unwrap();

        // Wait for AgentSettled { aborted: false } while drain is still active.
        let mut saw_settled = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), canonical_rx.recv()).await {
                Ok(Ok(CanonicalThreadEvent::AgentSettled {
                    project_id,
                    aborted: false,
                    ..
                })) if project_id == pid => {
                    saw_settled = true;
                    break;
                }
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => break,
            }
        }
        assert!(saw_settled, "T14: turn 1 must settle cleanly during drain");

        // Brief pause to confirm no queued follow-up is sent to stdin behind the scenes.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let logged_lines: Vec<String> = std::fs::read_to_string(&turns_log)
            .unwrap_or_default()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            logged_lines.len(),
            1,
            "T14: queued follow-up MUST NOT be sent to agy stdin during drain; log={logged_lines:?}"
        );

        // Thread settled to idle while preserving pending_follow_up count (never dropped silently).
        let snap_after = adapter.thread_snapshot(&pid).await.unwrap().unwrap();
        assert!(!snap_after.is_busy, "T14: builder must settle to idle during drain");
        assert_eq!(
            snap_after.pending_follow_up, 1,
            "T14: queued follow-up must not vanish from pending queue"
        );

        // Durable recovery record MUST exist on disk with exact queued message and drain reason!
        let rec = adapter
            .read_deferred_follow_up_recovery(&pid)
            .expect("T14: deferred follow-up recovery record must be persisted on disk");
        assert_eq!(rec.project_id, "t14-proj");
        assert_eq!(rec.harness_kind, "agy");
        assert_eq!(
            rec.queued_messages,
            vec!["queued follow-up turn during drain".to_string()]
        );
        assert!(rec.reason.contains("draining"));

        // Raw harness event stream also recorded `anvil_follow_up_deferred_drain`.
        let mut saw_raw_deferred = false;
        while let Ok(ev) = raw_rx.try_recv() {
            if ev.event_type == "anvil_follow_up_deferred_drain" {
                saw_raw_deferred = true;
                break;
            }
        }
        assert!(
            saw_raw_deferred,
            "T14: raw harness event stream must record anvil_follow_up_deferred_drain"
        );

        drop(drain_guard);
        adapter.shutdown_project(&pid).await.unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
