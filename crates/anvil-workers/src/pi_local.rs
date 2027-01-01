use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anvil_projects::{
    ContextPolicy, DEFAULT_BUILDER_MODEL, EffectiveLaunchPermissions, HarnessKind, ProjectId,
    ThreadStatus, TrackedThread, WorkerId, WorkspaceBinding,
};

pub const DEFAULT_PI_MODEL: &str = DEFAULT_BUILDER_MODEL;
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
use tracing::warn;

use crate::error::{Result, WorkerError};
use crate::pi_sessions::{
    default_pi_sessions_root, discover_pi_external_sessions, extract_message_text, truncate_line,
};
use crate::ports::WorkerHarnessAdapter;
use crate::runtime::{
    AbortOnDrop, DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT, HarnessCapabilities,
    MAX_JSONL_LINE_BYTES, ManagedRuntimeState, PersistentStderrHandle, PersistentStdinWriter,
    collect_persistent_eof_diagnostics, combine_diagnostic_signal_text, read_line_bounded,
    reap_idle_eof_child, reap_managed_process_group, run_ephemeral_streaming_process,
    spawn_persistent_stderr_reader,
};
use crate::skills::{
    BuilderLaunchScope, apply_launch_scope_extra_env, resolve_skill_sources,
    stage_pi_ephemeral_run_agent_dir, stage_pi_isolated_agent_dir_with_mcp,
};
use crate::types::{
    BuilderQuestionItem, BuilderQuestionOption, BuilderUserInputResolution, CanonicalThreadEvent,
    DispatchMode, ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot, WorkspaceCheckResult,
    WorkspaceEvidence,
};
use crate::workspace::{
    init_local_git_workspace, inspect_local_workspace_diff, resolve_cli_binary,
    verify_local_workspace,
};

/// Zero-tool prompt-only `pi` extension that injects `stack-contract.md` into a named
/// `systemPromptOptions.sections.anvil_project_stack` slot on every `before_agent_start`,
/// preserving the LLM provider KV-cache prefix across turns while keeping the builder harness
/// cognitively clean (zero extra tools).
const ANVIL_STACK_EXTENSION_TS: &str = r#"import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const CONTRACT_PATH = path.join(path.dirname(fileURLToPath(import.meta.url)), "stack-contract.md");

export default function anvilProjectStack(pi: any) {
  pi.on("before_agent_start", (event: any) => {
    try {
      const content = fs.readFileSync(CONTRACT_PATH, "utf8").trim();
      if (content) {
        event.systemPromptOptions.sections.anvil_project_stack = content;
      } else {
        delete event.systemPromptOptions.sections.anvil_project_stack;
      }
    } catch {
      delete event.systemPromptOptions.sections.anvil_project_stack;
    }
  });
}
"#;

#[derive(Debug, Clone)]
struct PendingPiUiRequest {
    rpc_id: String,
    method: String,
}

struct ManagedPiProcess {
    child: Arc<Mutex<Child>>,
    pgid: Option<u32>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    pending_rpc: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    pending_user_input: Arc<Mutex<HashMap<String, PendingPiUiRequest>>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    launch_scope: BuilderLaunchScope,
    reader_task: tokio::task::JoinHandle<()>,
    stderr_task: Option<AbortOnDrop<()>>,
    req_seq: AtomicU64,
}

impl ManagedPiProcess {
    async fn send_rpc(&self, mut cmd: Value) -> Result<Value> {
        let req_id = format!("anvil-rpc-{}", self.req_seq.fetch_add(1, Ordering::SeqCst) + 1);
        let command_name = cmd
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        if let Some(obj) = cmd.as_object_mut() {
            obj.insert("id".to_string(), Value::String(req_id.clone()));
        }

        let (tx, rx) = oneshot::channel();
        {
            self.pending_rpc.lock().await.insert(req_id.clone(), tx);
        }

        if let Err(err) = self.stdin.write_json_line(&cmd).await {
            self.pending_rpc.lock().await.remove(&req_id);
            return Err(err);
        }

        let resp = match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(_)) => {
                self.pending_rpc.lock().await.remove(&req_id);
                return Err(WorkerError::Process(format!(
                    "pi RPC channel closed while waiting for `{command_name}`"
                )));
            }
            Err(_) => {
                self.pending_rpc.lock().await.remove(&req_id);
                return Err(WorkerError::Process(format!(
                    "timed out waiting for pi RPC `{command_name}`"
                )));
            }
        };

        if resp.get("success").and_then(|v| v.as_bool()) == Some(false) {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown RPC error")
                .to_string();
            return Err(WorkerError::RpcFailed {
                command: command_name,
                error: err,
            });
        }
        Ok(resp)
    }

    async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        !self.reader_task.is_finished()
            && !self.stdin.is_closed()
            && matches!(child.try_wait(), Ok(None))
    }

    async fn shutdown(&self) -> Result<()> {
        self.reader_task.abort();
        if let Some(t) = &self.stderr_task {
            t.abort();
        }
        self.stdin.abort();
        reap_managed_process_group(
            &self.child,
            &self.pgid_guard,
            self.pgid,
            Duration::from_secs(5),
        )
        .await
    }
}

impl Drop for ManagedPiProcess {
    fn drop(&mut self) {
        self.reader_task.abort();
        if let Some(t) = &self.stderr_task {
            t.abort();
        }
        self.stdin.abort();
        self.pgid_guard
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .kill_now();
    }
}

/// Real local `pi.dev` (`pi --mode rpc`) builder harness adapter for `worker_id = "local"`.
///
/// Runs one long-lived `pi --mode rpc` subprocess per active project inside its bound workspace
/// using an Anvil-owned `--session-dir` so user terminal sessions are never hijacked, while
/// reading `~/.pi/agent/sessions/--<encoded-cwd>--/*.jsonl` read-only for external awareness.
pub struct PiLocalAdapter {
    worker_id: WorkerId,
    pi_binary: PathBuf,
    managed_sessions_root: PathBuf,
    external_sessions_root: Option<PathBuf>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    processes: RwLock<HashMap<ProjectId, Arc<ManagedPiProcess>>>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    ephemeral_min_timeout_secs: u64,
    stdin_write_timeout: Duration,
}

impl PiLocalAdapter {
    pub fn new(managed_sessions_root: PathBuf) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        Self {
            worker_id: WorkerId::local(),
            pi_binary: resolve_cli_binary("ANVIL_PI_BIN", "pi"),
            managed_sessions_root,
            external_sessions_root: default_pi_sessions_root(),
            events_tx,
            raw_events_tx,
            processes: RwLock::new(HashMap::new()),
            launch_scopes: RwLock::new(HashMap::new()),
            ephemeral_min_timeout_secs: 30,
            stdin_write_timeout: DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT,
        }
    }

    pub fn with_pi_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.pi_binary = path.into();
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

    pub fn with_external_sessions_root(mut self, path: PathBuf) -> Self {
        self.external_sessions_root = Some(path);
        self
    }

    pub fn pi_binary(&self) -> &Path {
        &self.pi_binary
    }

    fn project_session_dir(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_sessions_root.join(project_id.as_str())
    }

    /// Ensure the prompt-only `anvil-stack-section.ts` extension exists inside the project's
    /// Anvil-owned session directory and return its path.
    async fn ensure_stack_extension_file(&self, project_id: &ProjectId) -> Result<PathBuf> {
        let session_dir = self.project_session_dir(project_id);
        tokio::fs::create_dir_all(&session_dir).await?;
        let ext_path = session_dir.join("anvil-stack-section.ts");
        let needs_write = match tokio::fs::read_to_string(&ext_path).await {
            Ok(existing) => existing != ANVIL_STACK_EXTENSION_TS,
            Err(_) => true,
        };
        if needs_write {
            tokio::fs::write(&ext_path, ANVIL_STACK_EXTENSION_TS).await?;
        }
        Ok(ext_path)
    }
}

