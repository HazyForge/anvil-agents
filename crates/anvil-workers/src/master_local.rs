use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anvil_projects::{
    DEFAULT_MASTER_PAIR_SPEC, EffectiveLaunchPermissions, HarnessKind, LeaseAccess,
    MasterAccessMode, MasterHarnessSpec, PairedHarnessState, ProjectId, ThreadStatus,
    TrackedThread, WorkerId, WorkspaceBinding,
};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agy_local::AgyLocalAdapter;
use crate::claude_local::ClaudeLocalAdapter;
use crate::codex_local::CodexLocalAdapter;
use crate::error::{Result, WorkerError};
use crate::pi_local::PiLocalAdapter;
use crate::pi_sessions::truncate_line;
use crate::ports::WorkerHarnessAdapter;
use crate::runtime::{
    HarnessCapabilities, MAX_JSONL_LINE_BYTES, ManagedRuntimeState, read_line_bounded,
};
use crate::skills::BuilderLaunchScope;
use crate::types::{
    BuilderQuestionAnswer, BuilderQuestionItem, BuilderUserInputResolution, CanonicalThreadEvent,
    DispatchMode, ExternalSessionSummary, RawHarnessEmit, ThreadSnapshot, WorkspaceCheckResult,
    WorkspaceEvidence,
};
use crate::workspace::{
    init_local_git_workspace, inspect_local_workspace_diff,
    inspect_local_workspace_diff_with_baseline, verify_local_workspace,
};

/// Markers delimiting Master-only driving instructions & model playbooks inside a unified
/// `stack-contract.md` so `MasterHarnessAdapter` (both local and remote) gives the full contract
/// to the Master harness while keeping the Subordinate's prompt clean and focused.
pub const MASTER_ONLY_CONTRACT_START: &str = "<!-- ANVIL_MASTER_ONLY_START -->";
pub const MASTER_ONLY_CONTRACT_END: &str = "<!-- ANVIL_MASTER_ONLY_END -->";
pub const MASTER_ACTIVE_PLAYBOOKS_PREFIX: &str = "<!-- ANVIL_ACTIVE_PLAYBOOKS:";
pub const MASTER_ACTIVE_PLAYBOOKS_SUFFIX: &str = "-->";

const MAX_RECENT_SUB_EVENTS: usize = 120;
const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 120;
const MAX_WAIT_TIMEOUT_SECS: u64 = 300;
const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
const DRIVER_BRIDGE_IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_DRIVER_BRIDGE_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Extract active model-driving playbook IDs embedded by the Project Manager inside `stack-contract.md`.
pub fn extract_active_playbooks_from_contract(contract_markdown: &str) -> Vec<String> {
    for line in contract_markdown.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(MASTER_ACTIVE_PLAYBOOKS_PREFIX)
            && let Some(body) = rest.strip_suffix(MASTER_ACTIVE_PLAYBOOKS_SUFFIX)
        {
            return body
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Split a unified `stack-contract.md` into `(master_contract, subordinate_contract)`.
///
/// - Master receives the complete project stack, lease, composed `MasterDriver` protocol &
///   model-driving playbooks, access-mode guardrail, and `anvil-drive` CLI quick reference.
/// - Subordinate receives the project stack, lease boundaries, `owned_paths`, and builder
///   contexts with all Master-only sections cleanly stripped.
pub fn split_master_and_subordinate_contract(
    contract_markdown: &str,
    spec: &MasterHarnessSpec,
) -> (String, String) {
    let mut subordinate_clean = String::with_capacity(contract_markdown.len());
    let mut rest = contract_markdown;
    while let Some(start_idx) = rest.find(MASTER_ONLY_CONTRACT_START) {
        subordinate_clean.push_str(&rest[..start_idx]);
        let after_start = &rest[start_idx + MASTER_ONLY_CONTRACT_START.len()..];
        if let Some(end_idx) = after_start.find(MASTER_ONLY_CONTRACT_END) {
            rest = &after_start[end_idx + MASTER_ONLY_CONTRACT_END.len()..];
        } else {
            rest = "";
            break;
        }
    }
    subordinate_clean.push_str(rest);
    // Strip metadata comment lines from subordinate view.
    let subordinate_body: String = subordinate_clean
        .lines()
        .filter(|l| !l.trim().starts_with(MASTER_ACTIVE_PLAYBOOKS_PREFIX))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    let subordinate_contract = format!(
        "{subordinate_body}\n\n\
         ## ANVIL SUBORDINATE EXECUTION ROLE\n\
         - You are executing as the Anvil-managed subordinate coding harness (`{}` · `{}`) driven by Master supervisor `{}` (`{}`).\n\
         - Stay strictly within your brokered lease `owned_paths`, verify your changes with concrete commands before finishing each turn, and report factual results + any remaining caveats concisely.",
        spec.subordinate_harness.as_str(),
        spec.subordinate_model,
        spec.master_harness.as_str(),
        spec.master_model
    )
    .trim()
    .to_string();

    let master_body = contract_markdown
        .replace(MASTER_ONLY_CONTRACT_START, "")
        .replace(MASTER_ONLY_CONTRACT_END, "")
        .lines()
        .filter(|l| !l.trim().starts_with(MASTER_ACTIVE_PLAYBOOKS_PREFIX))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    let access_rule = match spec.master_access {
        MasterAccessMode::HandsOffSupervisor => {
            "**HANDS-OFF SUPERVISOR MODE (Default):** Read files, inspect diffs, run read/check/test verification commands, answer subordinate questions, and steer via `anvil-drive` — DO NOT directly edit or write repository source files; delegate all code mutations to your Subordinate."
        }
        MasterAccessMode::TurnLockedReadWrite => {
            "**TURN-LOCKED READ-WRITE MODE:** You may edit repository files directly ONLY while your Subordinate is idle (`status=idle`). Never edit files concurrently while a Subordinate turn is running."
        }
        MasterAccessMode::ReadOnly => {
            "**STRICT READ-ONLY MASTER MODE:** Never edit workspace files or run mutating workspace commands."
        }
    };

    let mut master_contract = format!(
        "{master_body}\n\n\
         ## NATIVE ANVIL SUBORDINATE BRIDGE (`anvil-drive`)\n\
         - Paired Architecture: Master `{}` (`{}`) -> Subordinate `{}` (`{}`)\n\
         - Master Workspace Policy: {access_rule}\n\
         - `anvil-drive` is pre-configured on your `PATH` (backed by `$ANVIL_DRIVER_SOCKET`). Always use it instead of spawning raw `{}` CLIs directly:\n\
           * `anvil-drive status` — inspect live subordinate state, active tool, tokens, backoff, and pending questions\n\
           * `anvil-drive send \"<clear self-contained prompt>\" --wait` — dispatch work to the managed subordinate and wait for settle/question/progress checkpoint\n\
           * `anvil-drive send --mode steer \"<correction>\" --wait` — mid-turn redirect ONLY if subordinate is clearly off-track\n\
           * `anvil-drive send --mode follow_up \"<next step>\" --wait` — queue follow-up after current turn settles\n\
           * `anvil-drive wait --timeout 120` — continue waiting if a previous wait returned `still_running` or `waiting_backoff`\n\
           * `anvil-drive read --tail 25` — read recent subordinate tool activity, reasoning, and last reply\n\
           * `anvil-drive answer <request_id> --question <qid> --choice \"<answer>\"` (or `--cancel`) — answer a paused subordinate's mid-turn question\n\
           * `anvil-drive diff` — inspect live `git status`, `git diff --stat`, and changed files in the workspace\n\
           * `anvil-drive abort` — abort the subordinate's active turn cleanly",
        spec.master_harness.as_str(),
        spec.master_model,
        spec.subordinate_harness.as_str(),
        spec.subordinate_model,
        spec.subordinate_harness.as_str(),
    );

    if !contract_markdown.contains(MASTER_ONLY_CONTRACT_START) {
        master_contract.push_str(
            "\n\n### Default Master Driving Protocol\n\
             - Plan from real code reads first, give the subordinate crisp architectural boundaries and exact verification commands, then inspect `anvil-drive diff` and run verification checks yourself before reporting done.",
        );
    }

    (master_contract.trim().to_string(), subordinate_contract)
}

/// Authenticated JSON-line request spoken over the scoped local Unix socket between `anvil-drive`
/// (`anvil-agentd drive`) and [`MasterHarnessAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverBridgeEnvelope {
    pub token: String,
    pub request: DriverBridgeRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DriverBridgeRequest {
    Status,
    Send {
        prompt: String,
        #[serde(default = "default_send_mode")]
        mode: DispatchMode,
        #[serde(default = "default_true")]
        wait: bool,
        #[serde(default = "default_wait_timeout")]
        timeout_secs: u64,
    },
    Wait {
        #[serde(default = "default_wait_timeout")]
        timeout_secs: u64,
    },
    Read {
        #[serde(default = "default_read_tail")]
        tail: usize,
    },
    Answer {
        request_id: String,
        #[serde(default)]
        answers: Vec<BuilderQuestionAnswer>,
        #[serde(default)]
        cancel: bool,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        wait: bool,
        #[serde(default = "default_wait_timeout")]
        timeout_secs: u64,
    },
    Abort,
    Diff,
}

fn default_send_mode() -> DispatchMode {
    DispatchMode::Prompt
}

fn default_true() -> bool {
    true
}

fn default_wait_timeout() -> u64 {
    DEFAULT_WAIT_TIMEOUT_SECS
}

fn default_read_tail() -> usize {
    25
}

/// Pending mid-turn structured question emitted by the Subordinate harness and queued for the
/// Master harness to inspect & answer via `anvil-drive answer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSubordinateQuestion {
    pub request_id: String,
    pub title: String,
    pub questions: Vec<BuilderQuestionItem>,
}

/// Canonical JSON-line response returned by the scoped local driver bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverBridgeResponse {
    pub ok: bool,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_state: Option<PairedHarnessState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_questions: Vec<PendingSubordinateQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<WorkspaceEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl DriverBridgeResponse {
    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            outcome: "error".to_string(),
            message: None,
            error: Some(msg.into()),
            assistant_text: None,
            delta: None,
            paired_state: None,
            pending_questions: Vec::new(),
            recent_events: Vec::new(),
            diff: None,
            hint: None,
        }
    }
}

