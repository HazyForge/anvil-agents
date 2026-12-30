//! Canonical streaming Ops Code Execution engine (`OpsCodeRunner`) with ZITADEL-ready
//! authorization hook (`OpsCodeAuthorizer`), secret environment scrubbing, concurrency limits,
//! live cancellation, and bounded stdout/stderr streaming.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anvil_protocol::{
    NodeId, OpsCallerPrincipal, OpsCodeExecRequest, OpsCodeLanguage, OpsCodeMode,
    OpsCodeNodeResult, OpsPolicySummary, OpsStreamKind, PeerOpsWsServerFrame,
};
use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{Semaphore, mpsc, watch};

const MAX_CODE_BYTES: usize = 256 * 1024;
const STREAM_READ_BUF_BYTES: usize = 4096;
const DEFAULT_MAX_STREAM_BYTES: usize = 512 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_MAX_TIMEOUT_SECS: u64 = 600;
const DEFAULT_MAX_CONCURRENT: usize = 4;

/// Node-local policy governing `run_ops_code` execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsCodePolicy {
    pub mode: OpsCodeMode,
    pub allowed_languages: Vec<OpsCodeLanguage>,
    pub default_timeout_secs: u64,
    pub max_timeout_secs: u64,
    pub max_output_bytes: usize,
    pub max_stream_bytes: usize,
    pub max_concurrent: usize,
    pub require_cluster_token_for_remote: bool,
    /// When `Some(root)`, this node operates in isolated Sandbox Node mode: all ops working
    /// directories are jailed inside `root` (defaulting `cwd` to `root`) and, when Linux `bwrap`
    /// user namespaces are available, execution runs with host OS mounted read-only and only
    /// `root` + ephemeral `/tmp` writable.
    pub sandbox_root: Option<PathBuf>,
}

impl Default for OpsCodePolicy {
    fn default() -> Self {
        Self {
            mode: OpsCodeMode::Cluster,
            allowed_languages: OpsCodeLanguage::ALL.to_vec(),
            default_timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_timeout_secs: DEFAULT_MAX_TIMEOUT_SECS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_stream_bytes: DEFAULT_MAX_STREAM_BYTES,
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            require_cluster_token_for_remote: true,
            sandbox_root: None,
        }
    }
}

/// Resolve a path component-by-component using `symlink_metadata()` + `read_link()` so BOTH
/// existing symlinks AND dangling symlinks are followed before checking sandbox containment.
fn resolve_path_following_symlinks(path: &Path) -> std::result::Result<PathBuf, String> {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::Component;

    enum PendingComp {
        Root,
        Prefix(OsString),
        Parent,
        Normal(OsString),
    }

    fn push_components_front(queue: &mut VecDeque<PendingComp>, p: &Path) {
        let mut items = Vec::new();
        for comp in p.components() {
            match comp {
                Component::Prefix(pref) => items.push(PendingComp::Prefix(pref.as_os_str().to_os_string())),
                Component::RootDir => items.push(PendingComp::Root),
                Component::CurDir => {}
                Component::ParentDir => items.push(PendingComp::Parent),
                Component::Normal(name) => items.push(PendingComp::Normal(name.to_os_string())),
            }
        }
        for item in items.into_iter().rev() {
            queue.push_front(item);
        }
    }

    const MAX_SYMLINK_HOPS: usize = 40;
    let mut queue = VecDeque::new();
    push_components_front(&mut queue, path);

    let mut resolved = PathBuf::new();
    let mut hops = 0usize;

    while let Some(comp) = queue.pop_front() {
        match comp {
            PendingComp::Prefix(pref) => {
                resolved.push(pref);
            }
            PendingComp::Root => {
                resolved.push(Component::RootDir.as_os_str());
            }
            PendingComp::Parent => {
                resolved.pop();
            }
            PendingComp::Normal(name) => {
                let candidate = resolved.join(&name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(format!(
                                "sandbox path boundary violation: too many symbolic links while resolving '{}'",
                                candidate.display()
                            ));
                        }
                        let target = std::fs::read_link(&candidate).map_err(|e| {
                            format!(
                                "sandbox path boundary violation: failed reading symlink '{}': {e}",
                                candidate.display()
                            )
                        })?;
                        if target.is_absolute() {
                            resolved.clear();
                        }
                        push_components_front(&mut queue, &target);
                    }
                    Ok(_) => {
                        resolved = candidate;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        resolved = candidate;
                    }
                    Err(e) => {
                        return Err(format!(
                            "sandbox path boundary violation: cannot inspect '{}': {e}",
                            candidate.display()
                        ));
                    }
                }
            }
        }
    }

    Ok(resolved)
}

/// Canonical host-path jail for Sandbox Nodes: expands `~`, resolves relative paths inside
/// `sandbox_root`, inspects every component with `symlink_metadata()` (defeating BOTH existing
/// and dangling symlink escapes as well as `..` traversals), and verifies the resulting path stays
/// strictly inside `sandbox_root`.
pub fn enforce_sandbox_path(sandbox_root: &Path, raw: &str) -> std::result::Result<PathBuf, String> {
    std::fs::create_dir_all(sandbox_root).map_err(|e| {
        format!(
            "failed to prepare sandbox root '{}': {e}",
            sandbox_root.display()
        )
    })?;
    let canon_root = std::fs::canonicalize(sandbox_root).map_err(|e| {
        format!(
            "failed to canonicalize sandbox root '{}': {e}",
            sandbox_root.display()
        )
    })?;

    let trimmed = raw.trim();
    let expanded = if trimmed.is_empty() || trimmed == "." {
        canon_root.clone()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(trimmed)
        }
    } else if trimmed == "~" {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| canon_root.clone())
    } else {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else {
            canon_root.join(p)
        }
    };

    let resolved = resolve_path_following_symlinks(&expanded)?;
    if !resolved.starts_with(&canon_root) {
        return Err(format!(
            "sandbox path boundary violation: '{}' escapes sandbox root '{}'",
            raw.trim(),
            canon_root.display()
        ));
    }
    Ok(resolved)
}

/// Probe once whether Linux Bubblewrap (`bwrap`) can create a read-only rootfs mount namespace
/// on this host (disabled when `ANVIL_SANDBOX_DISABLE_BWRAP=1` or non-Linux).
#[cfg(target_os = "linux")]
fn probe_bwrap_available() -> Option<String> {
    static CACHED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            if std::env::var("ANVIL_SANDBOX_DISABLE_BWRAP")
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            {
                return None;
            }
            let bwrap = find_in_path("bwrap")?;
            let ok = std::process::Command::new(&bwrap)
                .args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            ok.then_some(bwrap)
        })
        .clone()
}

#[cfg(not(target_os = "linux"))]
fn probe_bwrap_available() -> Option<String> {
    None
}

/// Structured denial returned by [`OpsCodeAuthorizer::authorize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsAuthDenied {
    pub code: String,
    pub reason: String,
}

impl OpsAuthDenied {
    pub fn new(code: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for OpsAuthDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.reason)
    }
}

/// Pluggable authorization boundary evaluated before every local or remote `run_ops_code` run.
///
/// Always runs *after* node-local [`OpsCodePolicy`] checks (disabled mode / local-only /
/// allowed languages), making it a clean extension point for OIDC / ZITADEL RBAC verification
/// (`subject`, `issuer`, `roles`) without changing the wire protocol or process runner.
#[async_trait]
pub trait OpsCodeAuthorizer: Send + Sync {
    async fn authorize(
        &self,
        principal: &OpsCallerPrincipal,
        request: &OpsCodeExecRequest,
        is_remote_peer: bool,
    ) -> std::result::Result<(), OpsAuthDenied>;
}