#[async_trait]
impl WorkerHarnessAdapter for PiLocalAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Pi,
            transport: "pi-rpc-jsonl".to_string(),
            contract_injection: "before_agent_start_section".to_string(),
            native_follow_up_queue: true,
            supports_mid_turn_steer: true,
            native_plan_stream: false,
            side_thread_strategy: "pi --mode json --no-session --tools read,grep,find,ls".to_string(),
            default_model: DEFAULT_BUILDER_MODEL.to_string(),
            persist_external_sessions: None,
        }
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
        let _ext_path = self.ensure_stack_extension_file(project_id).await?;
        let session_dir = self.project_session_dir(project_id);
        let contract_path = session_dir.join("stack-contract.md");
        let tmp_path = session_dir.join(format!("stack-contract.{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&tmp_path, contract_markdown).await?;
        tokio::fs::rename(&tmp_path, &contract_path).await?;
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> Result<()> {
        validate_pi_launch_scope(&scope)?;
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
        let desired_model = normalize_pi_model(model);
        let (provider_opt, model_id) = split_provider_model(&desired_model);
        let (_staged_agent_dir, _) =
            stage_pi_ephemeral_run_agent_dir(&self.managed_sessions_root, None).map_err(|e| {
                WorkerError::Process(format!(
                    "failed to stage isolated ephemeral PI_CODING_AGENT_DIR (refusing unisolated fallback): {e}"
                ))
            })?;

        let mut cmd = Command::new(&self.pi_binary);
        cmd.arg("--mode")
            .arg("json")
            .arg("--no-session")
            .arg("--no-context-files")
            .arg("--no-skills")
            .arg("--no-mcp")
            .arg("--no-extensions")
            .arg("--no-prompt-templates")
            .arg("--tools")
            .arg("read,grep,find,ls")
            .arg("--agent-dir")
            .arg(_staged_agent_dir.path());
        if let Some(provider) = provider_opt {
            cmd.arg("--provider").arg(provider);
        }
        cmd.arg("--model")
            .arg(model_id)
            .arg("-p")
            .current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn pi side consultation ({}): {e}",
                self.pi_binary.display()
            ))
        })?;
        let mut acc = PiJsonStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(question.as_bytes().to_vec()),
            Duration::from_secs(45),
            |line| acc.push_line(line),
        )
        .await?;

        if let Some(err) = acc.assistant_err {
            let signal = combine_diagnostic_signal_text(&[&err, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "pi",
                Some(&desired_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "read-only side consultation failed: {}",
                truncate_line(&err, 240)
            )));
        }
        if summary.timed_out {
            return Err(WorkerError::Process(
                "read-only side consultation timed out after 45s".into(),
            ));
        }
        if acc.saw_agent_end {
            summary.check_result_exit("pi", acc.last_final_assistant.as_deref())?;
            if let Some(answer) = acc.last_final_assistant.as_deref() {
                return Ok(answer.to_string());
            }
        }
        if !acc.saw_agent_end
            || summary.exit_status.is_some_and(|s| !s.success())
            || !summary.stderr.trim().is_empty()
            || summary.stdin_write_err.is_some()
            || summary.stdout_read_err.is_some()
        {
            let detail =
                summary.failure_detail(acc.last_any_assistant.as_deref(), "an agent_end event");
            let signal_text = combine_diagnostic_signal_text(&[
                &summary.stderr,
                &summary.diag_stdout_excerpt,
                &detail,
            ]);
            if !signal_text.is_empty() {
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "pi",
                    Some(&desired_model),
                    &signal_text,
                    Some(1),
                    Some(1),
                );
            }
            return Err(WorkerError::Process(format!(
                "read-only side consultation failed: {detail}"
            )));
        }
        Ok("(side consultation completed with no assistant text)".to_string())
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
        let normalized_model = normalize_pi_model(&spec.model);
        let (provider_opt, model_id) = split_provider_model(&normalized_model);

        let browseros_endpoint = if spec.allow_browseros {
            crate::browseros::detect_local_browseros_neo()
        } else {
            None
        };
        let (_staged_agent_dir, browseros_mcp_loaded) = stage_pi_ephemeral_run_agent_dir(
            &self.managed_sessions_root,
            browseros_endpoint.as_ref(),
        )
        .map_err(|e| {
            WorkerError::Process(format!(
                "failed to stage isolated ephemeral PI_CODING_AGENT_DIR (refusing unisolated fallback): {e}"
            ))
        })?;

        let mut cmd = Command::new(&self.pi_binary);
        cmd.arg("--mode")
            .arg("json")
            .arg("--no-session")
            .arg("--no-context-files")
            .arg("--no-skills")
            .arg("--no-extensions")
            .arg("--no-prompt-templates")
            .arg("--agent-dir")
            .arg(_staged_agent_dir.path());
        if browseros_mcp_loaded {
            cmd.arg("--extension").arg("builtin:mcp");
        } else {
            cmd.arg("--no-mcp");
        }
        let mut tools: Vec<&str> = vec!["read", "grep", "find", "ls"];
        if spec.allow_web_research
            && let Some(web_ext) = discover_pi_web_access_extension()
        {
            cmd.arg("--extension").arg(web_ext);
            tools.extend([
                "web_search",
                "fetch_content",
                "get_search_content",
                "code_search",
            ]);
        }
        if browseros_mcp_loaded {
            tools.push("mcp__browseros_neo__*");
        }
        cmd.arg("--tools").arg(tools.join(","));
        if let Some(provider) = provider_opt {
            cmd.arg("--provider").arg(provider);
        }
        // Pipe prompt via stdin (`pi -p ...`) so >128 KiB prompts never hit E2BIG and prompts
        // starting with `-` are never parsed as CLI flags.
        cmd.arg("--model")
            .arg(model_id)
            .arg("-p")
            .current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let timeout_secs = spec
            .timeout_secs
            .clamp(self.ephemeral_min_timeout_secs, 900);
        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn pi ephemeral specialist ({}): {e}",
                self.pi_binary.display()
            ))
        })?;

        let mut acc = PiJsonStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(spec.prompt.as_bytes().to_vec()),
            Duration::from_secs(timeout_secs),
            |line| acc.push_line(line),
        )
        .await?;

        if let Some(err) = acc.assistant_err {
            let signal = combine_diagnostic_signal_text(&[&err, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "pi",
                Some(&normalized_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "pi ephemeral specialist failed: {}",
                err
            )));
        }
        if summary.timed_out && !acc.saw_agent_end {
            let last_hint =
                summary.failure_detail(acc.last_any_assistant.as_deref(), "a final response");
            return Err(WorkerError::Process(format!(
                "pi ephemeral specialist timed out after {timeout_secs}s before agent_end\n{last_hint}"
            )));
        }
        if !acc.saw_agent_end {
            let detail = summary.failure_detail(
                acc.last_any_assistant.as_deref(),
                "an agent_end event",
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
                        "pi",
                        Some(&normalized_model),
                        &signal_text,
                        Some(1),
                        Some(1),
                    );
                }
            }
            return Err(WorkerError::Process(format!(
                "pi ephemeral specialist incomplete: {detail}"
            )));
        }
        summary.check_result_exit("pi", acc.last_any_assistant.as_deref())?;
        if let Some(answer) = acc.last_final_assistant {
            return Ok(crate::types::EphemeralHarnessRunOutput {
                final_text: answer,
                resolved_model: Some(normalized_model),
                input_tokens: acc.in_tok,
                output_tokens: acc.out_tok,
                cached_input_tokens: acc.cached_tok,
            });
        }
        let pre_tool_hint = acc
            .last_any_assistant
            .as_deref()
            .map(|t| format!(" (last pre-tool narration: {})", t))
            .unwrap_or_default();
        let stderr_hint = if !summary.stderr.trim().is_empty() {
            format!(" (stderr: {})", summary.stderr)
        } else {
            String::new()
        };
        Err(WorkerError::Process(format!(
            "pi ephemeral specialist completed with no final assistant text{pre_tool_hint}{stderr_hint}"
        )))
    }

    async fn discover_external_sessions(
        &self,
        _project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let Some(root) = self.external_sessions_root.clone() else {
            return Ok(Vec::new());
        };
        let worker_id = self.worker_id.clone();
        let path = binding.path.clone();
        tokio::task::spawn_blocking(move || {
            discover_pi_external_sessions(&root, &worker_id, &path, max_sessions)
        })
        .await
        .map_err(|e| WorkerError::Process(format!("external session discovery join error: {e}")))?
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread> {
        let desired_model = normalize_pi_model(model);

        let desired_scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        validate_pi_launch_scope(&desired_scope)?;

        // Reuse existing live subprocess ONLY if pointing at the same workspace path, compatible scope,
        // and matching requested model (including thinking-level suffix). Never silently reuse an
        // incompatible worker, and refuse rather than killing an actively busy incompatible worker.
        let existing = self.processes.read().await.get(project_id).cloned();
        if let Some(existing) = existing {
            let (same_ws, model_compatible, is_busy, current_model, current_requested) = {
                let st = existing.state.read().await;
                let same_ws = st.workspace_path == binding.path;
                let existing_req = st
                    .requested_model
                    .as_deref()
                    .map(normalize_pi_model)
                    .unwrap_or_else(|| normalize_pi_model(&st.model));
                let model_compatible = existing_req == desired_model;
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
                    HarnessKind::Pi,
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
                    "pi worker for project `{project_id}` is busy on model `{current_model}` (requested `{}`) with access `{}`; refusing incompatible request for model `{desired_model}` with access `{}`",
                    current_requested.as_deref().unwrap_or(current_model.as_str()),
                    existing.launch_scope.access.as_str(),
                    desired_scope.access.as_str(),
                )));
            }
            existing.shutdown().await?;
            self.processes.write().await.remove(project_id);
        }

        let ws_path = PathBuf::from(&binding.path);
        if !ws_path.is_dir() {
            return Err(WorkerError::WorkspaceMissing(binding.path.clone()));
        }

        let session_dir = self.project_session_dir(project_id);
        let ext_path = self.ensure_stack_extension_file(project_id).await?;

        let (provider_opt, model_id) = split_provider_model(&desired_model);

        let mut cmd = Command::new(&self.pi_binary);
        cmd.arg("--mode")
            .arg("rpc")
            .arg("--session-dir")
            .arg(&session_dir)
            .arg("--extension")
            .arg(&ext_path)
            .arg("--name")
            .arg(format!("anvil-{project_id}"));
        let browseros_ep = if desired_scope.access.is_read_only() {
            crate::browseros::detect_local_browseros_neo()
        } else {
            None
        };
        let mut browseros_mcp_loaded = false;
        match desired_scope.context_policy {
            ContextPolicy::Strict | ContextPolicy::ProjectOnly => {
                if let Ok((agent_dir, mcp_written)) = stage_pi_isolated_agent_dir_with_mcp(
                    &self.managed_sessions_root,
                    project_id.as_str(),
                    browseros_ep.as_ref(),
                ) {
                    cmd.arg("--agent-dir").arg(agent_dir);
                    browseros_mcp_loaded = mcp_written;
                }
                cmd.arg("--no-context-files")
                    .arg("--no-skills")
                    .arg("--no-extensions")
                    .arg("--no-prompt-templates");
                if browseros_mcp_loaded {
                    cmd.arg("--extension").arg("builtin:mcp");
                } else {
                    cmd.arg("--no-mcp");
                }
            }
            ContextPolicy::HostDefault => {}
        }
        let mut web_ext_loaded = false;
        if desired_scope.access.is_read_only()
            && let Some(web_ext) = discover_pi_web_access_extension()
        {
            cmd.arg("--extension").arg(web_ext);
            web_ext_loaded = true;
        }
        for skill in resolve_skill_sources(Some(&ws_path), &desired_scope.skills) {
            cmd.arg("--skill").arg(skill.path);
        }
        let enforced_allowed_tools = pi_effective_allowed_tools_with_web(
            &desired_scope,
            web_ext_loaded,
            browseros_mcp_loaded,
        );
        if !enforced_allowed_tools.is_empty() {
            cmd.arg("--tools").arg(enforced_allowed_tools.join(","));
        }
        if !desired_scope.disallowed_tools.is_empty() {
            cmd.arg("--exclude-tools")
                .arg(desired_scope.disallowed_tools.join(","));
        }
        if let Some(provider) = provider_opt {
            cmd.arg("--provider").arg(provider);
        }
        cmd.arg("--model").arg(model_id);
        cmd.current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        apply_launch_scope_extra_env(&mut cmd, &desired_scope.extra_env);

        let mut child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn `{}` in `{}`: {e}",
                self.pi_binary.display(),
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
            .ok_or_else(|| WorkerError::Process("pi rpc stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::Process("pi rpc stdout unavailable".into()))?;
        let stderr = child.stderr.take();

        let stdin_writer = PersistentStdinWriter::spawn(
            "pi",
            stdin,
            Arc::clone(&pgid_guard),
            self.stdin_write_timeout,
        );
        let child_arc = Arc::new(Mutex::new(child));
        let pending_rpc: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_user_input: Arc<Mutex<HashMap<String, PendingPiUiRequest>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let effective_permissions = EffectiveLaunchPermissions {
            requested_access: desired_scope.access,
            effective_access: desired_scope.access,
            sandbox_mode: if desired_scope.access.is_read_only() {
                "read-only-tools".to_string()
            } else {
                "read-write".to_string()
            },
            permission_mode: if desired_scope.access.is_read_only() {
                "tools-restricted".to_string()
            } else {
                "default".to_string()
            },
            enforced_allowed_tools,
            enforced_disallowed_tools: desired_scope.disallowed_tools.clone(),
            enforced_context_policy: desired_scope.context_policy,
            enforced_owned_paths: desired_scope.owned_paths.clone(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        };
        let thread_id = format!("pi-{project_id}");
        let mut initial_state = ManagedRuntimeState::new(
            HarnessKind::Pi,
            thread_id,
            session_dir.to_string_lossy().into_owned(),
            desired_model.to_string(),
            binding.path.clone(),
        );
        initial_state.requested_model = Some(desired_model.clone());
        initial_state.effective_permissions = Some(effective_permissions);
        let state = Arc::new(RwLock::new(initial_state));

        let (stderr_task, stderr_handle) = match stderr {
            Some(err_pipe) => {
                let (task, handle) = spawn_persistent_stderr_reader(
                    err_pipe,
                    "pi",
                    project_id.clone(),
                    Arc::clone(&state),
                    self.events_tx.clone(),
                    false,
                );
                (Some(task), Some(handle))
            }
            None => (None, None),
        };

        let reader_task = spawn_pi_stdout_reader(
            project_id.clone(),
            self.worker_id.clone(),
            Arc::clone(&child_arc),
            Arc::clone(&pgid_guard),
            stdout,
            stderr_handle,
            Arc::clone(&pending_rpc),
            Arc::clone(&pending_user_input),
            Arc::clone(&state),
            self.events_tx.clone(),
            self.raw_events_tx.clone(),
        );

        let proc_handle = Arc::new(ManagedPiProcess {
            child: child_arc,
            pgid,
            pgid_guard,
            stdin: stdin_writer,
            pending_rpc,
            pending_user_input,
            state: Arc::clone(&state),
            launch_scope: desired_scope,
            reader_task,
            stderr_task,
            req_seq: AtomicU64::new(0),
        });

        // Query initial RPC state (`get_state`) to obtain authoritative `sessionId`, `sessionFile`, and resolved model!
        match proc_handle.send_rpc(json!({"type": "get_state"})).await {
            Ok(resp) => {
                if let Some(data) = resp.get("data") {
                    let mut st = state.write().await;
                    if let Some(sid) = data.get("sessionId").and_then(|v| v.as_str())
                        && !sid.trim().is_empty()
                    {
                        st.thread_id = sid.to_string();
                    }
                    if let Some(sfile) = data.get("sessionFile").and_then(|v| v.as_str())
                        && !sfile.trim().is_empty()
                    {
                        st.session_ref = sfile.to_string();
                    }
                    if let Some(m) = data.get("model") {
                        let prov = m.get("provider").and_then(|v| v.as_str()).unwrap_or("");
                        let mid = m.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        if !mid.is_empty() {
                            st.model = if prov.is_empty() {
                                mid.to_string()
                            } else {
                                format!("{prov}/{mid}")
                            };
                        }
                    }
                    st.is_busy = data
                        .get("isStreaming")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                }
            }
            Err(err) => {
                warn!(project = %project_id, "pi RPC get_state failed on startup: {err}");
                let _ = proc_handle.shutdown().await;
                return Err(err);
            }
        }

        self.processes
            .write()
            .await
            .insert(project_id.clone(), Arc::clone(&proc_handle));

        let st = state.read().await;
        let _ = self.events_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: st.thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Pi,
            model: st.model.clone(),
            requested_model: st.requested_model.clone(),
            session_ref: st.session_ref.clone(),
        });

        let mut tracked = TrackedThread::new_managed(
            st.thread_id.clone(),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Pi,
            st.session_ref.clone(),
            st.model.clone(),
        );
        tracked.requested_model = st.requested_model.clone();
        tracked.effective_permissions = st.effective_permissions.clone();
        tracked.status = if st.is_busy {
            ThreadStatus::Busy
        } else {
            ThreadStatus::Idle
        };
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
        let was_busy = st.is_busy;
        let rpc_cmd = match mode {
            DispatchMode::Prompt => {
                if was_busy {
                    // Never crash a busy pi thread: fall back safely to undisturbed `follow_up`.
                    json!({
                        "type": "prompt",
                        "message": message,
                        "streamingBehavior": "followUp"
                    })
                } else {
                    json!({
                        "type": "prompt",
                        "message": message
                    })
                }
            }
            DispatchMode::FollowUp => {
                if was_busy {
                    json!({
                        "type": "follow_up",
                        "message": message
                    })
                } else {
                    json!({
                        "type": "prompt",
                        "message": message
                    })
                }
            }
            DispatchMode::Steer => {
                if was_busy {
                    json!({
                        "type": "steer",
                        "message": message
                    })
                } else {
                    json!({
                        "type": "prompt",
                        "message": message
                    })
                }
            }
        };

        st.push_note(format!(
            "dispatched ({}): {}",
            mode.as_str(),
            truncate_line(message, 140)
        ));
        st.is_busy = true;
        let thread_id = st.thread_id.clone();
        drop(st);

        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id,
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Pi,
            event_type: "anvil_dispatch".to_string(),
            summary: format!("dispatch({}): {}", mode.as_str(), truncate_line(message, 140)),
            raw_json: json!({
                "type": "anvil_dispatch",
                "mode": mode.as_str(),
                "message": message,
            })
            .to_string(),
        });

        let resp = match proc_handle.send_rpc(rpc_cmd).await {
            Ok(resp) => resp,
            Err(err) => {
                if !was_busy {
                    proc_handle.state.write().await.is_busy = false;
                }
                return Err(err);
            }
        };
        let disposition = resp
            .get("data")
            .and_then(|d| d.get("disposition"))
            .and_then(|v| v.as_str())
            .unwrap_or("accepted")
            .to_string();
        Ok(disposition)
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
                    "no pending pi extension_ui_request `{request_id}` on project `{project_id}`"
                ))
            })?;

        let cancelled = matches!(resolution, BuilderUserInputResolution::Cancelled { .. });
        let reply = build_pi_extension_ui_response(&pending, &resolution);
        proc_handle.stdin.write_json_line(&reply).await?;

        let thread_id = {
            let mut st = proc_handle.state.write().await;
            st.push_note(if cancelled {
                format!("pi extension UI `{request_id}` cancelled")
            } else {
                format!("pi extension UI `{request_id}` answered")
            });
            st.thread_id.clone()
        };
        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Pi,
            event_type: "anvil_user_input_response".to_string(),
            summary: if cancelled {
                format!("cancelled pi prompt `{request_id}`")
            } else {
                format!("answered pi prompt `{request_id}`")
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
        let _ = tokio::time::timeout(
            Duration::from_millis(500),
            proc_handle.send_rpc(json!({"type": "abort"})),
        )
        .await;
        if let Err(err) = proc_handle.shutdown().await {
            let mut st = proc_handle.state.write().await;
            st.push_note(format!("pi abort termination unconfirmed: {err}"));
            return Err(err);
        }
        self.processes.write().await.remove(project_id);
        let (thread_id, last_text) = {
            let mut st = proc_handle.state.write().await;
            st.is_busy = false;
            st.active_tool = None;
            st.push_note("aborted by operator/feeder".to_string());
            (st.thread_id.clone(), st.last_assistant_text.clone())
        };
        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Pi,
            event_type: "anvil_abort".to_string(),
            summary: "aborted active builder run".to_string(),
            raw_json: json!({"type": "anvil_abort"}).to_string(),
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
        let _ = proc_handle.send_rpc(json!({"type": "clear_queue"})).await?;
        let mut st = proc_handle.state.write().await;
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
        }
        let st = proc_handle.state.read().await;
        Ok(Some(st.snapshot(project_id, &self.worker_id)))
    }

    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let entries: Vec<(ProjectId, Arc<ManagedPiProcess>)> = self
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
                st.push_note(format!("pi shutdown termination unconfirmed: {err}"));
                return Err(err);
            }
            self.processes.write().await.remove(project_id);
            let (was_busy, thread_id, last_text) = {
                let mut st = proc_handle.state.write().await;
                let b = st.is_busy;
                st.is_busy = false;
                st.active_tool = None;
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

fn is_pi_read_only_tool(tool: &str) -> bool {
    let lower = tool.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "read"
            | "grep"
            | "find"
            | "ls"
            | "web_search"
            | "fetch_content"
            | "get_search_content"
            | "code_search"
    ) {
        return true;
    }
    if let Some(rest) = lower
        .strip_prefix("mcp__browseros_neo__")
        .or_else(|| lower.strip_prefix("mcp__browseros-neo__"))
    {
        return !crate::browseros::BROWSEROS_RESEARCH_DISALLOWED_TOOLS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(rest));
    }
    false
}