/// Send one typed [`DriverBridgeRequest`] to a local `MasterHarnessAdapter` Unix domain socket.
#[cfg(unix)]
pub async fn send_driver_bridge_request(
    socket_path: &Path,
    token: &str,
    request: DriverBridgeRequest,
) -> Result<DriverBridgeResponse> {
    use tokio::net::UnixStream;

    let stream = tokio::time::timeout(DRIVER_BRIDGE_IO_TIMEOUT, UnixStream::connect(socket_path))
        .await
        .map_err(|_| {
            WorkerError::Process(format!(
                "timed out connecting to anvil-drive socket `{}` after {}s",
                socket_path.display(),
                DRIVER_BRIDGE_IO_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| {
            WorkerError::Process(format!(
                "failed to connect to anvil-drive socket `{}`: {e}",
                socket_path.display()
            ))
        })?;
    let (reader_half, mut writer_half) = stream.into_split();
    let envelope = DriverBridgeEnvelope {
        token: token.to_string(),
        request,
    };
    let mut payload = serde_json::to_string(&envelope)?;
    payload.push('\n');
    tokio::time::timeout(DRIVER_BRIDGE_IO_TIMEOUT, async {
        writer_half
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| WorkerError::Process(format!("anvil-drive write failed: {e}")))?;
        writer_half
            .flush()
            .await
            .map_err(|e| WorkerError::Process(format!("anvil-drive flush failed: {e}")))?;
        let _ = writer_half.shutdown().await;
        Ok::<(), WorkerError>(())
    })
    .await
    .map_err(|_| {
        WorkerError::Process(format!(
            "anvil-drive request write timed out after {}s",
            DRIVER_BRIDGE_IO_TIMEOUT.as_secs()
        ))
    })??;

    let mut reader = BufReader::new(reader_half);
    let mut buf = Vec::with_capacity(4096);
    let read_timeout = Duration::from_secs(MAX_WAIT_TIMEOUT_SECS + 30);
    let n = tokio::time::timeout(
        read_timeout,
        read_line_bounded(&mut reader, &mut buf, MAX_DRIVER_BRIDGE_RESPONSE_BYTES),
    )
    .await
    .map_err(|_| {
        WorkerError::Process(format!(
            "anvil-drive response timed out after {}s",
            read_timeout.as_secs()
        ))
    })?
    .map_err(|e| WorkerError::Process(format!("anvil-drive read failed: {e}")))?;
    if n == 0 {
        return Err(WorkerError::Process(
            "anvil-drive bridge closed connection without response".into(),
        ));
    }
    if n > MAX_DRIVER_BRIDGE_RESPONSE_BYTES {
        return Err(WorkerError::Process(format!(
            "anvil-drive response exceeded {} byte limit ({n} bytes)",
            MAX_DRIVER_BRIDGE_RESPONSE_BYTES
        )));
    }
    let line = String::from_utf8_lossy(&buf);
    serde_json::from_str::<DriverBridgeResponse>(line.trim()).map_err(WorkerError::Json)
}

#[cfg(not(unix))]
pub async fn send_driver_bridge_request(
    _socket_path: &Path,
    _token: &str,
    _request: DriverBridgeRequest,
) -> Result<DriverBridgeResponse> {
    Err(WorkerError::Process(
        "anvil-drive unix socket bridge is currently supported on Unix hosts only".into(),
    ))
}

struct ManagedMasterPair {
    project_id: ProjectId,
    spec: MasterHarnessSpec,
    binding: WorkspaceBinding,
    outer_scope: BuilderLaunchScope,
    master_adapter: Arc<dyn WorkerHarnessAdapter>,
    subordinate_adapter: Arc<dyn WorkerHarnessAdapter>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    pending_sub_questions: Arc<Mutex<HashMap<String, PendingSubordinateQuestion>>>,
    bridge_socket_path: PathBuf,
    bridge_task: tokio::task::JoinHandle<()>,
    master_flush: tokio::sync::mpsc::Sender<tokio::sync::oneshot::Sender<()>>,
    master_ev_task: tokio::task::JoinHandle<()>,
    master_raw_task: tokio::task::JoinHandle<()>,
    sub_ev_task: tokio::task::JoinHandle<()>,
    sub_raw_task: tokio::task::JoinHandle<()>,
}

impl ManagedMasterPair {
    async fn shutdown(&self) -> Result<()> {
        self.bridge_task.abort();
        self.master_raw_task.abort();
        self.sub_ev_task.abort();
        self.sub_raw_task.abort();
        let mut errs = Vec::new();
        if let Err(e) = self.subordinate_adapter.shutdown_project(&self.project_id).await
            && !matches!(e, WorkerError::ThreadNotRunning(_))
        {
            errs.push(format!("subordinate shutdown failed: {e}"));
        }
        if let Err(e) = self.master_adapter.shutdown_project(&self.project_id).await
            && !matches!(e, WorkerError::ThreadNotRunning(_))
        {
            errs.push(format!("master shutdown failed: {e}"));
        }
        // The forwarder gives already-buffered master events priority over this barrier.
        // Bound the barrier wait so shutdown can never hang if the forwarder already exited.
        let (ack, drained) = tokio::sync::oneshot::channel();
        let flush_res = tokio::time::timeout(Duration::from_secs(2), async {
            self.master_flush.send(ack).await.map_err(|_| ())?;
            drained.await.map_err(|_| ())
        })
        .await;
        match flush_res {
            Ok(Ok(())) => {}
            Ok(Err(())) => {
                errs.push("master event forwarder stopped before shutdown drained".into());
            }
            Err(_) => {
                errs.push("master event forwarder flush timed out during shutdown".into());
            }
        }
        self.master_ev_task.abort();
        let _ = tokio::fs::remove_file(&self.bridge_socket_path).await;
        if errs.is_empty() {
            Ok(())
        } else {
            Err(WorkerError::Process(errs.join("; ")))
        }
    }
}

impl Drop for ManagedMasterPair {
    fn drop(&mut self) {
        self.bridge_task.abort();
        self.master_ev_task.abort();
        self.master_raw_task.abort();
        self.sub_ev_task.abort();
        self.sub_raw_task.abort();
        let _ = std::fs::remove_file(&self.bridge_socket_path);
    }
}

/// Native paired Master-over-Subordinate coding harness adapter (`HarnessKind::Master`).
///
/// Treats a Master coding harness driving a Subordinate coding harness (e.g. `agy:gemini-4-neon-high`
/// driving `codex:gpt-6.3-astra`) as ONE canonical `WorkerHarnessAdapter` while managing BOTH child
/// adapters cleanly under the hood, capturing dual telemetry in [`PairedHarnessState`], and exposing
/// a scoped, authenticated `anvil-drive` bridge for the Master harness.
pub struct MasterHarnessAdapter {
    worker_id: WorkerId,
    managed_root: PathBuf,
    child_adapters: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    pairs: RwLock<HashMap<ProjectId, Arc<ManagedMasterPair>>>,
    launch_scopes: RwLock<HashMap<ProjectId, BuilderLaunchScope>>,
    contracts: RwLock<HashMap<ProjectId, String>>,
    admission: std::sync::RwLock<Option<crate::WorkloadAdmissionHandle>>,
}

impl MasterHarnessAdapter {
    pub fn new(managed_root: PathBuf) -> Self {
        let children_root = managed_root.join("children");
        let mut child_adapters: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>> = HashMap::new();
        child_adapters.insert(
            HarnessKind::Pi,
            Arc::new(PiLocalAdapter::new(children_root.join("pi-sessions"))),
        );
        child_adapters.insert(
            HarnessKind::Codex,
            Arc::new(CodexLocalAdapter::new(children_root.join("codex-sessions"))),
        );
        child_adapters.insert(
            HarnessKind::Claude,
            Arc::new(ClaudeLocalAdapter::new(children_root.join("claude-sessions"))),
        );
        child_adapters.insert(
            HarnessKind::Agy,
            Arc::new(AgyLocalAdapter::new(children_root.join("agy-sessions"))),
        );
        Self::with_child_adapters(managed_root, child_adapters)
    }

    /// Construct a `MasterHarnessAdapter` backed by custom/test child adapters.
    pub fn with_child_adapters(
        managed_root: PathBuf,
        child_adapters: HashMap<HarnessKind, Arc<dyn WorkerHarnessAdapter>>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(512);
        let (raw_events_tx, _) = broadcast::channel(1024);
        Self {
            worker_id: WorkerId::local(),
            managed_root,
            child_adapters,
            events_tx,
            raw_events_tx,
            pairs: RwLock::new(HashMap::new()),
            launch_scopes: RwLock::new(HashMap::new()),
            contracts: RwLock::new(HashMap::new()),
            admission: std::sync::RwLock::new(None),
        }
    }

    fn child_adapter(&self, kind: HarnessKind) -> Result<Arc<dyn WorkerHarnessAdapter>> {
        self.child_adapters.get(&kind).cloned().ok_or_else(|| {
            WorkerError::AdapterNotFound {
                worker_id: self.worker_id.to_string(),
                harness: kind.to_string(),
            }
        })
    }

    fn build_master_launch_scope(
        outer_scope: &BuilderLaunchScope,
        spec: &MasterHarnessSpec,
        bin_dir: &Path,
        socket_path: &Path,
        token: &str,
    ) -> BuilderLaunchScope {
        let mut extra_env = outer_scope.extra_env.clone();
        extra_env.insert(
            "ANVIL_PREPEND_PATH".to_string(),
            bin_dir.to_string_lossy().into_owned(),
        );
        extra_env.insert(
            "ANVIL_DRIVER_SOCKET".to_string(),
            socket_path.to_string_lossy().into_owned(),
        );
        extra_env.insert("ANVIL_DRIVER_TOKEN".to_string(), token.to_string());
        extra_env.insert(
            "ANVIL_SUBORDINATE_HARNESS".to_string(),
            spec.subordinate_harness.as_str().to_string(),
        );
        extra_env.insert(
            "ANVIL_SUBORDINATE_MODEL".to_string(),
            spec.subordinate_model.clone(),
        );

        let effective_access = if outer_scope.access.is_read_only()
            || spec.master_access == MasterAccessMode::ReadOnly
        {
            LeaseAccess::ReadOnly
        } else {
            LeaseAccess::ReadWrite
        };

        let mut disallowed = outer_scope.disallowed_tools.clone();
        if !effective_access.is_read_only()
            && spec.master_access == MasterAccessMode::HandsOffSupervisor
        {
            match spec.master_harness {
                HarnessKind::Claude => {
                    for tool in ["Edit", "Write", "NotebookEdit"] {
                        if !disallowed.iter().any(|t| t.eq_ignore_ascii_case(tool)) {
                            disallowed.push(tool.to_string());
                        }
                    }
                }
                HarnessKind::Pi => {
                    for tool in ["edit", "write"] {
                        if !disallowed.iter().any(|t| t.eq_ignore_ascii_case(tool)) {
                            disallowed.push(tool.to_string());
                        }
                    }
                }
                // Agy and Codex do not support per-tool CLI deny lists; Hands-Off Supervisor
                // discipline is enforced via the high-priority Master contract guardrail.
                HarnessKind::Agy
                | HarnessKind::Codex
                | HarnessKind::OpenCode
                | HarnessKind::Master => {}
            }
        }

        BuilderLaunchScope {
            access: effective_access,
            context_policy: outer_scope.context_policy,
            skills: outer_scope.skills.clone(),
            allowed_tools: outer_scope.allowed_tools.clone(),
            disallowed_tools: disallowed,
            owned_paths: outer_scope.owned_paths.clone(),
            extra_env,
        }
    }

    fn build_subordinate_launch_scope(outer_scope: &BuilderLaunchScope) -> BuilderLaunchScope {
        BuilderLaunchScope {
            access: outer_scope.access,
            context_policy: outer_scope.context_policy,
            skills: outer_scope.skills.clone(),
            allowed_tools: outer_scope.allowed_tools.clone(),
            disallowed_tools: outer_scope.disallowed_tools.clone(),
            owned_paths: outer_scope.owned_paths.clone(),
            extra_env: BTreeMap::new(),
        }
    }

    async fn sync_split_contracts_for_pair(
        &self,
        project_id: &ProjectId,
        spec: &MasterHarnessSpec,
        master_adapter: &Arc<dyn WorkerHarnessAdapter>,
        subordinate_adapter: &Arc<dyn WorkerHarnessAdapter>,
        state: &Arc<RwLock<ManagedRuntimeState>>,
    ) -> Result<()> {
        let raw = self
            .contracts
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        let active_playbooks = extract_active_playbooks_from_contract(&raw);
        let (master_md, sub_md) = split_master_and_subordinate_contract(&raw, spec);
        master_adapter
            .sync_stack_contract(project_id, &master_md)
            .await?;
        subordinate_adapter
            .sync_stack_contract(project_id, &sub_md)
            .await?;
        if !active_playbooks.is_empty() {
            let mut st = state.write().await;
            if let Some(ref mut paired) = st.paired_state {
                paired.active_playbooks = active_playbooks;
            }
        }
        Ok(())
    }
}

fn short_driver_socket_path(project_id: &ProjectId) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let slug: String = project_id
        .as_str()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(10)
        .collect();
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    base.join("anvil-drv")
        .join(format!("{slug}-{short_id}.sock"))
}

/// Stage the executable `anvil-drive` CLI shim inside `<managed_root>/bin/anvil-drive`.
///
/// Prefers the native compiled `anvil-agentd drive` subcommand when `anvil-agentd` is installed,
/// and falls back cleanly to a tiny self-contained Python 3 stdlib Unix-socket client so tests
/// and minimal worker nodes work out of the box.
pub fn stage_anvil_drive_shim(managed_root: &Path) -> Result<PathBuf> {
    let bin_dir = managed_root.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let shim_path = bin_dir.join("anvil-drive");
    let script = r##"#!/usr/bin/env sh
set -eu
if [ -n "${ANVIL_AGENTD_BIN:-}" ] && [ -x "${ANVIL_AGENTD_BIN}" ]; then
  exec "${ANVIL_AGENTD_BIN}" drive "$@"
fi
if [ -x "${HOME:-}/.local/bin/anvil-agentd" ]; then
  exec "${HOME}/.local/bin/anvil-agentd" drive "$@"
fi
if command -v anvil-agentd >/dev/null 2>&1; then
  exec anvil-agentd drive "$@"
fi
exec python3 - "$@" <<'PYEOF'
import json, os, socket, sys

sock_path = os.environ.get("ANVIL_DRIVER_SOCKET", "").strip()
token = os.environ.get("ANVIL_DRIVER_TOKEN", "").strip()
if not sock_path or not token:
    sys.stderr.write("error: ANVIL_DRIVER_SOCKET / ANVIL_DRIVER_TOKEN not set\n")
    sys.exit(2)

args = sys.argv[1:]
if not args or args[0] in ("-h", "--help", "help"):
    print("Usage: anvil-drive <status|send|wait|read|answer|abort|diff> [options]")
    sys.exit(0)

cmd = args[0]
rest = args[1:]

def take_opt(lst, idx, name):
    if idx + 1 >= len(lst):
        sys.stderr.write(f"error: {name} requires a value\n")
        sys.exit(2)
    return lst[idx + 1], idx + 2

req = None
if cmd == "status":
    req = {"op": "status"}
elif cmd == "abort":
    req = {"op": "abort"}
elif cmd == "diff":
    req = {"op": "diff"}
elif cmd == "wait":
    timeout = 120
    i = 0
    while i < len(rest):
        if rest[i] in ("--timeout", "-t"):
            v, i = take_opt(rest, i, rest[i])
            timeout = int(v)
        else:
            i += 1
    req = {"op": "wait", "timeout_secs": timeout}
elif cmd == "read":
    tail = 25
    i = 0
    while i < len(rest):
        if rest[i] in ("--tail", "-n"):
            v, i = take_opt(rest, i, rest[i])
            tail = int(v)
        else:
            i += 1
    req = {"op": "read", "tail": tail}
elif cmd == "send":
    mode = "prompt"
    wait = True
    timeout = 120
    prompt_parts = []
    i = 0
    while i < len(rest):
        a = rest[i]
        if a in ("--mode", "-m"):
            mode, i = take_opt(rest, i, a)
        elif a == "--wait":
            wait = True
            i += 1
        elif a in ("--no-wait", "--async"):
            wait = False
            i += 1
        elif a in ("--timeout", "-t"):
            v, i = take_opt(rest, i, a)
            timeout = int(v)
        elif a == "--stdin":
            prompt_parts.append(sys.stdin.read())
            i += 1
        else:
            prompt_parts.append(a)
            i += 1
    prompt = " ".join(prompt_parts).strip()
    if not prompt:
        sys.stderr.write("error: send requires a non-empty prompt\n")
        sys.exit(2)
    req = {"op": "send", "prompt": prompt, "mode": mode, "wait": wait, "timeout_secs": timeout}
elif cmd == "answer":
    if not rest:
        sys.stderr.write("error: answer requires <request_id>\n")
        sys.exit(2)
    request_id = rest[0]
    i = 1
    answers_map = {}
    current_q = None
    cancel = False
    reason = None
    wait = False
    timeout = 120
    raw_json = None
    while i < len(rest):
        a = rest[i]
        if a in ("--question", "-q"):
            current_q, i = take_opt(rest, i, a)
            answers_map.setdefault(current_q, [])
        elif a in ("--choice", "--answer", "-a"):
            val, i = take_opt(rest, i, a)
            qid = current_q or "q1"
            answers_map.setdefault(qid, []).append(val)
        elif a == "--json":
            raw_json, i = take_opt(rest, i, a)
        elif a == "--cancel":
            cancel = True
            i += 1
        elif a == "--reason":
            reason, i = take_opt(rest, i, a)
        elif a == "--wait":
            wait = True
            i += 1
        elif a in ("--timeout", "-t"):
            v, i = take_opt(rest, i, a)
            timeout = int(v)
        else:
            i += 1
    if raw_json:
        answers = json.loads(raw_json)
    else:
        answers = [{"question_id": k, "answers": v} for k, v in answers_map.items()]
    req = {
        "op": "answer",
        "request_id": request_id,
        "answers": answers,
        "cancel": cancel,
        "reason": reason,
        "wait": wait,
        "timeout_secs": timeout,
    }
else:
    sys.stderr.write(f"error: unknown anvil-drive subcommand '{cmd}'\n")
    sys.exit(2)

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.sendall((json.dumps({"token": token, "request": req}) + "\n").encode("utf-8"))
s.shutdown(socket.SHUT_WR)
chunks = []
while True:
    data = s.recv(65536)
    if not data:
        break
    chunks.append(data)
s.close()
raw = b"".join(chunks).decode("utf-8", errors="replace").strip()
print(raw)
try:
    parsed = json.loads(raw)
    if not parsed.get("ok", False):
        sys.exit(1)
except Exception:
    sys.exit(1)
PYEOF
"##;
    std::fs::write(&shim_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(bin_dir)
}

#[derive(Clone)]
struct DriverBridgeContext {
    admission: Option<crate::WorkloadAdmissionHandle>,
    project_id: ProjectId,
    worker_id: WorkerId,
    spec: MasterHarnessSpec,
    binding: WorkspaceBinding,
    subordinate_adapter: Arc<dyn WorkerHarnessAdapter>,
    subordinate_ensured: Arc<Mutex<bool>>,
    state: Arc<RwLock<ManagedRuntimeState>>,
    pending_sub_questions: Arc<Mutex<HashMap<String, PendingSubordinateQuestion>>>,
    recent_sub_events: Arc<Mutex<VecDeque<String>>>,
    events_tx: broadcast::Sender<CanonicalThreadEvent>,
    raw_events_tx: broadcast::Sender<RawHarnessEmit>,
    token: String,
}

impl DriverBridgeContext {
    async fn ensure_subordinate_ready(&self) -> Result<()> {
        let mut ensured = self.subordinate_ensured.lock().await;
        if !*ensured
            || !self
                .subordinate_adapter
                .managed_thread_alive(&self.project_id)
                .await?
        {
            self.subordinate_adapter
                .ensure_managed_thread(&self.project_id, &self.binding, &self.spec.subordinate_model)
                .await?;
            *ensured = true;
        }
        Ok(())
    }

    async fn current_paired_state(&self) -> Option<PairedHarnessState> {
        self.state.read().await.paired_state.clone()
    }

    async fn list_pending_questions(&self) -> Vec<PendingSubordinateQuestion> {
        self.pending_sub_questions
            .lock()
            .await
            .values()
            .cloned()
            .collect()
    }

    async fn wait_for_subordinate(&self, timeout_secs: u64) -> DriverBridgeResponse {
        let clamped_secs = timeout_secs.clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS);
        let mut rx = self.subordinate_adapter.subscribe();

        // Check already-pending subordinate questions first (zero lost wakeups).
        let existing_qs = self.list_pending_questions().await;
        if !existing_qs.is_empty() {
            return DriverBridgeResponse {
                ok: true,
                outcome: "user_input_requested".to_string(),
                message: Some(format!(
                    "Subordinate `{}` paused awaiting answer to {} structured question(s).",
                    self.spec.subordinate_harness.as_str(),
                    existing_qs.len()
                )),
                error: None,
                assistant_text: None,
                delta: None,
                paired_state: self.current_paired_state().await,
                pending_questions: existing_qs,
                recent_events: self.tail_sub_events(12).await,
                diff: None,
                hint: Some(
                    "Answer decisively via `anvil-drive answer <request_id> --question <qid> --choice \"...\"` (or `--cancel`)."
                        .to_string(),
                ),
            };
        }

        // Check if subordinate already settled before we entered wait.
        if let Ok(Some(snap)) = self.subordinate_adapter.thread_snapshot(&self.project_id).await
            && !snap.is_busy
        {
            let delta = self
                .subordinate_adapter
                .take_delta_since_last_check(&self.project_id)
                .await
                .ok()
                .flatten()
                .map(|(d, _)| d)
                .filter(|d| !d.is_empty());
            let diff = self
                .subordinate_adapter
                .inspect_workspace_diff(&self.binding.path)
                .await
                .ok();
            return DriverBridgeResponse {
                ok: true,
                outcome: "settled".to_string(),
                message: Some(format!(
                    "Subordinate `{}` ({}) is idle/settled.",
                    self.spec.subordinate_harness.as_str(),
                    snap.model
                )),
                error: None,
                assistant_text: snap.last_assistant_text,
                delta,
                paired_state: self.current_paired_state().await,
                pending_questions: Vec::new(),
                recent_events: self.tail_sub_events(15).await,
                diff,
                hint: Some(
                    "Inspect diff and run real verification commands before declaring completion or sending follow-up critiques."
                        .to_string(),
                ),
            };
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(clamped_secs);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(ev)) => {
                    if ev.project_id() != &self.project_id {
                        continue;
                    }
                    match ev {
                        CanonicalThreadEvent::AgentSettled {
                            aborted,
                            last_assistant_text,
                            ..
                        } => {
                            let delta = self
                                .subordinate_adapter
                                .take_delta_since_last_check(&self.project_id)
                                .await
                                .ok()
                                .flatten()
                                .map(|(d, _)| d)
                                .filter(|d| !d.is_empty());
                            let diff = self
                                .subordinate_adapter
                                .inspect_workspace_diff(&self.binding.path)
                                .await
                                .ok();
                            return DriverBridgeResponse {
                                ok: true,
                                outcome: if aborted { "aborted" } else { "settled" }.to_string(),
                                message: Some(if aborted {
                                    "Subordinate turn was aborted.".to_string()
                                } else {
                                    format!(
                                        "Subordinate `{}` ({}) settled.",
                                        self.spec.subordinate_harness.as_str(),
                                        self.spec.subordinate_model
                                    )
                                }),
                                error: None,
                                assistant_text: last_assistant_text,
                                delta,
                                paired_state: self.current_paired_state().await,
                                pending_questions: Vec::new(),
                                recent_events: self.tail_sub_events(18).await,
                                diff,
                                hint: Some(
                                    "Verify the diff and test output directly before concluding or issuing a follow-up."
                                        .to_string(),
                                ),
                            };
                        }
                        CanonicalThreadEvent::UserInputRequested {
                            request_id,
                            title,
                            questions,
                            ..
                        } => {
                            let q = PendingSubordinateQuestion {
                                request_id: request_id.clone(),
                                title,
                                questions,
                            };
                            self.pending_sub_questions
                                .lock()
                                .await
                                .insert(request_id, q.clone());
                            return DriverBridgeResponse {
                                ok: true,
                                outcome: "user_input_requested".to_string(),
                                message: Some(format!(
                                    "Subordinate `{}` requested interactive input.",
                                    self.spec.subordinate_harness.as_str()
                                )),
                                error: None,
                                assistant_text: None,
                                delta: None,
                                paired_state: self.current_paired_state().await,
                                pending_questions: vec![q],
                                recent_events: self.tail_sub_events(12).await,
                                diff: None,
                                hint: Some(
                                    "Answer via `anvil-drive answer <request_id> --question <qid> --choice \"...\" --wait`."
                                        .to_string(),
                                ),
                            };
                        }
                        CanonicalThreadEvent::Error { message, .. } => {
                            let delta = self
                                .subordinate_adapter
                                .take_delta_since_last_check(&self.project_id)
                                .await
                                .ok()
                                .flatten()
                                .map(|(d, _)| d)
                                .filter(|d| !d.is_empty());
                            return DriverBridgeResponse {
                                ok: false,
                                outcome: "error".to_string(),
                                message: None,
                                error: Some(message),
                                assistant_text: None,
                                delta,
                                paired_state: self.current_paired_state().await,
                                pending_questions: Vec::new(),
                                recent_events: self.tail_sub_events(15).await,
                                diff: None,
                                hint: Some(
                                    "Inspect error/recent events; retry or steer subordinate if recoverable."
                                        .to_string(),
                                ),
                            };
                        }
                        _ => {}
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    // Check live snapshot after lag so we never miss a settlement.
                    if let Ok(Some(snap)) =
                        self.subordinate_adapter.thread_snapshot(&self.project_id).await
                        && !snap.is_busy
                    {
                        let diff = self
                            .subordinate_adapter
                            .inspect_workspace_diff(&self.binding.path)
                            .await
                            .ok();
                        return DriverBridgeResponse {
                            ok: true,
                            outcome: "settled".to_string(),
                            message: Some("Subordinate settled.".to_string()),
                            error: None,
                            assistant_text: snap.last_assistant_text,
                            delta: Some(snap.rolling_summary),
                            paired_state: self.current_paired_state().await,
                            pending_questions: self.list_pending_questions().await,
                            recent_events: self.tail_sub_events(18).await,
                            diff,
                            hint: None,
                        };
                    }
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return DriverBridgeResponse::err("subordinate event stream closed");
                }
                Err(_) => break,
            }
        }

        // Chunked wait expired — subordinate is still actively running (or waiting on backoff).
        let snap = self
            .subordinate_adapter
            .thread_snapshot(&self.project_id)
            .await
            .ok()
            .flatten();
        let delta = self
            .subordinate_adapter
            .take_delta_since_last_check(&self.project_id)
            .await
            .ok()
            .flatten()
            .map(|(d, _)| d)
            .filter(|d| !d.is_empty());
        let is_backoff = snap.as_ref().and_then(|s| s.provider_backoff.as_ref()).is_some();
        let outcome = if is_backoff {
            "waiting_backoff"
        } else {
            "still_running"
        };
        let active_tool = snap
            .as_ref()
            .and_then(|s| s.active_tool.as_deref())
            .unwrap_or("thinking");
        DriverBridgeResponse {
            ok: true,
            outcome: outcome.to_string(),
            message: Some(if is_backoff {
                format!(
                    "Subordinate `{}` is paused on provider retry/backoff ({}s check-in).",
                    self.spec.subordinate_harness.as_str(),
                    clamped_secs
                )
            } else {
                format!(
                    "Subordinate `{}` is still running (active_tool=`{active_tool}`) after {clamped_secs}s check-in.",
                    self.spec.subordinate_harness.as_str()
                )
            }),
            error: None,
            assistant_text: snap.and_then(|s| s.last_assistant_text),
            delta,
            paired_state: self.current_paired_state().await,
            pending_questions: self.list_pending_questions().await,
            recent_events: self.tail_sub_events(15).await,
            diff: None,
            hint: Some(if is_backoff {
                "Provider backoff is temporary; call `anvil-drive wait` to wait patiently rather than aborting prematurely."
                    .to_string()
            } else {
                "Call `anvil-drive wait` to keep waiting, `anvil-drive read` for deeper trace, or `anvil-drive send --mode steer \"...\"` only if off-track."
                    .to_string()
            }),
        }
    }

    async fn tail_sub_events(&self, limit: usize) -> Vec<String> {
        let guard = self.recent_sub_events.lock().await;
        let len = guard.len();
        let start = len.saturating_sub(limit);
        guard.iter().skip(start).cloned().collect()
    }

    async fn handle_request(&self, req: DriverBridgeRequest) -> DriverBridgeResponse {
        match req {
            DriverBridgeRequest::Status => {
                let snap = self
                    .subordinate_adapter
                    .thread_snapshot(&self.project_id)
                    .await
                    .ok()
                    .flatten();
                DriverBridgeResponse {
                    ok: true,
                    outcome: "status".to_string(),
                    message: Some(format!(
                        "Master `{}:{}` -> Subordinate `{}:{}` ({})",
                        self.spec.master_harness.as_str(),
                        self.spec.master_model,
                        self.spec.subordinate_harness.as_str(),
                        self.spec.subordinate_model,
                        if snap.as_ref().is_some_and(|s| s.is_busy) {
                            "subordinate_busy"
                        } else {
                            "subordinate_idle"
                        }
                    )),
                    error: None,
                    assistant_text: snap.and_then(|s| s.last_assistant_text),
                    delta: None,
                    paired_state: self.current_paired_state().await,
                    pending_questions: self.list_pending_questions().await,
                    recent_events: self.tail_sub_events(10).await,
                    diff: None,
                    hint: None,
                }
            }
            DriverBridgeRequest::Send {
                prompt,
                mode,
                wait,
                timeout_secs,
            } => {
                let clean_prompt = prompt.trim();
                if clean_prompt.is_empty() {
                    return DriverBridgeResponse::err("send prompt must not be empty");
                }
                let _admission = match &self.admission {
                    Some(gate) => match gate.try_admit(crate::AdmittedWorkloadCategory::BuilderTurn, true) {
                        Ok(guard) => Some(guard),
                        Err(e) => return DriverBridgeResponse::err(e.to_string()),
                    },
                    None => None,
                };
                if let Err(e) = self.ensure_subordinate_ready().await {
                    return DriverBridgeResponse::err(format!(
                        "failed to start subordinate `{}`: {e}",
                        self.spec.subordinate_harness.as_str()
                    ));
                }

                let handoff_preview = truncate_line(clean_prompt, 140);
                let thread_id = {
                    let mut st = self.state.write().await;
                    if let Some(ref mut paired) = st.paired_state {
                        paired.handoff_count = paired.handoff_count.saturating_add(1);
                        paired.last_handoff_summary =
                            Some(format!("[{}] {handoff_preview}", mode.as_str()));
                        paired.subordinate_status = ThreadStatus::Busy;
                    }
                    st.push_note(format!(
                        "master->sub[{}] ({}): {}",
                        self.spec.subordinate_harness.as_str(),
                        mode.as_str(),
                        handoff_preview
                    ));
                    st.thread_id.clone()
                };

                let call_id = format!("handoff-{}", &Uuid::new_v4().simple().to_string()[..8]);
                let _ = self.events_tx.send(CanonicalThreadEvent::ToolStarted {
                    project_id: self.project_id.clone(),
                    thread_id: thread_id.clone(),
                    tool_call_id: call_id.clone(),
                    tool_name: format!("drive:{}:{}", self.spec.subordinate_harness.as_str(), mode.as_str()),
                    args_summary: handoff_preview.clone(),
                });
                let _ = self.raw_events_tx.send(RawHarnessEmit {
                    project_id: self.project_id.clone(),
                    thread_id: thread_id.clone(),
                    worker_id: self.worker_id.clone(),
                    harness_kind: HarnessKind::Master,
                    event_type: "master_handoff".to_string(),
                    summary: format!(
                        "master({}) -> sub({}): [{}] {}",
                        self.spec.master_harness.as_str(),
                        self.spec.subordinate_harness.as_str(),
                        mode.as_str(),
                        handoff_preview
                    ),
                    raw_json: json!({
                        "type": "master_handoff",
                        "master_harness": self.spec.master_harness.as_str(),
                        "master_model": self.spec.master_model,
                        "subordinate_harness": self.spec.subordinate_harness.as_str(),
                        "subordinate_model": self.spec.subordinate_model,
                        "mode": mode.as_str(),
                        "prompt": clean_prompt,
                    })
                    .to_string(),
                });

                if let Err(e) = self
                    .subordinate_adapter
                    .dispatch(&self.project_id, mode, clean_prompt)
                    .await
                {
                    let _ = self.events_tx.send(CanonicalThreadEvent::ToolFinished {
                        project_id: self.project_id.clone(),
                        thread_id,
                        tool_call_id: call_id,
                        tool_name: format!("drive:{}:{}", self.spec.subordinate_harness.as_str(), mode.as_str()),
                        is_error: true,
                        result_summary: truncate_line(&e.to_string(), 160),
                    });
                    return DriverBridgeResponse::err(format!(
                        "subordinate dispatch failed: {e}"
                    ));
                }

                if wait {
                    let res = self.wait_for_subordinate(timeout_secs).await;
                    let _ = self.events_tx.send(CanonicalThreadEvent::ToolFinished {
                        project_id: self.project_id.clone(),
                        thread_id,
                        tool_call_id: call_id,
                        tool_name: format!("drive:{}:{}", self.spec.subordinate_harness.as_str(), mode.as_str()),
                        is_error: !res.ok,
                        result_summary: format!(
                            "{}: {}",
                            res.outcome,
                            res.message
                                .as_deref()
                                .or(res.error.as_deref())
                                .unwrap_or("done")
                        ),
                    });
                    res
                } else {
                    let _ = self.events_tx.send(CanonicalThreadEvent::ToolFinished {
                        project_id: self.project_id.clone(),
                        thread_id,
                        tool_call_id: call_id,
                        tool_name: format!("drive:{}:{}", self.spec.subordinate_harness.as_str(), mode.as_str()),
                        is_error: false,
                        result_summary: "dispatched asynchronously".to_string(),
                    });
                    DriverBridgeResponse {
                        ok: true,
                        outcome: "dispatched".to_string(),
                        message: Some(format!(
                            "Dispatched {} to subordinate `{}` asynchronously.",
                            mode.as_str(),
                            self.spec.subordinate_harness.as_str()
                        )),
                        error: None,
                        assistant_text: None,
                        delta: None,
                        paired_state: self.current_paired_state().await,
                        pending_questions: self.list_pending_questions().await,
                        recent_events: Vec::new(),
                        diff: None,
                        hint: Some("Call `anvil-drive wait` to wait for settle or check progress.".into()),
                    }
                }
            }
            DriverBridgeRequest::Wait { timeout_secs } => {
                self.wait_for_subordinate(timeout_secs).await
            }
            DriverBridgeRequest::Read { tail } => {
                let n = tail.clamp(1, MAX_RECENT_SUB_EVENTS);
                let snap = self
                    .subordinate_adapter
                    .thread_snapshot(&self.project_id)
                    .await
                    .ok()
                    .flatten();
                let mut combined_delta = String::new();
                if let Some(ref s) = snap {
                    if let Some(ref r) = s.last_reasoning_summary
                        && !r.trim().is_empty()
                    {
                        combined_delta.push_str(&format!("reasoning: {}\n", r.trim()));
                    }
                    if !s.rolling_summary.trim().is_empty() {
                        combined_delta.push_str(&s.rolling_summary);
                    }
                }
                DriverBridgeResponse {
                    ok: true,
                    outcome: "read".to_string(),
                    message: Some(format!("Last {} subordinate event(s).", n)),
                    error: None,
                    assistant_text: snap.and_then(|s| s.last_assistant_text),
                    delta: (!combined_delta.is_empty()).then_some(combined_delta),
                    paired_state: self.current_paired_state().await,
                    pending_questions: self.list_pending_questions().await,
                    recent_events: self.tail_sub_events(n).await,
                    diff: None,
                    hint: None,
                }
            }
            DriverBridgeRequest::Answer {
                request_id,
                answers,
                cancel,
                reason,
                wait,
                timeout_secs,
            } => {
                let resolution = if cancel {
                    BuilderUserInputResolution::Cancelled { reason }
                } else {
                    BuilderUserInputResolution::Answered { answers }
                };
                match self
                    .subordinate_adapter
                    .respond_to_user_input(&self.project_id, &request_id, resolution)
                    .await
                {
                    Ok(()) => {
                        self.pending_sub_questions.lock().await.remove(&request_id);
                        let thread_id = self.state.read().await.thread_id.clone();
                        let _ = self.raw_events_tx.send(RawHarnessEmit {
                            project_id: self.project_id.clone(),
                            thread_id,
                            worker_id: self.worker_id.clone(),
                            harness_kind: HarnessKind::Master,
                            event_type: "master_answer_subordinate".to_string(),
                            summary: format!(
                                "master {} subordinate input `{request_id}`",
                                if cancel { "cancelled" } else { "answered" }
                            ),
                            raw_json: json!({
                                "type": "master_answer_subordinate",
                                "request_id": request_id,
                                "cancelled": cancel,
                            })
                            .to_string(),
                        });
                        if wait {
                            self.wait_for_subordinate(timeout_secs).await
                        } else {
                            DriverBridgeResponse {
                                ok: true,
                                outcome: if cancel { "cancelled" } else { "answered" }.to_string(),
                                message: Some(format!(
                                    "Subordinate question `{request_id}` resolved."
                                )),
                                error: None,
                                assistant_text: None,
                                delta: None,
                                paired_state: self.current_paired_state().await,
                                pending_questions: self.list_pending_questions().await,
                                recent_events: Vec::new(),
                                diff: None,
                                hint: Some("Call `anvil-drive wait` to await subordinate completion.".into()),
                            }
                        }
                    }
                    Err(e) => DriverBridgeResponse::err(format!(
                        "failed to resolve subordinate question `{request_id}`: {e}"
                    )),
                }
            }
            DriverBridgeRequest::Abort => {
                let _ = self.subordinate_adapter.abort(&self.project_id).await;
                let _ = self.subordinate_adapter.clear_queue(&self.project_id).await;
                self.pending_sub_questions.lock().await.clear();
                {
                    let mut st = self.state.write().await;
                    if let Some(ref mut paired) = st.paired_state {
                        paired.subordinate_status = ThreadStatus::Idle;
                        paired.subordinate_active_tool = None;
                        paired.subordinate_backoff = None;
                    }
                }
                DriverBridgeResponse {
                    ok: true,
                    outcome: "aborted".to_string(),
                    message: Some(format!(
                        "Aborted subordinate `{}` turn and cleared its queue.",
                        self.spec.subordinate_harness.as_str()
                    )),
                    error: None,
                    assistant_text: None,
                    delta: None,
                    paired_state: self.current_paired_state().await,
                    pending_questions: Vec::new(),
                    recent_events: Vec::new(),
                    diff: None,
                    hint: None,
                }
            }
            DriverBridgeRequest::Diff => match self
                .subordinate_adapter
                .inspect_workspace_diff(&self.binding.path)
                .await
            {
                Ok(diff) => DriverBridgeResponse {
                    ok: true,
                    outcome: "diff".to_string(),
                    message: Some(format!(
                        "{} changed file(s) on branch {}",
                        diff.changed_files.len(),
                        diff.branch.as_deref().unwrap_or("unknown")
                    )),
                    error: None,
                    assistant_text: None,
                    delta: None,
                    paired_state: self.current_paired_state().await,
                    pending_questions: self.list_pending_questions().await,
                    recent_events: Vec::new(),
                    diff: Some(diff),
                    hint: None,
                },
                Err(e) => DriverBridgeResponse::err(format!("diff inspection failed: {e}")),
            },
        }
    }
}