/// Canonical per-node streaming script runner with concurrency control, cancellation registry,
/// secret env scrubbing, and pluggable [`OpsCodeAuthorizer`].
#[derive(Clone)]
pub struct OpsCodeRunner {
    node_id: NodeId,
    node_label: String,
    policy: Arc<std::sync::RwLock<OpsCodePolicy>>,
    authorizer: Arc<std::sync::RwLock<Option<Arc<dyn OpsCodeAuthorizer>>>>,
    semaphore: Arc<Semaphore>,
    active_cancels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    /// M10: Tracks live spawned process PIDs so `shutdown_all()` can reap every running ops
    /// process group cleanly even for externally-cancelled runs.
    active_pids: Arc<Mutex<HashMap<String, u32>>>,
}

impl OpsCodeRunner {
    pub fn new(node_id: NodeId, node_label: String, policy: OpsCodePolicy) -> Self {
        let permits = policy.max_concurrent.max(1);
        Self {
            node_id,
            node_label,
            policy: Arc::new(std::sync::RwLock::new(policy)),
            authorizer: Arc::new(std::sync::RwLock::new(None)),
            semaphore: Arc::new(Semaphore::new(permits)),
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
            active_pids: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn policy(&self) -> OpsCodePolicy {
        self.policy
            .read()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    pub fn set_policy(&self, policy: OpsCodePolicy) {
        if let Ok(mut guard) = self.policy.write() {
            *guard = policy;
        }
    }

    pub fn attach_authorizer(&self, authorizer: Arc<dyn OpsCodeAuthorizer>) {
        if let Ok(mut guard) = self.authorizer.write() {
            *guard = Some(authorizer);
        }
    }

    pub fn has_custom_authorizer(&self) -> bool {
        self.authorizer
            .read()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn policy_summary(&self) -> OpsPolicySummary {
        let p = self.policy();
        OpsPolicySummary {
            mode: p.mode,
            require_cluster_token_for_remote: p.require_cluster_token_for_remote,
            max_timeout_secs: p.max_timeout_secs,
            default_timeout_secs: p.default_timeout_secs,
            max_output_bytes: p.max_output_bytes,
            max_concurrent: p.max_concurrent,
            allowed_languages: p.allowed_languages,
            available_interpreters: probe_available_interpreters(),
            custom_authorizer_attached: self.has_custom_authorizer(),
        }
    }

    /// Register a cancellation handle for `exec_id` (used for both local and remote-proxied runs).
    pub fn register_cancel_handle(&self, exec_id: &str) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        if let Ok(mut map) = self.active_cancels.lock() {
            map.insert(exec_id.to_string(), tx);
        }
        rx
    }

    pub fn unregister_cancel_handle(&self, exec_id: &str) {
        if let Ok(mut map) = self.active_cancels.lock() {
            map.remove(exec_id);
        }
    }

    /// Trigger cancellation for an active execution ID. Returns `true` if a live execution matched.
    pub fn cancel(&self, exec_id: &str) -> bool {
        if let Ok(map) = self.active_cancels.lock()
            && let Some(tx) = map.get(exec_id)
        {
            let _ = tx.send(true);
            return true;
        }
        false
    }

    /// Cancel and reap all active local ops-code process groups on daemon shutdown (`M10`).
    pub async fn shutdown_all(&self) {
        if let Ok(map) = self.active_cancels.lock() {
            for tx in map.values() {
                let _ = tx.send(true);
            }
        }
        let pids: Vec<u32> = self
            .active_pids
            .lock()
            .map(|mut map| map.drain().map(|(_, pid)| pid).collect())
            .unwrap_or_default();
        for pid in pids {
            anvil_cli_runtime::kill_process_group(pid);
        }
    }

    /// Count of currently running local `run_ops_code` child process groups (`wi-68` / M2).
    pub fn active_count(&self) -> usize {
        self.active_pids.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// Validate node-local policy + any attached custom authorizer (`ZITADEL` / RBAC hook).
    pub async fn authorize_request(
        &self,
        request: &OpsCodeExecRequest,
        is_remote_peer: bool,
        cluster_token_configured: bool,
    ) -> std::result::Result<(), OpsAuthDenied> {
        let policy = self.policy();
        match policy.mode {
            OpsCodeMode::Disabled => {
                return Err(OpsAuthDenied::new(
                    "ops_code_disabled",
                    format!(
                        "ops code execution is disabled on node '{}'",
                        self.node_label
                    ),
                ));
            }
            OpsCodeMode::LocalOnly if is_remote_peer => {
                return Err(OpsAuthDenied::new(
                    "ops_remote_disabled",
                    format!(
                        "node '{}' only allows local ops code execution (mode=local_only)",
                        self.node_label
                    ),
                ));
            }
            _ => {}
        }

        if is_remote_peer && policy.require_cluster_token_for_remote && !cluster_token_configured {
            return Err(OpsAuthDenied::new(
                "cluster_token_required",
                format!(
                    "node '{}' requires ANVIL_CLUSTER_TOKEN for remote ops code execution",
                    self.node_label
                ),
            ));
        }

        if !policy.allowed_languages.contains(&request.language) {
            let allowed: Vec<&str> = policy.allowed_languages.iter().map(|l| l.as_str()).collect();
            return Err(OpsAuthDenied::new(
                "language_not_allowed",
                format!(
                    "language '{}' is not permitted on node '{}' (allowed: {})",
                    request.language.as_str(),
                    self.node_label,
                    allowed.join(", ")
                ),
            ));
        }

        if request.code.trim().is_empty() {
            return Err(OpsAuthDenied::new(
                "empty_code",
                "code snippet must not be empty",
            ));
        }
        if request.code.len() > MAX_CODE_BYTES {
            return Err(OpsAuthDenied::new(
                "code_too_large",
                format!(
                    "code snippet exceeds maximum size ({} bytes > {} bytes)",
                    request.code.len(),
                    MAX_CODE_BYTES
                ),
            ));
        }

        let custom = self.authorizer.read().ok().and_then(|g| g.clone());
        if let Some(auth) = custom {
            auth.authorize(&request.principal, request, is_remote_peer)
                .await?;
        }
        Ok(())
    }

    /// Execute `request` locally on this node, streaming [`PeerOpsWsServerFrame`] messages as
    /// output arrives and honoring both timeout and `external_cancel_rx` / [`Self::cancel`].
    pub async fn execute_local_streaming(
        &self,
        mut request: OpsCodeExecRequest,
        is_remote_peer: bool,
        cluster_token_configured: bool,
        frame_tx: Option<mpsc::UnboundedSender<PeerOpsWsServerFrame>>,
        external_cancel_rx: Option<watch::Receiver<bool>>,
    ) -> OpsCodeNodeResult {
        if request.exec_id.trim().is_empty() {
            request.exec_id = format!("ops-{}", uuid::Uuid::new_v4().simple());
        }
        let exec_id = request.exec_id.clone();
        let started = Instant::now();

        if let Err(denied) = self
            .authorize_request(&request, is_remote_peer, cluster_token_configured)
            .await
        {
            let err_msg = denied.to_string();
            let res = self.error_result(&exec_id, request.language, started, err_msg.clone());
            if let Some(ref tx) = frame_tx {
                let _ = tx.send(PeerOpsWsServerFrame::Finished {
                    result: res.clone(),
                });
            }
            return res;
        }

        let policy = self.policy();
        let timeout_secs = request
            .timeout_secs
            .unwrap_or(policy.default_timeout_secs)
            .clamp(1, policy.max_timeout_secs.max(1));

        let cwd = match resolve_cwd(request.cwd.as_deref(), policy.sandbox_root.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                let res = self.error_result(&exec_id, request.language, started, err);
                if let Some(ref tx) = frame_tx {
                    let _ = tx.send(PeerOpsWsServerFrame::Finished {
                        result: res.clone(),
                    });
                }
                return res;
            }
        };

        let Some((program, prefix_args)) = resolve_interpreter(request.language) else {
            let err = format!(
                "no interpreter found in PATH on node '{}' for language '{}'",
                self.node_label,
                request.language.as_str()
            );
            let res = self.error_result(&exec_id, request.language, started, err);
            if let Some(ref tx) = frame_tx {
                let _ = tx.send(PeerOpsWsServerFrame::Finished {
                    result: res.clone(),
                });
            }
            return res;
        };

        // Acquire concurrency permit (bounded wait so bursty cluster calls queue cleanly).
        let permit = match tokio::time::timeout(
            Duration::from_secs(10),
            self.semaphore.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(p)) => p,
            Ok(Err(_)) => {
                let res = self.error_result(
                    &exec_id,
                    request.language,
                    started,
                    "ops execution semaphore closed".to_string(),
                );
                if let Some(ref tx) = frame_tx {
                    let _ = tx.send(PeerOpsWsServerFrame::Finished {
                        result: res.clone(),
                    });
                }
                return res;
            }
            Err(_) => {
                let res = self.error_result(
                    &exec_id,
                    request.language,
                    started,
                    format!(
                        "node '{}' is busy (max {} concurrent ops code executions reached)",
                        self.node_label, policy.max_concurrent
                    ),
                );
                if let Some(ref tx) = frame_tx {
                    let _ = tx.send(PeerOpsWsServerFrame::Finished {
                        result: res.clone(),
                    });
                }
                return res;
            }
        };

        // Materialize script into an ephemeral 0600 file removed automatically on drop.
        let temp_script = match TempScriptFile::create(
            &exec_id,
            request.language,
            &request.code,
            policy.sandbox_root.as_deref(),
        ) {
            Ok(f) => f,
            Err(err) => {
                drop(permit);
                let res = self.error_result(&exec_id, request.language, started, err);
                if let Some(ref tx) = frame_tx {
                    let _ = tx.send(PeerOpsWsServerFrame::Finished {
                        result: res.clone(),
                    });
                }
                return res;
            }
        };

        let mut cmd = if let (Some(sb_root), Some(bwrap_bin)) =
            (policy.sandbox_root.as_deref(), probe_bwrap_available())
        {
            let canon_root = std::fs::canonicalize(sb_root).unwrap_or_else(|_| sb_root.to_path_buf());
            let mut c = Command::new(&bwrap_bin);
            // Mount `--tmpfs /tmp` BEFORE `--bind <canon_root>` so even `/tmp/...` sandbox roots
            // remain visible and writable inside the bubblewrap namespace.
            c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"])
                .arg("--bind")
                .arg(&canon_root)
                .arg(&canon_root)
                .arg("--chdir")
                .arg(&cwd)
                .arg("--")
                .arg(&program)
                .args(&prefix_args)
                .arg(temp_script.path())
                .args(&request.args);
            c
        } else {
            let mut c = Command::new(&program);
            c.args(&prefix_args)
                .arg(temp_script.path())
                .args(&request.args)
                .current_dir(&cwd);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        anvil_cli_runtime::configure_process_group(&mut cmd);
        apply_scrubbed_env(&mut cmd, &self.node_id, &self.node_label, &exec_id);
        if let Some(ref sb_root) = policy.sandbox_root {
            let canon_root = std::fs::canonicalize(sb_root).unwrap_or_else(|_| sb_root.clone());
            cmd.env("ANVIL_SANDBOX", "1");
            cmd.env("ANVIL_SANDBOX_ROOT", canon_root);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                drop(temp_script);
                drop(permit);
                let res = self.error_result(
                    &exec_id,
                    request.language,
                    started,
                    format!("failed to spawn `{program}`: {err}"),
                );
                if let Some(ref tx) = frame_tx {
                    let _ = tx.send(PeerOpsWsServerFrame::Finished {
                        result: res.clone(),
                    });
                }
                return res;
            }
        };

        let pid = child.id();
        // M10: Always reap the entire process group on future drop/cancellation/panic.
        let mut process_group_guard = Some(anvil_cli_runtime::ProcessGroupKillGuard::new(pid));
        struct ActivePidUnregister {
            active_pids: Arc<Mutex<HashMap<String, u32>>>,
            exec_id: String,
        }
        impl Drop for ActivePidUnregister {
            fn drop(&mut self) {
                if let Ok(mut map) = self.active_pids.lock() {
                    map.remove(&self.exec_id);
                }
            }
        }
        if let Some(p) = pid
            && let Ok(mut map) = self.active_pids.lock()
        {
            map.insert(exec_id.clone(), p);
        }
        let _active_pid_guard = ActivePidUnregister {
            active_pids: Arc::clone(&self.active_pids),
            exec_id: exec_id.clone(),
        };
        if let Some(ref tx) = frame_tx {
            let _ = tx.send(PeerOpsWsServerFrame::Started {
                exec_id: exec_id.clone(),
                node_id: self.node_id.clone(),
                node_label: self.node_label.clone(),
                language: request.language,
                pid,
            });
        }

        let mut ext_cancel_rx = external_cancel_rx;
        // When invoked via `AnvilRuntime::execute_ops_code`, the caller already registered the
        // shared batch cancel handle under `exec_id` and passes `external_cancel_rx` to every
        // local + remote target. Re-registering under the same `exec_id` here would overwrite
        // that shared sender and orphan remote peer targets on `ops cancel`.
        let mut local_cancel_rx = if ext_cancel_rx.is_none() {
            Some(self.register_cancel_handle(&exec_id))
        } else {
            None
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (chunk_tx, mut chunk_rx) = mpsc::channel::<(OpsStreamKind, Vec<u8>)>(128);

        let mut stdout_reader =
            spawn_pipe_reader(stdout_pipe, OpsStreamKind::Stdout, chunk_tx.clone());
        let mut stderr_reader = spawn_pipe_reader(stderr_pipe, OpsStreamKind::Stderr, chunk_tx);

        // Collector task handles live forwarding + bounded head/tail stdout & stderr capture
        // concurrently with `child.wait()`. Captured bytes live in a shared mutex so even a
        // drain timeout or cancellation preserves all diagnostics emitted so far.
        struct OpsCapturedBuffers {
            stdout: crate::process_util::HeadTailBuffer,
            stderr: crate::process_util::HeadTailBuffer,
            stream_truncated: bool,
        }
        let captured = Arc::new(Mutex::new(OpsCapturedBuffers {
            stdout: crate::process_util::HeadTailBuffer::with_total_cap(policy.max_output_bytes),
            stderr: crate::process_util::HeadTailBuffer::with_total_cap(policy.max_output_bytes),
            stream_truncated: false,
        }));

        let node_id_c = self.node_id.clone();
        let node_label_c = self.node_label.clone();
        let exec_id_c = exec_id.clone();
        let frame_tx_c = frame_tx.clone();
        let max_stream = policy.max_stream_bytes;
        let captured_c = Arc::clone(&captured);

        let mut collector = crate::process_util::AbortOnDrop::new(tokio::spawn(async move {
            let mut total_streamed: usize = 0;
            let mut seq: u64 = 0;

            while let Some((stream, raw_bytes)) = chunk_rx.recv().await {
                if raw_bytes.is_empty() {
                    continue;
                }
                let data = String::from_utf8_lossy(&raw_bytes);
                let mut stream_trunc = false;
                // Forward live chunk up to max_stream_bytes.
                if total_streamed < max_stream {
                    let remaining_stream = max_stream - total_streamed;
                    let slice = if data.len() <= remaining_stream {
                        data.as_ref()
                    } else {
                        stream_trunc = true;
                        clip_utf8_prefix(&data, remaining_stream)
                    };
                    if !slice.is_empty() {
                        total_streamed += slice.len();
                        seq += 1;
                        if let Some(ref tx) = frame_tx_c {
                            let _ = tx.send(PeerOpsWsServerFrame::Chunk {
                                exec_id: exec_id_c.clone(),
                                node_id: node_id_c.clone(),
                                node_label: node_label_c.clone(),
                                stream,
                                seq,
                                data: slice.to_string(),
                            });
                        }
                    }
                } else {
                    stream_trunc = true;
                }

                // Capture bounded head+tail stdout/stderr independently so noisy stdout never
                // drops trailing stderr errors and memory stays strictly bounded.
                let mut guard = captured_c.lock().unwrap_or_else(|p| p.into_inner());
                if stream_trunc {
                    guard.stream_truncated = true;
                }
                match stream {
                    OpsStreamKind::Stdout => guard.stdout.push_bytes(&raw_bytes),
                    OpsStreamKind::Stderr => guard.stderr.push_bytes(&raw_bytes),
                }
            }
        }));

        let timeout_sleep = tokio::time::sleep(Duration::from_secs(timeout_secs));
        tokio::pin!(timeout_sleep);

        let mut timed_out = false;
        let mut cancelled = false;
        let mut exit_code: i32 = -1;
        let mut signal_err: Option<String> = None;
        let mut wait_err: Option<String> = None;
        let mut reap_err: Option<String> = None;

        tokio::select! {
            status = child.wait() => {
                match status {
                    Ok(st) => {
                        // Snapshot escaped descendants BEFORE deciding whether pipes closed cleanly.
                        if let Some(ref mut g) = process_group_guard {
                            g.capture_descendants();
                        }
                        if let Some(code) = st.code() {
                            exit_code = code;
                        } else if let Some((sig, _)) = crate::process_util::exit_signal_info(st) {
                            exit_code = 128 + sig;
                            signal_err = Some(format!(
                                "process terminated by {}",
                                crate::process_util::format_exit_status(st)
                            ));
                        } else {
                            exit_code = -1;
                            signal_err = Some(format!(
                                "process terminated abnormally ({})",
                                crate::process_util::format_exit_status(st)
                            ));
                        }
                    }
                    Err(err) => {
                        wait_err = Some(format!("wait failed: {err}"));
                        reap_err = reap_ops_process_tree(pid, &mut child, &mut process_group_guard).await;
                    }
                }
            }
            _ = &mut timeout_sleep => {
                timed_out = true;
                reap_err = reap_ops_process_tree(pid, &mut child, &mut process_group_guard).await;
            }
            _ = async {
                if let Some(ref mut rx) = local_cancel_rx {
                    wait_for_true(rx).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                cancelled = true;
                reap_err = reap_ops_process_tree(pid, &mut child, &mut process_group_guard).await;
            }
            _ = async {
                if let Some(ref mut rx) = ext_cancel_rx {
                    wait_for_true(rx).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                cancelled = true;
                reap_err = reap_ops_process_tree(pid, &mut child, &mut process_group_guard).await;
            }
        }

        if local_cancel_rx.is_some() {
            self.unregister_cancel_handle(&exec_id);
        }

        let drain_budget = if timed_out || cancelled || wait_err.is_some() {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(2)
        };
        let drain_deadline = tokio::time::Instant::now() + drain_budget;
        let mut drain_hung = false;
        if let Some(mut h) = stdout_reader.take() {
            if tokio::time::timeout_at(drain_deadline, &mut *h)
                .await
                .is_err()
            {
                drain_hung = true;
            }
            drop(h);
        }
        if let Some(mut h) = stderr_reader.take() {
            if tokio::time::timeout_at(drain_deadline, &mut *h)
                .await
                .is_err()
            {
                drain_hung = true;
            }
            drop(h);
        }

        if !timed_out
            && !cancelled
            && wait_err.is_none()
            && let Some(mut g) = process_group_guard.take()
        {
            if drain_hung {
                // A background child/grandchild inherited stdout or stderr and stayed alive
                // after the root process exited: kill and confirm the entire process group.
                g.kill_now();
                if !g
                    .confirm_gone(crate::process_util::DEFAULT_REAP_TIMEOUT)
                    .await
                {
                    reap_err = Some(format!(
                        "surviving pipe-holding process group {:?} did not exit within {}ms",
                        pid,
                        crate::process_util::DEFAULT_REAP_TIMEOUT.as_millis()
                    ));
                }
            } else {
                g.disarm();
            }
        }

        // Both pipe readers are dropped now, so `chunk_tx` is closed; give collector a short
        // grace window to finish draining queued chunks, then abort via `AbortOnDrop`.
        let _ = tokio::time::timeout(Duration::from_millis(250), &mut *collector).await;
        drop(collector);

        let (stdout, stderr, truncated) = {
            let guard = captured.lock().unwrap_or_else(|p| p.into_inner());
            let stdout = guard.stdout.render_lossy("\n…[stdout truncated]…\n");
            let stderr = guard.stderr.render_lossy("\n…[stderr truncated]…\n");
            let truncated = guard.stream_truncated
                || guard.stdout.is_truncated()
                || guard.stderr.is_truncated();
            (stdout, stderr, truncated)
        };

        drop(temp_script);
        drop(permit);

        let ok = !timed_out
            && !cancelled
            && wait_err.is_none()
            && signal_err.is_none()
            && exit_code == 0;
        let error = if timed_out {
            Some(match reap_err {
                Some(re) => format!("execution timed out after {timeout_secs}s (cleanup warning: {re})"),
                None => format!("execution timed out after {timeout_secs}s"),
            })
        } else if cancelled {
            Some(match reap_err {
                Some(re) => format!("execution cancelled (cleanup warning: {re})"),
                None => "execution cancelled".to_string(),
            })
        } else if let Some(we) = wait_err {
            Some(match reap_err {
                Some(re) => format!("{we} (cleanup warning: {re})"),
                None => we,
            })
        } else if let Some(se) = signal_err {
            Some(match reap_err {
                Some(re) => format!("{se} (cleanup warning: {re})"),
                None => se,
            })
        } else {
            reap_err.map(|re| format!("cleanup warning: {re}"))
        };

        let result = OpsCodeNodeResult {
            exec_id,
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            language: request.language,
            ok,
            exit_code,
            timed_out,
            cancelled,
            truncated,
            duration_ms: started.elapsed().as_millis() as u64,
            stdout,
            stderr,
            error,
        };

        if let Some(ref tx) = frame_tx {
            let _ = tx.send(PeerOpsWsServerFrame::Finished {
                result: result.clone(),
            });
        }
        result
    }

    fn error_result(
        &self,
        exec_id: &str,
        language: OpsCodeLanguage,
        started: Instant,
        error: String,
    ) -> OpsCodeNodeResult {
        OpsCodeNodeResult {
            exec_id: exec_id.to_string(),
            node_id: self.node_id.clone(),
            node_label: self.node_label.clone(),
            language,
            ok: false,
            exit_code: -1,
            timed_out: false,
            cancelled: false,
            truncated: false,
            duration_ms: started.elapsed().as_millis() as u64,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(error),
        }
    }
}

async fn reap_ops_process_tree(
    pid: Option<u32>,
    child: &mut tokio::process::Child,
    guard: &mut Option<anvil_cli_runtime::ProcessGroupKillGuard>,
) -> Option<String> {
    if let Some(ref mut g) = *guard {
        g.capture_descendants();
    }
    let reap_res = anvil_cli_runtime::kill_and_confirm_process_group(
        child,
        pid,
        crate::process_util::DEFAULT_REAP_TIMEOUT,
    )
    .await;
    let confirmed = match guard.take() {
        Some(mut g) => {
            if reap_res.is_err() {
                g.kill_now();
            }
            g.confirm_gone(Duration::from_millis(500)).await
        }
        None => true,
    };
    match reap_res {
        Err(err) => Some(err),
        Ok(()) if !confirmed => Some(format!(
            "process group {:?} still had live descendants after cleanup",
            pid
        )),
        Ok(()) => None,
    }
}

async fn wait_for_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn spawn_pipe_reader<R>(
    pipe: Option<R>,
    stream: OpsStreamKind,
    tx: mpsc::Sender<(OpsStreamKind, Vec<u8>)>,
) -> Option<crate::process_util::AbortOnDrop<()>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut reader = pipe?;
    Some(crate::process_util::AbortOnDrop::new(tokio::spawn(
        async move {
            let mut buf = [0u8; STREAM_READ_BUF_BYTES];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send((stream, buf[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        },
    )))
}

fn clip_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

fn resolve_cwd(
    raw: Option<&str>,
    sandbox_root: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    if let Some(sb_root) = sandbox_root {
        let jailed = match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(path_str) => enforce_sandbox_path(sb_root, path_str)?,
            None => enforce_sandbox_path(sb_root, ".")?,
        };
        if !jailed.exists() {
            return Err(format!(
                "sandbox working directory '{}' does not exist",
                jailed.display()
            ));
        }
        if !jailed.is_dir() {
            return Err(format!(
                "sandbox working directory '{}' is not a directory",
                jailed.display()
            ));
        }
        return Ok(jailed);
    }

    let candidate = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(path_str) => {
            if let Some(rest) = path_str.strip_prefix("~/") {
                if let Ok(home) = std::env::var("HOME") {
                    PathBuf::from(home).join(rest)
                } else {
                    PathBuf::from(path_str)
                }
            } else if path_str == "~" {
                std::env::var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| PathBuf::from("."))
            } else {
                PathBuf::from(path_str)
            }
        }
        None => std::env::var("HOME")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))),
    };

    if !candidate.exists() {
        return Err(format!(
            "working directory '{}' does not exist",
            candidate.display()
        ));
    }
    if !candidate.is_dir() {
        return Err(format!(
            "working directory '{}' is not a directory",
            candidate.display()
        ));
    }
    Ok(candidate)
}

/// Probe which scripting interpreters are currently installed in `PATH` on this host.
pub fn probe_available_interpreters() -> Vec<OpsCodeLanguage> {
    OpsCodeLanguage::ALL
        .iter()
        .copied()
        .filter(|lang| resolve_interpreter(*lang).is_some())
        .collect()
}

/// Resolve the executable path + leading flags for one [`OpsCodeLanguage`].
pub fn resolve_interpreter(lang: OpsCodeLanguage) -> Option<(String, Vec<&'static str>)> {
    match lang {
        OpsCodeLanguage::Python => {
            if let Some(bin) = find_in_path("python3").or_else(|| find_in_path("python")) {
                Some((bin, vec!["-u"]))
            } else {
                None
            }
        }
        OpsCodeLanguage::Bash => find_in_path("bash").map(|bin| (bin, vec![])),
        OpsCodeLanguage::Sh => find_in_path("sh").map(|bin| (bin, vec![])),
        OpsCodeLanguage::Node => find_in_path("node").map(|bin| (bin, vec![])),
        OpsCodeLanguage::Ruby => find_in_path("ruby").map(|bin| (bin, vec![])),
        OpsCodeLanguage::Powershell => {
            if let Some(bin) = find_in_path("pwsh").or_else(|| find_in_path("powershell")) {
                Some((bin, vec!["-NoProfile", "-NonInteractive", "-File"]))
            } else {
                None
            }
        }
    }
}

fn find_in_path(binary: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(binary);
        if full.is_file() {
            return Some(full.to_string_lossy().into_owned());
        }
    }
    None
}