fn discover_pi_web_access_extension() -> Option<PathBuf> {
    let base = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".pi/agent"))
        })?;
    let cand = base.join("npm/node_modules/pi-web-access/index.ts");
    cand.is_file().then_some(cand)
}

fn validate_pi_launch_scope(scope: &BuilderLaunchScope) -> Result<()> {
    if scope.access.is_read_only() {
        for tool in &scope.allowed_tools {
            if !is_pi_read_only_tool(tool) {
                return Err(WorkerError::InvalidArgument(format!(
                    "pi read-only launch scope cannot allow mutating tool `{tool}`"
                )));
            }
        }
    }
    Ok(())
}

fn pi_effective_allowed_tools_with_web(
    scope: &BuilderLaunchScope,
    web_ext_loaded: bool,
    browseros_mcp_loaded: bool,
) -> Vec<String> {
    if scope.access.is_read_only() {
        if scope.allowed_tools.is_empty() {
            let mut defaults = vec!["read".into(), "grep".into(), "find".into()];
            if web_ext_loaded {
                for web_tool in ["web_search", "fetch_content"] {
                    if !scope
                        .disallowed_tools
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(web_tool))
                    {
                        defaults.push(web_tool.into());
                    }
                }
            }
            if browseros_mcp_loaded {
                defaults.push("mcp__browseros_neo__*".into());
            }
            defaults
        } else {
            scope
                .allowed_tools
                .iter()
                .filter(|t| is_pi_read_only_tool(t))
                .cloned()
                .collect()
        }
    } else {
        scope.allowed_tools.clone()
    }
}