#[cfg(unix)]
async fn spawn_driver_bridge_listener(
    socket_path: PathBuf,
    ctx: DriverBridgeContext,
) -> Result<tokio::task::JoinHandle<()>> {
    use tokio::net::UnixListener;

    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).map_err(|e| {
        WorkerError::Process(format!(
            "failed to bind anvil-drive socket `{}`: {e}",
            socket_path.display()
        ))
    })?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    }

    let handle = tokio::spawn(async move {
        // Track every active connection handler in a JoinSet so aborting `bridge_task` on
        // pair shutdown or Drop automatically aborts all in-flight `anvil-drive` handlers.
        let mut conns = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = conns.join_next(), if !conns.is_empty() => {}
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let ctx_c = ctx.clone();
                            conns.spawn(async move {
                                let (r, mut w) = stream.into_split();
                                let mut reader = BufReader::new(r);
                                let mut buf = Vec::with_capacity(4096);
                                let resp = match tokio::time::timeout(
                                    DRIVER_BRIDGE_IO_TIMEOUT,
                                    read_line_bounded(&mut reader, &mut buf, MAX_JSONL_LINE_BYTES),
                                )
                                .await
                                {
                                    Ok(Ok(0)) => return,
                                    Ok(Ok(n)) if n > MAX_JSONL_LINE_BYTES => {
                                        DriverBridgeResponse::err(format!(
                                            "anvil-drive request exceeded {} byte limit ({n} bytes)",
                                            MAX_JSONL_LINE_BYTES
                                        ))
                                    }
                                    Ok(Ok(_)) => {
                                        let line = String::from_utf8_lossy(&buf);
                                        match serde_json::from_str::<DriverBridgeEnvelope>(line.trim()) {
                                            Ok(env) if env.token == ctx_c.token => {
                                                ctx_c.handle_request(env.request).await
                                            }
                                            Ok(_) => DriverBridgeResponse::err(
                                                "unauthorized anvil-drive session token",
                                            ),
                                            Err(e) => DriverBridgeResponse::err(format!(
                                                "invalid anvil-drive request JSON: {e}"
                                            )),
                                        }
                                    }
                                    Ok(Err(e)) => {
                                        DriverBridgeResponse::err(format!("socket read error: {e}"))
                                    }
                                    Err(_) => DriverBridgeResponse::err(format!(
                                        "anvil-drive request read timed out after {}s",
                                        DRIVER_BRIDGE_IO_TIMEOUT.as_secs()
                                    )),
                                };
                                if let Ok(mut encoded) = serde_json::to_string(&resp) {
                                    encoded.push('\n');
                                    let _ = tokio::time::timeout(DRIVER_BRIDGE_IO_TIMEOUT, async {
                                        let _ = w.write_all(encoded.as_bytes()).await;
                                        let _ = w.flush().await;
                                        let _ = w.shutdown().await;
                                    })
                                    .await;
                                }
                            });
                        }
                        Err(e) => {
                            warn!("anvil-drive listener error: {e}");
                            break;
                        }
                    }
                }
            }
        }
    });
    Ok(handle)
}