/// Strip sensitive daemon/auth/database/provider credentials from a child process environment
/// while preserving normal host tooling variables (`PATH`, `HOME`, `XDG_RUNTIME_DIR`, etc.).
pub(crate) fn apply_scrubbed_process_env(cmd: &mut Command) {
    cmd.env_clear();
    for (k, v) in std::env::vars() {
        if !is_sensitive_env_key(&k) {
            cmd.env(k, v);
        }
    }
}

/// Strip sensitive daemon/auth/provider credentials from the child process environment while
/// preserving normal host tooling variables (`PATH`, `HOME`, `XDG_RUNTIME_DIR`, etc.).
fn apply_scrubbed_env(cmd: &mut Command, node_id: &NodeId, node_label: &str, exec_id: &str) {
    apply_scrubbed_process_env(cmd);
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.env("ANVIL_OPS_NODE_ID", node_id.as_str());
    cmd.env("ANVIL_OPS_NODE_LABEL", node_label);
    cmd.env("ANVIL_OPS_EXEC_ID", exec_id);
}

pub fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "ANVIL_CLUSTER_TOKEN"
            | "ANVIL_ADMIN_TOKEN"
            | "ANVIL_AGENTD_TOKEN"
            | "ANVIL_DAEMON_TOKEN"
            | "ANVIL_VIZ_TOKEN"
            | "ANVIL_API_TOKEN"
            | "ANVIL_DATABASE_URL"
            | "DATABASE_URL"
            | "OPENAI_API_KEY"
            | "ANTHROPIC_API_KEY"
            | "GEMINI_API_KEY"
            | "GOOGLE_API_KEY"
            | "XAI_API_KEY"
            | "CODEX_API_KEY"
            | "GITHUB_TOKEN"
            | "GH_TOKEN"
            | "NPM_TOKEN"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
    ) {
        return true;
    }
    for prefix in ["ZITADEL_", "ANVIL_SECRET", "AWS_SECRET"] {
        if upper.starts_with(prefix) {
            return true;
        }
    }
    for suffix in [
        "_SECRET",
        "_SECRET_KEY",
        "_API_KEY",
        "_PRIVATE_KEY",
        "_AUTH_TOKEN",
        "_BEARER_TOKEN",
        "_API_TOKEN",
        "_ACCESS_TOKEN",
        "_REFRESH_TOKEN",
        "_PASSWORD",
    ] {
        if upper.ends_with(suffix) {
            return true;
        }
    }
    false
}