/// Extract `(total_input_tokens, output_tokens, cached_input_tokens)` from a `pi --mode rpc`
/// assistant `message_end` event.
pub fn extract_pi_message_usage(val: &Value) -> Option<(u64, u64, u64)> {
    if val.get("type").and_then(|v| v.as_str()) != Some("message_end") {
        return None;
    }
    let msg = val.get("message")?;
    if msg.get("role").and_then(|v| v.as_str()) != Some("assistant") {
        return None;
    }
    let u = msg.get("usage")?;
    let base_in = u
        .get("input")
        .or_else(|| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = u
        .get("cacheRead")
        .or_else(|| u.get("cache_read_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_write = u
        .get("cacheWrite")
        .or_else(|| u.get("cache_creation_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = u
        .get("output")
        .or_else(|| u.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_input = base_in
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    if total_input == 0 && output == 0 {
        return None;
    }
    Some((total_input, output, cache_read))
}

/// Pure JSONL parser mapping one `pi --mode rpc` stdout line into a canonical event (or `None` for responses/deltas).
pub fn parse_pi_rpc_event(
    project_id: &ProjectId,
    thread_id: &str,
    val: &Value,
) -> Option<CanonicalThreadEvent> {
    let ev_type = val.get("type").and_then(|v| v.as_str())?;
    match ev_type {
        "agent_start" | "turn_start" => Some(CanonicalThreadEvent::TurnStarted {
            project_id: project_id.clone(),
            thread_id: thread_id.to_string(),
        }),
        "tool_execution_start" => {
            let tool_call_id = val
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("tc")
                .to_string();
            let tool_name = val
                .get("toolName")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let args_summary = summarize_tool_args(val.get("args"));
            Some(CanonicalThreadEvent::ToolStarted {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                tool_call_id,
                tool_name,
                args_summary,
            })
        }
        "tool_execution_end" => {
            let tool_call_id = val
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("tc")
                .to_string();
            let tool_name = val
                .get("toolName")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let is_error = val.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
            let result_summary = val
                .get("result")
                .map(extract_message_text)
                .map(|t| truncate_line(&t, 160))
                .unwrap_or_default();
            Some(CanonicalThreadEvent::ToolFinished {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                tool_call_id,
                tool_name,
                is_error,
                result_summary,
            })
        }
        "message_end" => {
            let msg = val.get("message")?;
            if msg.get("role").and_then(|v| v.as_str()) != Some("assistant") {
                return None;
            }
            let text = extract_message_text(msg);
            if !text.is_empty() {
                return Some(CanonicalThreadEvent::AssistantMessage {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    text,
                });
            }
            let thinking = msg
                .get("content")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("thinking"))
                        .filter_map(|b| {
                            b.get("thinking")
                                .or_else(|| b.get("text"))
                                .and_then(|t| t.as_str())
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let clean = thinking.trim();
            if clean.is_empty() {
                return None;
            }
            Some(CanonicalThreadEvent::ReasoningUpdated {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                summary: truncate_line(clean, 320),
                is_final: true,
            })
        }
        "queue_update" => {
            let steering_count = val
                .get("steering")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let follow_up_count = val
                .get("followUp")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Some(CanonicalThreadEvent::QueueUpdated {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                steering_count,
                follow_up_count,
            })
        }
        "agent_settled" => {
            let aborted = val
                .get("aborted")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Some(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                aborted,
                last_assistant_text: None,
            })
        }
        "auto_retry_start" => {
            let now = Utc::now();
            let reason = val
                .get("errorMessage")
                .or_else(|| val.get("reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("provider retry backoff")
                .to_string();
            let attempt = val
                .get("attempt")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            let max_attempts = val
                .get("maxAttempts")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            let retry_delay_ms = val
                .get("delayMs")
                .or_else(|| val.get("retryDelayMs"))
                .and_then(|v| v.as_u64());
            let next_retry_at = retry_delay_ms
                .and_then(|ms| chrono::Duration::try_milliseconds(ms as i64).map(|d| now + d));
            Some(CanonicalThreadEvent::ProviderBackoff {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                backoff: anvil_projects::ProviderBackoffState {
                    reason,
                    attempt,
                    max_attempts,
                    retry_delay_ms,
                    next_retry_at,
                    updated_at: now,
                },
            })
        }
        "auto_retry_end" if val.get("success").and_then(|v| v.as_bool()) == Some(true) => {
            Some(CanonicalThreadEvent::ProviderBackoffCleared {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
            })
        }
        "auto_retry_end" if val.get("success").and_then(|v| v.as_bool()) == Some(false) => {
            let msg = val
                .get("finalError")
                .and_then(|v| v.as_str())
                .unwrap_or("pi auto-retry failed")
                .to_string();
            Some(CanonicalThreadEvent::Error {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                message: msg,
            })
        }
        _ => None,
    }
}

/// Summarize any substantive `pi --mode rpc` JSONL line for verbatim durable storage.
///
/// Returns `None` only for char-by-char streaming token/chunk deltas (`message_update`,
/// `tool_execution_update`) and successful `response` acks, so 100% of complete messages,
/// tool inputs/outputs, turns, queues, compactions, retries, errors, and settle boundaries
/// are stored verbatim without flooding storage with 1-char delta fragments.
pub fn summarize_pi_raw_event(val: &Value) -> Option<(String, String)> {
    let ev_type = val.get("type").and_then(|v| v.as_str())?;
    match ev_type {
        "message_update" | "tool_execution_update" => None,
        "response" => {
            if val.get("success").and_then(|v| v.as_bool()) == Some(false) {
                let cmd = val.get("command").and_then(|v| v.as_str()).unwrap_or("rpc");
                let err = val
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown error");
                Some((
                    "rpc_error".to_string(),
                    format!("rpc `{cmd}` error: {}", truncate_line(err, 160)),
                ))
            } else {
                None
            }
        }
        "tool_execution_start" => {
            let name = val.get("toolName").and_then(|v| v.as_str()).unwrap_or("tool");
            let args = summarize_tool_args(val.get("args"));
            Some((ev_type.to_string(), format!("tool {name}({args})")))
        }
        "tool_execution_end" => {
            let name = val.get("toolName").and_then(|v| v.as_str()).unwrap_or("tool");
            let is_err = val.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
            let res = val
                .get("result")
                .map(extract_message_text)
                .map(|t| truncate_line(&t, 160))
                .unwrap_or_default();
            let prefix = if is_err { "ERROR" } else { "ok" };
            Some((ev_type.to_string(), format!("tool {name} {prefix}: {res}")))
        }
        "message_start" => {
            let role = val
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(|v| v.as_str())
                .unwrap_or("message");
            Some((ev_type.to_string(), format!("{role} message started")))
        }
        "message_end" => {
            let msg = val.get("message");
            let role = msg
                .and_then(|m| m.get("role"))
                .and_then(|v| v.as_str())
                .unwrap_or("message");
            let text = msg
                .map(extract_message_text)
                .map(|t| truncate_line(&t, 180))
                .unwrap_or_default();
            Some((
                ev_type.to_string(),
                if text.is_empty() {
                    format!("{role} message completed")
                } else {
                    format!("{role}: {text}")
                },
            ))
        }
        "queue_update" => {
            let s = val
                .get("steering")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let f = val
                .get("followUp")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Some((
                ev_type.to_string(),
                format!("queue steering={s} follow_up={f}"),
            ))
        }
        "agent_settled" => {
            let aborted = val.get("aborted").and_then(|v| v.as_bool()).unwrap_or(false);
            Some((
                ev_type.to_string(),
                if aborted {
                    "agent settled (aborted)".to_string()
                } else {
                    "agent settled (idle)".to_string()
                },
            ))
        }
        other => Some((other.to_string(), other.replace('_', " "))),
    }
}

/// Pure parser mapping a blocking Pi `extension_ui_request` (`select`, `confirm`, `input`, `editor`)
/// into `(rpc_id, method, title, questions)`. Returns `None` for fire-and-forget UI notifications.
pub fn parse_pi_extension_ui_request(
    val: &Value,
) -> Option<(String, String, String, Vec<BuilderQuestionItem>)> {
    if val.get("type").and_then(|v| v.as_str()) != Some("extension_ui_request") {
        return None;
    }
    let rpc_id = val.get("id").and_then(|v| v.as_str())?.trim().to_string();
    if rpc_id.is_empty() {
        return None;
    }
    let method = val.get("method").and_then(|v| v.as_str())?.trim().to_string();
    let title = val
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Pi needs your input")
        .to_string();

    let question = match method.as_str() {
        "select" => {
            let options: Vec<BuilderQuestionOption> = val
                .get("options")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| BuilderQuestionOption {
                            label: s.to_string(),
                            description: None,
                            recommended: s.to_ascii_lowercase().contains("(recommended)"),
                        })
                        .collect()
                })
                .unwrap_or_default();
            BuilderQuestionItem {
                id: "q1".to_string(),
                header: Some("Selection".to_string()),
                question: title.clone(),
                options,
                multi_select: false,
                allow_other: true,
                is_secret: false,
            }
        }
        "confirm" => {
            let msg = val
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&title);
            BuilderQuestionItem {
                id: "q1".to_string(),
                header: Some(title.clone()),
                question: msg.to_string(),
                options: vec![
                    BuilderQuestionOption {
                        label: "Confirm".to_string(),
                        description: None,
                        recommended: true,
                    },
                    BuilderQuestionOption {
                        label: "Cancel".to_string(),
                        description: None,
                        recommended: false,
                    },
                ],
                multi_select: false,
                allow_other: false,
                is_secret: false,
            }
        }
        "input" | "editor" => {
            let hint = val
                .get("placeholder")
                .or_else(|| val.get("prefill"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let q = match hint {
                Some(h) => format!("{title} ({h})"),
                None => title.clone(),
            };
            BuilderQuestionItem {
                id: "q1".to_string(),
                header: Some("Input".to_string()),
                question: q,
                options: Vec::new(),
                multi_select: false,
                allow_other: true,
                is_secret: false,
            }
        }
        _ => return None,
    };
    Some((rpc_id, method, title, vec![question]))
}

fn build_pi_extension_ui_response(
    pending: &PendingPiUiRequest,
    resolution: &BuilderUserInputResolution,
) -> Value {
    match resolution {
        BuilderUserInputResolution::Cancelled { .. } => json!({
            "type": "extension_ui_response",
            "id": pending.rpc_id,
            "cancelled": true
        }),
        BuilderUserInputResolution::Answered { answers } => {
            let first = answers
                .first()
                .and_then(|a| a.answers.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if pending.method == "confirm" {
                let confirmed = matches!(
                    first.to_ascii_lowercase().as_str(),
                    "confirm" | "yes" | "y" | "ok" | "true" | "approve"
                );
                json!({
                    "type": "extension_ui_response",
                    "id": pending.rpc_id,
                    "confirmed": confirmed
                })
            } else {
                let joined = answers
                    .first()
                    .map(|a| a.answers.join(", "))
                    .unwrap_or_default();
                json!({
                    "type": "extension_ui_response",
                    "id": pending.rpc_id,
                    "value": joined
                })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_pi_stdout_reader(
    project_id: ProjectId,
    worker_id: WorkerId,
    child: Arc<Mutex<Child>>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdout: tokio::process::ChildStdout,
    stderr: Option<PersistentStderrHandle>,
    pending_rpc: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    pending_user_input: Arc<Mutex<HashMap<String, PendingPiUiRequest>>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        let mut stdout_read_err: Option<String> = None;
        let mut eof_after_line = false;
        // Split strictly on LF (`\n`), stripping optional `\r` (never splitting on U+2028/U+2029).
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
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            if buf.is_empty() {
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }
            if truncated {
                warn!(
                    project = %project_id,
                    bytes = total_read,
                    cap = MAX_JSONL_LINE_BYTES,
                    "pi stdout line exceeded bounded JSONL cap; skipping oversized line"
                );
                buf.clear();
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }
            let raw_json = String::from_utf8_lossy(&buf).into_owned();
            let Ok(val) = serde_json::from_slice::<Value>(&buf) else {
                buf.clear();
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            };
            buf.clear();

            let thread_id = state.read().await.thread_id.clone();

            if let Some((event_type, summary)) = summarize_pi_raw_event(&val) {
                let _ = raw_events_tx.send(RawHarnessEmit {
                    project_id: project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: worker_id.clone(),
                    harness_kind: HarnessKind::Pi,
                    event_type,
                    summary,
                    raw_json,
                });
            }

            if val.get("type").and_then(|v| v.as_str()) == Some("response") {
                if let Some(id) = val.get("id").and_then(|v| v.as_str())
                    && let Some(tx) = pending_rpc.lock().await.remove(id)
                {
                    let _ = tx.send(val);
                }
                continue;
            }

            if let Some((rpc_id, method, title, questions)) = parse_pi_extension_ui_request(&val) {
                let request_id = format!("pi-ui-{rpc_id}");
                pending_user_input.lock().await.insert(
                    request_id.clone(),
                    PendingPiUiRequest { rpc_id, method },
                );
                {
                    let mut st = state.write().await;
                    st.push_note(format!(
                        "awaiting pi extension UI: {}",
                        truncate_line(&title, 140)
                    ));
                }
                let _ = events_tx.send(CanonicalThreadEvent::UserInputRequested {
                    project_id: project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: worker_id.clone(),
                    harness_kind: HarnessKind::Pi,
                    request_id,
                    title,
                    questions,
                });
                continue;
            }

            if let Some((d_in, d_out, d_cached)) = extract_pi_message_usage(&val) {
                let model = {
                    let mut st = state.write().await;
                    st.record_token_delta(d_in, d_out, d_cached);
                    st.model.clone()
                };
                let _ = events_tx.send(CanonicalThreadEvent::TokenUsageReported {
                    project_id: project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: worker_id.clone(),
                    harness_kind: HarnessKind::Pi,
                    model,
                    input_tokens: d_in,
                    output_tokens: d_out,
                    cached_input_tokens: d_cached,
                });
            }

            let Some(mut canonical) = parse_pi_rpc_event(&project_id, &thread_id, &val) else {
                continue;
            };

            {
                let mut st = state.write().await;
                match &mut canonical {
                    CanonicalThreadEvent::TurnStarted { .. } => {
                        st.is_busy = true;
                        st.updated_at = Utc::now();
                    }
                    CanonicalThreadEvent::ToolStarted {
                        tool_name,
                        args_summary,
                        ..
                    } => {
                        st.is_busy = true;
                        st.active_tool = Some(tool_name.clone());
                        st.tool_calls_since_start += 1;
                        st.push_note(format!("tool {tool_name}({args_summary})"));
                    }
                    CanonicalThreadEvent::ToolFinished {
                        tool_name,
                        is_error,
                        result_summary,
                        ..
                    } => {
                        st.active_tool = None;
                        if *is_error {
                            st.push_note(format!("tool {tool_name} ERROR: {result_summary}"));
                        } else if !result_summary.is_empty() {
                            st.push_note(format!("tool {tool_name} ok: {result_summary}"));
                        }
                    }
                    CanonicalThreadEvent::ReasoningUpdated { summary, .. } => {
                        st.last_reasoning_summary = Some(truncate_line(summary, 320));
                    }
                    CanonicalThreadEvent::AssistantMessage { text, .. } => {
                        st.last_assistant_text = Some(text.clone());
                        st.push_note(format!("pi: {}", truncate_line(text, 200)));
                    }
                    CanonicalThreadEvent::QueueUpdated {
                        steering_count,
                        follow_up_count,
                        ..
                    } => {
                        st.pending_steering = *steering_count;
                        st.pending_follow_up = *follow_up_count;
                        st.updated_at = Utc::now();
                    }
                    CanonicalThreadEvent::ProviderBackoff { backoff, .. } => {
                        let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
                            "pi",
                            Some(&st.model),
                            &backoff.reason,
                            backoff.attempt,
                            backoff.max_attempts,
                            st.spawn_credential_stamp.as_deref(),
                        );
                        st.is_busy = true;
                        st.provider_backoff = Some(backoff.clone());
                        st.updated_at = Utc::now();
                        st.push_note(format!("provider backoff: {}", backoff.reason));
                    }
                    CanonicalThreadEvent::ProviderBackoffCleared { .. } => {
                        st.provider_backoff = None;
                        st.updated_at = Utc::now();
                    }
                    CanonicalThreadEvent::AgentSettled {
                        aborted,
                        last_assistant_text,
                        ..
                    } => {
                        st.is_busy = false;
                        st.provider_backoff = None;
                        st.active_tool = None;
                        *last_assistant_text = st.last_assistant_text.clone();
                        st.push_note(if *aborted {
                            "pi settled (aborted)".to_string()
                        } else {
                            "pi settled (idle)".to_string()
                        });
                    }
                    CanonicalThreadEvent::Error { message, .. } => {
                        let stderr_snap = stderr
                            .as_ref()
                            .map(PersistentStderrHandle::snapshot_lossy)
                            .unwrap_or_default();
                        let signal = combine_diagnostic_signal_text(&[message, &stderr_snap]);
                        if !signal.is_empty() {
                            let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
                                "pi",
                                Some(&st.model),
                                &signal,
                                Some(1),
                                Some(1),
                                st.spawn_credential_stamp.as_deref(),
                            );
                        }
                        st.is_busy = false;
                        st.provider_backoff = None;
                        st.active_tool = None;
                        st.push_note(format!("pi error: {message}"));
                    }
                    _ => {}
                }
            }

            let _ = events_tx.send(canonical);
            if stdout_read_err.is_some() {
                break;
            }
        }

        // Process exited: mark not busy, clear dangling RPC/UI waiters, and report crash if mid-turn.
        let (was_busy, tid, model, spawn_stamp) = {
            let mut st = state.write().await;
            let b = st.is_busy;
            st.is_busy = false;
            st.provider_backoff = None;
            st.active_tool = None;
            (
                b,
                st.thread_id.clone(),
                st.model.clone(),
                st.spawn_credential_stamp.clone(),
            )
        };
        pending_rpc.lock().await.clear();
        pending_user_input.lock().await.clear();
        if was_busy {
            let message = collect_persistent_eof_diagnostics(
                "pi",
                &model,
                &child,
                &pgid_guard,
                stderr.as_ref(),
                stdout_read_err.as_deref(),
                spawn_stamp.as_deref(),
            )
            .await;
            let _ = events_tx.send(CanonicalThreadEvent::Error {
                project_id,
                thread_id: tid,
                message,
            });
        } else {
            reap_idle_eof_child(&child, &pgid_guard).await;
        }
    })
}

fn summarize_tool_args(args: Option<&Value>) -> String {
    let Some(v) = args else {
        return String::new();
    };
    if let Some(obj) = v.as_object() {
        for key in ["command", "path", "file", "pattern", "query"] {
            if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                return truncate_line(s, 90);
            }
        }
        return truncate_line(&v.to_string(), 90);
    }
    truncate_line(&v.to_string(), 90)
}

/// Incremental JSONL accumulator for `pi --mode json -p` streams.
#[derive(Debug, Default)]
struct PiJsonStreamAccumulator {
    last_final_assistant: Option<String>,
    last_any_assistant: Option<String>,
    assistant_err: Option<String>,
    saw_agent_end: bool,
    in_tok: u64,
    out_tok: u64,
    cached_tok: u64,
}

impl PiJsonStreamAccumulator {
    fn is_non_final_assistant(msg: &Value) -> bool {
        let stop_non_final = matches!(
            msg.get("stopReason").and_then(|v| v.as_str()),
            Some("toolUse" | "tool_use" | "error" | "aborted")
        );
        let has_tool_call = msg
            .get("content")
            .and_then(|v| v.as_array())
            .is_some_and(|blocks| {
                blocks.iter().any(|b| {
                    matches!(
                        b.get("type").and_then(|v| v.as_str()),
                        Some("toolCall" | "tool_use")
                    )
                })
            });
        stop_non_final || has_tool_call
    }

    fn extract_assistant_error(msg: &Value) -> Option<String> {
        let stop = msg.get("stopReason").and_then(|v| v.as_str()).unwrap_or("");
        let err_msg = msg
            .get("errorMessage")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if matches!(stop, "error" | "aborted") || err_msg.is_some() {
            Some(
                err_msg
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("pi assistant stopped with stopReason={stop}")),
            )
        } else {
            None
        }
    }

    /// Feed one trimmed JSONL stdout line; returns `true` once `agent_end` arrives so callers
    /// can terminate promptly without stalling on grandchildren holding stdout/stderr FDs.
    fn push_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return false;
        };
        if let Some((di, do_, dc)) = extract_pi_message_usage(&val) {
            self.in_tok = self.in_tok.saturating_add(di);
            self.out_tok = self.out_tok.saturating_add(do_);
            self.cached_tok = self.cached_tok.saturating_add(dc);
        }
        match val.get("type").and_then(|v| v.as_str()) {
            Some("tool_execution_start" | "tool_execution_update" | "tool_execution_end") => {
                // Tool execution invalidates any pre-tool narration.
                self.last_final_assistant = None;
                false
            }
            Some("message_end") => {
                if let Some(msg) = val.get("message") {
                    match msg.get("role").and_then(|v| v.as_str()) {
                        Some("assistant") => {
                            let text = extract_message_text(msg);
                            if !text.is_empty() {
                                self.last_any_assistant = Some(text.clone());
                            }
                            if let Some(err) = Self::extract_assistant_error(msg) {
                                self.assistant_err = Some(err);
                                self.last_final_assistant = None;
                            } else if Self::is_non_final_assistant(msg) {
                                self.last_final_assistant = None;
                            } else if !text.is_empty() {
                                self.last_final_assistant = Some(text);
                                self.assistant_err = None;
                            }
                        }
                        Some("toolResult" | "tool") => {
                            self.last_final_assistant = None;
                        }
                        _ => {}
                    }
                }
                false
            }
            Some("agent_end") => {
                self.saw_agent_end = true;
                let mut saw_assistant_in_end = false;
                if let Some(msgs) = val.get("messages").and_then(|v| v.as_array()) {
                    for msg in msgs.iter().rev() {
                        match msg.get("role").and_then(|v| v.as_str()) {
                            Some("toolResult" | "tool") => {
                                self.last_final_assistant = None;
                                saw_assistant_in_end = true;
                                break;
                            }
                            Some("assistant") => {
                                saw_assistant_in_end = true;
                                let text = extract_message_text(msg);
                                if !text.is_empty() {
                                    self.last_any_assistant = Some(text.clone());
                                }
                                if let Some(err) = Self::extract_assistant_error(msg) {
                                    self.assistant_err = Some(err);
                                    self.last_final_assistant = None;
                                } else if Self::is_non_final_assistant(msg) {
                                    self.last_final_assistant = None;
                                } else {
                                    // Clean final assistant message clears any prior transient
                                    // retryable `stopReason: "error"`.
                                    self.assistant_err = None;
                                    if !text.is_empty() {
                                        self.last_final_assistant = Some(text);
                                    }
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                if !saw_assistant_in_end && self.last_final_assistant.is_some() {
                    self.assistant_err = None;
                }
                true
            }
            _ => false,
        }
    }
}

/// Normalize a Pi model string, routing bare Google AI Ultra Gemini pilot slugs
/// (`gemini-4-neon`, `gemini-4-hydrogen`, `gemini-4-carbon`, `gemini-3.5-flash-lite`, plus
/// optional `:<thinking>` suffixes) explicitly to the `google-ai-ultra` subscription provider.
pub fn normalize_pi_model(raw: &str) -> String {
    let mut trimmed = raw.trim();
    if let Some((head, rest)) = trimmed.split_once('/')
        && head.eq_ignore_ascii_case("pi")
    {
        trimmed = rest.trim();
    } else if let Some((head, rest)) = trimmed.split_once(':')
        && head.eq_ignore_ascii_case("pi")
        && !anvil_projects::is_valid_reasoning_effort(rest)
    {
        trimmed = rest.trim();
    }
    if trimmed.is_empty() {
        return DEFAULT_PI_MODEL.to_string();
    }
    if trimmed.contains('/') {
        return trimmed.to_string();
    }
    let (base, thinking_suffix) = match trimmed.split_once(':') {
        Some((b, t)) if !t.trim().is_empty() => (b.trim(), Some(t.trim())),
        _ => (trimmed, None),
    };
    let normalized_ultra = match base.to_ascii_lowercase().as_str() {
        "neon" | "gemini-4-neon" | "gemini 4 neon" => Some("google-ai-ultra/gemini-4-neon"),
        "hydrogen" | "gemini-4-hydrogen" | "gemini 4 hydrogen" => {
            Some("google-ai-ultra/gemini-4-hydrogen")
        }
        "carbon" | "gemini-4-carbon" | "gemini 4 carbon" => Some("google-ai-ultra/gemini-4-carbon"),
        "flash-lite" | "gemini-3.5-flash-lite" | "gemini-flash-lite-latest"
        | "gemini 3.5 flash-lite" => Some("google-ai-ultra/gemini-3.5-flash-lite"),
        _ => None,
    };
    if let Some(ultra_model) = normalized_ultra {
        return match thinking_suffix {
            Some(t) => format!("{ultra_model}:{t}"),
            None => ultra_model.to_string(),
        };
    }
    trimmed.to_string()
}

pub fn split_provider_model(raw: &str) -> (Option<&str>, &str) {
    let mut trimmed = raw.trim();
    if let Some((head, rest)) = trimmed.split_once('/')
        && head.eq_ignore_ascii_case("pi")
        && !rest.trim().is_empty()
    {
        trimmed = rest.trim();
    }
    if let Some((prov, id)) = trimmed.split_once('/')
        && !prov.is_empty()
        && !id.is_empty()
    {
        return (Some(prov), id);
    }
    (None, trimmed)
}
