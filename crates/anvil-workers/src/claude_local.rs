use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anvil_projects::{
    ContextPolicy, EffectiveLaunchPermissions, HarnessKind, ProjectId, ThreadStatus,
    TrackedThread, WorkerId, WorkspaceBinding,
};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::warn;

use crate::claude_sessions::{default_claude_projects_root, discover_claude_external_sessions};
use crate::error::{Result, WorkerError};
use crate::pi_sessions::truncate_line;
use crate::ports::WorkerHarnessAdapter;
use crate::registry::{
    AdmittedWorkloadCategory, DeferredFollowUpRecoveryRecord, WorkloadAdmissionHandle,
    persist_deferred_follow_up_recovery,
};
use crate::runtime::{
    AbortOnDrop, DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT, HarnessCapabilities,
    MAX_JSONL_LINE_BYTES, ManagedRuntimeState, PendingTurnStart, PersistentStderrHandle,
    PersistentStdinWriter, TrackedTasks, collect_persistent_eof_diagnostics,
    combine_diagnostic_signal_text, read_line_bounded, reap_idle_eof_child,
    reap_managed_process_group, run_ephemeral_streaming_process, spawn_persistent_stderr_reader,
};
use crate::skills::{BuilderLaunchScope, apply_launch_scope_extra_env};
use crate::types::{
    BuilderQuestionItem, BuilderQuestionOption, BuilderUserInputResolution, CanonicalThreadEvent,
    DispatchMode, ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot, WorkspaceCheckResult,
    WorkspaceEvidence,
};
use crate::workspace::{
    init_local_git_workspace, inspect_local_workspace_diff, resolve_cli_binary,
    verify_local_workspace,
};

pub const DEFAULT_CLAUDE_MODEL: &str = anvil_projects::DEFAULT_CLAUDE_MODEL;
const DEFAULT_CLAUDE_PERMISSION_MODE: &str = "auto";
/// Non-plan permission mode for headless read-only runs (Human Trier QA, ephemeral specialists,
/// side consultations, and read-only builder leases): executes `--allowedTools` without prompting
/// or entering plan mode and auto-denies every other or `--disallowedTools` tool.
const CLAUDE_READ_ONLY_PERMISSION_MODE: &str = "dontAsk";
/// File-mutation tools ALWAYS denied on read-only Human Trier, specialist, and side-consult runs.
const CLAUDE_READ_ONLY_DISALLOWED_EDIT_TOOLS: &[&str] =
    &["Edit", "Write", "MultiEdit", "NotebookEdit"];

#[derive(Debug, Clone)]
struct PendingClaudeQuestion {
    control_request_id: String,
    original_input: Value,
    question_texts_by_id: HashMap<String, String>,
}

struct ManagedClaudeProcess {
    child: Arc<Mutex<Child>>,
    pgid: Option<u32>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    pending_user_input: Arc<Mutex<HashMap<String, PendingClaudeQuestion>>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    launch_scope: BuilderLaunchScope,
    aborted_flag: Arc<AtomicBool>,
    pending_turn_start: PendingTurnStart,
    bg_tasks: TrackedTasks,
    reader_task: tokio::task::JoinHandle<()>,
    stderr_task: Option<AbortOnDrop<()>>,
    req_seq: Arc<AtomicU64>,
}

impl ManagedClaudeProcess {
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

impl Drop for ManagedClaudeProcess {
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

fn claude_user_turn_json(content: &str) -> Value {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        }
    })
}

/// Real local Claude Code (`claude -p --input-format stream-json --output-format stream-json --verbose`)
/// builder harness adapter for `worker_id = "local"`.
///
/// Mirrors `PiLocalAdapter` and `CodexLocalAdapter` behind [`WorkerHarnessAdapter`]:
/// - Defaults to `claude-opus-5-6` (ideal for UI visual design, frontend polish, and video editing).
/// - Injects `stack-contract.md` via `--append-system-prompt` on startup and KV-cache-friendly
///   turn-prefix contract deltas whenever the Outside Stack changes mid-session (zero extra tools).
/// - Streams live tool calls (`Edit`, `Write`, `Bash`, `TodoWrite`, MCP tools) into canonical
///   `ToolStarted`/`ToolFinished`/`PlanUpdated`/`AssistantMessage`/`AgentSettled` events plus
///   100% verbatim `RawHarnessEmit` records.
/// - Emulates follow-up queuing inside Layer 2 (`ManagedRuntimeState::queued_follow_ups`), draining
///   queued follow-ups automatically on `result` before emitting `AgentSettled`.
/// - Uses ephemeral read-only `claude -p --permission-mode dontAsk --tools Read,Grep,Glob` for
///   side consultations without disturbing the running managed thread.
pub struct ClaudeLocalAdapter {
    worker_id: WorkerId,
    claude_binary: PathBuf,
    permission_mode: String,
    managed_contracts_root: PathBuf,
    external_projects_root: Option<PathBuf>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    processes: Arc<RwLock<HashMap<ProjectId, Arc<ManagedClaudeProcess>>>>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    last_session_ids: Arc<RwLock<HashMap<ProjectId, (String, String)>>>,
    admission: Arc<std::sync::RwLock<Option<WorkloadAdmissionHandle>>>,
    ephemeral_min_timeout_secs: u64,
    stdin_write_timeout: Duration,
}

impl ClaudeLocalAdapter {
    pub fn new(managed_contracts_root: PathBuf) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        let permission_mode = std::env::var("ANVIL_CLAUDE_PERMISSION_MODE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_CLAUDE_PERMISSION_MODE.to_string());
        Self {
            worker_id: WorkerId::local(),
            claude_binary: resolve_cli_binary("ANVIL_CLAUDE_BIN", "claude"),
            permission_mode,
            managed_contracts_root,
            external_projects_root: default_claude_projects_root(),
            events_tx,
            raw_events_tx,
            processes: Arc::default(),
            launch_scopes: RwLock::new(HashMap::new()),
            last_session_ids: Arc::new(RwLock::new(HashMap::new())),
            admission: Arc::new(std::sync::RwLock::new(None)),
            ephemeral_min_timeout_secs: 30,
            stdin_write_timeout: DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT,
        }
    }

    pub fn deferred_follow_up_recovery_path(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_contracts_root
            .join(project_id.as_str())
            .join("deferred-follow-ups.json")
    }

    pub fn with_claude_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.claude_binary = path.into();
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

    pub fn with_permission_mode(mut self, mode: impl Into<String>) -> Self {
        self.permission_mode = mode.into();
        self
    }

    pub fn with_external_projects_root(mut self, path: PathBuf) -> Self {
        self.external_projects_root = Some(path);
        self
    }

    pub fn claude_binary(&self) -> &Path {
        &self.claude_binary
    }

    fn project_contract_path(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_contracts_root
            .join(project_id.as_str())
            .join("stack-contract.md")
    }

