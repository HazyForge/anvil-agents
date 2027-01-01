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
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
use tracing::warn;

use crate::codex_sessions::{default_codex_sessions_root, discover_codex_external_sessions};
use crate::error::{Result, WorkerError};
use crate::pi_sessions::truncate_line;
use crate::ports::WorkerHarnessAdapter;
use crate::registry::{
    AdmittedWorkloadCategory, DeferredFollowUpRecoveryRecord, WorkloadAdmissionHandle,
    persist_deferred_follow_up_recovery,
};
use crate::runtime::{
    AbortOnDrop, DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT, HarnessCapabilities,
    MAX_JSONL_LINE_BYTES, ManagedRuntimeState, PersistentStderrHandle, PersistentStdinWriter,
    TrackedTasks, collect_persistent_eof_diagnostics, combine_diagnostic_signal_text,
    read_line_bounded, reap_idle_eof_child, reap_managed_process_group,
    run_ephemeral_streaming_process, spawn_persistent_stderr_reader,
};
use crate::skills::{
    BuilderLaunchScope, apply_launch_scope_extra_env, stage_codex_ephemeral_run_home,
    stage_codex_isolated_home,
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

pub const DEFAULT_CODEX_MODEL: &str = "gpt-6.3-astra";

#[derive(Debug, Clone)]
enum PendingCodexInputKind {
    ToolRequestUserInput,
    McpFormElicitation {
        field_keys: Vec<String>,
        multi_select_keys: std::collections::HashSet<String>,
    },
}

#[derive(Debug, Clone)]
struct PendingCodexInput {
    jsonrpc_id: Value,
    kind: PendingCodexInputKind,
}

struct ManagedCodexProcess {
    child: Arc<Mutex<Child>>,
    pgid: Option<u32>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    stdin: PersistentStdinWriter,
    pending_rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    pending_user_input: Arc<Mutex<HashMap<String, PendingCodexInput>>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    base_model: String,
    desired_effort: Option<String>,
    launch_scope: BuilderLaunchScope,
    bg_tasks: TrackedTasks,
    reader_task: tokio::task::JoinHandle<()>,
    stderr_task: Option<AbortOnDrop<()>>,
    req_seq: Arc<AtomicU64>,
}

impl ManagedCodexProcess {
    async fn send_rpc(&self, method: &str, params: Value) -> Result<Value> {
        send_codex_jsonrpc(
            &self.stdin,
            &self.pending_rpc,
            &self.req_seq,
            method,
            params,
        )
        .await
    }

    async fn send_notification(&self, method: &str, params: Option<Value>) -> Result<()> {
        let mut msg = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params
            && let Some(obj) = msg.as_object_mut()
        {
            obj.insert("params".to_string(), p);
        }
        self.stdin.write_json_line(&msg).await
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

impl Drop for ManagedCodexProcess {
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

async fn send_codex_jsonrpc(
    stdin: &PersistentStdinWriter,
    pending_rpc: &Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    req_seq: &Arc<AtomicU64>,
    method: &str,
    params: Value,
) -> Result<Value> {
    let req_id = req_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": method,
        "params": params,
    });

    let (tx, rx) = oneshot::channel();
    {
        pending_rpc.lock().await.insert(req_id, tx);
    }

    if let Err(err) = stdin.write_json_line(&msg).await {
        pending_rpc.lock().await.remove(&req_id);
        return Err(err);
    }

    let resp = match tokio::time::timeout(Duration::from_secs(25), rx).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) => {
            pending_rpc.lock().await.remove(&req_id);
            return Err(WorkerError::Process(format!(
                "codex RPC channel closed while waiting for `{method}`"
            )));
        }
        Err(_) => {
            pending_rpc.lock().await.remove(&req_id);
            return Err(WorkerError::Process(format!(
                "timed out waiting for codex RPC `{method}`"
            )));
        }
    };

    if let Some(err_obj) = resp.get("error") {
        let err_msg = err_obj
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| err_obj.to_string());
        return Err(WorkerError::RpcFailed {
            command: method.to_string(),
            error: err_msg,
        });
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

/// Real local `codex` (`codex app-server --stdio`) builder harness adapter for `worker_id = "local"`.
///
/// Mirrors `PiLocalAdapter` cleanly behind [`WorkerHarnessAdapter`]:
/// - Speaks JSON-RPC 2.0 (`initialize`, `thread/start`, `thread/inject_items`, `turn/start`, `turn/steer`, `turn/interrupt`).
/// - Injects `stack-contract.md` via `developerInstructions` on thread start and KV-cache-preserving
///   mid-thread `thread/inject_items` developer messages whenever the lease/stack changes (zero extra tools).
/// - Emulates follow-up queuing inside Layer 2 (`ManagedRuntimeState::queued_follow_ups`), automatically
///   draining queued follow-ups on `turn/completed` before emitting `AgentSettled`.
/// - Captures 100% of substantive notifications verbatim via `subscribe_raw()`, plus native `PlanUpdated`.
/// - Uses `codex exec --json --ephemeral --sandbox read-only` for zero-disturbance side consultation.
pub struct CodexLocalAdapter {
    worker_id: WorkerId,
    codex_binary: PathBuf,
    managed_contracts_root: PathBuf,
    external_sessions_root: Option<PathBuf>,
    persist_sessions: AtomicBool,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    processes: RwLock<HashMap<ProjectId, Arc<ManagedCodexProcess>>>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    admission: Arc<std::sync::RwLock<Option<WorkloadAdmissionHandle>>>,
    ephemeral_min_timeout_secs: u64,
    stdin_write_timeout: Duration,
}

impl CodexLocalAdapter {
    pub fn new(managed_contracts_root: PathBuf) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        // Default ON (`persist_sessions = true` -> `ephemeral = false`) so Anvil projects appear
        // in the Codex app/CLI session list unless explicitly disabled via toggle or env override.
        let default_persist = match std::env::var("ANVIL_CODEX_PERSIST_SESSIONS") {
            Ok(v) if !v.trim().is_empty() => {
                !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
            }
            _ => match std::env::var("ANVIL_CODEX_EPHEMERAL") {
                Ok(v) if !v.trim().is_empty() => {
                    !matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
                }
                _ => true,
            },
        };
        Self {
            worker_id: WorkerId::local(),
            codex_binary: resolve_cli_binary("ANVIL_CODEX_BIN", "codex"),
            managed_contracts_root,
            external_sessions_root: default_codex_sessions_root(),
            persist_sessions: AtomicBool::new(default_persist),
            events_tx,
            raw_events_tx,
            processes: RwLock::new(HashMap::new()),
            launch_scopes: RwLock::new(HashMap::new()),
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

    pub fn with_persist_sessions(self, persist: bool) -> Self {
        self.persist_sessions.store(persist, Ordering::SeqCst);
        self
    }

    pub fn persist_sessions(&self) -> bool {
        self.persist_sessions.load(Ordering::SeqCst)
    }

    pub fn with_codex_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.codex_binary = path.into();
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

    pub fn codex_binary(&self) -> &Path {
        &self.codex_binary
    }

    fn project_contract_path(&self, project_id: &ProjectId) -> PathBuf {
        self.managed_contracts_root
            .join(project_id.as_str())
            .join("stack-contract.md")
    }

    async fn read_contract_if_present(&self, project_id: &ProjectId) -> Option<String> {
        let path = self.project_contract_path(project_id);
        tokio::fs::read_to_string(&path)
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

#[async_trait]
impl WorkerHarnessAdapter for CodexLocalAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Codex,
            transport: "codex-app-server-jsonrpc2".to_string(),
            contract_injection: "developer_instructions_and_inject_items".to_string(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: true,
            side_thread_strategy: "codex exec --json --ephemeral --sandbox read-only".to_string(),
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            persist_external_sessions: Some(self.persist_sessions()),
        }
    }

    fn attach_admission_handle(&self, handle: WorkloadAdmissionHandle) {
        *self.admission.write().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    async fn set_persist_external_sessions(&self, persist: bool) -> Result<bool> {
        let prev = self.persist_sessions.swap(persist, Ordering::SeqCst);
        if prev != persist {
            // Shut down idle Codex processes so their next turn immediately uses the updated
            // `ephemeral` setting without interrupting any active busy build.
            let candidates: Vec<(ProjectId, Arc<ManagedCodexProcess>)> = self
                .processes
                .read()
                .await
                .iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect();
            let mut idle_procs = Vec::new();
            for (pid, proc_handle) in candidates {
                if !proc_handle.state.read().await.is_busy {
                    idle_procs.push((pid, proc_handle));
                }
            }
            for (pid, proc_handle) in idle_procs {
                if proc_handle.shutdown().await.is_ok() {
                    let mut map = self.processes.write().await;
                    if map
                        .get(&pid)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &proc_handle))
                    {
                        map.remove(&pid);
                    }
                }
            }
        }
        Ok(true)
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

        let trimmed = contract_markdown.trim().to_string();
        if trimmed.is_empty() {
            return Ok(());
        }

        // If a live Codex thread is already running and the contract changed, append a KV-cache-
        // preserving developer message via `thread/inject_items` (zero extra tools!).
        let proc_handle = self.processes.read().await.get(project_id).cloned();
        if let Some(proc_handle) = proc_handle
            && proc_handle.is_alive().await
        {
            let (needs_inject, thread_id) = {
                let st = proc_handle.state.read().await;
                (
                    st.last_injected_contract.as_deref() != Some(trimmed.as_str()),
                    st.thread_id.clone(),
                )
            };
            if needs_inject {
                let res = proc_handle
                    .send_rpc(
                        "thread/inject_items",
                        json!({
                            "threadId": thread_id,
                            "items": [{
                                "type": "message",
                                "role": "developer",
                                "content": [{
                                    "type": "input_text",
                                    "text": trimmed,
                                }]
                            }]
                        }),
                    )
                    .await;
                match res {
                    Ok(_) => {
                        let mut st = proc_handle.state.write().await;
                        st.last_injected_contract = Some(trimmed.clone());
                        let _ = self.raw_events_tx.send(RawHarnessEmit {
                            project_id: project_id.clone(),
                            thread_id: st.thread_id.clone(),
                            worker_id: self.worker_id.clone(),
                            harness_kind: HarnessKind::Codex,
                            event_type: "anvil_contract_injected".to_string(),
                            summary: format!(
                                "injected developer stack contract ({} chars)",
                                trimmed.len()
                            ),
                            raw_json: json!({
                                "type": "anvil_contract_injected",
                                "method": "thread/inject_items",
                                "contract": trimmed,
                            })
                            .to_string(),
                        });
                    }
                    Err(err) => {
                        warn!(project = %project_id, "codex thread/inject_items failed: {err}");
                    }
                }
            }
        }
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> Result<()> {
        validate_codex_launch_scope(&scope)?;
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
        let (codex_base_model, codex_effort) = normalize_codex_model_and_effort(model);
        let _staged_home =
            stage_codex_ephemeral_run_home(&self.managed_contracts_root, false, false).map_err(
                |e| {
                    WorkerError::Process(format!(
                        "failed to stage isolated ephemeral CODEX_HOME (refusing unisolated fallback): {e}"
                    ))
                },
            )?;
        let mut cmd = Command::new(&self.codex_binary);
        cmd.args(build_codex_ephemeral_exec_args(
            CodexEphemeralSandbox::ReadOnly {
                workspace_path: &ws_path,
            },
            &codex_base_model,
            codex_effort.as_deref(),
        ))
        .env("CODEX_HOME", _staged_home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn codex side consultation ({}): {e}",
                self.codex_binary.display()
            ))
        })?;
        let mut acc = CodexExecStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(question.as_bytes().to_vec()),
            Duration::from_secs(45),
            |line| acc.push_line(line),
        )
        .await?;

        if let Some(err_msg) = acc.turn_error {
            let signal = combine_diagnostic_signal_text(&[&err_msg, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "codex",
                Some(&codex_base_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "codex side consultation failed: {}",
                truncate_line(&err_msg, 240)
            )));
        }
        if summary.timed_out {
            return Err(WorkerError::Process(
                "codex read-only side consultation timed out after 45s".into(),
            ));
        }
        if acc.saw_turn_completed {
            summary.check_result_exit("codex", acc.last_final_agent_message.as_deref())?;
            if let Some(answer) = acc.last_final_agent_message.as_deref() {
                return Ok(answer.to_string());
            }
        }
        if !acc.saw_turn_completed
            || summary.exit_status.is_some_and(|s| !s.success())
            || !summary.stderr.trim().is_empty()
            || summary.stdin_write_err.is_some()
            || summary.stdout_read_err.is_some()
        {
            let detail = summary.failure_detail(
                acc.last_any_agent_message.as_deref(),
                "a turn.completed event",
            );
            let signal_text = combine_diagnostic_signal_text(&[
                &summary.stderr,
                &summary.diag_stdout_excerpt,
                &detail,
            ]);
            if !signal_text.is_empty() {
                let _ = anvil_cli_runtime::record_builder_quota_signal(
                    "codex",
                    Some(&codex_base_model),
                    &signal_text,
                    Some(1),
                    Some(1),
                );
            }
            return Err(WorkerError::Process(format!(
                "codex side consultation failed: {detail}"
            )));
        }
        Ok("(codex side consultation completed with no assistant text)".to_string())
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
        let (codex_base_model, codex_effort) = normalize_codex_model_and_effort(&spec.model);
        let _staged_home = stage_codex_ephemeral_run_home(
            &self.managed_contracts_root,
            spec.allow_web_research,
            spec.allow_browseros,
        )
        .map_err(|e| {
            WorkerError::Process(format!(
                "failed to stage isolated ephemeral CODEX_HOME (refusing unisolated fallback): {e}"
            ))
        })?;

        let mut cmd = Command::new(&self.codex_binary);
        if spec.allow_browseros {
            // BrowserOS / Human Trier runs need loopback & network access (local preview servers
            // such as `127.0.0.1:3410` and BrowserOS neo / CDP on `127.0.0.1:44018`) WITHOUT
            // allowing writes to the project workspace. Root `workspace-write` strictly at a
            // fresh per-run throwaway directory under `_staged_home.run_dir()` (auto-deleted on
            // drop) and exclude `/tmp` & `$TMPDIR` so even `/tmp`-hosted workspaces stay read-only.
            let sandbox_cwd = _staged_home.run_dir().join("sandbox-cwd");
            let sandbox_tmp = sandbox_cwd.join(".tmp");
            std::fs::create_dir_all(&sandbox_tmp).map_err(|e| {
                WorkerError::Process(format!(
                    "failed to stage isolated codex sandbox working directory `{}`: {e}",
                    sandbox_cwd.display()
                ))
            })?;
            cmd.args(build_codex_ephemeral_exec_args(
                CodexEphemeralSandbox::LoopbackIsolated {
                    sandbox_cwd: &sandbox_cwd,
                },
                &codex_base_model,
                codex_effort.as_deref(),
            ))
            .env("TMPDIR", &sandbox_tmp);
        } else {
            cmd.args(build_codex_ephemeral_exec_args(
                CodexEphemeralSandbox::ReadOnly {
                    workspace_path: &ws_path,
                },
                &codex_base_model,
                codex_effort.as_deref(),
            ));
        }
        cmd.env("CODEX_HOME", _staged_home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);

        let timeout_secs = spec
            .timeout_secs
            .clamp(self.ephemeral_min_timeout_secs, 900);
        let child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn codex ephemeral specialist ({}): {e}",
                self.codex_binary.display()
            ))
        })?;

        let mut acc = CodexExecStreamAccumulator::default();
        let summary = run_ephemeral_streaming_process(
            child,
            Some(spec.prompt.as_bytes().to_vec()),
            Duration::from_secs(timeout_secs),
            |line| acc.push_line(line),
        )
        .await?;

        let resolved_model = match codex_effort {
            Some(ref e) => format!("{codex_base_model}:{e}"),
            None => codex_base_model,
        };
        if let Some(err_msg) = acc.turn_error {
            let signal = combine_diagnostic_signal_text(&[&err_msg, &summary.stderr]);
            let _ = anvil_cli_runtime::record_builder_quota_signal(
                "codex",
                Some(&resolved_model),
                &signal,
                Some(1),
                Some(1),
            );
            return Err(WorkerError::Process(format!(
                "codex ephemeral specialist failed: {}",
                err_msg
            )));
        }
        if summary.timed_out && !acc.saw_turn_completed {
            let last_hint =
                summary.failure_detail(acc.last_any_agent_message.as_deref(), "a final response");
            return Err(WorkerError::Process(format!(
                "codex ephemeral specialist timed out after {timeout_secs}s before turn.completed\n{last_hint}"
            )));
        }
        if !acc.saw_turn_completed {
            let detail = summary.failure_detail(
                acc.last_any_agent_message.as_deref(),
                "a turn.completed event",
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
                        "codex",
                        Some(&resolved_model),
                        &signal_text,
                        Some(1),
                        Some(1),
                    );
                }
            }
            return Err(WorkerError::Process(format!(
                "codex ephemeral specialist incomplete: {detail}"
            )));
        }
        summary.check_result_exit("codex", acc.last_any_agent_message.as_deref())?;
        if let Some(answer) = acc.last_final_agent_message {
            return Ok(crate::types::EphemeralHarnessRunOutput {
                final_text: answer,
                resolved_model: Some(resolved_model),
                input_tokens: acc.in_tok,
                output_tokens: acc.out_tok,
                cached_input_tokens: acc.cached_tok,
            });
        }
        let pre_tool_hint = acc
            .last_any_agent_message
            .as_deref()
            .map(|t| format!(" (last pre-tool narration: {})", t))
            .unwrap_or_default();
        let stderr_hint = if !summary.stderr.trim().is_empty() {
            format!(" (stderr: {})", summary.stderr)
        } else {
            String::new()
        };
        Err(WorkerError::Process(format!(
            "codex ephemeral specialist completed with no assistant text{pre_tool_hint}{stderr_hint}"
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
            discover_codex_external_sessions(&root, &worker_id, &path, max_sessions)
        })
        .await
        .map_err(|e| WorkerError::Process(format!("codex external discovery join error: {e}")))?
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread> {
        let (codex_base_model, codex_effort) = normalize_codex_model_and_effort(model);
        let codex_model = normalize_codex_model(model);

        let desired_scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        validate_codex_launch_scope(&desired_scope)?;

        let existing = self.processes.read().await.get(project_id).cloned();
        if let Some(existing) = existing {
            let current_cred_stamp =
                anvil_cli_runtime::credential_stamp_for_harness_model("codex", Some(&codex_model));
            let (
                same_ws,
                model_compatible,
                is_busy,
                current_model,
                current_requested,
                credentials_fresh,
            ) = {
                let st = existing.state.read().await;
                let same_ws = st.workspace_path == binding.path;
                let existing_req = st
                    .requested_model
                    .as_deref()
                    .map(normalize_codex_model)
                    .unwrap_or_else(|| normalize_codex_model(&st.model));
                let model_compatible = existing_req == codex_model;
                let credentials_fresh = match (&st.spawn_credential_stamp, &current_cred_stamp) {
                    (Some(spawned), Some(curr)) => spawned == curr,
                    (None, Some(_)) => false,
                    _ => true,
                };
                (
                    same_ws,
                    model_compatible,
                    st.is_busy,
                    st.model.clone(),
                    st.requested_model.clone(),
                    credentials_fresh,
                )
            };
            let scope_compatible = !existing
                .launch_scope
                .requires_respawn_compared_to(&desired_scope);
            let alive = existing.is_alive().await;
            if same_ws && scope_compatible && model_compatible && credentials_fresh && alive {
                let st = existing.state.read().await;
                let mut t = TrackedThread::new_managed(
                    st.thread_id.clone(),
                    project_id.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Codex,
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
                    "codex worker for project `{project_id}` is busy on model `{current_model}` (requested `{}`) with access `{}`; refusing incompatible request for model `{codex_model}` with access `{}`",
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

        let mut cmd = Command::new(&self.codex_binary);
        cmd.arg("app-server")
            .arg("--stdio")
            .current_dir(&ws_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        if desired_scope.context_policy != ContextPolicy::HostDefault
            && let Ok(staged_home) = stage_codex_isolated_home(
                &self.managed_contracts_root,
                project_id,
                &desired_scope,
                &ws_path,
            )
        {
            cmd.env("CODEX_HOME", staged_home);
        }
        apply_launch_scope_extra_env(&mut cmd, &desired_scope.extra_env);

        let mut child = cmd.spawn().map_err(|e| {
            WorkerError::Process(format!(
                "failed to spawn `{}` in `{}`: {e}",
                self.codex_binary.display(),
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
            .ok_or_else(|| WorkerError::Process("codex app-server stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::Process("codex app-server stdout unavailable".into()))?;
        let stderr = child.stderr.take();

        let stdin_writer = PersistentStdinWriter::spawn(
            "codex",
            stdin,
            Arc::clone(&pgid_guard),
            self.stdin_write_timeout,
        );
        let pending_rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_user_input: Arc<Mutex<HashMap<String, PendingCodexInput>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let req_seq = Arc::new(AtomicU64::new(0));
        let bg_tasks = TrackedTasks::new();
        let child_arc = Arc::new(Mutex::new(child));
        let initial_contract = self.read_contract_if_present(project_id).await;

        let effective_permissions = codex_effective_permissions(&self.worker_id, &desired_scope);
        let mut initial_state = ManagedRuntimeState::new(
            HarnessKind::Codex,
            format!("codex-{project_id}"),
            binding.path.clone(),
            codex_model.clone(),
            binding.path.clone(),
        );
        initial_state.requested_model = Some(codex_model.clone());
        initial_state.effective_permissions = Some(effective_permissions.clone());
        let state = Arc::new(RwLock::new(initial_state));

        let (stderr_task, stderr_handle) = match stderr {
            Some(err_pipe) => {
                let (task, handle) = spawn_persistent_stderr_reader(
                    err_pipe,
                    "codex",
                    project_id.clone(),
                    Arc::clone(&state),
                    self.events_tx.clone(),
                    true,
                );
                (Some(task), Some(handle))
            }
            None => (None, None),
        };

        let reader_task = spawn_codex_stdout_reader(CodexReaderCtx {
            project_id: project_id.clone(),
            worker_id: self.worker_id.clone(),
            child: Arc::clone(&child_arc),
            pgid_guard: Arc::clone(&pgid_guard),
            contract_path: self.project_contract_path(project_id),
            recovery_path: self.deferred_follow_up_recovery_path(project_id),
            admission: Arc::clone(&self.admission),
            stdin: stdin_writer.clone(),
            stderr: stderr_handle,
            pending_rpc: Arc::clone(&pending_rpc),
            pending_user_input: Arc::clone(&pending_user_input),
            req_seq: Arc::clone(&req_seq),
            bg_tasks: bg_tasks.clone(),
            state: Arc::clone(&state),
            base_model: codex_base_model.clone(),
            desired_effort: codex_effort.clone(),
            launch_scope: desired_scope.clone(),
            events_tx: self.events_tx.clone(),
            raw_events_tx: self.raw_events_tx.clone(),
        }, stdout);

        let proc_handle = Arc::new(ManagedCodexProcess {
            child: child_arc,
            pgid,
            pgid_guard,
            stdin: stdin_writer,
            pending_rpc,
            pending_user_input,
            state: Arc::clone(&state),
            base_model: codex_base_model.clone(),
            desired_effort: codex_effort.clone(),
            launch_scope: desired_scope.clone(),
            bg_tasks,
            reader_task,
            stderr_task,
            req_seq,
        });

        // 1. JSON-RPC 2.0 Handshake: `initialize` -> `initialized`
        if let Err(err) = proc_handle
            .send_rpc(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "anvil-agents",
                        "title": "Anvil Agents Project Floor",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "experimentalApi": true
                    }
                }),
            )
            .await
        {
            let _ = proc_handle.shutdown().await;
            return Err(err);
        }
        if let Err(err) = proc_handle.send_notification("initialized", None).await {
            let _ = proc_handle.shutdown().await;
            return Err(err);
        }

        // 2. Start dedicated managed Codex thread with initial `developerInstructions` stack contract.
        // Read-write brokered leases use `danger-full-access` (matching pi/claude/agy) so linked
        // git worktrees, `.git` commits, and shared `CARGO_TARGET_DIR` caches are writable;
        // read-only leases stay strictly sandboxed in `read-only`.
        let sandbox_mode = if desired_scope.access.is_read_only() {
            "read-only"
        } else {
            "danger-full-access"
        };
        let mut start_params = json!({
            "cwd": binding.path,
            "model": codex_base_model,
            "approvalPolicy": "never",
            "sandbox": sandbox_mode,
            "ephemeral": !self.persist_sessions(),
        });
        if let Some(ref effort) = codex_effort
            && let Some(obj) = start_params.as_object_mut()
        {
            obj.insert(
                "config".to_string(),
                json!({
                    "model_reasoning_effort": effort,
                }),
            );
        }
        if let Some(ref contract) = initial_contract
            && let Some(obj) = start_params.as_object_mut()
        {
            obj.insert(
                "developerInstructions".to_string(),
                Value::String(contract.clone()),
            );
        }

        match proc_handle.send_rpc("thread/start", start_params).await {
            Ok(result) => {
                let confirmed_model = result
                    .get("model")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let confirmed_effort = result
                    .get("reasoningEffort")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                // Fail-closed no-substitution check: never silently accept a downgraded model or effort.
                if !model.trim().is_empty()
                    && let Some(actual_m) = confirmed_model
                    && !actual_m.eq_ignore_ascii_case(&codex_base_model)
                {
                    let _ = proc_handle.shutdown().await;
                    return Err(WorkerError::Process(format!(
                        "codex substituted model `{actual_m}` instead of requested `{codex_base_model}` — refusing silent model substitution"
                    )));
                }
                if let Some(ref want_effort) = codex_effort
                    && let Some(actual_effort) = confirmed_effort
                    && !actual_effort.eq_ignore_ascii_case(want_effort)
                {
                    let _ = proc_handle.shutdown().await;
                    return Err(WorkerError::Process(format!(
                        "codex confirmed reasoningEffort `{actual_effort}` instead of requested `{want_effort}` for `{codex_base_model}` — refusing silent reasoning downgrade"
                    )));
                }

                let mut st = state.write().await;
                if let Some(tid) = result
                    .get("thread")
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                    && !tid.trim().is_empty()
                {
                    st.thread_id = tid.to_string();
                }
                if let Some(path) = result
                    .get("thread")
                    .and_then(|t| t.get("path"))
                    .and_then(|v| v.as_str())
                    && !path.trim().is_empty()
                {
                    st.session_ref = path.to_string();
                } else {
                    st.session_ref = st.thread_id.clone();
                }
                let base_confirmed = confirmed_model.unwrap_or(&codex_base_model);
                st.model = match (codex_effort.as_deref(), confirmed_effort) {
                    (Some(_), Some(eff)) => format!("{base_confirmed}:{}", eff.to_ascii_lowercase()),
                    (Some(eff), None) => format!("{base_confirmed}:{eff}"),
                    (None, _) => base_confirmed.to_string(),
                };
                st.last_injected_contract = initial_contract;

                let _ = self.raw_events_tx.send(RawHarnessEmit {
                    project_id: project_id.clone(),
                    thread_id: st.thread_id.clone(),
                    worker_id: self.worker_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    event_type: "anvil_thread_confirmed".to_string(),
                    summary: format!(
                        "confirmed model={} reasoning_effort={} sandbox={}",
                        base_confirmed,
                        confirmed_effort
                            .or(codex_effort.as_deref())
                            .unwrap_or("default"),
                        sandbox_mode
                    ),
                    raw_json: json!({
                        "type": "anvil_thread_confirmed",
                        "harness": "codex",
                        "requested_model": codex_model,
                        "confirmed_model": base_confirmed,
                        "requested_effort": codex_effort,
                        "confirmed_reasoning_effort": confirmed_effort,
                        "sandbox": sandbox_mode,
                    })
                    .to_string(),
                });
            }
            Err(err) => {
                warn!(project = %project_id, "codex thread/start failed: {err}");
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
            harness_kind: HarnessKind::Codex,
            model: st.model.clone(),
            requested_model: st.requested_model.clone(),
            session_ref: st.session_ref.clone(),
        });

        let mut tracked = TrackedThread::new_managed(
            st.thread_id.clone(),
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Codex,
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
            harness_kind: HarnessKind::Codex,
            event_type: "anvil_dispatch".to_string(),
            summary: format!("dispatch({}): {}", mode.as_str(), truncate_line(message, 140)),
            raw_json: json!({
                "type": "anvil_dispatch",
                "harness": "codex",
                "mode": mode.as_str(),
                "message": message,
            })
            .to_string(),
        });

        match mode {
            DispatchMode::FollowUp | DispatchMode::Prompt if st.is_busy => {
                // Adapter-emulated follow-up queue (Layer 2): never disturb an active Codex turn!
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
                if let Some(turn_id) = st.active_turn_id.clone() {
                    drop(st);
                    let _ = proc_handle
                        .send_rpc(
                            "turn/steer",
                            json!({
                                "threadId": thread_id,
                                "expectedTurnId": turn_id,
                                "input": [{ "type": "text", "text": message }],
                            }),
                        )
                        .await?;
                    let mut st = proc_handle.state.write().await;
                    st.push_note(format!("steered: {}", truncate_line(message, 140)));
                    Ok("steered".to_string())
                } else {
                    // Turn is starting/settling without turn_id yet: queue safely as follow-up.
                    st.queued_follow_ups.push_back(message.to_string());
                    st.pending_follow_up = st.queued_follow_ups.len();
                    Ok("queued_follow_up".to_string())
                }
            }
            _ => {
                st.is_busy = true;
                drop(st);
                // Belt-and-suspenders: if context compaction invalidated the cached developer
                // stack contract and background re-injection has not completed yet, re-inject the
                // latest authoritative `stack-contract.md` right before `turn/start`.
                let needs_contract_reinject = proc_handle
                    .state
                    .read()
                    .await
                    .last_injected_contract
                    .is_none();
                if needs_contract_reinject
                    && let Some(latest_contract) = self.read_contract_if_present(project_id).await
                    && proc_handle
                        .send_rpc(
                            "thread/inject_items",
                            json!({
                                "threadId": thread_id,
                                "items": [{
                                    "type": "message",
                                    "role": "developer",
                                    "content": [{
                                        "type": "input_text",
                                        "text": latest_contract,
                                    }]
                                }]
                            }),
                        )
                        .await
                        .is_ok()
                {
                    proc_handle.state.write().await.last_injected_contract =
                        Some(latest_contract.clone());
                    let _ = self.raw_events_tx.send(RawHarnessEmit {
                        project_id: project_id.clone(),
                        thread_id: thread_id.clone(),
                        worker_id: self.worker_id.clone(),
                        harness_kind: HarnessKind::Codex,
                        event_type: "anvil_contract_reinjected".to_string(),
                        summary: format!(
                            "re-injected developer stack contract before turn ({} chars)",
                            latest_contract.len()
                        ),
                        raw_json: json!({
                            "type": "anvil_contract_reinjected",
                            "trigger": "dispatch_after_compaction",
                            "method": "thread/inject_items",
                            "contract": latest_contract,
                        })
                        .to_string(),
                    });
                }

                // Idle: launch turn immediately via `turn/start`.
                {
                    let mut st = proc_handle.state.write().await;
                    st.push_note(format!(
                        "dispatched ({}): {}",
                        mode.as_str(),
                        truncate_line(message, 140)
                    ));
                }
                let mut turn_params = json!({
                    "threadId": thread_id,
                    "input": [{ "type": "text", "text": message }],
                    "model": proc_handle.base_model,
                });
                if let Some(ref effort) = proc_handle.desired_effort
                    && let Some(obj) = turn_params.as_object_mut()
                {
                    obj.insert("effort".to_string(), Value::String(effort.clone()));
                }
                let result = proc_handle.send_rpc("turn/start", turn_params).await;
                match result {
                    Ok(val) => {
                        if let Some(tid) = val
                            .get("turn")
                            .and_then(|t| t.get("id"))
                            .and_then(|v| v.as_str())
                        {
                            proc_handle.state.write().await.active_turn_id = Some(tid.to_string());
                        }
                        Ok("started".to_string())
                    }
                    Err(e) => {
                        proc_handle.state.write().await.is_busy = false;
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
                    "no pending codex user-input request `{request_id}` on project `{project_id}`"
                ))
            })?;

        let cancelled = matches!(resolution, BuilderUserInputResolution::Cancelled { .. });
        let reply = build_codex_user_input_reply(&pending, &resolution);
        proc_handle.stdin.write_json_line(&reply).await?;

        let thread_id = {
            let mut st = proc_handle.state.write().await;
            st.push_note(if cancelled {
                format!("user input `{request_id}` cancelled")
            } else {
                format!("user input `{request_id}` answered")
            });
            st.thread_id.clone()
        };
        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            event_type: "anvil_user_input_response".to_string(),
            summary: if cancelled {
                format!("cancelled user input `{request_id}`")
            } else {
                format!("answered user input `{request_id}`")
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

        let (thread_id, active_turn_id) = {
            let st = proc_handle.state.read().await;
            (st.thread_id.clone(), st.active_turn_id.clone())
        };

        // Best-effort soft interrupt first so Codex can flush turn state, then tear down the
        // managed process and its entire descendant tree (including any `setsid()` shell tools
        // that survive `turn/interrupt`) and confirm exit before clearing state (`wi-68` / H6).
        if let Some(turn_id) = active_turn_id {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                proc_handle.send_rpc(
                    "turn/interrupt",
                    json!({
                        "threadId": thread_id,
                        "turnId": turn_id,
                    }),
                ),
            )
            .await;
        }

        if let Err(err) = proc_handle.shutdown().await {
            let mut st = proc_handle.state.write().await;
            st.push_note(format!("codex abort termination unconfirmed: {err}"));
            return Err(err);
        }

        self.processes.write().await.remove(project_id);
        let last_text = {
            let mut st = proc_handle.state.write().await;
            st.queued_follow_ups.clear();
            st.pending_follow_up = 0;
            st.is_busy = false;
            st.active_turn_id = None;
            st.provider_backoff = None;
            st.active_tool = None;
            st.push_note("aborted by operator/feeder".to_string());
            st.last_assistant_text.clone()
        };
        let _ = self.raw_events_tx.send(RawHarnessEmit {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Codex,
            event_type: "anvil_abort".to_string(),
            summary: "aborted active codex turn".to_string(),
            raw_json: json!({"type": "anvil_abort", "harness": "codex"}).to_string(),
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
            st.active_turn_id = None;
            st.active_tool = None;
        }
        let st = proc_handle.state.read().await;
        Ok(Some(st.snapshot(project_id, &self.worker_id)))
    }

    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let entries: Vec<(ProjectId, Arc<ManagedCodexProcess>)> = self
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
                st.active_turn_id = None;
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
                st.push_note(format!("codex shutdown termination unconfirmed: {err}"));
                return Err(err);
            }
            self.processes.write().await.remove(project_id);
            let (was_busy, thread_id, last_text) = {
                let mut st = proc_handle.state.write().await;
                let b = st.is_busy;
                st.is_busy = false;
                st.active_turn_id = None;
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

/// Incremental accumulator for `codex exec --json` JSONL streams.
#[derive(Debug, Default)]
struct CodexExecStreamAccumulator {
    last_final_agent_message: Option<String>,
    last_any_agent_message: Option<String>,
    saw_turn_completed: bool,
    turn_error: Option<String>,
    in_tok: u64,
    out_tok: u64,
    cached_tok: u64,
}

impl CodexExecStreamAccumulator {
    /// Feed one trimmed JSONL stdout line; returns `true` when `turn.completed` arrives so callers
    /// can terminate promptly without stalling on grandchildren holding stdout/stderr FDs.
    fn push_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return false;
        };
        match val.get("type").and_then(|v| v.as_str()) {
            Some("item.started" | "item.updated") => {
                if let Some(item_type) = val
                    .get("item")
                    .and_then(|i| i.get("type"))
                    .and_then(|v| v.as_str())
                    && !matches!(item_type, "agent_message" | "reasoning")
                {
                    self.last_final_agent_message = None;
                }
                false
            }
            Some("item.completed") => {
                if let Some(item) = val.get("item") {
                    match item.get("type").and_then(|v| v.as_str()) {
                        Some("agent_message") => {
                            if let Some(text) = item.get("text").and_then(|v| v.as_str())
                                && !text.trim().is_empty()
                            {
                                let clean = text.trim().to_string();
                                self.last_final_agent_message = Some(clean.clone());
                                self.last_any_agent_message = Some(clean);
                            }
                        }
                        Some("reasoning") | None => {}
                        Some(_) => {
                            // Tool/command/search completion invalidates any pre-tool narration.
                            self.last_final_agent_message = None;
                        }
                    }
                }
                false
            }
            Some("turn.completed") => {
                self.saw_turn_completed = true;
                // A clean `turn.completed` after a transient retryable `error` clears the
                // transient error so recovered runs succeed cleanly.
                self.turn_error = None;
                if let Some(u) = val.get("usage") {
                    self.in_tok = self.in_tok.saturating_add(
                        u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                    );
                    self.cached_tok = self.cached_tok.saturating_add(
                        u.get("cached_input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    );
                    self.out_tok = self.out_tok.saturating_add(
                        u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
                    );
                }
                true
            }
            Some("turn.failed") => {
                let msg = val
                    .pointer("/error/message")
                    .or_else(|| val.get("message"))
                    .or_else(|| val.get("error"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex turn failed");
                self.saw_turn_completed = false;
                self.turn_error = Some(msg.to_string());
                false
            }
            Some("error") => {
                let msg = val
                    .pointer("/error/message")
                    .or_else(|| val.get("message"))
                    .or_else(|| val.get("error"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex turn error");
                self.turn_error = Some(msg.to_string());
                false
            }
            _ => false,
        }
    }
}

/// Split a Codex model string (e.g. `openai-codex/gpt-6.3-astra:xhigh` or `astra-xhigh`)
/// into `(base_model_id, optional_reasoning_effort)`.
pub fn normalize_codex_model_and_effort(raw: &str) -> (String, Option<String>) {
    let (without_effort, explicit_effort) = anvil_projects::split_model_and_effort(raw);
    let mut trimmed = without_effort.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && anvil_projects::HarnessKind::parse_loose(prefix)
            == Some(anvil_projects::HarnessKind::Codex)
        && !rest.trim().is_empty()
    {
        trimmed = rest.trim();
    }
    let bare = trimmed
        .split_once('/')
        .map(|(_, id)| id.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    if bare.is_empty() {
        return (DEFAULT_CODEX_MODEL.to_string(), explicit_effort);
    }
    let lower = bare.to_ascii_lowercase();
    let (base_lower, effective_effort, preserved_bare) = if let Some(prefix) =
        lower.strip_suffix("-xhigh")
        && !prefix.is_empty()
    {
        let orig_prefix = &bare[..bare.len() - "-xhigh".len()];
        (
            prefix,
            explicit_effort.or_else(|| Some("xhigh".to_string())),
            orig_prefix,
        )
    } else {
        (lower.as_str(), explicit_effort, bare)
    };
    let normalized = match base_lower {
        "astra" | "gpt-astra-6.3" => "gpt-6.3-astra".to_string(),
        _ => preserved_bare.to_string(),
    };
    (normalized, effective_effort)
}

/// Normalize a provider-qualified model string (`openai-codex/gpt-6.2-sol`) into a canonical Codex
/// model ID, preserving any explicit `:<effort>` suffix (e.g. `gpt-6.3-astra:xhigh`).
pub fn normalize_codex_model(raw: &str) -> String {
    let (base, effort) = normalize_codex_model_and_effort(raw);
    match effort {
        Some(e) => format!("{base}:{e}"),
        None => base,
    }
}

/// Extract the final assistant message from `codex exec --json` JSONL stdout, ignoring pre-tool
/// narration superseded by subsequent tool execution items.
pub fn parse_codex_exec_last_agent_message(stdout: &str) -> Option<String> {
    let mut acc = CodexExecStreamAccumulator::default();
    for line in stdout.lines() {
        let _ = acc.push_line(line);
    }
    acc.last_final_agent_message
}

/// Extract cumulative `(total_input_tokens, total_output_tokens, total_cached_input_tokens)` from a
/// `codex app-server` `thread/tokenUsage/updated` JSON-RPC notification.
pub fn extract_codex_token_usage(val: &Value) -> Option<(u64, u64, u64)> {
    if val.get("method").and_then(|v| v.as_str()) != Some("thread/tokenUsage/updated") {
        return None;
    }
    let tu = val.get("params")?.get("tokenUsage")?;
    let total = tu.get("total").or_else(|| tu.get("last"))?;
    let input = total
        .get("inputTokens")
        .or_else(|| total.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_write = total
        .get("cacheWriteInputTokens")
        .or_else(|| total.get("cache_write_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached = total
        .get("cachedInputTokens")
        .or_else(|| total.get("cached_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = total
        .get("outputTokens")
        .or_else(|| total.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_input = input.saturating_add(cache_write);
    if total_input == 0 && output == 0 && cached == 0 {
        return None;
    }
    Some((total_input, output, cached))
}

/// Pure parser mapping one `codex app-server` JSON-RPC 2.0 notification into a [`CanonicalThreadEvent`].
pub fn parse_codex_notification(
    project_id: &ProjectId,
    thread_id: &str,
    val: &Value,
) -> Option<CanonicalThreadEvent> {
    let method = val.get("method").and_then(|v| v.as_str())?;
    let params = val.get("params")?;

    match method {
        "turn/started" => Some(CanonicalThreadEvent::TurnStarted {
            project_id: project_id.clone(),
            thread_id: thread_id.to_string(),
        }),
        "item/started" => {
            let item = params.get("item")?;
            let item_type = item.get("type").and_then(|v| v.as_str())?;
            let item_id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("item")
                .to_string();
            match item_type {
                "commandExecution" => {
                    let cmd = item
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    Some(CanonicalThreadEvent::ToolStarted {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: "bash".to_string(),
                        args_summary: truncate_line(cmd, 110),
                    })
                }
                "fileChange" => Some(CanonicalThreadEvent::ToolStarted {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    tool_call_id: item_id,
                    tool_name: "file_change".to_string(),
                    args_summary: summarize_codex_file_changes(item.get("changes")),
                }),
                "mcpToolCall" | "dynamicToolCall" => {
                    let tool = item
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or(item_type)
                        .to_string();
                    let args = item
                        .get("arguments")
                        .map(|v| truncate_line(&v.to_string(), 100))
                        .unwrap_or_default();
                    Some(CanonicalThreadEvent::ToolStarted {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: tool,
                        args_summary: args,
                    })
                }
                "webSearch" => {
                    let q = item.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    Some(CanonicalThreadEvent::ToolStarted {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: "web_search".to_string(),
                        args_summary: truncate_line(q, 100),
                    })
                }
                _ => None,
            }
        }
        "item/completed" => {
            let item = params.get("item")?;
            let item_type = item.get("type").and_then(|v| v.as_str())?;
            let item_id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("item")
                .to_string();
            match item_type {
                "reasoning" => {
                    let summary = item
                        .get("summary")
                        .and_then(|s| s.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|part| {
                                    part.as_str().or_else(|| part.get("text").and_then(|v| v.as_str()))
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .or_else(|| item.get("text").and_then(|v| v.as_str()).map(str::to_string))
                        .unwrap_or_default();
                    let clean = summary.trim();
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
                "agentMessage" => {
                    let text = item.get("text").and_then(|v| v.as_str())?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    Some(CanonicalThreadEvent::AssistantMessage {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        text: text.to_string(),
                    })
                }
                "commandExecution" => {
                    let exit_code = item.get("exitCode").and_then(|v| v.as_i64());
                    let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let is_error = exit_code.is_some_and(|c| c != 0) || status == "failed";
                    let out = item
                        .get("aggregatedOutput")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let summary = if !out.trim().is_empty() {
                        truncate_line(out, 160)
                    } else if let Some(code) = exit_code {
                        format!("exit={code}")
                    } else {
                        status.to_string()
                    };
                    Some(CanonicalThreadEvent::ToolFinished {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: "bash".to_string(),
                        is_error,
                        result_summary: summary,
                    })
                }
                "fileChange" => {
                    let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let is_error = status == "failed" || status == "declined";
                    let summary = summarize_codex_file_changes(item.get("changes"));
                    Some(CanonicalThreadEvent::ToolFinished {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: "file_change".to_string(),
                        is_error,
                        result_summary: if summary.is_empty() {
                            status.to_string()
                        } else {
                            summary
                        },
                    })
                }
                "mcpToolCall" | "dynamicToolCall" => {
                    let tool = item
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or(item_type)
                        .to_string();
                    let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let is_error = status == "failed"
                        || item.get("error").is_some_and(|e| !e.is_null())
                        || item.get("success").and_then(|v| v.as_bool()) == Some(false);
                    let result_summary = item
                        .get("error")
                        .filter(|e| !e.is_null())
                        .or_else(|| item.get("result"))
                        .map(|v| truncate_line(&v.to_string(), 160))
                        .unwrap_or_else(|| status.to_string());
                    Some(CanonicalThreadEvent::ToolFinished {
                        project_id: project_id.clone(),
                        thread_id: thread_id.to_string(),
                        tool_call_id: item_id,
                        tool_name: tool,
                        is_error,
                        result_summary,
                    })
                }
                _ => None,
            }
        }
        "turn/plan/updated" => {
            let items: Vec<String> = params
                .get("plan")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|step| {
                            let s = step.get("step").and_then(|v| v.as_str())?;
                            let st = step
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("pending");
                            Some(format!("[{st}] {s}"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(CanonicalThreadEvent::PlanUpdated {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                items,
            })
        }
        "turn/completed" => {
            let status = params
                .get("turn")
                .and_then(|t| t.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("completed");
            if status == "failed" {
                let err_msg = params
                    .get("turn")
                    .and_then(|t| t.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("codex turn failed")
                    .to_string();
                return Some(CanonicalThreadEvent::Error {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    message: err_msg,
                });
            }
            Some(CanonicalThreadEvent::AgentSettled {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                aborted: status == "interrupted",
                last_assistant_text: None,
            })
        }
        "error" => {
            let msg = params
                .get("error")
                .and_then(|e| e.get("message"))
                .or_else(|| params.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("codex app-server error")
                .to_string();
            let will_retry = params
                .get("willRetry")
                .and_then(|v| v.as_bool())
                .or_else(|| {
                    params
                        .get("error")
                        .and_then(|e| e.get("willRetry"))
                        .and_then(|v| v.as_bool())
                })
                .unwrap_or(false);
            if will_retry {
                let now = Utc::now();
                let retry_delay_ms = params
                    .get("retryAfterMs")
                    .or_else(|| params.get("retryDelayMs"))
                    .and_then(|v| v.as_u64())
                    .or_else(|| {
                        params
                            .get("retryAfterSeconds")
                            .and_then(|v| v.as_f64())
                            .map(|s| (s * 1000.0).round() as u64)
                    });
                let next_retry_at = retry_delay_ms.and_then(|ms| {
                    chrono::Duration::try_milliseconds(ms as i64).map(|d| now + d)
                });
                let attempt = params.get("attempt").and_then(|v| v.as_u64()).map(|n| n as u32);
                let max_attempts = params
                    .get("maxAttempts")
                    .or_else(|| params.get("maxRetries"))
                    .and_then(|v| v.as_u64())
                    .map(|n| n as u32);
                return Some(CanonicalThreadEvent::ProviderBackoff {
                    project_id: project_id.clone(),
                    thread_id: thread_id.to_string(),
                    backoff: anvil_projects::ProviderBackoffState {
                        reason: msg,
                        attempt,
                        max_attempts,
                        retry_delay_ms,
                        next_retry_at,
                        updated_at: now,
                    },
                });
            }
            Some(CanonicalThreadEvent::Error {
                project_id: project_id.clone(),
                thread_id: thread_id.to_string(),
                message: msg,
            })
        }
        _ => None,
    }
}

/// Summarize any substantive `codex app-server` JSON-RPC message for 100% durable verbatim storage.
///
/// Skips ONLY high-frequency streaming token/output deltas (`*/delta`, `*/outputDelta`) and
/// successful JSON-RPC replies so complete items, full stdout, diffs, plans, messages, compactions,
/// and turn boundaries are stored verbatim without flooding storage with char-by-char chunks.
pub fn summarize_codex_raw_event(val: &Value) -> Option<(String, String)> {
    // Failed JSON-RPC responses are preserved verbatim.
    if val.get("method").is_none() {
        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("jsonrpc error");
            return Some((
                "rpc_error".to_string(),
                format!("codex rpc error: {}", truncate_line(msg, 160)),
            ));
        }
        return None;
    }

    let method = val.get("method").and_then(|v| v.as_str())?;
    if method.ends_with("/delta")
        || method.ends_with("/outputDelta")
        || method.ends_with("TextDelta")
        || method.ends_with("textDelta")
        || matches!(
            method,
            "item/reasoning/summaryPartAdded"
                | "mcpServer/startupStatus/updated"
                | "account/updated"
                | "account/rateLimits/updated"
                | "remoteControl/status/changed"
                | "app/list/updated"
        )
    {
        return None;
    }

    let params = val.get("params");
    match method {
        "item/started" => {
            let item = params.and_then(|p| p.get("item"));
            let kind = item
                .and_then(|i| i.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("item");
            let detail = match kind {
                "commandExecution" => item
                    .and_then(|i| i.get("command"))
                    .and_then(|v| v.as_str())
                    .map(|c| format!("bash({})", truncate_line(c, 110)))
                    .unwrap_or_else(|| "bash".to_string()),
                "fileChange" => {
                    let f = summarize_codex_file_changes(item.and_then(|i| i.get("changes")));
                    format!("file_change({f})")
                }
                _ => format!("{kind} started"),
            };
            Some((method.to_string(), detail))
        }
        "item/completed" => {
            let item = params.and_then(|p| p.get("item"));
            let kind = item
                .and_then(|i| i.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("item");
            let detail = match kind {
                "agentMessage" => {
                    let t = item
                        .and_then(|i| i.get("text"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    format!("codex: {}", truncate_line(t, 180))
                }
                "commandExecution" => {
                    let code = item.and_then(|i| i.get("exitCode")).and_then(|v| v.as_i64());
                    let out = item
                        .and_then(|i| i.get("aggregatedOutput"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let prefix = if code.is_some_and(|c| c != 0) {
                        format!("ERROR(exit={})", code.unwrap_or(-1))
                    } else {
                        "ok".to_string()
                    };
                    format!("bash {prefix}: {}", truncate_line(out, 150))
                }
                "fileChange" => {
                    let f = summarize_codex_file_changes(item.and_then(|i| i.get("changes")));
                    format!("file_change ok: {f}")
                }
                "userMessage" => "user message recorded".to_string(),
                _ => format!("{kind} completed"),
            };
            Some((method.to_string(), detail))
        }
        "turn/completed" => {
            let status = params
                .and_then(|p| p.get("turn"))
                .and_then(|t| t.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("completed");
            Some((method.to_string(), format!("turn completed ({status})")))
        }
        "turn/plan/updated" => {
            let count = params
                .and_then(|p| p.get("plan"))
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Some((method.to_string(), format!("plan updated ({count} steps)")))
        }
        other => Some((other.to_string(), other.replace('/', " "))),
    }
}

fn summarize_codex_file_changes(changes: Option<&Value>) -> String {
    let Some(arr) = changes.and_then(|v| v.as_array()) else {
        return String::new();
    };
    let paths: Vec<String> = arr
        .iter()
        .filter_map(|c| {
            c.get("path")
                .or_else(|| c.get("file"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    truncate_line(&paths.join(", "), 110)
}

fn validate_codex_launch_scope(scope: &BuilderLaunchScope) -> Result<()> {
    if !scope.allowed_tools.is_empty() || !scope.disallowed_tools.is_empty() {
        return Err(WorkerError::InvalidArgument(format!(
            "codex harness cannot enforce custom tool allow/deny lists (allowed={:?}, disallowed={:?}); refusing launch",
            scope.allowed_tools, scope.disallowed_tools
        )));
    }
    Ok(())
}

fn codex_effective_permissions(
    worker_id: &WorkerId,
    scope: &BuilderLaunchScope,
) -> EffectiveLaunchPermissions {
    let read_only = scope.access.is_read_only();
    EffectiveLaunchPermissions {
        requested_access: scope.access,
        effective_access: scope.access,
        sandbox_mode: if read_only {
            "read-only".to_string()
        } else {
            "danger-full-access".to_string()
        },
        permission_mode: if read_only {
            "decline_approvals".to_string()
        } else {
            "never".to_string()
        },
        enforced_allowed_tools: Vec::new(),
        enforced_disallowed_tools: Vec::new(),
        enforced_context_policy: scope.context_policy,
        enforced_owned_paths: scope.owned_paths.clone(),
        enforced_by_worker_id: worker_id.to_string(),
        acknowledged_at: Utc::now(),
    }
}

struct CodexReaderCtx {
    project_id: ProjectId,
    worker_id: WorkerId,
    child: Arc<Mutex<Child>>,
    pgid_guard: Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
    contract_path: PathBuf,
    recovery_path: PathBuf,
    admission: Arc<std::sync::RwLock<Option<WorkloadAdmissionHandle>>>,
    stdin: PersistentStdinWriter,
    stderr: Option<PersistentStderrHandle>,
    pending_rpc: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    pending_user_input: Arc<Mutex<HashMap<String, PendingCodexInput>>>,
    req_seq: Arc<AtomicU64>,
    bg_tasks: TrackedTasks,
    state: Arc<RwLock<ManagedRuntimeState>>,
    base_model: String,
    desired_effort: Option<String>,
    launch_scope: BuilderLaunchScope,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
}

/// Returns true when a `codex app-server` notification signals that Codex compacted the thread's
/// context (dropping earlier `thread/inject_items` developer messages back to the initial
/// `developerInstructions` from thread start).
pub fn is_codex_compaction_notification(val: &Value) -> bool {
    let Some(method) = val.get("method").and_then(|v| v.as_str()) else {
        return false;
    };
    if method == "thread/compacted" {
        return true;
    }
    if method == "item/completed"
        && let Some(kind) = val
            .get("params")
            .and_then(|p| p.get("item"))
            .and_then(|i| i.get("type"))
            .and_then(|v| v.as_str())
    {
        return kind.eq_ignore_ascii_case("contextCompaction")
            || kind.eq_ignore_ascii_case("context_compaction");
    }
    false
}

/// Pure parser turning a Codex `item/tool/requestUserInput` or `mcpServer/elicitation/request`
/// JSON-RPC server request into canonical [`BuilderQuestionItem`]s.
pub fn parse_codex_user_input_request(val: &Value) -> Option<(String, Vec<BuilderQuestionItem>)> {
    parse_codex_user_input_request_internal(val).map(|(title, questions, _)| (title, questions))
}

fn parse_codex_user_input_request_internal(
    val: &Value,
) -> Option<(String, Vec<BuilderQuestionItem>, PendingCodexInputKind)> {
    let method = val.get("method").and_then(|v| v.as_str())?;
    let params = val.get("params")?;
    match method {
        "item/tool/requestUserInput" => {
            let raw_qs = params.get("questions")?.as_array()?;
            let mut questions = Vec::new();
            for (idx, q) in raw_qs.iter().enumerate() {
                let id = q
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("q{}", idx + 1));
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
                let is_other = q.get("isOther").and_then(|v| v.as_bool()).unwrap_or(true);
                let is_secret = q.get("isSecret").and_then(|v| v.as_bool()).unwrap_or(false);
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
                let allow_other = is_other || options.is_empty();
                questions.push(BuilderQuestionItem {
                    id,
                    header,
                    question,
                    options,
                    multi_select: false,
                    allow_other,
                    is_secret,
                });
            }
            if questions.is_empty() {
                return None;
            }
            let title = questions
                .first()
                .and_then(|q| q.header.clone())
                .unwrap_or_else(|| "Codex needs your input".to_string());
            Some((title, questions, PendingCodexInputKind::ToolRequestUserInput))
        }
        "mcpServer/elicitation/request" => {
            let mode = params.get("mode").and_then(|v| v.as_str())?;
            if mode != "form" {
                return None;
            }
            let server = params
                .get("serverName")
                .and_then(|v| v.as_str())
                .unwrap_or("MCP server");
            let message = params
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Input requested");
            let props = params
                .get("requestedSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|p| p.as_object())?;
            let mut questions = Vec::new();
            let mut field_keys = Vec::new();
            let mut multi_select_keys = std::collections::HashSet::new();
            for (key, schema) in props {
                let stype = schema.get("type").and_then(|v| v.as_str()).unwrap_or("string");
                let label = schema
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or(key.as_str());
                let desc = schema.get("description").and_then(|v| v.as_str()).unwrap_or("");
                let q_text = if desc.is_empty() {
                    format!("{message} — {label}")
                } else {
                    format!("{label}: {desc}")
                };
                let (options, multi_select) = if stype == "array" {
                    let mut opts = Vec::new();
                    if let Some(items) = schema.get("items") {
                        if let Some(any_of) = items.get("anyOf").and_then(|v| v.as_array()) {
                            for entry in any_of {
                                if let Some(c) = entry.get("const").and_then(|v| v.as_str()) {
                                    let t = entry.get("title").and_then(|v| v.as_str()).unwrap_or(c);
                                    opts.push(BuilderQuestionOption {
                                        label: t.to_string(),
                                        description: (t != c).then(|| c.to_string()),
                                        recommended: false,
                                    });
                                }
                            }
                        } else if let Some(en) = items.get("enum").and_then(|v| v.as_array()) {
                            for entry in en {
                                if let Some(s) = entry.as_str() {
                                    opts.push(BuilderQuestionOption {
                                        label: s.to_string(),
                                        description: None,
                                        recommended: false,
                                    });
                                }
                            }
                        }
                    }
                    multi_select_keys.insert(key.clone());
                    (opts, true)
                } else if stype == "boolean" {
                    (
                        vec![
                            BuilderQuestionOption {
                                label: "Yes".to_string(),
                                description: None,
                                recommended: false,
                            },
                            BuilderQuestionOption {
                                label: "No".to_string(),
                                description: None,
                                recommended: false,
                            },
                        ],
                        false,
                    )
                } else if let Some(one_of) = schema.get("oneOf").and_then(|v| v.as_array()) {
                    let opts = one_of
                        .iter()
                        .filter_map(|entry| {
                            let c = entry.get("const").and_then(|v| v.as_str())?;
                            let t = entry.get("title").and_then(|v| v.as_str()).unwrap_or(c);
                            Some(BuilderQuestionOption {
                                label: t.to_string(),
                                description: (t != c).then(|| c.to_string()),
                                recommended: false,
                            })
                        })
                        .collect();
                    (opts, false)
                } else if let Some(en) = schema.get("enum").and_then(|v| v.as_array()) {
                    let opts = en
                        .iter()
                        .filter_map(|entry| {
                            entry.as_str().map(|s| BuilderQuestionOption {
                                label: s.to_string(),
                                description: None,
                                recommended: false,
                            })
                        })
                        .collect();
                    (opts, false)
                } else {
                    (Vec::new(), false)
                };
                field_keys.push(key.clone());
                let allow_other = options.is_empty();
                questions.push(BuilderQuestionItem {
                    id: key.clone(),
                    header: Some(label.to_string()),
                    question: q_text,
                    options,
                    multi_select,
                    allow_other,
                    is_secret: false,
                });
            }
            if questions.is_empty() {
                return None;
            }
            Some((
                format!("{server}: {message}"),
                questions,
                PendingCodexInputKind::McpFormElicitation {
                    field_keys,
                    multi_select_keys,
                },
            ))
        }
        _ => None,
    }
}

fn build_codex_user_input_reply(
    pending: &PendingCodexInput,
    resolution: &BuilderUserInputResolution,
) -> Value {
    match (&pending.kind, resolution) {
        (PendingCodexInputKind::ToolRequestUserInput, BuilderUserInputResolution::Answered { answers }) => {
            let mut map = serde_json::Map::new();
            for ans in answers {
                map.insert(
                    ans.question_id.clone(),
                    json!({ "answers": ans.answers }),
                );
            }
            json!({
                "jsonrpc": "2.0",
                "id": pending.jsonrpc_id,
                "result": { "answers": map }
            })
        }
        (PendingCodexInputKind::ToolRequestUserInput, BuilderUserInputResolution::Cancelled { .. }) => {
            json!({
                "jsonrpc": "2.0",
                "id": pending.jsonrpc_id,
                "result": { "answers": {} }
            })
        }
        (
            PendingCodexInputKind::McpFormElicitation {
                field_keys,
                multi_select_keys,
            },
            BuilderUserInputResolution::Answered { answers },
        ) => {
            let mut content = serde_json::Map::new();
            for ans in answers {
                if !field_keys.contains(&ans.question_id) {
                    continue;
                }
                if multi_select_keys.contains(&ans.question_id) {
                    content.insert(ans.question_id.clone(), json!(ans.answers));
                } else if let Some(first) = ans.answers.first() {
                    let val = match first.to_ascii_lowercase().as_str() {
                        "yes" | "true" => json!(true),
                        "no" | "false" => json!(false),
                        _ => json!(first),
                    };
                    content.insert(ans.question_id.clone(), val);
                }
            }
            json!({
                "jsonrpc": "2.0",
                "id": pending.jsonrpc_id,
                "result": { "action": "accept", "content": content }
            })
        }
        (PendingCodexInputKind::McpFormElicitation { .. }, BuilderUserInputResolution::Cancelled { .. }) => {
            json!({
                "jsonrpc": "2.0",
                "id": pending.jsonrpc_id,
                "result": { "action": "decline" }
            })
        }
    }
}

fn spawn_codex_stdout_reader(
    ctx: CodexReaderCtx,
    stdout: tokio::process::ChildStdout,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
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
                    project = %ctx.project_id,
                    bytes = total_read,
                    cap = MAX_JSONL_LINE_BYTES,
                    "codex stdout line exceeded bounded JSONL cap; skipping oversized line"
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

            let thread_id = ctx.state.read().await.thread_id.clone();

            if let Some((event_type, summary)) = summarize_codex_raw_event(&val) {
                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                    project_id: ctx.project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: ctx.worker_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    event_type,
                    summary,
                    raw_json,
                });
            }

            // 1. JSON-RPC Response to our client request (`id` present, `method` absent).
            if val.get("method").is_none()
                && let Some(id) = val.get("id").and_then(|v| v.as_u64())
            {
                if let Some(tx) = ctx.pending_rpc.lock().await.remove(&id) {
                    let _ = tx.send(val);
                }
                continue;
            }

            // 2. Server Request (`id` AND `method` both present): proxy user-input/elicitation prompts
            //    to Anvil's PM/Chat pipeline, auto-accept approvals, and safely reject unknown methods.
            if let (Some(req_id), Some(method)) = (val.get("id"), val.get("method").and_then(|v| v.as_str())) {
                if let Some((title, questions, kind)) = parse_codex_user_input_request_internal(&val) {
                    let item_part = val
                        .get("params")
                        .and_then(|p| p.get("itemId"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("req");
                    let id_str = req_id
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| req_id.to_string());
                    let request_id = format!("codex-ui-{item_part}-{id_str}");
                    ctx.pending_user_input.lock().await.insert(
                        request_id.clone(),
                        PendingCodexInput {
                            jsonrpc_id: req_id.clone(),
                            kind,
                        },
                    );
                    {
                        let mut st = ctx.state.write().await;
                        st.push_note(format!(
                            "awaiting user input ({}): {}",
                            questions.len(),
                            truncate_line(&title, 140)
                        ));
                    }
                    let _ = ctx.events_tx.send(CanonicalThreadEvent::UserInputRequested {
                        project_id: ctx.project_id.clone(),
                        thread_id: thread_id.clone(),
                        worker_id: ctx.worker_id.clone(),
                        harness_kind: HarnessKind::Codex,
                        request_id,
                        title,
                        questions,
                    });
                    continue;
                }
                let reply = if method.contains("Approval") || method.contains("requestApproval") {
                    let decision = if ctx.launch_scope.access.is_read_only() {
                        "decline"
                    } else {
                        "accept"
                    };
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "decision": decision }
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32601, "message": format!("method {method} unsupported by headless anvil adapter") }
                    })
                };
                if let Err(err) = ctx.stdin.try_enqueue_json_line(&reply) {
                    warn!(
                        project = %ctx.project_id,
                        method,
                        "failed to enqueue codex server-request reply: {err}"
                    );
                }
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }

            // Context compaction drops prior `thread/inject_items` developer messages back to the
            // thread's original `developerInstructions` (stale earlier leases!). Immediately clear
            // our injected-contract cache and re-inject the latest `stack-contract.md` on disk so
            // Codex never loses active lease authorization mid-run.
            if is_codex_compaction_notification(&val) {
                let (tid_for_inject, fallback_contract) = {
                    let mut st = ctx.state.write().await;
                    let prev = st.last_injected_contract.take();
                    st.push_note(
                        "codex context compacted — re-injecting authoritative stack contract"
                            .to_string(),
                    );
                    (st.thread_id.clone(), prev)
                };
                let contract_path_c = ctx.contract_path.clone();
                let stdin_c = ctx.stdin.clone();
                let pending_c = Arc::clone(&ctx.pending_rpc);
                let req_seq_c = Arc::clone(&ctx.req_seq);
                let state_c = Arc::clone(&ctx.state);
                let raw_events_tx_c = ctx.raw_events_tx.clone();
                let pid_c = ctx.project_id.clone();
                let wid_c = ctx.worker_id.clone();
                ctx.bg_tasks.spawn(async move {
                    let latest = tokio::fs::read_to_string(&contract_path_c)
                        .await
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or(fallback_contract);
                    let Some(contract_md) = latest else {
                        return;
                    };
                    let res = send_codex_jsonrpc(
                        &stdin_c,
                        &pending_c,
                        &req_seq_c,
                        "thread/inject_items",
                        json!({
                            "threadId": tid_for_inject,
                            "items": [{
                                "type": "message",
                                "role": "developer",
                                "content": [{
                                    "type": "input_text",
                                    "text": contract_md,
                                }]
                            }]
                        }),
                    )
                    .await;
                    match res {
                        Ok(_) => {
                            state_c.write().await.last_injected_contract =
                                Some(contract_md.clone());
                            let _ = raw_events_tx_c.send(RawHarnessEmit {
                                project_id: pid_c,
                                thread_id: tid_for_inject,
                                worker_id: wid_c,
                                harness_kind: HarnessKind::Codex,
                                event_type: "anvil_contract_reinjected".to_string(),
                                summary: format!(
                                    "re-injected developer stack contract after compaction ({} chars)",
                                    contract_md.len()
                                ),
                                raw_json: json!({
                                    "type": "anvil_contract_reinjected",
                                    "trigger": "context_compaction",
                                    "method": "thread/inject_items",
                                    "contract": contract_md,
                                })
                                .to_string(),
                            });
                        }
                        Err(err) => {
                            warn!(
                                project = %pid_c,
                                "codex post-compaction thread/inject_items failed (will retry on next sync/turn): {err}"
                            );
                        }
                    }
                });
            }

            // Capture authoritative `turn.id` on `turn/started` for mid-turn `turn/steer` & `turn/interrupt`.
            if val.get("method").and_then(|v| v.as_str()) == Some("turn/started")
                && let Some(tid) = val
                    .get("params")
                    .and_then(|p| p.get("turn"))
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
            {
                ctx.state.write().await.active_turn_id = Some(tid.to_string());
            }

            // Capture real monotonic Codex token usage deltas from `thread/tokenUsage/updated`.
            if let Some((total_in, total_out, total_cached)) = extract_codex_token_usage(&val) {
                let maybe_ev = {
                    let mut st = ctx.state.write().await;
                    st.record_cumulative_totals(total_in, total_out, total_cached).map(
                        |(d_in, d_out, d_cached)| CanonicalThreadEvent::TokenUsageReported {
                            project_id: ctx.project_id.clone(),
                            thread_id: st.thread_id.clone(),
                            worker_id: ctx.worker_id.clone(),
                            harness_kind: HarnessKind::Codex,
                            model: st.model.clone(),
                            input_tokens: d_in,
                            output_tokens: d_out,
                            cached_input_tokens: d_cached,
                        },
                    )
                };
                if let Some(ev) = maybe_ev {
                    let _ = ctx.events_tx.send(ev);
                }
                continue;
            }

            let Some(mut canonical) = parse_codex_notification(&ctx.project_id, &thread_id, &val)
            else {
                continue;
            };

            let mut follow_up_to_start: Option<(
                String,
                String,
                Option<crate::registry::AdmittedWorkloadGuard>,
            )> = None;
            let mut deferred_record_to_persist: Option<DeferredFollowUpRecoveryRecord> = None;
            let mut error_signal_to_classify: Option<(String, String, Option<String>)> = None;
            let mut cleared_backoff = false;
            {
                let mut st = ctx.state.write().await;
                match &mut canonical {
                    CanonicalThreadEvent::TurnStarted { .. } => {
                        st.is_busy = true;
                        st.provider_backoff = None;
                        st.updated_at = Utc::now();
                    }
                    CanonicalThreadEvent::ProviderBackoff { backoff, .. } => {
                        st.is_busy = true;
                        st.provider_backoff = Some(backoff.clone());
                        st.updated_at = Utc::now();
                        st.push_note(format!("provider backoff: {}", backoff.reason));
                    }
                    CanonicalThreadEvent::ProviderBackoffCleared { .. } => {
                        st.provider_backoff = None;
                        st.updated_at = Utc::now();
                    }
                    CanonicalThreadEvent::ToolStarted {
                        tool_name,
                        args_summary,
                        ..
                    } => {
                        if st.provider_backoff.take().is_some() {
                            cleared_backoff = true;
                        }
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
                        if st.provider_backoff.take().is_some() {
                            cleared_backoff = true;
                        }
                        st.active_tool = None;
                        if *is_error {
                            st.push_note(format!("tool {tool_name} ERROR: {result_summary}"));
                        } else if !result_summary.is_empty() {
                            st.push_note(format!("tool {tool_name} ok: {result_summary}"));
                        }
                    }
                    CanonicalThreadEvent::PlanUpdated { items, .. } => {
                        if st.provider_backoff.take().is_some() {
                            cleared_backoff = true;
                        }
                        if !items.is_empty() {
                            st.push_note(format!("plan: {}", truncate_line(&items.join("; "), 180)));
                        }
                    }
                    CanonicalThreadEvent::ReasoningUpdated { summary, .. } => {
                        if st.provider_backoff.take().is_some() {
                            cleared_backoff = true;
                        }
                        st.last_reasoning_summary = Some(truncate_line(summary, 320));
                    }
                    CanonicalThreadEvent::AssistantMessage { text, .. } => {
                        if st.provider_backoff.take().is_some() {
                            cleared_backoff = true;
                        }
                        st.last_assistant_text = Some(text.clone());
                        st.push_note(format!("codex: {}", truncate_line(text, 200)));
                    }
                    CanonicalThreadEvent::AgentSettled {
                        aborted,
                        last_assistant_text,
                        ..
                    } => {
                        st.provider_backoff = None;
                        st.active_turn_id = None;
                        st.active_tool = None;
                        if !*aborted && !st.queued_follow_ups.is_empty() {
                            let admission_handle = ctx
                                .admission
                                .read()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            let admission_res = match admission_handle.as_ref() {
                                Some(h) => h
                                    .try_admit(AdmittedWorkloadCategory::QueuedFollowUp, true)
                                    .map(Some),
                                None => Ok(None),
                            };
                            match admission_res {
                                Ok(guard) => {
                                    let next_msg = st
                                        .queued_follow_ups
                                        .pop_front()
                                        .expect("queued_follow_ups checked non-empty");
                                    st.pending_follow_up = st.queued_follow_ups.len();
                                    st.is_busy = true;
                                    st.push_note(format!(
                                        "draining queued follow_up: {}",
                                        truncate_line(&next_msg, 120)
                                    ));
                                    follow_up_to_start =
                                        Some((st.thread_id.clone(), next_msg, guard));
                                }
                                Err(err) => {
                                    let queued_messages: Vec<String> =
                                        st.queued_follow_ups.iter().cloned().collect();
                                    let rem = queued_messages.len();
                                    st.pending_follow_up = rem;
                                    st.is_busy = false;
                                    *last_assistant_text = st.last_assistant_text.clone();
                                    st.push_note(format!(
                                        "deferred {rem} queued follow_up(s) due to admission gate: {err}"
                                    ));
                                    deferred_record_to_persist =
                                        Some(DeferredFollowUpRecoveryRecord {
                                            project_id: ctx.project_id.to_string(),
                                            thread_id: st.thread_id.clone(),
                                            worker_id: ctx.worker_id.to_string(),
                                            harness_kind: HarnessKind::Codex.as_str().to_string(),
                                            reason: err.to_string(),
                                            queued_messages,
                                            deferred_at: Utc::now(),
                                        });
                                }
                            }
                        } else {
                            if *aborted {
                                st.queued_follow_ups.clear();
                                st.pending_follow_up = 0;
                            }
                            st.is_busy = false;
                            *last_assistant_text = st.last_assistant_text.clone();
                            st.push_note(if *aborted {
                                "codex settled (interrupted)".to_string()
                            } else {
                                "codex settled (idle)".to_string()
                            });
                        }
                    }
                    CanonicalThreadEvent::Error { message, .. } => {
                        st.provider_backoff = None;
                        st.is_busy = false;
                        st.active_turn_id = None;
                        st.active_tool = None;
                        st.push_note(format!("codex error: {message}"));
                        error_signal_to_classify = Some((
                            st.model.clone(),
                            message.clone(),
                            st.spawn_credential_stamp.clone(),
                        ));
                    }
                    _ => {}
                }
            }
            if let Some((cur_model, err_msg, spawn_stamp)) = error_signal_to_classify {
                let stderr_snap = ctx
                    .stderr
                    .as_ref()
                    .map(PersistentStderrHandle::snapshot_lossy)
                    .unwrap_or_default();
                let signal = combine_diagnostic_signal_text(&[&err_msg, &stderr_snap]);
                if !signal.is_empty() {
                    let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
                        "codex",
                        Some(&cur_model),
                        &signal,
                        Some(1),
                        Some(1),
                        spawn_stamp.as_deref(),
                    );
                }
            }
            if let Some(record) = deferred_record_to_persist {
                let persist_err =
                    persist_deferred_follow_up_recovery(&ctx.recovery_path, &record)
                        .err()
                        .map(|e| e.to_string());
                let _ = ctx.raw_events_tx.send(RawHarnessEmit {
                    project_id: ctx.project_id.clone(),
                    thread_id: record.thread_id.clone(),
                    worker_id: ctx.worker_id.clone(),
                    harness_kind: HarnessKind::Codex,
                    event_type: "anvil_follow_up_deferred_drain".to_string(),
                    summary: format!(
                        "deferred {} queued follow_up(s) during admission drain/pause",
                        record.queued_messages.len()
                    ),
                    raw_json: json!({
                        "type": "anvil_follow_up_deferred_drain",
                        "harness": "codex",
                        "recovery_path": ctx.recovery_path.display().to_string(),
                        "persist_error": persist_err,
                        "record": record,
                    })
                    .to_string(),
                });
            }
            if cleared_backoff {
                let _ = ctx.events_tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
                    project_id: ctx.project_id.clone(),
                    thread_id: thread_id.clone(),
                });
            }

            if let Some((tid, next_msg, admitted_guard)) = follow_up_to_start {
                let stdin_c = ctx.stdin.clone();
                let pending_c = Arc::clone(&ctx.pending_rpc);
                let req_seq_c = Arc::clone(&ctx.req_seq);
                let state_c = Arc::clone(&ctx.state);
                let events_tx_c = ctx.events_tx.clone();
                let pid_c = ctx.project_id.clone();
                let base_model_c = ctx.base_model.clone();
                let desired_effort_c = ctx.desired_effort.clone();
                ctx.bg_tasks.spawn(async move {
                    let _admitted_guard = admitted_guard;
                    let mut turn_params = json!({
                        "threadId": tid,
                        "input": [{ "type": "text", "text": next_msg }],
                        "model": base_model_c,
                    });
                    if let Some(ref effort) = desired_effort_c
                        && let Some(obj) = turn_params.as_object_mut()
                    {
                        obj.insert("effort".to_string(), Value::String(effort.clone()));
                    }
                    match send_codex_jsonrpc(
                        &stdin_c,
                        &pending_c,
                        &req_seq_c,
                        "turn/start",
                        turn_params,
                    )
                    .await
                    {
                        Ok(res) => {
                            if let Some(turn_id) = res
                                .get("turn")
                                .and_then(|t| t.get("id"))
                                .and_then(|v| v.as_str())
                            {
                                state_c.write().await.active_turn_id = Some(turn_id.to_string());
                            }
                        }
                        Err(err) => {
                            let mut st = state_c.write().await;
                            st.is_busy = false;
                            let _ = events_tx_c.send(CanonicalThreadEvent::Error {
                                project_id: pid_c,
                                thread_id: tid,
                                message: format!("queued follow_up failed: {err}"),
                            });
                        }
                    }
                });
                // Suppress intermediate AgentSettled while adapter drains queued follow-up.
                if stdout_read_err.is_some() {
                    break;
                }
                continue;
            }

            let _ = ctx.events_tx.send(canonical);
            if stdout_read_err.is_some() {
                break;
            }
        }

        let (was_busy, tid, model, spawn_stamp) = {
            let mut st = ctx.state.write().await;
            let b = st.is_busy;
            st.is_busy = false;
            st.active_turn_id = None;
            st.provider_backoff = None;
            st.active_tool = None;
            (
                b,
                st.thread_id.clone(),
                st.model.clone(),
                st.spawn_credential_stamp.clone(),
            )
        };
        ctx.pending_rpc.lock().await.clear();
        ctx.pending_user_input.lock().await.clear();
        if was_busy {
            let message = collect_persistent_eof_diagnostics(
                "codex",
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
        } else {
            reap_idle_eof_child(&ctx.child, &ctx.pgid_guard).await;
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodexEphemeralSandbox<'a> {
    /// Strictly `--sandbox read-only` (no writes, no network), rooted at the project workspace.
    ReadOnly { workspace_path: &'a Path },
    /// Loopback/network-enabled sandbox for BrowserOS / Human Trier runs, rooted strictly at an
    /// isolated throwaway directory (`sandbox_cwd`) so the project workspace remains non-writable.
    LoopbackIsolated { sandbox_cwd: &'a Path },
}

/// Build the exact `codex exec` argv for an ephemeral non-interactive read-only run.
pub(crate) fn build_codex_ephemeral_exec_args(
    sandbox: CodexEphemeralSandbox<'_>,
    codex_base_model: &str,
    codex_effort: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--ephemeral".to_string(),
        "--sandbox".to_string(),
    ];
    let effective_cwd = match sandbox {
        CodexEphemeralSandbox::ReadOnly { workspace_path } => {
            args.push("read-only".to_string());
            workspace_path
        }
        CodexEphemeralSandbox::LoopbackIsolated { sandbox_cwd } => {
            args.push("workspace-write".to_string());
            args.push("-c".to_string());
            args.push("sandbox_workspace_write.network_access=true".to_string());
            args.push("-c".to_string());
            args.push("sandbox_workspace_write.exclude_slash_tmp=true".to_string());
            args.push("-c".to_string());
            args.push("sandbox_workspace_write.exclude_tmpdir_env_var=true".to_string());
            sandbox_cwd
        }
    };
    args.push("--skip-git-repo-check".to_string());
    args.push("-C".to_string());
    args.push(effective_cwd.to_string_lossy().into_owned());
    args.push("-m".to_string());
    args.push(codex_base_model.to_string());
    if let Some(effort) = codex_effort {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort=\"{effort}\""));
    }
    // Pipe prompt via stdin (`codex exec ... -`) so >128 KiB prompts never hit E2BIG
    // and prompts starting with `-` are never parsed as CLI flags.
    args.push("-".to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_ephemeral_args_keep_plain_readonly_strictly_read_only_without_network() {
        let ws = Path::new("/srv/projects/wishlist");
        let argv = build_codex_ephemeral_exec_args(
            CodexEphemeralSandbox::ReadOnly { workspace_path: ws },
            "gpt-5.4",
            Some("high"),
        );
        assert_eq!(
            argv,
            vec![
                "exec",
                "--json",
                "--ephemeral",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "-C",
                "/srv/projects/wishlist",
                "-m",
                "gpt-5.4",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-",
            ]
        );
        assert!(!argv.iter().any(|a| a.contains("workspace-write")));
        assert!(!argv.iter().any(|a| a.contains("network_access")));
    }

    #[test]
    fn codex_ephemeral_args_enable_loopback_on_isolated_cwd_for_browseros_human_trier() {
        let scratch = Path::new("/var/lib/anvil/_ephemeral_runs/run123/sandbox-cwd");
        let argv = build_codex_ephemeral_exec_args(
            CodexEphemeralSandbox::LoopbackIsolated {
                sandbox_cwd: scratch,
            },
            "gpt-5.4",
            Some("medium"),
        );
        assert_eq!(
            argv,
            vec![
                "exec",
                "--json",
                "--ephemeral",
                "--sandbox",
                "workspace-write",
                "-c",
                "sandbox_workspace_write.network_access=true",
                "-c",
                "sandbox_workspace_write.exclude_slash_tmp=true",
                "-c",
                "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                "--skip-git-repo-check",
                "-C",
                "/var/lib/anvil/_ephemeral_runs/run123/sandbox-cwd",
                "-m",
                "gpt-5.4",
                "-c",
                "model_reasoning_effort=\"medium\"",
                "-",
            ]
        );
        assert!(!argv.iter().any(|a| a == "--add-dir"));
        assert!(!argv.iter().any(|a| a == "danger-full-access"));
    }
}