/// Ephemeral script file cleaned up automatically on drop.
struct TempScriptFile {
    path: PathBuf,
}

impl TempScriptFile {
    fn create(
        exec_id: &str,
        lang: OpsCodeLanguage,
        code: &str,
        sandbox_root: Option<&Path>,
    ) -> std::result::Result<Self, String> {
        let dir = match sandbox_root {
            Some(root) => root.join(".anvil-ops-scripts"),
            None => std::env::temp_dir().join("anvil-ops-scripts"),
        };
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create ops script temp dir: {e}"))?;
        let safe_id: String = exec_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(48)
            .collect();
        let unique = uuid::Uuid::new_v4().simple();
        let file_name = format!(
            "{}-{}.{}",
            if safe_id.is_empty() { "ops" } else { &safe_id },
            unique,
            lang.file_extension()
        );
        let path = dir.join(file_name);
        std::fs::write(&path, code)
            .map_err(|e| format!("failed to write temp ops script: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempScriptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Maximum UTF-8 bytes of the full Ops script/command stored in `OpsCodeStarted` audit events.
/// Large enough to capture full multi-line scripts and long shell invocations while bounding log size.
pub const MAX_OPS_AUDIT_CODE_BYTES: usize = 32 * 1024;

/// Produce a single-line human-readable preview of a script for durable audit logs & Studio.
pub fn preview_code_snippet(code: &str, max_chars: usize) -> String {
    let first_meaningful = code
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("#!"))
        .unwrap_or("")
        .replace('\t', " ");
    let compact: String = first_meaningful.chars().take(max_chars).collect();
    if first_meaningful.chars().count() > max_chars {
        format!("{compact}…")
    } else {
        compact
    }
}

/// Capture the full script/command for durable Ops inspection, bounding cleanly on a UTF-8 char
/// boundary only when the script exceeds `max_bytes`.
pub fn capture_ops_code_for_audit(code: &str, max_bytes: usize) -> String {
    let trimmed = code.trim_matches(['\r', '\n']);
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… [truncated at {} KiB]", &trimmed[..end], max_bytes / 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DenyRoleAuthorizer {
        required_role: String,
    }

    #[async_trait]
    impl OpsCodeAuthorizer for DenyRoleAuthorizer {
        async fn authorize(
            &self,
            principal: &OpsCallerPrincipal,
            _request: &OpsCodeExecRequest,
            _is_remote_peer: bool,
        ) -> std::result::Result<(), OpsAuthDenied> {
            if principal.has_role(&self.required_role) {
                Ok(())
            } else {
                Err(OpsAuthDenied::new(
                    "missing_zitadel_role",
                    format!("principal '{}' lacks role '{}'", principal.subject, self.required_role),
                ))
            }
        }
    }

    #[tokio::test]
    async fn python_script_streams_chunks_and_scrubs_secret_env() {
        // SAFETY: unit test isolates env key that only this test reads.
        unsafe {
            std::env::set_var("ANVIL_CLUSTER_TOKEN", "top-secret-should-not-leak");
        }
        let runner = OpsCodeRunner::new(
            NodeId::new("node-test-1"),
            "test-host".into(),
            OpsCodePolicy::default(),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let req = OpsCodeExecRequest {
            exec_id: "ops-test-py".into(),
            language: OpsCodeLanguage::Python,
            code: "import os, sys\nprint('line-1')\nprint('tok=' + str(os.environ.get('ANVIL_CLUSTER_TOKEN')))\nprint('node=' + str(os.environ.get('ANVIL_OPS_NODE_LABEL')))\nprint('err-1', file=sys.stderr)\n".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(15),
            target_node: None,
            principal: OpsCallerPrincipal::system_ops_agent(None),
        };

        let res = runner
            .execute_local_streaming(req, false, true, Some(tx), None)
            .await;

        assert!(res.ok, "expected python script to succeed: {res:?}");
        assert_eq!(res.exit_code, 0);
        assert!(res.stdout.contains("line-1"));
        assert!(res.stdout.contains("tok=None"), "secret token leaked: {}", res.stdout);
        assert!(res.stdout.contains("node=test-host"));
        assert!(res.stderr.contains("err-1"));

        let mut saw_started = false;
        let mut saw_stdout_chunk = false;
        let mut saw_stderr_chunk = false;
        let mut saw_finished = false;
        while let Ok(frame) = rx.try_recv() {
            match frame {
                PeerOpsWsServerFrame::Started { .. } => saw_started = true,
                PeerOpsWsServerFrame::Chunk {
                    stream: OpsStreamKind::Stdout,
                    ..
                } => saw_stdout_chunk = true,
                PeerOpsWsServerFrame::Chunk {
                    stream: OpsStreamKind::Stderr,
                    ..
                } => saw_stderr_chunk = true,
                PeerOpsWsServerFrame::Finished { .. } => saw_finished = true,
                _ => {}
            }
        }
        assert!(saw_started && saw_stdout_chunk && saw_stderr_chunk && saw_finished);
    }

    #[tokio::test]
    async fn enforces_mode_policy_custom_authorizer_and_timeout() {
        // 1. Disabled mode rejects
        let disabled = OpsCodeRunner::new(
            NodeId::new("node-off"),
            "off-host".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Disabled,
                ..Default::default()
            },
        );
        let req = OpsCodeExecRequest {
            exec_id: "ops-dis".into(),
            language: OpsCodeLanguage::Sh,
            code: "echo hi".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(5),
            target_node: None,
            principal: OpsCallerPrincipal::default(),
        };
        let res = disabled
            .execute_local_streaming(req.clone(), false, false, None, None)
            .await;
        assert!(!res.ok);
        assert!(res.error.as_deref().unwrap_or("").contains("ops_code_disabled"));

        // 2. ZITADEL-style custom authorizer enforces roles
        let authed = OpsCodeRunner::new(
            NodeId::new("node-rbac"),
            "rbac-host".into(),
            OpsCodePolicy::default(),
        );
        authed.attach_authorizer(Arc::new(DenyRoleAuthorizer {
            required_role: "anvil:ops:prod".into(),
        }));
        let denied = authed
            .execute_local_streaming(req.clone(), false, false, None, None)
            .await;
        assert!(!denied.ok);
        assert!(denied.error.as_deref().unwrap_or("").contains("missing_zitadel_role"));

        let mut allowed_req = req.clone();
        allowed_req.principal.roles = vec!["anvil:ops:prod".into()];
        let allowed = authed
            .execute_local_streaming(allowed_req, false, false, None, None)
            .await;
        assert!(allowed.ok, "expected authorized run to pass: {allowed:?}");
        assert_eq!(allowed.stdout.trim(), "hi");

        // 3. Timeout kills slow process cleanly
        let timed = OpsCodeRunner::new(
            NodeId::new("node-to"),
            "to-host".into(),
            OpsCodePolicy::default(),
        );
        let slow_req = OpsCodeExecRequest {
            exec_id: "ops-slow".into(),
            language: OpsCodeLanguage::Sh,
            code: "sleep 10".into(),
            args: vec![],
            cwd: None,
            timeout_secs: Some(1),
            target_node: None,
            principal: OpsCallerPrincipal::default(),
        };
        let to_res = timed
            .execute_local_streaming(slow_req, false, false, None, None)
            .await;
        assert!(!to_res.ok);
        assert!(to_res.timed_out);
    }

    #[tokio::test]
    async fn external_cancel_handle_is_not_overwritten_by_local_batch_target() {
        let runner = Arc::new(OpsCodeRunner::new(
            NodeId::new("node-leader"),
            "ubuntu-wsl".into(),
            OpsCodePolicy::default(),
        ));
        let batch_id = "ops-batch-shared-cancel";
        let shared_rx = runner.register_cancel_handle(batch_id);
        let mut peer_rx = shared_rx.clone();

        let runner_bg = Arc::clone(&runner);
        let local_task = tokio::spawn(async move {
            let req = OpsCodeExecRequest {
                exec_id: batch_id.to_string(),
                language: OpsCodeLanguage::Sh,
                code: "sleep 15".into(),
                args: vec![],
                cwd: None,
                timeout_secs: Some(20),
                target_node: None,
                principal: OpsCallerPrincipal::default(),
            };
            runner_bg
                .execute_local_streaming(req, false, false, None, Some(shared_rx))
                .await
        });

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(runner.cancel(batch_id), "batch cancel handle must remain registered");
        let local_res = local_task.await.expect("local task joined");
        assert!(local_res.cancelled, "local target must cancel cleanly");
        assert!(
            *peer_rx.borrow_and_update(),
            "remote peer clone of batch cancel receiver must also observe cancel=true"
        );
        runner.unregister_cancel_handle(batch_id);
    }

    #[tokio::test]
    async fn sandbox_root_jails_paths_blocks_traversal_and_symlinks_and_confines_exec() {
        let base = std::env::temp_dir().join(format!(
            "anvil-sandbox-ops-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let root = base.join("sandbox-root");
        let outside = base.join("outside-secret");
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "do-not-read").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("escape-link")).unwrap();

        // 1. Paths inside sandbox_root (relative and absolute) are permitted.
        let rel = enforce_sandbox_path(&root, "app/new-sub").expect("relative path allowed");
        assert!(rel.starts_with(std::fs::canonicalize(&root).unwrap()));
        let abs = enforce_sandbox_path(&root, &root.join("app").to_string_lossy())
            .expect("absolute path inside root allowed");
        assert!(abs.starts_with(std::fs::canonicalize(&root).unwrap()));

        // 2. Host paths, parent traversal, and symlink escapes are rejected.
        let etc_err = enforce_sandbox_path(&root, "/etc/passwd").unwrap_err();
        assert!(etc_err.contains("sandbox path boundary violation"), "got {etc_err}");
        let trav_err = enforce_sandbox_path(&root, "../../outside-secret").unwrap_err();
        assert!(trav_err.contains("sandbox path boundary violation"), "got {trav_err}");
        #[cfg(unix)]
        {
            let sym_err =
                enforce_sandbox_path(&root, &root.join("escape-link/secret.txt").to_string_lossy())
                    .unwrap_err();
            assert!(sym_err.contains("sandbox path boundary violation"), "got {sym_err}");

            // H10: Dangling symlinks whose target resolves outside sandbox_root MUST be rejected!
            let dangling_outside = base.join("outside-does-not-exist");
            std::os::unix::fs::symlink(&dangling_outside, root.join("dangling-escape")).unwrap();
            let dangling_err = enforce_sandbox_path(
                &root,
                &root.join("dangling-escape/new-file.txt").to_string_lossy(),
            )
            .unwrap_err();
            assert!(
                dangling_err.contains("sandbox path boundary violation"),
                "dangling symlink escape must be rejected, got {dangling_err}"
            );

            // Relative dangling symlink escaping root must also be rejected!
            std::os::unix::fs::symlink("../../../outside-nonexistent", root.join("rel-dangling"))
                .unwrap();
            let rel_dangling_err =
                enforce_sandbox_path(&root, "rel-dangling/pwned.txt").unwrap_err();
            assert!(
                rel_dangling_err.contains("sandbox path boundary violation"),
                "relative dangling symlink escape must be rejected, got {rel_dangling_err}"
            );
        }

        // C1: Default OpsCodePolicy must require cluster token for remote execution.
        assert!(OpsCodePolicy::default().require_cluster_token_for_remote);

        // 3. OpsCodeRunner with sandbox_root defaults cwd to sandbox_root and exports ANVIL_SANDBOX.
        let runner = OpsCodeRunner::new(
            NodeId::new("node-sbx"),
            "lab-sandbox".into(),
            OpsCodePolicy {
                sandbox_root: Some(root.clone()),
                ..Default::default()
            },
        );
        let ok_res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-sbx-ok".into(),
                    language: OpsCodeLanguage::Sh,
                    code: "printf '%s|%s|%s' \"$ANVIL_SANDBOX\" \"$ANVIL_SANDBOX_ROOT\" \"$(pwd)\""
                        .into(),
                    args: vec![],
                    cwd: None,
                    timeout_secs: Some(10),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;
        assert!(ok_res.ok, "sandboxed ops exec failed: {:?}", ok_res.error);
        let canon_root = std::fs::canonicalize(&root).unwrap();
        let expected_prefix = format!("1|{}|{}", canon_root.display(), canon_root.display());
        assert_eq!(ok_res.stdout.trim(), expected_prefix);

        // 4. Escaping cwd outside sandbox_root is rejected immediately.
        let bad_res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-sbx-bad".into(),
                    language: OpsCodeLanguage::Sh,
                    code: "pwd".into(),
                    args: vec![],
                    cwd: Some("/etc".into()),
                    timeout_secs: Some(5),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;
        assert!(!bad_res.ok);
        assert!(
            bad_res
                .error
                .as_deref()
                .unwrap_or("")
                .contains("sandbox path boundary violation"),
            "expected sandbox path boundary violation error, got {:?}",
            bad_res.error
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn capture_ops_code_for_audit_preserves_multiline_and_bounds_utf8() {
        let script = "\nline 1\n  line 2 with emoji 🚀\n";
        assert_eq!(
            capture_ops_code_for_audit(script, MAX_OPS_AUDIT_CODE_BYTES),
            "line 1\n  line 2 with emoji 🚀"
        );

        let long_utf8 = "🚀".repeat(500);
        let bounded = capture_ops_code_for_audit(&long_utf8, 1024);
        assert!(bounded.ends_with("\n… [truncated at 1 KiB]"));
        let prefix = bounded.strip_suffix("\n… [truncated at 1 KiB]").unwrap();
        assert!(prefix.len() <= 1024);
        assert!(prefix.chars().all(|c| c == '🚀'));
    }

    #[tokio::test]
    async fn m10_ops_runner_shutdown_all_reaps_active_process_group() {
        let runner = OpsCodeRunner::new(
            NodeId::new("ops-test"),
            "ops-test".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Cluster,
                require_cluster_token_for_remote: false,
                ..OpsCodePolicy::default()
            },
        );
        let runner_bg = runner.clone();
        let handle = tokio::spawn(async move {
            runner_bg
                .execute_local_streaming(
                    OpsCodeExecRequest {
                        exec_id: "ops-m10-shutdown".into(),
                        language: OpsCodeLanguage::Sh,
                        code: "sleep 30 & wait".into(),
                        args: vec![],
                        cwd: None,
                        timeout_secs: Some(30),
                        target_node: None,
                        principal: OpsCallerPrincipal::default(),
                    },
                    false,
                    false,
                    None,
                    None,
                )
                .await
        });

        // Wait until the active child PID is registered.
        for _ in 0..40 {
            if !runner.active_pids.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !runner.active_pids.lock().unwrap().is_empty(),
            "expected spawned ops script PID to be tracked"
        );

        runner.shutdown_all().await;

        let res = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("M10: shutdown_all must terminate running ops script promptly")
            .unwrap();
        assert!(!res.ok);
        assert!(res.cancelled, "expected cancelled=true after shutdown_all");
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn wi94_ops_code_timeout_reaps_setsid_descendants_and_preserves_partial_output() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-wi94-ops-setsid-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let runner = OpsCodeRunner::new(
            NodeId::new("ops-wi94"),
            "ops-wi94".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Cluster,
                require_cluster_token_for_remote: false,
                ..OpsCodePolicy::default()
            },
        );
        let res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-wi94-setsid-to".into(),
                    language: OpsCodeLanguage::Python,
                    code: format!(
                        "import subprocess, sys, time\n\
                         p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
                         open({:?}, 'w').write(str(p.pid))\n\
                         print('ops-partial-out', flush=True)\n\
                         print('ops-partial-err', file=sys.stderr, flush=True)\n\
                         time.sleep(120)\n",
                        pid_file.to_string_lossy()
                    ),
                    args: vec![],
                    cwd: None,
                    timeout_secs: Some(2),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;

        assert!(!res.ok);
        assert!(res.timed_out);
        assert!(
            res.stdout.contains("ops-partial-out"),
            "partial stdout must be preserved on timeout: {:?}",
            res.stdout
        );
        assert!(
            res.stderr.contains("ops-partial-err"),
            "partial stderr must be preserved on timeout: {:?}",
            res.stderr
        );

        let gpid: u32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file written")
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pid_file);
        assert!(
            !anvil_cli_runtime::is_process_group_alive(gpid),
            "setsid grandchild {gpid} must be reaped on ops_code timeout"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wi94_ops_code_surfaces_unix_signal_and_preserves_stderr_under_noisy_stdout() {
        let runner = OpsCodeRunner::new(
            NodeId::new("ops-wi94-sig"),
            "ops-wi94-sig".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Cluster,
                require_cluster_token_for_remote: false,
                max_output_bytes: 4096,
                ..OpsCodePolicy::default()
            },
        );

        // 1. SIGKILL must surface explicit signal name in `error` and non-zero exit code.
        let sig_res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-wi94-sigkill".into(),
                    language: OpsCodeLanguage::Python,
                    code: "import os, signal, sys\nprint('before-sigkill', file=sys.stderr, flush=True)\nos.kill(os.getpid(), signal.SIGKILL)\n".into(),
                    args: vec![],
                    cwd: None,
                    timeout_secs: Some(10),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;
        assert!(!sig_res.ok);
        assert!(!sig_res.timed_out);
        assert_eq!(sig_res.exit_code, 137);
        assert!(
            sig_res
                .error
                .as_deref()
                .is_some_and(|e| e.contains("SIGKILL")),
            "expected SIGKILL in ops_code error, got {:?}",
            sig_res.error
        );
        assert!(sig_res.stderr.contains("before-sigkill"));

        // 2. Massive stdout MUST NOT starve stderr capture and must keep head + tail.
        let noisy_res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-wi94-noisy".into(),
                    language: OpsCodeLanguage::Python,
                    code: "import sys\n\
                           sys.stdout.write('OPS_HEAD\\n' + ('x' * 200000) + '\\nOPS_TAIL\\n')\n\
                           sys.stderr.write('CRITICAL_STDERR_ERROR\\n')\n\
                           sys.exit(2)\n"
                        .into(),
                    args: vec![],
                    cwd: None,
                    timeout_secs: Some(10),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;
        assert!(!noisy_res.ok);
        assert_eq!(noisy_res.exit_code, 2);
        assert!(noisy_res.truncated);
        assert!(noisy_res.stdout.contains("OPS_HEAD"));
        assert!(noisy_res.stdout.contains("OPS_TAIL"));
        assert!(
            noisy_res.stderr.contains("CRITICAL_STDERR_ERROR"),
            "noisy stdout must never starve stderr capture: {:?}",
            noisy_res.stderr
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn wi94_ops_code_reaps_pipe_holding_grandchild_and_preserves_output() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-wi94-ops-pipeholder-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let runner = OpsCodeRunner::new(
            NodeId::new("ops-wi94-pipe"),
            "ops-wi94-pipe".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Cluster,
                require_cluster_token_for_remote: false,
                ..OpsCodePolicy::default()
            },
        );
        let started = Instant::now();
        let res = runner
            .execute_local_streaming(
                OpsCodeExecRequest {
                    exec_id: "ops-wi94-pipeholder".into(),
                    language: OpsCodeLanguage::Python,
                    code: format!(
                        "import subprocess\n\
                         p = subprocess.Popen(['sleep', '120'])\n\
                         open({:?}, 'w').write(str(p.pid))\n\
                         print('ops-root-done', flush=True)\n",
                        pid_file.to_string_lossy()
                    ),
                    args: vec![],
                    cwd: None,
                    timeout_secs: Some(20),
                    target_node: None,
                    principal: OpsCallerPrincipal::default(),
                },
                false,
                false,
                None,
                None,
            )
            .await;
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "pipe-holding child must not stall ops_code until outer 20s timeout"
        );
        assert!(res.ok, "root exited 0: {res:?}");
        assert!(
            res.stdout.contains("ops-root-done"),
            "captured stdout must be preserved after pipe-holding child drain timeout: {:?}",
            res.stdout
        );
        let gpid: u32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file written")
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pid_file);
        assert!(
            !anvil_cli_runtime::is_process_group_alive(gpid),
            "pipe-holding grandchild {gpid} must be reaped when ops_code drain times out"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn wi94_ops_code_future_drop_reaps_process_group_and_setsid_descendants() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-wi94-ops-drop-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let runner = OpsCodeRunner::new(
            NodeId::new("ops-wi94-drop"),
            "ops-wi94-drop".into(),
            OpsCodePolicy {
                mode: OpsCodeMode::Cluster,
                require_cluster_token_for_remote: false,
                ..OpsCodePolicy::default()
            },
        );
        let pid_file_c = pid_file.clone();
        let task = tokio::spawn(async move {
            let _ = runner
                .execute_local_streaming(
                    OpsCodeExecRequest {
                        exec_id: "ops-wi94-drop".into(),
                        language: OpsCodeLanguage::Python,
                        code: format!(
                            "import subprocess, time\n\
                             p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
                             open({:?}, 'w').write(str(p.pid))\n\
                             time.sleep(120)\n",
                            pid_file_c.to_string_lossy()
                        ),
                        args: vec![],
                        cwd: None,
                        timeout_secs: Some(30),
                        target_node: None,
                        principal: OpsCallerPrincipal::default(),
                    },
                    false,
                    false,
                    None,
                    None,
                )
                .await;
        });

        let mut gpid: Option<u32> = None;
        for _ in 0..80 {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(p) = raw.trim().parse::<u32>()
            {
                gpid = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let gpid = gpid.expect("setsid grandchild should write its pid");
        assert!(anvil_cli_runtime::is_process_group_alive(gpid));

        task.abort();
        let _ = task.await;

        let mut dead = false;
        for _ in 0..80 {
            if !anvil_cli_runtime::is_process_group_alive(gpid) {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let _ = std::fs::remove_file(&pid_file);
        assert!(
            dead,
            "dropping execute_local_streaming future must reap setsid grandchild {gpid}"
        );
    }
}