#[cfg(not(unix))]
async fn spawn_driver_bridge_listener(
    _socket_path: PathBuf,
    _ctx: DriverBridgeContext,
) -> Result<tokio::task::JoinHandle<()>> {
    Err(WorkerError::Process(
        "anvil-drive unix socket bridge is currently supported on Unix hosts only".into(),
    ))
}

#[async_trait]
impl WorkerHarnessAdapter for MasterHarnessAdapter {
    fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    fn harness_kind(&self) -> HarnessKind {
        HarnessKind::Master
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            harness_kind: HarnessKind::Master,
            transport: "master-paired-uds-bridge".to_string(),
            contract_injection: "split_master_driver_playbooks_and_subordinate_lease".to_string(),
            native_follow_up_queue: false,
            supports_mid_turn_steer: true,
            native_plan_stream: true,
            side_thread_strategy: "delegates read-only consultation to master harness".to_string(),
            default_model: DEFAULT_MASTER_PAIR_SPEC.to_string(),
            persist_external_sessions: None,
        }
    }

    fn attach_admission_handle(&self, handle: crate::WorkloadAdmissionHandle) {
        for child in self.child_adapters.values() {
            child.attach_admission_handle(handle.clone());
        }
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
        inspect_local_workspace_diff_with_baseline(path, baseline_commit).await
    }

    async fn init_git_workspace(&self, path: &str) -> Result<WorkspaceBinding> {
        init_local_git_workspace(&self.worker_id, path).await
    }

    async fn sync_stack_contract(
        &self,
        project_id: &ProjectId,
        contract_markdown: &str,
    ) -> Result<()> {
        self.contracts
            .write()
            .await
            .insert(project_id.clone(), contract_markdown.to_string());
        if let Some(pair) = self.pairs.read().await.get(project_id).cloned() {
            self.sync_split_contracts_for_pair(
                project_id,
                &pair.spec,
                &pair.master_adapter,
                &pair.subordinate_adapter,
                &pair.state,
            )
            .await?;
        }
        Ok(())
    }

    async fn configure_launch_scope(
        &self,
        project_id: &ProjectId,
        scope: BuilderLaunchScope,
    ) -> Result<()> {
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
        let spec = MasterHarnessSpec::parse(model)
            .map_err(WorkerError::InvalidArgument)?;
        let master = self.child_adapter(spec.master_harness)?;
        master
            .consult_side_thread(binding, &spec.master_model, question)
            .await
    }

    async fn run_ephemeral_specialist(
        &self,
        binding: &WorkspaceBinding,
        spec: &crate::types::EphemeralHarnessRunSpec,
    ) -> Result<crate::types::EphemeralHarnessRunOutput> {
        let pair = MasterHarnessSpec::parse(&spec.model).map_err(WorkerError::InvalidArgument)?;
        let master = self.child_adapter(pair.master_harness)?;
        let child_spec = crate::types::EphemeralHarnessRunSpec {
            model: pair.master_model.clone(),
            prompt: spec.prompt.clone(),
            allow_web_research: spec.allow_web_research,
            allow_browseros: spec.allow_browseros,
            allow_shell: spec.allow_shell,
            timeout_secs: spec.timeout_secs,
        };
        let mut out = master.run_ephemeral_specialist(binding, &child_spec).await?;
        let raw_child = out
            .resolved_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(pair.master_model.as_str());
        let mut bare_child = raw_child;
        // Strip any redundant leading `master:`/`master/` or `<master_harness>:`/`<master_harness>/`
        // prefix so `resolved_model` is canonically single-prefixed (`<master_harness>/<model>`)
        // and never becomes `master:agy:...` or `agy:agy:...` when callers add a badge prefix.
        loop {
            let stripped = if let Some((head, rest)) = bare_child.split_once(':')
                && matches!(
                    HarnessKind::parse_loose(head),
                    Some(h) if h == pair.master_harness || h == HarnessKind::Master
                )
                && !anvil_projects::is_valid_reasoning_effort(rest)
                && !rest.trim().is_empty()
            {
                Some(rest.trim())
            } else if let Some((head, rest)) = bare_child.split_once('/')
                && (HarnessKind::parse_loose(head) == Some(pair.master_harness)
                    || HarnessKind::parse_loose(head) == Some(HarnessKind::Master))
                && !rest.trim().is_empty()
            {
                Some(rest.trim())
            } else {
                None
            };
            match stripped {
                Some(next) => bare_child = next,
                None => break,
            }
        }
        out.resolved_model = Some(format!("{}/{}", pair.master_harness.as_str(), bare_child));
        Ok(out)
    }

    async fn discover_external_sessions(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        max_sessions: usize,
    ) -> Result<Vec<ExternalSessionSummary>> {
        let spec = self
            .pairs
            .read()
            .await
            .get(project_id)
            .map(|p| p.spec.clone())
            .unwrap_or_default();
        let mut combined = Vec::new();
        if let Ok(master) = self.child_adapter(spec.master_harness)
            && let Ok(list) = master
                .discover_external_sessions(project_id, binding, max_sessions)
                .await
        {
            combined.extend(list);
        }
        if spec.subordinate_harness != spec.master_harness
            && let Ok(sub) = self.child_adapter(spec.subordinate_harness)
            && let Ok(list) = sub
                .discover_external_sessions(project_id, binding, max_sessions)
                .await
        {
            combined.extend(list);
        }
        combined.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        combined.truncate(max_sessions);
        Ok(combined)
    }

    async fn ensure_managed_thread(
        &self,
        project_id: &ProjectId,
        binding: &WorkspaceBinding,
        model: &str,
    ) -> Result<TrackedThread> {
        let spec = MasterHarnessSpec::parse(model)
            .map_err(WorkerError::InvalidArgument)?;
        let outer_scope = self
            .launch_scopes
            .read()
            .await
            .get(project_id)
            .cloned()
            .unwrap_or_default();

        let existing = self.pairs.read().await.get(project_id).cloned();
        if let Some(existing) = existing {
            let same_ws = existing.binding.path == binding.path;
            let same_spec = existing.spec == spec;
            let same_scope = !existing
                .outer_scope
                .requires_respawn_compared_to(&outer_scope);
            let master_alive = existing
                .master_adapter
                .managed_thread_alive(project_id)
                .await?;
            let is_busy = existing.state.read().await.is_busy;

            if same_ws && same_spec && same_scope && master_alive {
                let st = existing.state.read().await;
                let mut t = TrackedThread::new_managed(
                    st.thread_id.clone(),
                    project_id.clone(),
                    self.worker_id.clone(),
                    HarnessKind::Master,
                    st.session_ref.clone(),
                    st.model.clone(),
                );
                t.requested_model = st.requested_model.clone();
                t.effective_permissions = st.effective_permissions.clone();
                t.status = if st.provider_backoff.is_some() {
                    ThreadStatus::Waiting
                } else if st.is_busy {
                    ThreadStatus::Busy
                } else {
                    ThreadStatus::Idle
                };
                t.active_tool = st.active_tool.clone();
                t.active_turn_id = st.active_turn_id.clone();
                t.provider_backoff = st.provider_backoff.clone();
                t.paired_state = st.paired_state.clone();
                t.rolling_summary = st.rolling_summary();
                t.updated_at = st.updated_at;
                return Ok(t);
            }

            if master_alive && is_busy {
                return Err(WorkerError::Process(format!(
                    "master harness for project `{project_id}` is busy on `{}` (access `{}`); refusing incompatible request for `{}` (access `{}`)",
                    existing.spec.canonical_spec(),
                    existing.outer_scope.access.as_str(),
                    spec.canonical_spec(),
                    outer_scope.access.as_str()
                )));
            }

            existing.shutdown().await?;
            self.pairs.write().await.remove(project_id);
        }

        let master_adapter = self.child_adapter(spec.master_harness)?;
        let subordinate_adapter = self.child_adapter(spec.subordinate_harness)?;

        let bin_dir = stage_anvil_drive_shim(&self.managed_root)?;
        let socket_path = short_driver_socket_path(project_id);
        let token = format!("drv-{}", Uuid::new_v4().simple());

        let master_scope = Self::build_master_launch_scope(
            &outer_scope,
            &spec,
            &bin_dir,
            &socket_path,
            &token,
        );
        let sub_scope = Self::build_subordinate_launch_scope(&outer_scope);

        master_adapter
            .configure_launch_scope(project_id, master_scope)
            .await?;
        subordinate_adapter
            .configure_launch_scope(project_id, sub_scope)
            .await?;

        let canonical_model = spec.canonical_spec();
        let thread_id = format!("master-{project_id}");
        let mut runtime_state = ManagedRuntimeState::new(
            HarnessKind::Master,
            thread_id.clone(),
            binding.path.clone(),
            canonical_model.clone(),
            binding.path.clone(),
        );
        runtime_state.requested_model = Some(canonical_model.clone());
        runtime_state.paired_state = Some(PairedHarnessState::from_spec(&spec));
        let state = Arc::new(RwLock::new(runtime_state));

        self.sync_split_contracts_for_pair(
            project_id,
            &spec,
            &master_adapter,
            &subordinate_adapter,
            &state,
        )
        .await?;

        // Subscribe to both child adapters BEFORE spawning so zero initial events are dropped.
        let mut master_rx = master_adapter.subscribe();
        let mut master_raw_rx = master_adapter.subscribe_raw();
        let mut sub_rx = subordinate_adapter.subscribe();
        let mut sub_raw_rx = subordinate_adapter.subscribe_raw();

        let pending_sub_questions: Arc<Mutex<HashMap<String, PendingSubordinateQuestion>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let recent_sub_events: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_RECENT_SUB_EVENTS)));
        let subordinate_ensured = Arc::new(Mutex::new(false));

        let bridge_ctx = DriverBridgeContext {
            admission: self.admission.read().unwrap_or_else(|e| e.into_inner()).clone(),
            project_id: project_id.clone(),
            worker_id: self.worker_id.clone(),
            spec: spec.clone(),
            binding: binding.clone(),
            subordinate_adapter: Arc::clone(&subordinate_adapter),
            subordinate_ensured: Arc::clone(&subordinate_ensured),
            state: Arc::clone(&state),
            pending_sub_questions: Arc::clone(&pending_sub_questions),
            recent_sub_events: Arc::clone(&recent_sub_events),
            events_tx: self.events_tx.clone(),
            raw_events_tx: self.raw_events_tx.clone(),
            token,
        };
        let bridge_task = spawn_driver_bridge_listener(socket_path.clone(), bridge_ctx).await?;

        let master_thread = match master_adapter
            .ensure_managed_thread(project_id, binding, &spec.master_model)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                bridge_task.abort();
                let _ = tokio::fs::remove_file(&socket_path).await;
                return Err(e);
            }
        };

        let effective_permissions = EffectiveLaunchPermissions {
            requested_access: outer_scope.access,
            effective_access: outer_scope.access,
            sandbox_mode: format!(
                "master:{}+sub:{}",
                spec.master_access.short_tag(),
                outer_scope.access.as_str()
            ),
            permission_mode: spec.master_access.as_str().to_string(),
            enforced_allowed_tools: outer_scope.allowed_tools.clone(),
            enforced_disallowed_tools: outer_scope.disallowed_tools.clone(),
            enforced_context_policy: outer_scope.context_policy,
            enforced_owned_paths: outer_scope.owned_paths.clone(),
            enforced_by_worker_id: self.worker_id.to_string(),
            acknowledged_at: Utc::now(),
        };
        {
            let mut st = state.write().await;
            st.effective_permissions = Some(effective_permissions.clone());
            st.session_ref = master_thread.session_ref.clone();
            if let Some(ref mut paired) = st.paired_state {
                paired.master_model = master_thread.model.clone();
            }
        }

        // Forward Master canonical events -> outer HarnessKind::Master stream + PairedHarnessState.
        let (master_flush, mut flush_rx) =
            tokio::sync::mpsc::channel::<tokio::sync::oneshot::Sender<()>>(1);
        let master_ev_task = {
            let pid = project_id.clone();
            let wid = self.worker_id.clone();
            let tid = thread_id.clone();
            let st_arc = Arc::clone(&state);
            let tx = self.events_tx.clone();
            let master_h = spec.master_harness;
            tokio::spawn(async move {
                let mut flushing: Option<tokio::sync::oneshot::Sender<()>> = None;
                let mut remaining = 0;
                loop {
                    let next = if remaining > 0 {
                        remaining -= 1;
                        master_rx.recv().await
                    } else {
                        if let Some(ack) = flushing.take() {
                            let _ = ack.send(());
                        }
                        tokio::select! {
                            event = master_rx.recv() => event,
                            request = flush_rx.recv() => {
                                let Some(ack) = request else { break };
                                // Freeze the backlog at shutdown. Traffic from other projects
                                // on this shared adapter must not keep the pair alive.
                                remaining = master_rx.len();
                                flushing = Some(ack);
                                continue;
                            }
                        }
                    };
                    let ev = match next {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            remaining = remaining.min(master_rx.len());
                            warn!(project_id = %pid, skipped, "master event forwarder lagged; continuing");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if ev.project_id() != &pid {
                        continue;
                    }
                    match ev {
                        CanonicalThreadEvent::TurnStarted { .. } => {
                            {
                                let mut st = st_arc.write().await;
                                st.is_busy = true;
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_status = ThreadStatus::Busy;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::TurnStarted {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                            });
                        }
                        CanonicalThreadEvent::ToolStarted {
                            tool_call_id,
                            tool_name,
                            args_summary,
                            ..
                        } => {
                            let labeled = format!("master:{tool_name}");
                            {
                                let mut st = st_arc.write().await;
                                st.active_tool = Some(labeled.clone());
                                st.tool_calls_since_start =
                                    st.tool_calls_since_start.saturating_add(1);
                                st.push_note(format!(
                                    "[master:{}] {tool_name} {}",
                                    master_h.as_str(),
                                    truncate_line(&args_summary, 110)
                                ));
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_status = ThreadStatus::Busy;
                                    p.master_active_tool = Some(tool_name.clone());
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::ToolStarted {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                tool_call_id,
                                tool_name: labeled,
                                args_summary,
                            });
                        }
                        CanonicalThreadEvent::ToolFinished {
                            tool_call_id,
                            tool_name,
                            is_error,
                            result_summary,
                            ..
                        } => {
                            let labeled = format!("master:{tool_name}");
                            {
                                let mut st = st_arc.write().await;
                                if st.active_tool.as_deref() == Some(labeled.as_str()) {
                                    st.active_tool = None;
                                }
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_active_tool = None;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::ToolFinished {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                tool_call_id,
                                tool_name: labeled,
                                is_error,
                                result_summary,
                            });
                        }
                        CanonicalThreadEvent::PlanUpdated { items, .. } => {
                            let _ = tx.send(CanonicalThreadEvent::PlanUpdated {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                items,
                            });
                        }
                        CanonicalThreadEvent::ReasoningUpdated {
                            summary, is_final, ..
                        } => {
                            {
                                let mut st = st_arc.write().await;
                                st.last_reasoning_summary = Some(summary.clone());
                            }
                            let _ = tx.send(CanonicalThreadEvent::ReasoningUpdated {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                summary,
                                is_final,
                            });
                        }
                        CanonicalThreadEvent::AssistantMessage { text, .. } => {
                            {
                                let mut st = st_arc.write().await;
                                st.last_assistant_text = Some(text.clone());
                                st.push_note(format!("master: {}", truncate_line(&text, 160)));
                            }
                            let _ = tx.send(CanonicalThreadEvent::AssistantMessage {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                text,
                            });
                        }
                        CanonicalThreadEvent::TokenUsageReported {
                            harness_kind,
                            model,
                            input_tokens,
                            output_tokens,
                            cached_input_tokens,
                            ..
                        } => {
                            {
                                let mut st = st_arc.write().await;
                                st.record_token_delta(
                                    input_tokens,
                                    output_tokens,
                                    cached_input_tokens,
                                );
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_input_tokens =
                                        p.master_input_tokens.saturating_add(input_tokens);
                                    p.master_output_tokens =
                                        p.master_output_tokens.saturating_add(output_tokens);
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::TokenUsageReported {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                worker_id: wid.clone(),
                                harness_kind,
                                model,
                                input_tokens,
                                output_tokens,
                                cached_input_tokens,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoff { backoff, .. } => {
                            {
                                let mut st = st_arc.write().await;
                                st.provider_backoff = Some(backoff.clone());
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_status = ThreadStatus::Waiting;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::ProviderBackoff {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                backoff,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoffCleared { .. } => {
                            {
                                let mut st = st_arc.write().await;
                                let sub_bo = st
                                    .paired_state
                                    .as_ref()
                                    .and_then(|p| p.subordinate_backoff.clone());
                                st.provider_backoff = sub_bo;
                                if let Some(ref mut p) = st.paired_state
                                    && p.master_status == ThreadStatus::Waiting
                                {
                                    p.master_status = ThreadStatus::Busy;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                            });
                        }
                        CanonicalThreadEvent::UserInputRequested {
                            request_id,
                            title,
                            questions,
                            ..
                        } => {
                            let _ = tx.send(CanonicalThreadEvent::UserInputRequested {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                worker_id: wid.clone(),
                                harness_kind: HarnessKind::Master,
                                request_id,
                                title,
                                questions,
                            });
                        }
                        CanonicalThreadEvent::UserInputResolved {
                            request_id,
                            cancelled,
                            ..
                        } => {
                            let _ = tx.send(CanonicalThreadEvent::UserInputResolved {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                request_id,
                                cancelled,
                            });
                        }
                        CanonicalThreadEvent::AgentSettled {
                            aborted,
                            last_assistant_text,
                            ..
                        } => {
                            {
                                let mut st = st_arc.write().await;
                                st.is_busy = false;
                                st.active_tool = None;
                                st.provider_backoff = None;
                                if let Some(ref t) = last_assistant_text {
                                    st.last_assistant_text = Some(t.clone());
                                }
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_status = ThreadStatus::Idle;
                                    p.master_active_tool = None;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::AgentSettled {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                aborted,
                                last_assistant_text,
                            });
                        }
                        CanonicalThreadEvent::Error { message, .. } => {
                            {
                                let mut st = st_arc.write().await;
                                st.is_busy = false;
                                st.push_note(format!("master error: {message}"));
                                if let Some(ref mut p) = st.paired_state {
                                    p.master_status = ThreadStatus::Error;
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::Error {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                message,
                            });
                        }
                        CanonicalThreadEvent::ThreadStarted { .. }
                        | CanonicalThreadEvent::QueueUpdated { .. } => {}
                    }
                }
            })
        };

        // Forward Master raw records tagged with `[master]`.
        let master_raw_task = {
            let pid = project_id.clone();
            let wid = self.worker_id.clone();
            let tid = thread_id.clone();
            let raw_tx = self.raw_events_tx.clone();
            tokio::spawn(async move {
                loop {
                    let ev = match master_raw_rx.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(project_id = %pid, skipped, "master raw event forwarder lagged; continuing");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if ev.project_id != pid {
                        continue;
                    }
                    let _ = raw_tx.send(RawHarnessEmit {
                        project_id: pid.clone(),
                        thread_id: tid.clone(),
                        worker_id: wid.clone(),
                        harness_kind: HarnessKind::Master,
                        event_type: format!("master:{}", ev.event_type),
                        summary: format!("[master:{}] {}", ev.harness_kind.as_str(), ev.summary),
                        raw_json: ev.raw_json,
                    });
                }
            })
        };

        // Forward Subordinate canonical events -> PairedHarnessState, token rollup, backoff, and
        // tool telemetry (NEVER forwarding Subordinate's `AgentSettled` as outer `AgentSettled`!).
        let sub_ev_task = {
            let pid = project_id.clone();
            let wid = self.worker_id.clone();
            let tid = thread_id.clone();
            let st_arc = Arc::clone(&state);
            let tx = self.events_tx.clone();
            let recent_sub = Arc::clone(&recent_sub_events);
            let pending_qs = Arc::clone(&pending_sub_questions);
            let sub_h = spec.subordinate_harness;
            tokio::spawn(async move {
                let push_sub = |buf: &mut VecDeque<String>, line: String| {
                    buf.push_back(truncate_line(&line, 220));
                    while buf.len() > MAX_RECENT_SUB_EVENTS {
                        buf.pop_front();
                    }
                };
                loop {
                    let ev = match sub_rx.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(project_id = %pid, skipped, "subordinate event forwarder lagged; continuing");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if ev.project_id() != &pid {
                        continue;
                    }
                    match ev {
                        CanonicalThreadEvent::TurnStarted { .. } => {
                            {
                                let mut st = st_arc.write().await;
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_status = ThreadStatus::Busy;
                                    p.subordinate_backoff = None;
                                }
                            }
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!("[sub:{}] turn started", sub_h.as_str()),
                            );
                        }
                        CanonicalThreadEvent::ToolStarted {
                            tool_call_id,
                            tool_name,
                            args_summary,
                            ..
                        } => {
                            let labeled = format!("sub[{}:{}]", sub_h.as_str(), tool_name);
                            {
                                let mut st = st_arc.write().await;
                                st.tool_calls_since_start =
                                    st.tool_calls_since_start.saturating_add(1);
                                st.push_note(format!(
                                    "[sub:{}] {tool_name} {}",
                                    sub_h.as_str(),
                                    truncate_line(&args_summary, 110)
                                ));
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_status = ThreadStatus::Busy;
                                    p.subordinate_active_tool = Some(tool_name.clone());
                                }
                            }
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!("tool_start {tool_name}: {}", truncate_line(&args_summary, 140)),
                            );
                            let _ = tx.send(CanonicalThreadEvent::ToolStarted {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                tool_call_id: format!("sub-{tool_call_id}"),
                                tool_name: labeled,
                                args_summary,
                            });
                        }
                        CanonicalThreadEvent::ToolFinished {
                            tool_call_id,
                            tool_name,
                            is_error,
                            result_summary,
                            ..
                        } => {
                            let labeled = format!("sub[{}:{}]", sub_h.as_str(), tool_name);
                            {
                                let mut st = st_arc.write().await;
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_active_tool = None;
                                }
                            }
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!(
                                    "tool_end {tool_name} ({}): {}",
                                    if is_error { "err" } else { "ok" },
                                    truncate_line(&result_summary, 140)
                                ),
                            );
                            let _ = tx.send(CanonicalThreadEvent::ToolFinished {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                tool_call_id: format!("sub-{tool_call_id}"),
                                tool_name: labeled,
                                is_error,
                                result_summary,
                            });
                        }
                        CanonicalThreadEvent::AssistantMessage { text, .. } => {
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!("assistant: {}", truncate_line(&text, 180)),
                            );
                            let mut st = st_arc.write().await;
                            st.push_note(format!(
                                "[sub:{}] {}",
                                sub_h.as_str(),
                                truncate_line(&text, 150)
                            ));
                        }
                        CanonicalThreadEvent::TokenUsageReported {
                            harness_kind,
                            model,
                            input_tokens,
                            output_tokens,
                            cached_input_tokens,
                            ..
                        } => {
                            {
                                let mut st = st_arc.write().await;
                                st.record_token_delta(
                                    input_tokens,
                                    output_tokens,
                                    cached_input_tokens,
                                );
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_input_tokens =
                                        p.subordinate_input_tokens.saturating_add(input_tokens);
                                    p.subordinate_output_tokens =
                                        p.subordinate_output_tokens.saturating_add(output_tokens);
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::TokenUsageReported {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                worker_id: wid.clone(),
                                harness_kind,
                                model,
                                input_tokens,
                                output_tokens,
                                cached_input_tokens,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoff { backoff, .. } => {
                            {
                                let mut st = st_arc.write().await;
                                st.provider_backoff = Some(backoff.clone());
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_status = ThreadStatus::Waiting;
                                    p.subordinate_backoff = Some(backoff.clone());
                                }
                            }
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!("provider_backoff: {}", backoff.reason),
                            );
                            let _ = tx.send(CanonicalThreadEvent::ProviderBackoff {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                                backoff,
                            });
                        }
                        CanonicalThreadEvent::ProviderBackoffCleared { .. } => {
                            {
                                let mut st = st_arc.write().await;
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_backoff = None;
                                    if p.subordinate_status == ThreadStatus::Waiting {
                                        p.subordinate_status = ThreadStatus::Busy;
                                    }
                                    if p.master_status != ThreadStatus::Waiting {
                                        st.provider_backoff = None;
                                    }
                                }
                            }
                            let _ = tx.send(CanonicalThreadEvent::ProviderBackoffCleared {
                                project_id: pid.clone(),
                                thread_id: tid.clone(),
                            });
                        }
                        CanonicalThreadEvent::UserInputRequested {
                            request_id,
                            title,
                            questions,
                            ..
                        } => {
                            pending_qs.lock().await.insert(
                                request_id.clone(),
                                PendingSubordinateQuestion {
                                    request_id: request_id.clone(),
                                    title: title.clone(),
                                    questions,
                                },
                            );
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!("user_input_requested ({request_id}): {title}"),
                            );
                        }
                        CanonicalThreadEvent::UserInputResolved { request_id, .. } => {
                            pending_qs.lock().await.remove(&request_id);
                        }
                        CanonicalThreadEvent::AgentSettled {
                            aborted,
                            last_assistant_text,
                            ..
                        } => {
                            {
                                let mut st = st_arc.write().await;
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_status = ThreadStatus::Idle;
                                    p.subordinate_active_tool = None;
                                    p.subordinate_backoff = None;
                                }
                                st.push_note(format!(
                                    "[sub:{}] settled{}",
                                    sub_h.as_str(),
                                    if aborted { " (aborted)" } else { "" }
                                ));
                            }
                            push_sub(
                                &mut *recent_sub.lock().await,
                                format!(
                                    "settled{}: {}",
                                    if aborted { " (aborted)" } else { "" },
                                    last_assistant_text
                                        .as_deref()
                                        .map(|t| truncate_line(t, 140))
                                        .unwrap_or_default()
                                ),
                            );
                        }
                        CanonicalThreadEvent::Error { message, .. } => {
                            {
                                let mut st = st_arc.write().await;
                                if let Some(ref mut p) = st.paired_state {
                                    p.subordinate_status = ThreadStatus::Error;
                                    p.subordinate_active_tool = None;
                                }
                                st.push_note(format!("[sub:{}] error: {message}", sub_h.as_str()));
                            }
                            push_sub(&mut *recent_sub.lock().await, format!("error: {message}"));
                        }
                        CanonicalThreadEvent::ThreadStarted { model, .. } => {
                            let mut st = st_arc.write().await;
                            if let Some(ref mut p) = st.paired_state {
                                p.subordinate_model = model;
                            }
                        }
                        CanonicalThreadEvent::PlanUpdated { .. }
                        | CanonicalThreadEvent::ReasoningUpdated { .. }
                        | CanonicalThreadEvent::QueueUpdated { .. } => {}
                    }
                }
            })
        };

        // Forward Subordinate raw records tagged with `[sub]`.
        let sub_raw_task = {
            let pid = project_id.clone();
            let wid = self.worker_id.clone();
            let tid = thread_id.clone();
            let raw_tx = self.raw_events_tx.clone();
            tokio::spawn(async move {
                loop {
                    let ev = match sub_raw_rx.recv().await {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(project_id = %pid, skipped, "subordinate raw event forwarder lagged; continuing");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if ev.project_id != pid {
                        continue;
                    }
                    let _ = raw_tx.send(RawHarnessEmit {
                        project_id: pid.clone(),
                        thread_id: tid.clone(),
                        worker_id: wid.clone(),
                        harness_kind: HarnessKind::Master,
                        event_type: format!("sub:{}", ev.event_type),
                        summary: format!("[sub:{}] {}", ev.harness_kind.as_str(), ev.summary),
                        raw_json: ev.raw_json,
                    });
                }
            })
        };

        let pair = Arc::new(ManagedMasterPair {
            project_id: project_id.clone(),
            spec: spec.clone(),
            binding: binding.clone(),
            outer_scope,
            master_adapter,
            subordinate_adapter,
            state: Arc::clone(&state),
            pending_sub_questions,
            bridge_socket_path: socket_path,
            bridge_task,
            master_flush,
            master_ev_task,
            master_raw_task,
            sub_ev_task,
            sub_raw_task,
        });
        self.pairs.write().await.insert(project_id.clone(), pair);

        let _ = self.events_tx.send(CanonicalThreadEvent::ThreadStarted {
            project_id: project_id.clone(),
            thread_id: thread_id.clone(),
            worker_id: self.worker_id.clone(),
            harness_kind: HarnessKind::Master,
            model: canonical_model.clone(),
            requested_model: Some(canonical_model.clone()),
            session_ref: master_thread.session_ref.clone(),
        });

        debug!(
            project_id = %project_id,
            pair = %canonical_model,
            "started native Master -> Subordinate harness pair"
        );

        let mut tracked = TrackedThread::new_managed(
            thread_id,
            project_id.clone(),
            self.worker_id.clone(),
            HarnessKind::Master,
            master_thread.session_ref,
            canonical_model.clone(),
        );
        tracked.requested_model = Some(canonical_model);
        tracked.effective_permissions = Some(effective_permissions);
        tracked.paired_state = state.read().await.paired_state.clone();
        Ok(tracked)
    }

    async fn dispatch(
        &self,
        project_id: &ProjectId,
        mode: DispatchMode,
        message: &str,
    ) -> Result<String> {
        let pair = self
            .pairs
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;

        // Refresh split contracts before dispatching so any updated contexts/playbooks take effect.
        let _ = self
            .sync_split_contracts_for_pair(
                project_id,
                &pair.spec,
                &pair.master_adapter,
                &pair.subordinate_adapter,
                &pair.state,
            )
            .await;

        let previous = {
            let mut st = pair.state.write().await;
            let previous = (
                st.is_busy,
                st.paired_state.as_ref().map(|p| p.master_status),
            );
            st.is_busy = true;
            if let Some(p) = &mut st.paired_state {
                p.master_status = ThreadStatus::Busy;
            }
            previous
        };
        let result = pair
            .master_adapter
            .dispatch(project_id, mode, message)
            .await;
        if result.is_err() {
            let mut st = pair.state.write().await;
            // Preserve a terminal event delivered while dispatch was in flight.
            if st.is_busy {
                st.is_busy = previous.0;
                if let (Some(p), Some(status)) = (&mut st.paired_state, previous.1) {
                    p.master_status = status;
                }
            }
        }
        result
    }

    async fn respond_to_user_input(
        &self,
        project_id: &ProjectId,
        request_id: &str,
        resolution: BuilderUserInputResolution,
    ) -> Result<()> {
        let pair = self
            .pairs
            .read()
            .await
            .get(project_id)
            .cloned()
            .ok_or_else(|| WorkerError::ThreadNotRunning(project_id.to_string()))?;
        let is_sub = pair
            .pending_sub_questions
            .lock()
            .await
            .contains_key(request_id);
        if is_sub {
            pair.subordinate_adapter
                .respond_to_user_input(project_id, request_id, resolution)
                .await?;
            pair.pending_sub_questions.lock().await.remove(request_id);
            Ok(())
        } else {
            pair.master_adapter
                .respond_to_user_input(project_id, request_id, resolution)
                .await
        }
    }

    async fn abort(&self, project_id: &ProjectId) -> Result<()> {
        let Some(pair) = self.pairs.read().await.get(project_id).cloned() else {
            return Ok(());
        };
        let mut errs = Vec::new();
        if let Err(e) = pair.subordinate_adapter.abort(project_id).await
            && !matches!(e, WorkerError::ThreadNotRunning(_))
        {
            errs.push(format!("subordinate abort failed: {e}"));
        } else {
            let _ = pair.subordinate_adapter.clear_queue(project_id).await;
        }
        if let Err(e) = pair.master_adapter.abort(project_id).await
            && !matches!(e, WorkerError::ThreadNotRunning(_))
        {
            errs.push(format!("master abort failed: {e}"));
        } else {
            let _ = pair.master_adapter.clear_queue(project_id).await;
        }
        if !errs.is_empty() {
            return Err(WorkerError::Process(errs.join("; ")));
        }
        pair.pending_sub_questions.lock().await.clear();
        let mut st = pair.state.write().await;
        st.is_busy = false;
        st.active_tool = None;
        st.provider_backoff = None;
        if let Some(ref mut p) = st.paired_state {
            p.master_status = ThreadStatus::Idle;
            p.master_active_tool = None;
            p.subordinate_status = ThreadStatus::Idle;
            p.subordinate_active_tool = None;
            p.subordinate_backoff = None;
        }
        Ok(())
    }

    async fn clear_queue(&self, project_id: &ProjectId) -> Result<()> {
        let Some(pair) = self.pairs.read().await.get(project_id).cloned() else {
            return Ok(());
        };
        let _ = pair.subordinate_adapter.clear_queue(project_id).await;
        let _ = pair.master_adapter.clear_queue(project_id).await;
        Ok(())
    }

    async fn managed_thread_alive(&self, project_id: &ProjectId) -> Result<bool> {
        let Some(pair) = self.pairs.read().await.get(project_id).cloned() else {
            return Ok(false);
        };
        pair.master_adapter.managed_thread_alive(project_id).await
    }

    async fn thread_snapshot(&self, project_id: &ProjectId) -> Result<Option<ThreadSnapshot>> {
        let Some(pair) = self.pairs.read().await.get(project_id).cloned() else {
            return Ok(None);
        };
        Ok(Some(pair.state.read().await.snapshot(project_id, &self.worker_id)))
    }

    async fn list_active_snapshots(&self) -> Vec<ThreadSnapshot> {
        let pairs: Vec<(ProjectId, Arc<ManagedMasterPair>)> = self
            .pairs
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        let mut out = Vec::with_capacity(pairs.len());
        for (pid, pair) in pairs {
            let master_live = pair
                .master_adapter
                .thread_snapshot(&pid)
                .await
                .ok()
                .flatten();
            if master_live.is_none() {
                let mut st = pair.state.write().await;
                if st.is_busy {
                    st.is_busy = false;
                    st.active_tool = None;
                }
            }
            out.push(pair.state.read().await.snapshot(&pid, &self.worker_id));
        }
        out
    }

    async fn take_delta_since_last_check(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<(String, ThreadSnapshot)>> {
        let Some(pair) = self.pairs.read().await.get(project_id).cloned() else {
            return Ok(None);
        };
        let mut st = pair.state.write().await;
        let delta = st.drain_delta();
        let snap = st.snapshot(project_id, &self.worker_id);
        Ok(Some((delta, snap)))
    }

    async fn shutdown_project(&self, project_id: &ProjectId) -> Result<()> {
        let pair = self.pairs.read().await.get(project_id).cloned();
        if let Some(pair) = pair {
            pair.shutdown().await?;
            self.pairs.write().await.remove(project_id);
        }
        Ok(())
    }
}