    async fn read_contract_if_present(&self, project_id: &ProjectId) -> Option<String> {
        read_contract_file(&self.project_contract_path(project_id)).await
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
impl WorkerHarnessAdapter for ClaudeLocalAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Claude
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Claude,
            transport: "claude-stream-json".to_string(),
            contract_injection: "append_system_prompt_and_turn_delta".to_string(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: true,
            side_thread_strategy:
                "claude -p --output-format stream-json --permission-mode dontAsk --tools Read,Grep,Glob --no-session-persistence"
                    .to_string(),
            default_model: DEFAULT_CLAUDE_MODEL.to_string(),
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
        validate_claude_launch_scope(&scope)?;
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
        let args = build_claude_side_consult_args(model);
        let mut cmd = Command::new(&self.claude_binary);
        // Pipe the prompt via stdin rather than passing a positional arg after variadic
        // `--disallowedTools` / `--allowedTools` (which otherwise swallows the prompt).
        cmd.args(&args)
            .current_dir(&ws_path)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!("failed to spawn claude side consultation: {e}"))
        })?;
        let mut acc = ClaudeStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(question.as_bytes().to_vec()),
            Duration::from_secs(60),
            |line| acc.push_line(line),
        )
        .await?;

        let normalized_model = normalize_claude_model(model);
        let outcome = acc.finish();
        if outcome.result_is_error {
            let subtype = outcome.result_subtype.as_deref().unwrap_or("error");
            let detail = outcome
                .result_error_text
                .as_deref()
                .unwrap_or("claude returned an error result");
            let signal = combine_diagnostic_signal_text(&[detail, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "claude",
                Some(&normalized_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "claude side consultation failed ({subtype}): {}",
                truncate_line(detail, 240)
            )));
        }
        if summary.timed_out {
            return Err(WorkerError::Process(
                "claude read-only side consultation timed out after 60s".into(),
            ));
        }
        if outcome.saw_result {
            summary.check_result_exit("claude", outcome.final_answer())?;
            if let Some(answer) = outcome.final_answer() {
                return Ok(answer.to_string());
            }
        }
        if !outcome.saw_result
            || summary.exit_status.is_some_and(|s| !s.success())
            || !summary.stderr.trim().is_empty()
            || summary.stdin_write_err.is_some()
            || summary.stdout_read_err.is_some()
        {
            let detail = summary.failure_detail(
                outcome.last_any_assistant_text.as_deref(),
                "a final result event",
            );
            let signal_text = combine_diagnostic_signal_text(&[
                &summary.stderr,
                &summary.diag_stdout_excerpt,
                &detail,
            ]);
            if !signal_text.is_empty() {
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "claude",
                    Some(&normalized_model),
                    &signal_text,
                    Some(1),
                    Some(1),
                );
            }
            return Err(WorkerError::Process(format!(
                "claude side consultation failed: {detail}"
            )));
        }
        Err(WorkerError::Process(
            "claude side consultation completed with no final assistant text".to_string(),
        ))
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
        let (claude_base_model, claude_effort) = normalize_claude_model_and_effort(&spec.model);
        let browseros_mcp = if spec.allow_browseros {
            crate::browseros::detect_local_browseros_neo()
        } else {
            None
        };
        let args = build_claude_ephemeral_specialist_args(spec, browseros_mcp.as_ref());
        let mut cmd = Command::new(&self.claude_binary);
        cmd.args(&args);
        // Pipe prompt via stdin rather than passing it as a positional arg after variadic
        // `--disallowedTools` (which otherwise swallows the prompt and exits with code 1) and run
        // inside an isolated process group (`process_group(0)`) so temporary dev servers or MCP
        // bridges are always cleaned up on completion/timeout.
        cmd.current_dir(&ws_path)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let timeout_secs = spec
            .timeout_secs
            .clamp(self.ephemeral_min_timeout_secs, 900);
        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn claude ephemeral specialist ({}): {e}",
                self.claude_binary.display()
            ))
        })?;

        // Parse the entire stream incrementally without any byte cap so long multi-turn runs
        // (with large file `Read` tool_results exceeding 512 KB) NEVER drop the final `assistant`
        // or `result` frame and regress to stale mid-turn pre-tool narration.
        let mut acc = ClaudeStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(spec.prompt.as_bytes().to_vec()),
            Duration::from_secs(timeout_secs),
            |line| acc.push_line(line),
        )
        .await?;

        let outcome = acc.finish();
        let resolved_model = match claude_effort {
            Some(ref e) => format!("{claude_base_model}:{e}"),
            None => claude_base_model,
        };
        if outcome.result_is_error {
            let subtype = outcome.result_subtype.as_deref().unwrap_or("error");
            let err_detail = outcome
                .result_error_text
                .unwrap_or_else(|| format!("claude returned {subtype}"));
            let signal = combine_diagnostic_signal_text(&[&err_detail, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "claude",
                Some(&resolved_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "claude ephemeral specialist failed ({subtype}): {}",
                err_detail
            )));
        }
        if summary.timed_out && !outcome.saw_result {
            let last_hint = summary.failure_detail(
                outcome.last_any_assistant_text.as_deref(),
                "a final response",
            );
            return Err(WorkerError::Process(format!(
                "claude ephemeral specialist timed out after {timeout_secs}s before emitting a final result\n{last_hint}"
            )));
        }
        if outcome.saw_result {
            summary.check_result_exit("claude", outcome.final_answer())?;
            if let Some(answer) = outcome.final_answer() {
                return Ok(crate::types::EphemeralHarnessRunOutput {
                    final_text: answer.to_string(),
                    resolved_model: Some(resolved_model),
                    input_tokens: outcome.input_tokens,
                    output_tokens: outcome.output_tokens,
                    cached_input_tokens: outcome.cached_input_tokens,
                });
            }
            let last_hint = outcome
                .last_any_assistant_text
                .as_deref()
                .map(|t| format!(" (last pre-tool narration: {})", t))
                .unwrap_or_default();
            let stderr_hint = if !summary.stderr.trim().is_empty() {
                format!(" (stderr: {})", summary.stderr)
            } else {
                String::new()
            };
            return Err(WorkerError::Process(format!(
                "claude ephemeral specialist completed without a final assistant answer (empty result and no final non-tool assistant message){last_hint}{stderr_hint}"
            )));
        }

        let detail = summary.failure_detail(
            outcome.last_any_assistant_text.as_deref(),
            "a final result event",
        );
        if !summary.stderr.trim().is_empty()
            || summary.exit_status.is_some_and(|s| !s.success())
            || !summary.diag_stdout_excerpt.trim().is_empty()
        {
            let signal_text = combine_diagnostic_signal_text(&[
                &summary.stderr,
                &summary.diag_stdout_excerpt,
                &detail,
            ]);
            if !signal_text.is_empty() {
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "claude",
                    Some(&resolved_model),
                    &signal_text,
                    Some(1),
                    Some(1),
                );
            }
        }
        Err(WorkerError::Process(format!(
            "claude ephemeral specialist incomplete: {detail}"
        )))
    }

    async fn discover_external_sessions(
        &self,
        _project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let Some(root) = self.external_projects_root.clone() else {
            return Ok(Vec::new());
        };
        let worker_id = self.worker_id.clone();
        let path = binding.path.clone();
        tokio::task::spawn_blocking(move || {
            discover_claude_external_sessions(&root, &worker_id, &path, max_sessions)
        })
        .await
        .map_err(|e| WorkerError::Process(format!("claude external discovery join error: {e}")))?
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread> {
        let (claude_base_model, claude_effort) = normalize_claude_model_and_effort(model);
        let claude_model = normalize_claude_model(model);

        let desired_scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        validate_claude_launch_scope(&desired_scope)?;

        let mut allow_session_resume = true;
        let existing = self.processes.read().await.get(project_id).cloned();
        if let Some(existing) = existing {
            let (same_ws, model_compatible, is_busy, current_model, current_requested) = {
                let st = existing.state.read().await;
                let same_ws = st.workspace_path == binding.path;
                let existing_req = st
                    .requested_model
                    .as_deref()
                    .map(normalize_claude_model)
                    .unwrap_or_else(|| normalize_claude_model(&st.model));
                let model_compatible = existing_req == claude_model;
                (
                    same_ws,
                    model_compatible,
                    st.is_busy,
                    st.model.clone(),
                    st.requested_model.clone(),
                )
            };
            let scope_compatible = !existing
                .launch_scope
                .requires_respawn_compared_to(&desired_scope);
            let alive = existing.is_alive().await;
            if same_ws && scope_compatible && model_compatible && alive {
                let st = existing.state.read().await;
                let mut t = TrackedThread::new_managed(
                    st.thread_id.clone(),
                    project_id.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Claude,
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
                    "claude worker for project `{project_id}` is busy on model `{current_model}` (requested `{}`) with access `{}`; refusing incompatible request for model `{claude_model}` with access `{}`",
                    current_requested.as_deref().unwrap_or(current_model.as_str()),
                    existing.launch_scope.access.as_str(),
                    desired_scope.access.as_str(),
                )));
            }
            if !model_compatible || !scope_compatible || !same_ws {
                allow_session_resume = false;
                self.last_session_ids.write().await.remove(project_id);
            }
            existing.shutdown().await?;
            self.processes.write().await.remove(project_id);
        }

        let ws_path = PathBuf::from(&binding.path);
        if !ws_path.is_dir() {
            return Err(WorkerError::WorkspaceMissing(binding.path.clone()));
        }

        let initial_contract = self.read_contract_if_present(project_id).await;
        let resume_session_id = if allow_session_resume {
            self.last_session_ids
                .read()
                .await
                .get(project_id)
                .and_then(|(ws, sid)| (ws == &binding.path).then(|| sid.clone()))
        } else {
            None
        };

        let effective_permission_mode = if desired_scope.access.is_read_only() {
            CLAUDE_READ_ONLY_PERMISSION_MODE.to_string()
        } else {
            self.permission_mode.clone()
        };
        let enforced_allowed_tools = claude_effective_allowed_tools(&desired_scope);

        let mut cmd = Command::new(&self.claude_binary);
        cmd.arg("-p")
            .arg("--input-format")
            .arg("stream-json")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--verbose")
            .arg("--permission-prompt-tool")
            .arg("stdio")
            .arg("--model")
            .arg(&claude_base_model);
        if let Some(ref effort) = claude_effort {
            cmd.arg("--effort").arg(effort);
        }
        cmd.arg("--permission-mode")
            .arg(&effective_permission_mode);
        if !desired_scope.access.is_read_only() && effective_permission_mode == "bypassPermissions" {
            cmd.arg("--allow-dangerously-skip-permissions");
        }
        let browseros_mcp = if desired_scope.access.is_read_only() {
            crate::browseros::detect_local_browseros_neo()
        } else {
            None
        };
        let mut effective_disallowed = desired_scope.disallowed_tools.clone();
        if desired_scope.access.is_read_only() {
            for blocked in CLAUDE_READ_ONLY_DISALLOWED_EDIT_TOOLS
                .iter()
                .copied()
                .chain(std::iter::once("Bash"))
            {
                if !effective_disallowed
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(blocked))
                {
                    effective_disallowed.push(blocked.to_string());
                }
            }
            if browseros_mcp.is_some() {
                for tool in crate::browseros::BROWSEROS_RESEARCH_DISALLOWED_TOOLS {
                    let full = format!("mcp__browseros-neo__{tool}");
                    if !effective_disallowed
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(&full))
                    {
                        effective_disallowed.push(full);
                    }
                }
            }
        }
        // Apply clean Anvil-managed isolation (`Strict` and `ProjectOnly`): block CLAUDE.md
        // auto-discovery, installed plugins, hooks, global skills, custom commands, and arbitrary
        // host MCP servers while keeping OAuth auth + built-in tools working normally. On read-only
        // research leases when local BrowserOS neo MCP is installed, mount ONLY `browseros-neo`
        // via `--strict-mcp-config` (omitting `--safe-mode`, which strips all MCP servers, while
        // keeping `--setting-sources ""` + `--disable-slash-commands` + `--strict-mcp-config`).
        match desired_scope.context_policy {
            ContextPolicy::Strict | ContextPolicy::ProjectOnly => {
                if let Some(ref ep) = browseros_mcp {
                    cmd.arg("--setting-sources")
                        .arg("")
                        .arg("--strict-mcp-config")
                        .arg("--mcp-config")
                        .arg(ep.to_claude_mcp_config_json())
                        .arg("--disable-slash-commands");
                } else {
                    cmd.arg("--safe-mode")
                        .arg("--setting-sources")
                        .arg("")
                        .arg("--strict-mcp-config")
                        .arg("--mcp-config")
                        .arg(r#"{"mcpServers":{}}"#)
                        .arg("--disable-slash-commands");
                }
            }
            ContextPolicy::HostDefault => {}
        }
        if desired_scope.access.is_read_only() {
            cmd.arg("--tools").arg(enforced_allowed_tools.join(","));
            let mut allowed_with_mcp = enforced_allowed_tools.clone();
            if browseros_mcp.is_some() {
                allowed_with_mcp.push("mcp__browseros-neo__*".to_string());
            }
            if !allowed_with_mcp.is_empty() {
                cmd.arg("--allowedTools").arg(allowed_with_mcp.join(","));
            }
        } else if !enforced_allowed_tools.is_empty() {
            cmd.arg("--allowedTools")
                .arg(enforced_allowed_tools.join(","));
        }
        if !effective_disallowed.is_empty() {
            cmd.arg("--disallowedTools")
                .arg(effective_disallowed.join(","));
        }
        if let Some(ref contract) = initial_contract {
            cmd.arg("--append-system-prompt").arg(contract);
        }
        if let Some(ref sid) = resume_session_id {
            cmd.arg("--resume").arg(sid);
        }
        cmd.current_dir(&ws_path)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        apply_launch_scope_extra_env(&mut cmd, &desired_scope.extra_env);

        let mut child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn `{}` in `{}`: {e}",
                self.claude_binary.display(),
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
            .ok_or_else(|| WorkerError::Process("claude stream-json stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::Process("claude stream-json stdout unavailable".into()))?;
        let stderr = child.stderr.take();

        let stdin_writer = PersistentStdinWriter::spawn(
            "claude",
            stdin,
            Arc::clone(&pgid_guard),
            self.stdin_write_timeout,
        );
        let pending_user_input: Arc<Mutex<HashMap<String, PendingClaudeQuestion>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let req_seq = Arc::new(AtomicU64::new(0));
        let aborted_flag = Arc::new(AtomicBool::new(false));
        let pending_turn_start = PendingTurnStart::new();
        let bg_tasks = TrackedTasks::new();
        let child_arc = Arc::new(Mutex::new(child));
        let initial_tid = resume_session_id
            .clone()
            .unwrap_or_else(|| format!("claude-{project_id}"));

        let effective_permissions = EffectiveLaunchPermissions {
            requested_access: desired_scope.access,
            effective_access: desired_scope.access,
            sandbox_mode: if desired_scope.access.is_read_only() {
                "read-only".to_string()
            } else {
                "read-write".to_string()
            },
            permission_mode: effective_permission_mode,
            enforced_allowed_tools,
            enforced_disallowed_tools: effective_disallowed,
            enforced_context_policy: desired_scope.context_policy,
            enforced_owned_paths: desired_scope.owned_paths.clone(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        };

        let mut runtime_state = ManagedRuntimeState::new(
            HarnessKind::Claude,
            initial_tid.clone(),
            resume_session_id.unwrap_or_else(|| binding.path.clone()),
            claude_model.clone(),
            binding.path.clone(),
        );
        runtime_state.requested_model = Some(claude_model.clone());
        runtime_state.effective_permissions = Some(effective_permissions.clone());
        runtime_state.last_injected_contract = initial_contract;
        let state = Arc::new(RwLock::new(runtime_state));

        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: initial_tid,
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Claude,
            event_type: "anvil_thread_confirmed".to_string(),
            summary: format!(
                "confirmed model={} reasoning_effort={} tools=[{}]",
                claude_base_model,
                claude_effort.as_deref().unwrap_or("default"),
                effective_permissions.enforced_allowed_tools.join(",")
            ),
            raw_json: json!({
                "type": "anvil_thread_confirmed",
                "harness": "claude",
                "requested_model": claude_model,
                "confirmed_model": claude_base_model,
                "confirmed_reasoning_effort": claude_effort,
                "access": desired_scope.access.as_str(),
                "tools": effective_permissions.enforced_allowed_tools,
            })
            .to_string(),
        });

        let (stderr_task, stderr_handle) = match stderr {
            Some(err_pipe) => {
                let (task, handle) = spawn_persistent_stderr_reader(
                    err_pipe,
                    "claude",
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
        // Publish the process before the reader can evict it on an init mismatch.
        let mut processes = self.processes.write().await;
        let reader_task = spawn_claude_stdout_reader(
            ClaudeReaderCtx {
                processes: Arc::downgrade(&self.processes),
                project_id: project_id.clone(),
                worker_id: self.worker_id.clone(),
                child: Arc::clone(&child_arc),
                pgid,
                pgid_guard: Arc::clone(&pgid_guard),
                stdin: stdin_writer.clone(),
                stderr: stderr_handle,
                pending_user_input: Arc::clone(&pending_user_input),
                state: Arc::clone(&state),
                requested_base_model: (!model.trim().is_empty()).then_some(claude_base_model.clone()),
                launch_scope: desired_scope.clone(),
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

        let proc_handle = Arc::new(ManagedClaudeProcess {
            child: child_arc,
            pgid,
            pgid_guard,
            stdin: stdin_writer,
            pending_user_input,
            state: Arc::clone(&state),
            launch_scope: desired_scope,
            aborted_flag,
            pending_turn_start,
            bg_tasks,
            reader_task,
            stderr_task,
            req_seq,
        });

        processes.insert(project_id.clone(), Arc::clone(&proc_handle));
        drop(processes);

        let st = state.read().await;
        let _ = self.events_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: st.thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Claude,
            model: st.model.clone(),
            requested_model: st.requested_model.clone(),
            session_ref: st.session_ref.clone(),
        });

        let mut tracked = TrackedThread::new_managed(
            st.thread_id.clone(),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Claude,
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
            harness_kind: HarnessKind::Claude,
            event_type: "anvil_dispatch".to_string(),
            summary: format!("dispatch({}): {}", mode.as_str(), truncate_line(message, 140)),
            raw_json: json!({
                "type": "anvil_dispatch",
                "harness": "claude",
                "mode": mode.as_str(),
                "message": message,
            })
            .to_string(),
        });

        match mode {
            DispatchMode::FollowUp | DispatchMode::Prompt if st.is_busy => {
                // Adapter-emulated Layer 2 follow-up queue: never disturb an active Claude turn!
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
                // Request interrupt on active turn and prioritize the steer message immediately on `result`.
                // Release `state.write()` BEFORE stdin I/O so stdout/stderr readers never AB-BA deadlock.
                let req_id = format!(
                    "anvil-int-{}",
                    proc_handle.req_seq.fetch_add(1, Ordering::SeqCst) + 1
                );
                let pending = {
                    st.queued_follow_ups.push_front(message.to_string());
                    let count = st.queued_follow_ups.len();
                    st.pending_follow_up = count;
                    st.pending_steering = 1;
                    st.push_note(format!("steered: {}", truncate_line(message, 140)));
                    count
                };
                drop(st);
                if let Err(err) = proc_handle
                    .write_json_line(&json!({
                        "type": "control_request",
                        "request_id": req_id,
                        "request": { "subtype": "interrupt" }
                    }))
                    .await
                {
                    let mut st = proc_handle.state.write().await;
                    if st.queued_follow_ups.front().map(String::as_str) == Some(message) {
                        st.queued_follow_ups.pop_front();
                    }
                    st.pending_follow_up = st.queued_follow_ups.len();
                    st.pending_steering = st.pending_steering.saturating_sub(1);
                    return Err(err);
                }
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
                // stdin pipe I/O (`wi-91` C-1 + `wi-88` ordering invariant).
                proc_handle.pending_turn_start.arm(thread_id.clone());
                match proc_handle
                    .write_json_line(&claude_user_turn_json(&effective_msg))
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

    async fn respond_to_user_input(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        resolution: BuilderUserInputResolution,
    ) -> Result<()> {
        let proc_handle = self
            .processes
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;

        let pending = proc_handle
            .pending_user_input
            .lock()
            .await
            .remove(request_id)
            .ok_or_else(|| {
                WorkerError::Process(format!(
                    "no pending claude AskUserQuestion `{request_id}` on project `{project_id}`"
                ))
            })?;

        let cancelled = matches!(resolution, BuilderUserInputResolution::Cancelled { .. });
        let reply = build_claude_ask_user_control_response(&pending, &resolution);
        proc_handle.write_json_line(&reply).await?;

        let thread_id = {
            let mut st = proc_handle.state.write().await;
            st.push_note(if cancelled {
                format!("claude AskUserQuestion `{request_id}` cancelled")
            } else {
                format!("claude AskUserQuestion `{request_id}` answered")
            });
            st.thread_id.clone()
        };
        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Claude,
            event_type: "anvil_user_input_response".to_string(),
            summary: if cancelled {
                format!("cancelled AskUserQuestion `{request_id}`")
            } else {
                format!("answered AskUserQuestion `{request_id}`")
            },
            raw_json: reply.to_string(),
        });
        let _ = self.events_tx.send(CanonicalThreadEvent::UserInputResolved {
            project_id: project_id.clone(),
            thread_id,
            request_id: request_id.to_string(),
            cancelled,
        });
        Ok(())
    }

    async fn abort(&self, project_id: &ProjectId) -> Result<()> {
        let proc_handle = self
            .processes
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;

        let req_id = format!(
            "anvil-abort-{}",
            proc_handle.req_seq.fetch_add(1, Ordering::SeqCst) + 1
        );
        proc_handle.aborted_flag.store(true, Ordering::SeqCst);

        let _ = proc_handle
            .stdin
            .write_json_line_with_timeout(
                &json!({
                    "type": "control_request",
                    "request_id": req_id,
                    "request": { "subtype": "interrupt" }
                }),
                Duration::from_millis(500),
            )
            .await;
        if let Err(err) = proc_handle.shutdown().await {
            let mut st = proc_handle.state.write().await;
            st.push_note(format!("claude abort termination unconfirmed: {err}"));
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
            harness_kind: HarnessKind::Claude,
            event_type: "anvil_abort".to_string(),
            summary: "aborted active claude turn".to_string(),
            raw_json: json!({"type": "anvil_abort", "harness": "claude"}).to_string(),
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
        let entries: Vec<(ProjectId, Arc<ManagedClaudeProcess>)> = self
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
            if let Err(err) = proc_handle.shutdown().await {
                let mut st = proc_handle.state.write().await;
                st.push_note(format!("claude shutdown termination unconfirmed: {err}"));
                return Err(err);
            }
            self.processes.write().await.remove(project_id);
            let (was_busy, thread_id, last_text) = {
                let mut st = proc_handle.state.write().await;
                let b = st.is_busy;
                st.queued_follow_ups.clear();
                st.pending_follow_up = 0;
                st.pending_steering = 0;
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
    let (changed, thread_id) = {
        let st = state.read().await;
        (
            st.last_injected_contract.as_deref() != Some(latest.as_str()),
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
        harness_kind: HarnessKind::Claude,
        event_type: "anvil_contract_injected".to_string(),
        summary: format!("attached updated stack contract ({} chars)", latest.len()),
        raw_json: json!({
            "type": "anvil_contract_injected",
            "method": "turn_prefix_delta",
            "contract": latest,
        })
        .to_string(),
    });
    format!("[ANVIL STACK CONTRACT UPDATE]\n{latest}\n---\n{message}")
}

fn build_claude_side_consult_args(model: &str) -> Vec<String> {
    let (claude_base_model, claude_effort) = normalize_claude_model_and_effort(model);
    let mut disallowed: Vec<String> = CLAUDE_READ_ONLY_DISALLOWED_EDIT_TOOLS
        .iter()
        .map(|t| (*t).to_string())
        .collect();
    disallowed.push("Bash".to_string());

    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--model".to_string(),
        claude_base_model,
    ];
    if let Some(effort) = claude_effort {
        args.push("--effort".to_string());
        args.push(effort);
    }
    args.extend([
        "--permission-mode".to_string(),
        CLAUDE_READ_ONLY_PERMISSION_MODE.to_string(),
        "--tools".to_string(),
        "Read,Grep,Glob".to_string(),
        "--allowedTools".to_string(),
        "Read,Grep,Glob".to_string(),
        "--disallowedTools".to_string(),
        disallowed.join(","),
        "--safe-mode".to_string(),
        "--setting-sources".to_string(),
        String::new(),
        "--strict-mcp-config".to_string(),
        "--mcp-config".to_string(),
        r#"{"mcpServers":{}}"#.to_string(),
        "--disable-slash-commands".to_string(),
        "--no-session-persistence".to_string(),
    ]);
    args
}

fn build_claude_ephemeral_specialist_args(
    spec: &crate::types::EphemeralHarnessRunSpec,
    browseros_mcp: Option<&crate::browseros::LocalBrowserOsEndpoint>,
) -> Vec<String> {
    let (claude_base_model, claude_effort) = normalize_claude_model_and_effort(&spec.model);
    let mut tools = vec!["Read", "Grep", "Glob"];
    if spec.allow_web_research {
        tools.push("WebSearch");
        tools.push("WebFetch");
    }
    if spec.allow_shell {
        tools.push("Bash");
    }

    let mut allowed_list: Vec<String> = tools.iter().map(|t| (*t).to_string()).collect();
    let mut disallowed_list: Vec<String> = CLAUDE_READ_ONLY_DISALLOWED_EDIT_TOOLS
        .iter()
        .map(|t| (*t).to_string())
        .collect();
    if !spec.allow_shell {
        disallowed_list.push("Bash".to_string());
    }
    if browseros_mcp.is_some() {
        allowed_list.push("mcp__browseros-neo__*".to_string());
        for tool in crate::browseros::BROWSEROS_RESEARCH_DISALLOWED_TOOLS {
            disallowed_list.push(format!("mcp__browseros-neo__{tool}"));
        }
    }

    let mut args = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--model".to_string(),
        claude_base_model,
    ];
    if let Some(effort) = claude_effort {
        args.push("--effort".to_string());
        args.push(effort);
    }
    args.extend([
        "--permission-mode".to_string(),
        CLAUDE_READ_ONLY_PERMISSION_MODE.to_string(),
        "--tools".to_string(),
        tools.join(","),
        "--setting-sources".to_string(),
        String::new(),
        "--disable-slash-commands".to_string(),
        "--no-session-persistence".to_string(),
        "--strict-mcp-config".to_string(),
    ]);
    if let Some(ep) = browseros_mcp {
        args.extend([
            "--mcp-config".to_string(),
            ep.to_claude_mcp_config_json(),
        ]);
    } else {
        args.push("--safe-mode".to_string());
        args.extend([
            "--mcp-config".to_string(),
            r#"{"mcpServers":{}}"#.to_string(),
        ]);
    }
    args.extend([
        "--allowedTools".to_string(),
        allowed_list.join(","),
        "--disallowedTools".to_string(),
        disallowed_list.join(","),
    ]);
    args
}

fn is_claude_read_only_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "read" | "grep" | "glob" | "ls" | "find" | "webfetch" | "websearch"
    ) {
        return true;
    }
    if let Some(rest) = lower
        .strip_prefix("mcp__browseros-neo__")
        .or_else(|| lower.strip_prefix("mcp__browseros_neo__"))
    {
        return !crate::browseros::BROWSEROS_RESEARCH_DISALLOWED_TOOLS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(rest));
    }
    false
}

fn validate_claude_launch_scope(scope: &BuilderLaunchScope) -> Result<()> {
    if scope.access.is_read_only() {
        for tool in &scope.allowed_tools {
            if !is_claude_read_only_tool(tool) {
                return Err(WorkerError::InvalidArgument(format!(
                    "claude read-only launch scope cannot allow mutating tool `{tool}`"
                )));
            }
        }
    }
    Ok(())
}

fn claude_effective_allowed_tools(scope: &BuilderLaunchScope) -> Vec<String> {
    if scope.access.is_read_only() {
        let mut tools: Vec<String> = if scope.allowed_tools.is_empty() {
            vec![
                "Read".into(),
                "Grep".into(),
                "Glob".into(),
                "WebSearch".into(),
                "WebFetch".into(),
            ]
        } else {
            scope
                .allowed_tools
                .iter()
                .filter(|t| is_claude_read_only_tool(t))
                .cloned()
                .collect()
        };
        tools.retain(|t| {
            !scope
                .disallowed_tools
                .iter()
                .any(|d| d.eq_ignore_ascii_case(t))
        });
        tools
    } else {
        scope.allowed_tools.clone()
    }
}

struct ClaudeReaderCtx {
    processes: std::sync::Weak<RwLock<HashMap<ProjectId, Arc<ManagedClaudeProcess>>>>,
    project_id: ProjectId,
    worker_id: WorkerId,
    child: Arc<Mutex<Child>>,
    pgid: Option<u32>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    stderr: Option<PersistentStderrHandle>,
    pending_user_input: Arc<Mutex<HashMap<String, PendingClaudeQuestion>>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    requested_base_model: Option<String>,
    launch_scope: BuilderLaunchScope,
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

/// Pure parser mapping Claude Code's `AskUserQuestion` tool input into canonical [`BuilderQuestionItem`]s.
pub fn parse_claude_ask_user_question(input: &Value) -> Option<(String, Vec<BuilderQuestionItem>)> {
    let raw_qs = input.get("questions")?.as_array()?;
    let mut questions = Vec::new();
    for (idx, q) in raw_qs.iter().enumerate() {
        let question = q
            .get("question")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let header = q
            .get("header")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let multi_select = q
            .get("multiSelect")
            .or_else(|| q.get("multi_select"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let options: Vec<BuilderQuestionOption> = q
            .get("options")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|opt| {
                        let label = opt
                            .get("label")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?
                            .to_string();
                        let description = opt
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let recommended = label.to_ascii_lowercase().contains("(recommended)");
                        Some(BuilderQuestionOption {
                            label,
                            description,
                            recommended,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        questions.push(BuilderQuestionItem {
            id: format!("q{}", idx + 1),
            header,
            question,
            options,
            multi_select,
            allow_other: true,
            is_secret: false,
        });
    }
    if questions.is_empty() {
        return None;
    }
    let title = questions
        .first()
        .and_then(|q| q.header.clone())
        .unwrap_or_else(|| "Claude needs your input".to_string());
    Some((title, questions))
}

fn build_claude_ask_user_control_response(
    pending: &PendingClaudeQuestion,
    resolution: &BuilderUserInputResolution,
) -> Value {
    match resolution {
        BuilderUserInputResolution::Answered { answers } => {
            let mut answer_map = serde_json::Map::new();
            for ans in answers {
                let key = pending
                    .question_texts_by_id
                    .get(&ans.question_id)
                    .cloned()
                    .unwrap_or_else(|| ans.question_id.clone());
                let joined = ans
                    .answers
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                if !joined.is_empty() {
                    answer_map.insert(key, Value::String(joined));
                }
            }
            let mut updated_input = pending.original_input.clone();
            if let Some(obj) = updated_input.as_object_mut() {
                obj.insert("answers".to_string(), Value::Object(answer_map));
            } else {
                updated_input = json!({ "answers": answer_map });
            }
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": pending.control_request_id,
                    "response": {
                        "behavior": "allow",
                        "updatedInput": updated_input
                    }
                }
            })
        }
        BuilderUserInputResolution::Cancelled { reason } => {
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": pending.control_request_id,
                    "response": {
                        "behavior": "deny",
                        "message": reason
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("User dismissed the question prompt.")
                    }
                }
            })
        }
    }
}

fn spawn_claude_stdout_reader(
    ctx: ClaudeReaderCtx,
    stdout: tokio::process::ChildStdout,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        let mut tool_names_by_id: HashMap<String, String> = HashMap::new();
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
                    "claude stdout line exceeded bounded JSONL cap; skipping oversized line"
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

            // Update session_id & actual model whenever Claude announces them;
            // if the real UUID replaces our placeholder `claude-<project>` thread_id,
            // re-emit `ThreadStarted` so `anvil-runtime` & Iso Studio bind the UUID to Claude!
            let (mut thread_id, announced_new_thread) = {
                let mut st = ctx.state.write().await;
                let mut changed_thread: Option<(String, String, String)> = None;
                if let Some(sid) = val
                    .get("session_id")
                    .or_else(|| val.get("sessionId"))
                    .and_then(|v| v.as_str())
                    && !sid.trim().is_empty()
                {
                    let changed = st.thread_id != sid;
                    st.thread_id = sid.to_string();
                    st.session_ref = sid.to_string();
                    let ws_path = st.workspace_path.clone();
                    ctx.last_session_ids
                        .write()
                        .await
                        .insert(ctx.project_id.clone(), (ws_path, sid.to_string()));
                    if changed {
                        changed_thread = Some((
                            st.thread_id.clone(),
                            st.session_ref.clone(),
                            st.model.clone(),
                        ));
                    }
                }
                if let Some(m) = val
                    .get("message")
                    .and_then(|m| m.get("model"))
                    .or_else(|| val.get("model"))
                    .and_then(|v| v.as_str())
                    && !m.trim().is_empty()
                {
                    if val.get("type").and_then(|v| v.as_str()) == Some("system")
                        && val.get("subtype").and_then(|v| v.as_str()) == Some("init")
                        && let Some(ref req_base) = ctx.requested_base_model
                        && !claude_reported_model_matches(req_base, m)
                    {
                        st.is_busy = false;
                        st.queued_follow_ups.clear();
                        st.pending_follow_up = 0;
                        st.pending_steering = 0;
                        st.active_tool = None;
                        st.active_turn_id = None;
                        st.provider_backoff = None;
                        let err_msg = format!(
                            "claude substituted model `{}` instead of requested `{req_base}` — refusing silent model substitution",
                            m.trim()
                        );
                        st.push_note(err_msg.clone());
                        ctx.aborted_flag.store(true, Ordering::SeqCst);
                        let _ = ctx.pending_turn_start.cancel();
                        let thread_id = st.thread_id.clone();
                        drop(st);
                        ctx.pending_user_input.lock().await.clear();
                        ctx.stdin.abort();
                        ctx.bg_tasks.abort_all();
                        let removed_process = if let Some(processes) = ctx.processes.upgrade() {
                            let mut processes = processes.write().await;
                            if processes
                                .get(&ctx.project_id)
                                .is_some_and(|p| Arc::ptr_eq(&p.state, &ctx.state))
                            {
                                processes.remove(&ctx.project_id)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(ref process) = removed_process {
                            if let Some(ref t) = process.stderr_task {
                                t.abort();
                            }
                            if let Err(error) = reap_managed_process_group(
                                &process.child,
                                &process.pgid_guard,
                                process.pgid,
                                Duration::from_secs(5),
                            )
                            .await
                            {
                                tracing::warn!(%error, "Claude model mismatch termination unconfirmed");
                            }
                        } else {
                            // Even if process was already removed, ensure the process group is torn down.
                            let _ = reap_managed_process_group(
                                &ctx.child,
                                &ctx.pgid_guard,
                                ctx.pgid,
                                Duration::from_secs(5),
                            )
                            .await;
                        }
                        // Publish Error BEFORE dropping `removed_process` (whose Drop aborts `reader_task`).
                        let _ = ctx.events_tx.send(CanonicalThreadEvent::Error {
                            project_id: ctx.project_id.clone(),
                            thread_id,
                            message: err_msg,
                        });
                        drop(removed_process);
                        return;
                    }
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
                    harness_kind: HarnessKind::Claude,
                    model: new_model,
                    requested_model: req_model,
                    session_ref: new_ref,
                });
            }

            // Record substantive raw JSONL events verbatim (compact oversized system.init plugin lists to keep snapshots fast)
            if let Some((ev_type, summary)) = summarize_claude_raw_event(&val) {
                let raw_json = if ev_type == "system.init" && raw_line.len() > 4096 {
                    json!({
                        "type": "system",
                        "subtype": "init",
                        "session_id": val.get("session_id"),
                        "cwd": val.get("cwd"),
                        "model": val.get("model"),
                        "permissionMode": val.get("permissionMode"),
                        "tools_count": val.get("tools").and_then(|v| v.as_array()).map(Vec::len).unwrap_or(0),
                        "mcp_servers_count": val.get("mcp_servers").and_then(|v| v.as_array()).map(Vec::len).unwrap_or(0),
                        "truncated_original_bytes": raw_line.len(),
                    })
                    .to_string()
                } else {
                    raw_line.clone()
                };
                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                    project_id: ctx.project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: ctx.worker_id.clone(),
                    harness_kind: HarnessKind::Claude,
                    event_type: ev_type,
                    summary,
                    raw_json,
                });
            }

            // Handle incoming Claude stdio control_request frames (`--permission-prompt-tool stdio`):
            // - Intercept `AskUserQuestion` so Anvil's PM/Chat can answer or proxy it to the user.
            // - Auto-allow routine non-question tool permission checks so headless turns never stall.
            if val.get("type").and_then(|v| v.as_str()) == Some("control_request") {
                if let Some(ctrl_req_id) = val.get("request_id").and_then(|v| v.as_str()) {
                    let req = val.get("request");
                    let subtype = req
                        .and_then(|r| r.get("subtype"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if subtype == "can_use_tool" {
                        let tool_name = req
                            .and_then(|r| r.get("tool_name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let input = req
                            .and_then(|r| r.get("input"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if tool_name == "AskUserQuestion"
                            && let Some((title, questions)) = parse_claude_ask_user_question(&input)
                        {
                            let request_id = format!("claude-ui-{ctrl_req_id}");
                            let question_texts_by_id = questions
                                .iter()
                                .map(|q| (q.id.clone(), q.question.clone()))
                                .collect();
                            ctx.pending_user_input.lock().await.insert(
                                request_id.clone(),
                                PendingClaudeQuestion {
                                    control_request_id: ctrl_req_id.to_string(),
                                    original_input: input,
                                    question_texts_by_id,
                                },
                            );
                            {
                                let mut st = ctx.state.write().await;
                                st.push_note(format!(
                                    "awaiting AskUserQuestion ({}): {}",
                                    questions.len(),
                                    truncate_line(&title, 140)
                                ));
                            }
                            let _ = ctx.events_tx.send(CanonicalThreadEvent::UserInputRequested {
                                project_id: ctx.project_id.clone(),
                                thread_id: thread_id.clone(),
                                worker_id: ctx.worker_id.clone(),
                                harness_kind: HarnessKind::Claude,
                                request_id,
                                title,
                                questions,
                            });
                        } else {
                            let deny_reason = if ctx.launch_scope.access.is_read_only()
                                && !is_claude_read_only_tool(tool_name)
                            {
                                Some(format!(
                                    "Tool `{tool_name}` is blocked under read-only lease scope."
                                ))
                            } else if ctx
                                .launch_scope
                                .disallowed_tools
                                .iter()
                                .any(|t| t.eq_ignore_ascii_case(tool_name))
                            {
                                Some(format!("Tool `{tool_name}` is disallowed by launch scope."))
                            } else if !ctx.launch_scope.allowed_tools.is_empty()
                                && !ctx
                                    .launch_scope
                                    .allowed_tools
                                    .iter()
                                    .any(|t| t.eq_ignore_ascii_case(tool_name))
                            {
                                Some(format!(
                                    "Tool `{tool_name}` is not in the allowed_tools launch scope."
                                ))
                            } else {
                                None
                            };
                            let resp = if let Some(msg) = deny_reason {
                                json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": ctrl_req_id,
                                        "response": {
                                            "behavior": "deny",
                                            "message": msg
                                        }
                                    }
                                })
                            } else {
                                json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": ctrl_req_id,
                                        "response": {
                                            "behavior": "allow",
                                            "updatedInput": input
                                        }
                                    }
                                })
                            };
                            if let Err(err) = ctx.stdin.try_enqueue_json_line(&resp) {
                                warn!(
                                    project = %ctx.project_id,
                                    "failed to enqueue claude control_response: {err}"
                                );
                            }
                        }
                    }
                }
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }

            let parsed_events =
                parse_claude_stream_events(&ctx.project_id, &thread_id, &val, &mut tool_names_by_id);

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
                            harness_kind: HarnessKind::Claude,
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
                            st.push_note(format!("claude: {}", truncate_line(text, 160)));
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
                            st.push_note(format!("claude error: {}", truncate_line(message, 160)));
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
                                "claude",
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
                            let had_pending_steer = st.pending_steering > 0;
                            let was_aborted = if had_pending_steer && !explicitly_aborted {
                                false
                            } else {
                                *aborted || explicitly_aborted
                            };
                            st.active_tool = None;
                            st.active_turn_id = None;
                            st.provider_backoff = None;
                            st.pending_steering = 0;
                            thread_id = st.thread_id.clone();

                            if was_aborted {
                                st.queued_follow_ups.clear();
                                st.pending_follow_up = 0;
                            }
                            if !was_aborted && !st.queued_follow_ups.is_empty() {
                                let admission_res = if had_pending_steer {
                                    // Mid-turn cooperative steer already delivered an interrupt for
                                    // this turn; still respect drain/pause for ordinary follow-ups.
                                    Ok(None)
                                } else {
                                    match admission_handle.as_ref() {
                                        Some(h) => h
                                            .try_admit(
                                                AdmittedWorkloadCategory::QueuedFollowUp,
                                                true,
                                            )
                                            .map(Some),
                                        None => Ok(None),
                                    }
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
                                        st.is_busy = false;
                                        st.pending_follow_up = rem;
                                        st.push_note(format!(
                                            "deferred {rem} queued follow_up(s) due to admission gate: {err}"
                                        ));
                                        let record = DeferredFollowUpRecoveryRecord {
                                            project_id: ctx.project_id.to_string(),
                                            thread_id: thread_id.clone(),
                                            worker_id: ctx.worker_id.to_string(),
                                            harness_kind: HarnessKind::Claude.as_str().to_string(),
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
                                    "claude settled (aborted)".to_string()
                                } else {
                                    "claude settled (idle)".to_string()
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
                                    stdin.write_json_line(&claude_user_turn_json(&effective)).await
                                {
                                    if pending_turn_start.cancel() {
                                        state.write().await.is_busy = false;
                                    }
                                    let _ = events_tx.send(CanonicalThreadEvent::Error {
                                        project_id,
                                        thread_id: tid_c,
                                        message: format!(
                                            "failed to send queued follow_up to claude: {err}"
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
                                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                                    project_id: ctx.project_id.clone(),
                                    thread_id: thread_id.clone(),
                                    worker_id: ctx.worker_id.clone(),
                                    harness_kind: HarnessKind::Claude,
                                    event_type: "anvil_follow_up_deferred_drain".to_string(),
                                    summary: format!(
                                        "deferred {} queued follow_up(s) during admission drain/pause",
                                        record.queued_messages.len()
                                    ),
                                    raw_json: json!({
                                        "type": "anvil_follow_up_deferred_drain",
                                        "harness": "claude",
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
        ctx.pending_user_input.lock().await.clear();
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
                    "claude",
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

/// Split a Claude model string (e.g. `claude-opus-5-6:xhigh`, `haiku 5.5`) into
/// `(exact_claude_model_id, optional_cli_effort)`.
pub fn normalize_claude_model_and_effort(raw: &str) -> (String, Option<String>) {
    anvil_projects::normalize_claude_model_and_effort(raw)
}

fn claude_reported_model_matches(requested_base: &str, reported: &str) -> bool {
    let req = requested_base.trim().to_ascii_lowercase();
    let rep = reported.trim().to_ascii_lowercase();
    if req.is_empty() || rep.is_empty() {
        return true;
    }
    rep == req || rep.starts_with(&format!("{req}-")) || req.starts_with(&format!("{rep}-"))
}

/// Normalize a Claude model string into the exact CLI model ID (defaults to `claude-opus-5-6`),
/// preserving any explicit `:<effort>` suffix (e.g. `claude-opus-5-6:xhigh`).
pub fn normalize_claude_model(raw: &str) -> String {
    let (base, effort) = normalize_claude_model_and_effort(raw);
    match effort {
        Some(e) => format!("{base}:{e}"),
        None => base,
    }
}

/// Normalize Claude Code tool names to match Anvil's canonical tool naming (`edit`, `write`, `bash`, ...),
/// ensuring live 3D FS Tree file-edit detection fires seamlessly on Claude file edits.
pub fn normalize_claude_tool_name(raw: &str) -> String {
    match raw.trim() {
        "Bash" => "bash".to_string(),
        "Edit" | "MultiEdit" | "NotebookEdit" => "edit".to_string(),
        "Write" => "write".to_string(),
        "Read" => "read".to_string(),
        "Grep" => "grep".to_string(),
        "Glob" => "find".to_string(),
        "TodoWrite" => "todo_write".to_string(),
        "WebFetch" => "web_fetch".to_string(),
        "WebSearch" => "web_search".to_string(),
        other => other.to_string(),
    }
}

/// Extract `(total_input_tokens, output_tokens, cached_input_tokens)` from a Claude Code
/// `stream-json` `"result"` event's `usage` payload.
pub fn extract_claude_result_usage(val: &Value) -> Option<(u64, u64, u64)> {
    if val.get("type").and_then(|v| v.as_str()) != Some("result") {
        return None;
    }
    let u = val.get("usage")?;
    let base_in = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let cache_create = u
        .get("cache_creation_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = u
        .get("cache_read_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let total_input = base_in
        .saturating_add(cache_create)
        .saturating_add(cache_read);
    if total_input == 0 && output == 0 {
        return None;
    }
    Some((total_input, output, cache_read))
}

/// Pure parser mapping one Claude Code `stream-json` stdout object into zero or more [`CanonicalThreadEvent`]s.
pub fn parse_claude_stream_events(
    project_id: &ProjectId,
    thread_id: &str,
    val: &Value,
    tool_names_by_id: &mut HashMap<String, String>,
) -> Vec<CanonicalThreadEvent> {
    let mut out = Vec::new();
    let Some(ev_type) = val.get("type").and_then(|v| v.as_str()) else {
        return out;
    };

    match ev_type {
        "assistant" => {
            let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            else {
                return out;
            };
            let mut text_parts: Vec<String> = Vec::new();
            for block in blocks {
                let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match btype {
                    "thinking" => {
                        if let Some(t) = block
                            .get("thinking")
                            .or_else(|| block.get("text"))
                            .and_then(|v| v.as_str())
                        {
                            let clean = t.trim();
                            if !clean.is_empty() {
                                out.push(CanonicalThreadEvent::ReasoningUpdated {
                                    project_id: project_id.clone(),
                                    thread_id: thread_id.to_string(),
                                    summary: truncate_line(clean, 320),
                                    is_final: true,
                                });
                            }
                        }
                    }
                    "text" => {
                        if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                            let clean = t.trim();
                            if !clean.is_empty() {
                                text_parts.push(clean.to_string());
                            }
                        }
                    }
                    "tool_use" => {
                        let call_id = block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("toolu")
                            .to_string();
                        let raw_name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool");
                        let norm_name = normalize_claude_tool_name(raw_name);
                        tool_names_by_id.insert(call_id.clone(), norm_name.clone());
                        let input = block.get("input");

                        if raw_name == "TodoWrite" {
                            let items = extract_claude_todo_items(input);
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
                            tool_call_id: call_id,
                            tool_name: norm_name,
                            args_summary: summarize_claude_tool_input(raw_name, input),
                        });
                    }
                    _ => {}
                }
            }
            if !text_parts.is_empty() {
                out.push(CanonicalThreadEvent::AssistantMessage {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    text: text_parts.join("\n"),
                });
            }
        }
        "user" => {
            let Some(blocks) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            else {
                return out;
            };
            for block in blocks {
                if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                    continue;
                }
                let call_id = block
                    .get("tool_use_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("toolu")
                    .to_string();
                let tool_name = tool_names_by_id
                    .remove(&call_id)
                    .unwrap_or_else(|| "tool".to_string());
                let is_error = block
                    .get("is_error")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let result_summary = extract_tool_result_text(block.get("content"));
                out.push(CanonicalThreadEvent::ToolFinished {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    tool_call_id: call_id,
                    tool_name,
                    is_error,
                    result_summary,
                });
            }
        }
        "result" => {
            let is_error = val
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let subtype = val.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            let result_text = val
                .get("result")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let non_success_subtype =
                !subtype.is_empty() && !subtype.eq_ignore_ascii_case("success");
            if is_error || non_success_subtype {
                out.push(CanonicalThreadEvent::Error {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    message: result_text
                        .clone()
                        .unwrap_or_else(|| format!("claude result error ({subtype})")),
                });
                return out;
            }

            if let Some((input_tokens, output_tokens, cached_input_tokens)) =
                extract_claude_result_usage(val)
            {
                out.push(CanonicalThreadEvent::TokenUsageReported {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    worker_id: WorkerId::local(),
                    harness_kind: HarnessKind::Claude,
                    model: String::new(),
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                });
            }

            let aborted = val
                .get("terminal_reason")
                .and_then(|v| v.as_str())
                .is_some_and(|r| r.contains("interrupt") || r.contains("abort"));
            out.push(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                aborted,
                last_assistant_text: result_text,
            });
        }
        _ => {}
    }

    out
}

/// Structured outcome parsed from a `claude -p --output-format stream-json --verbose` stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeStreamOutcome {
    /// Final text from a clean `type="result"` frame (`subtype == "success"` or absent, `!is_error`).
    pub result_text: Option<String>,
    /// True once a terminal `type="result"` frame has been observed.
    pub saw_result: bool,
    /// Raw `subtype` on the `type="result"` frame (e.g. `"success"`, `"error_max_turns"`).
    pub result_subtype: Option<String>,
    /// True when the `type="result"` frame signaled an error (`is_error == true` or non-`"success"` subtype).
    pub result_is_error: bool,
    /// Human-readable error diagnostic for error/non-success `result` frames.
    pub result_error_text: Option<String>,
    /// Last `type="assistant"` text that did NOT accompany or precede a `tool_use` / `tool_result`.
    pub last_final_assistant_text: Option<String>,
    /// Last `type="assistant"` text of any kind (including pre-tool narration) — diagnostics only.
    pub last_any_assistant_text: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

impl ClaudeStreamOutcome {
    /// Return the clean final answer when the run did not end in an error `result`.
    /// Prefers the `type="result"` text and falls back ONLY to a final non-tool assistant message
    /// (never to pre-tool narration).
    pub fn final_answer(&self) -> Option<&str> {
        if self.result_is_error {
            return None;
        }
        self.result_text
            .as_deref()
            .or(self.last_final_assistant_text.as_deref())
    }
}

/// Incremental, unbounded-stream accumulator for Claude `stream-json` NDJSON lines.
#[derive(Debug, Default)]
struct ClaudeStreamAccumulator {
    outcome: ClaudeStreamOutcome,
    last_final_assistant_msg_id: Option<String>,
}

impl ClaudeStreamAccumulator {
    /// Process one trimmed NDJSON stdout line. Returns `true` when a terminal `type="result"` frame
    /// is observed.
    fn push_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return false;
        };
        if let Some((di, do_, dc)) = extract_claude_result_usage(&val) {
            self.outcome.input_tokens = self.outcome.input_tokens.saturating_add(di);
            self.outcome.output_tokens = self.outcome.output_tokens.saturating_add(do_);
            self.outcome.cached_input_tokens = self.outcome.cached_input_tokens.saturating_add(dc);
        }
        match val.get("type").and_then(|v| v.as_str()) {
            Some("assistant") => {
                if let Some(blocks) = val
                    .pointer("/message/content")
                    .and_then(|v| v.as_array())
                {
                    let has_tool_use = blocks.iter().any(|b| {
                        matches!(
                            b.get("type").and_then(|v| v.as_str()),
                            Some("tool_use" | "server_tool_use" | "mcp_tool_use")
                        )
                    });
                    let stop_is_non_final = matches!(
                        val.pointer("/message/stop_reason").and_then(|v| v.as_str()),
                        Some("tool_use" | "max_tokens" | "pause_turn" | "refusal")
                    );
                    let msg_id = val
                        .pointer("/message/id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let joined: Vec<&str> = blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    let text = if joined.is_empty() {
                        None
                    } else {
                        Some(joined.join("\n"))
                    };
                    if let Some(ref t) = text {
                        self.outcome.last_any_assistant_text = Some(t.clone());
                    }
                    if has_tool_use || stop_is_non_final {
                        // This turn is mid-turn pre-tool narration or truncated/refused — NEVER
                        // promote it (or an earlier split text block of the same message) as the
                        // final completed answer!
                        self.outcome.last_final_assistant_text = None;
                        self.last_final_assistant_msg_id = None;
                    } else if let Some(t) = text {
                        if let Some(id) = msg_id
                            && self.last_final_assistant_msg_id.as_deref() == Some(id)
                            && let Some(ref mut prev) = self.outcome.last_final_assistant_text
                        {
                            if !prev.ends_with(&t) {
                                prev.push('\n');
                                prev.push_str(&t);
                            }
                        } else {
                            self.outcome.last_final_assistant_text = Some(t);
                            self.last_final_assistant_msg_id = msg_id.map(str::to_string);
                        }
                    }
                }
                false
            }
            Some("user") => {
                // Any `tool_result` frame confirms that all preceding assistant text was mid-turn
                // pre-tool narration rather than the final answer.
                let has_tool_result = val
                    .pointer("/message/content")
                    .and_then(|v| v.as_array())
                    .is_some_and(|blocks| {
                        blocks
                            .iter()
                            .any(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
                    });
                if has_tool_result {
                    self.outcome.last_final_assistant_text = None;
                    self.last_final_assistant_msg_id = None;
                }
                false
            }
            Some("result") => {
                self.outcome.saw_result = true;
                let subtype = val
                    .get("subtype")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let is_error_flag = val
                    .get("is_error")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let non_success_subtype = subtype
                    .as_deref()
                    .is_some_and(|s| !s.eq_ignore_ascii_case("success"));
                let raw_result = val
                    .get("result")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let errors_list: Vec<String> = val
                    .get("errors")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                e.as_str()
                                    .or_else(|| e.get("message").and_then(|m| m.as_str()))
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let denials_count = val
                    .get("permission_denials")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);

                self.outcome.result_subtype = subtype.clone();
                if is_error_flag || non_success_subtype {
                    self.outcome.result_is_error = true;
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(ref res) = raw_result {
                        parts.push(res.clone());
                    }
                    if !errors_list.is_empty() {
                        parts.push(errors_list.join("; "));
                    }
                    if denials_count > 0 {
                        parts.push(format!("permission_denials={denials_count}"));
                    }
                    if parts.is_empty() {
                        let tag = subtype.as_deref().unwrap_or("is_error=true");
                        if let Some(ref last) = self.outcome.last_any_assistant_text {
                            parts.push(format!(
                                "{tag} (last assistant text before stop: {})",
                                truncate_line(last, 160)
                            ));
                        } else {
                            parts.push(tag.to_string());
                        }
                    }
                    self.outcome.result_error_text = Some(parts.join(" | "));
                } else {
                    self.outcome.result_is_error = false;
                    self.outcome.result_text = raw_result;
                }
                true
            }
            _ => false,
        }
    }

    fn finish(self) -> ClaudeStreamOutcome {
        self.outcome
    }
}

/// Parse a complete `claude -p --output-format stream-json --verbose` stdout transcript into a
/// structured [`ClaudeStreamOutcome`].
pub fn parse_claude_stream_outcome(stdout: &str) -> ClaudeStreamOutcome {
    let mut acc = ClaudeStreamAccumulator::default();
    for line in stdout.lines() {
        acc.push_line(line);
    }
    acc.finish()
}

/// Extract final result text from `claude -p --output-format stream-json --verbose` stdout.
/// Returns `None` on error/non-success `result` subtypes (e.g. `error_max_turns`, `is_error=true`)
/// or when only pre-tool narration was emitted without a clean final answer.
pub fn parse_claude_stream_last_result(stdout: &str) -> Option<String> {
    parse_claude_stream_outcome(stdout)
        .final_answer()
        .map(str::to_string)
}

/// Classify substantive Claude Code `stream-json` events for durable verbatim persistence.
pub fn summarize_claude_raw_event(val: &Value) -> Option<(String, String)> {
    let ev_type = val.get("type").and_then(|v| v.as_str())?;
    match ev_type {
        "system" => {
            let subtype = val.get("subtype").and_then(|v| v.as_str()).unwrap_or("system");
            if subtype == "init" {
                let sid = val
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("init");
                Some(("system.init".to_string(), format!("session {sid} initialized")))
            } else {
                None
            }
        }
        "assistant" => {
            let blocks = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())?;
            let mut tool_tags = Vec::new();
            let mut first_text = None;
            for b in blocks {
                match b.get("type").and_then(|v| v.as_str()) {
                    Some("tool_use") => {
                        if let Some(name) = b.get("name").and_then(|v| v.as_str()) {
                            let summary = summarize_claude_tool_input(name, b.get("input"));
                            if summary.is_empty() {
                                tool_tags.push(name.to_string());
                            } else {
                                tool_tags.push(format!("{name}({summary})"));
                            }
                        }
                    }
                    Some("text") if first_text.is_none() => {
                        if let Some(t) = b
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            first_text = Some(truncate_line(t, 150));
                        }
                    }
                    _ => {}
                }
            }
            if !tool_tags.is_empty() {
                Some((
                    "assistant.tool_use".to_string(),
                    truncate_line(&tool_tags.join(", "), 180),
                ))
            } else {
                first_text.map(|t| ("assistant.text".to_string(), t))
            }
        }
        "user" => {
            let blocks = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())?;
            let results: Vec<String> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
                .map(|b| {
                    let err = b.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                    let txt = extract_tool_result_text(b.get("content"));
                    if err {
                        format!("ERR: {txt}")
                    } else {
                        txt
                    }
                })
                .collect();
            if results.is_empty() {
                None
            } else {
                Some((
                    "user.tool_result".to_string(),
                    truncate_line(&results.join(" | "), 180),
                ))
            }
        }
        "result" => {
            let subtype = val.get("subtype").and_then(|v| v.as_str()).unwrap_or("done");
            let res = val
                .get("result")
                .and_then(|v| v.as_str())
                .map(|s| truncate_line(s, 140))
                .unwrap_or_default();
            Some((
                format!("result.{subtype}"),
                if res.is_empty() {
                    subtype.to_string()
                } else {
                    res
                },
            ))
        }
        _ => None,
    }
}

fn summarize_claude_tool_input(raw_name: &str, input: Option<&Value>) -> String {
    let Some(inp) = input else {
        return String::new();
    };
    match raw_name {
        "Bash" => inp
            .get("command")
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "Edit" | "MultiEdit" | "Write" | "Read" | "NotebookEdit" => inp
            .get("file_path")
            .or_else(|| inp.get("path"))
            .or_else(|| inp.get("notebook_path"))
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "Grep" | "Glob" => inp
            .get("pattern")
            .and_then(|v| v.as_str())
            .map(|s| truncate_line(s, 110))
            .unwrap_or_default(),
        "TodoWrite" => {
            let n = inp
                .get("todos")
                .and_then(|v| v.as_array())
                .map(Vec::len)
                .unwrap_or(0);
            format!("{n} todo item(s)")
        }
        _ => truncate_line(&inp.to_string(), 100),
    }
}

fn extract_claude_todo_items(input: Option<&Value>) -> Vec<String> {
    let Some(todos) = input.and_then(|i| i.get("todos")).and_then(|t| t.as_array()) else {
        return Vec::new();
    };
    todos
        .iter()
        .filter_map(|item| {
            let content = item.get("content").and_then(|v| v.as_str())?.trim();
            if content.is_empty() {
                return None;
            }
            let status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending");
            Some(format!("[{status}] {content}"))
        })
        .collect()
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return "ok".to_string();
    };
    if let Some(s) = c.as_str() {
        let t = truncate_line(s, 160);
        return if t.is_empty() { "ok".to_string() } else { t };
    }
    if let Some(arr) = c.as_array() {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return truncate_line(&joined.join(" "), 160);
        }
    }
    truncate_line(&c.to_string(), 160)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browseros::LocalBrowserOsEndpoint;
    use crate::types::EphemeralHarnessRunSpec;

    fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|idx| args.get(idx + 1))
            .map(String::as_str)
    }

    fn split_csv(val: &str) -> Vec<&str> {
        val.split(',').filter(|s| !s.is_empty()).collect()
    }

    #[test]
    fn claude_ephemeral_human_trier_uses_non_plan_mode_with_bash_and_browseros_mcp_while_denying_edits()
    {
        let prompt = "Run live black-box QA against http://127.0.0.1:4177";
        let spec = EphemeralHarnessRunSpec {
            model: "claude-sonnet-5-5:high".to_string(),
            prompt: prompt.to_string(),
            allow_web_research: false,
            allow_browseros: true,
            allow_shell: true,
            timeout_secs: 300,
        };
        let ep = LocalBrowserOsEndpoint::WslStdioBridge {
            node_exe: "/mnt/c/nvm4w/nodejs/node.exe".to_string(),
            bridge_path: "/home/tester/.local/share/browseros-neo-mcp/windows-bridge.cjs"
                .to_string(),
        };

        let args = build_claude_ephemeral_specialist_args(&spec, Some(&ep));

        assert_eq!(flag_value(&args, "--permission-mode"), Some("dontAsk"));
        assert!(
            !args.iter().any(|a| a == "plan"),
            "Human Trier must not launch in Claude plan mode: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "--safe-mode"),
            "Human Trier with BrowserOS MCP must omit --safe-mode: {args:?}"
        );

        let tools = split_csv(flag_value(&args, "--tools").expect("--tools missing"));
        for required in ["Read", "Grep", "Glob", "Bash"] {
            assert!(tools.contains(&required), "--tools missing `{required}`: {tools:?}");
        }

        let allowed = split_csv(
            flag_value(&args, "--allowedTools").expect("--allowedTools missing"),
        );
        for required in ["Read", "Grep", "Glob", "Bash", "mcp__browseros-neo__*"] {
            assert!(
                allowed.contains(&required),
                "--allowedTools missing `{required}`: {allowed:?}"
            );
        }

        let disallowed = split_csv(
            flag_value(&args, "--disallowedTools").expect("--disallowedTools missing"),
        );
        for blocked in [
            "Edit",
            "Write",
            "MultiEdit",
            "NotebookEdit",
            "mcp__browseros-neo__credentials",
            "mcp__browseros-neo__payment_cards",
            "mcp__browseros-neo__upload",
            "mcp__browseros-neo__run",
            "mcp__browseros-neo__evaluate_in_page",
        ] {
            assert!(
                disallowed.contains(&blocked),
                "--disallowedTools missing `{blocked}`: {disallowed:?}"
            );
        }
        assert!(
            !disallowed.contains(&"Bash"),
            "Human Trier with allow_shell=true must not disallow Bash: {disallowed:?}"
        );

        let mcp_cfg = flag_value(&args, "--mcp-config").expect("--mcp-config missing");
        assert!(mcp_cfg.contains("browseros-neo"));
        assert!(args.iter().any(|a| a == "--strict-mcp-config"));

        // Prompt must NEVER appear as a positional arg where variadic `--disallowedTools` can swallow it.
        assert!(
            !args.iter().any(|a| a == prompt),
            "prompt must be piped via stdin, never passed as positional argv: {args:?}"
        );
    }

    #[test]
    fn claude_ephemeral_human_trier_without_browseros_bridge_keeps_safe_mode_and_respects_allow_shell() {
        let spec = EphemeralHarnessRunSpec {
            model: "claude-sonnet-5-5".to_string(),
            prompt: "Verify local health and report BrowserOS bridge status".to_string(),
            allow_web_research: false,
            allow_browseros: true,
            allow_shell: true,
            timeout_secs: 180,
        };

        let args = build_claude_ephemeral_specialist_args(&spec, None);
        assert_eq!(flag_value(&args, "--permission-mode"), Some("dontAsk"));
        assert!(
            args.iter().any(|a| a == "--safe-mode"),
            "--safe-mode must remain enabled whenever browseros_mcp is None: {args:?}"
        );

        let allowed = split_csv(flag_value(&args, "--allowedTools").unwrap());
        assert!(allowed.contains(&"Bash"));
        assert!(!allowed.contains(&"mcp__browseros-neo__*"));

        let disallowed = split_csv(flag_value(&args, "--disallowedTools").unwrap());
        for blocked in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
            assert!(disallowed.contains(&blocked));
        }
        assert!(!disallowed.contains(&"Bash"));
    }

    #[test]
    fn claude_ephemeral_browseros_research_without_allow_shell_never_grants_bash() {
        let spec = EphemeralHarnessRunSpec {
            model: "claude-sonnet-5-5:medium".to_string(),
            prompt: "Research public docs using BrowserOS neo only".to_string(),
            allow_web_research: true,
            allow_browseros: true,
            allow_shell: false,
            timeout_secs: 180,
        };
        let ep = LocalBrowserOsEndpoint::WslStdioBridge {
            node_exe: "/mnt/c/nvm4w/nodejs/node.exe".to_string(),
            bridge_path: "/home/tester/.local/share/browseros-neo-mcp/windows-bridge.cjs"
                .to_string(),
        };

        // With BrowserOS MCP detected: MCP allowed, Bash STILL blocked.
        let with_mcp = build_claude_ephemeral_specialist_args(&spec, Some(&ep));
        assert!(!with_mcp.iter().any(|a| a == "--safe-mode"));
        let tools_mcp = split_csv(flag_value(&with_mcp, "--tools").unwrap());
        assert!(!tools_mcp.contains(&"Bash"), "Bash must not be in --tools: {tools_mcp:?}");
        let allowed_mcp = split_csv(flag_value(&with_mcp, "--allowedTools").unwrap());
        assert!(!allowed_mcp.contains(&"Bash"));
        assert!(allowed_mcp.contains(&"mcp__browseros-neo__*"));
        let disallowed_mcp = split_csv(flag_value(&with_mcp, "--disallowedTools").unwrap());
        assert!(disallowed_mcp.contains(&"Bash"));

        // Without BrowserOS MCP detected: --safe-mode enabled and Bash STILL blocked.
        let without_mcp = build_claude_ephemeral_specialist_args(&spec, None);
        assert!(without_mcp.iter().any(|a| a == "--safe-mode"));
        let tools_no = split_csv(flag_value(&without_mcp, "--tools").unwrap());
        assert!(!tools_no.contains(&"Bash"));
        let allowed_no = split_csv(flag_value(&without_mcp, "--allowedTools").unwrap());
        assert!(!allowed_no.contains(&"Bash"));
        let disallowed_no = split_csv(flag_value(&without_mcp, "--disallowedTools").unwrap());
        assert!(disallowed_no.contains(&"Bash"));
    }

    #[test]
    fn claude_ephemeral_plain_read_only_specialist_uses_non_plan_mode_and_blocks_bash_and_edits() {
        let prompt = "Audit read-only files without running shell commands";
        let spec = EphemeralHarnessRunSpec {
            model: "claude-haiku-5-5:low".to_string(),
            prompt: prompt.to_string(),
            allow_web_research: true,
            allow_browseros: false,
            allow_shell: false,
            timeout_secs: 180,
        };

        let args = build_claude_ephemeral_specialist_args(&spec, None);
        assert_eq!(flag_value(&args, "--permission-mode"), Some("dontAsk"));
        assert!(!args.iter().any(|a| a == "plan"));
        assert!(args.iter().any(|a| a == "--safe-mode"));

        let tools = split_csv(flag_value(&args, "--tools").unwrap());
        assert_eq!(tools, vec!["Read", "Grep", "Glob", "WebSearch", "WebFetch"]);

        let allowed = split_csv(flag_value(&args, "--allowedTools").unwrap());
        assert_eq!(allowed, vec!["Read", "Grep", "Glob", "WebSearch", "WebFetch"]);

        let disallowed = split_csv(flag_value(&args, "--disallowedTools").unwrap());
        for blocked in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"] {
            assert!(disallowed.contains(&blocked));
        }
        assert!(!args.iter().any(|a| a == prompt));
    }

    #[test]
    fn claude_side_consult_uses_non_plan_mode_denies_edits_and_bash_and_omits_positional_prompt() {
        let args = build_claude_side_consult_args("opus 5.5:medium");

        assert_eq!(flag_value(&args, "--permission-mode"), Some("dontAsk"));
        assert!(!args.iter().any(|a| a == "plan"));
        assert_eq!(flag_value(&args, "--effort"), Some("medium"));
        assert_eq!(flag_value(&args, "--tools"), Some("Read,Grep,Glob"));
        assert_eq!(flag_value(&args, "--allowedTools"), Some("Read,Grep,Glob"));

        let disallowed = split_csv(flag_value(&args, "--disallowedTools").unwrap());
        for blocked in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"] {
            assert!(disallowed.contains(&blocked));
        }
        // `--disallowedTools` is immediately followed by the next `--flag`, never a positional prompt.
        let dis_idx = args.iter().position(|a| a == "--disallowedTools").unwrap();
        assert!(
            args.get(dis_idx + 2).is_some_and(|next| next.starts_with("--")),
            "next token after `--disallowedTools <value>` must be a flag, not a positional prompt: {args:?}"
        );
    }

    #[test]
    fn claude_read_only_tool_filter_allows_safe_browseros_and_blocks_script_exec_and_edits() {
        for allowed in [
            "Read",
            "Grep",
            "Glob",
            "WebSearch",
            "WebFetch",
            "mcp__browseros-neo__tabs",
            "mcp__browseros-neo__navigate",
            "mcp__browseros-neo__snapshot",
            "mcp__browseros-neo__screenshot",
            "mcp__browseros-neo__act",
            "mcp__browseros-neo__read",
            "mcp__browseros-neo__wait",
        ] {
            assert!(is_claude_read_only_tool(allowed), "expected `{allowed}` allowed");
        }
        for blocked in [
            "Edit",
            "Write",
            "MultiEdit",
            "NotebookEdit",
            "Bash",
            "mcp__browseros-neo__credentials",
            "mcp__browseros-neo__payment_cards",
            "mcp__browseros-neo__upload",
            "mcp__browseros-neo__run",
            "mcp__browseros-neo__evaluate_in_page",
        ] {
            assert!(!is_claude_read_only_tool(blocked), "expected `{blocked}` blocked");
        }
    }
}
