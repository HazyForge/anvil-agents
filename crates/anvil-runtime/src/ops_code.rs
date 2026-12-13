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
            require_cluster_token_for_remote: false,
        }
    }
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

        let cwd = match resolve_cwd(request.cwd.as_deref()) {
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
        let temp_script = match TempScriptFile::create(&exec_id, request.language, &request.code) {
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

        let mut cmd = Command::new(&program);
        cmd.args(&prefix_args)
            .arg(temp_script.path())
            .args(&request.args)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        apply_scrubbed_env(&mut cmd, &self.node_id, &self.node_label, &exec_id);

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
        let (chunk_tx, mut chunk_rx) = mpsc::channel::<(OpsStreamKind, String)>(128);

        let stdout_reader = spawn_pipe_reader(stdout_pipe, OpsStreamKind::Stdout, chunk_tx.clone());
        let stderr_reader = spawn_pipe_reader(stderr_pipe, OpsStreamKind::Stderr, chunk_tx);

        // Collector task handles live forwarding + output/stream capping concurrently with child.wait().
        let node_id_c = self.node_id.clone();
        let node_label_c = self.node_label.clone();
        let exec_id_c = exec_id.clone();
        let frame_tx_c = frame_tx.clone();
        let max_output = policy.max_output_bytes;
        let max_stream = policy.max_stream_bytes;

        let collector = tokio::spawn(async move {
            let mut stdout_buf = String::new();
            let mut stderr_buf = String::new();
            let mut total_captured: usize = 0;
            let mut total_streamed: usize = 0;
            let mut truncated = false;
            let mut seq: u64 = 0;

            while let Some((stream, data)) = chunk_rx.recv().await {
                if data.is_empty() {
                    continue;
                }
                // Forward live chunk up to max_stream_bytes.
                if total_streamed < max_stream {
                    let remaining_stream = max_stream - total_streamed;
                    let slice = if data.len() <= remaining_stream {
                        data.as_str()
                    } else {
                        truncated = true;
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
                    truncated = true;
                }

                // Capture bounded stdout/stderr for the structured return payload.
                if total_captured < max_output {
                    let remaining_cap = max_output - total_captured;
                    let slice = if data.len() <= remaining_cap {
                        data.as_str()
                    } else {
                        truncated = true;
                        clip_utf8_prefix(&data, remaining_cap)
                    };
                    total_captured += slice.len();
                    match stream {
                        OpsStreamKind::Stdout => stdout_buf.push_str(slice),
                        OpsStreamKind::Stderr => stderr_buf.push_str(slice),
                    }
                } else {
                    truncated = true;
                }
            }

            (stdout_buf, stderr_buf, truncated)
        });

        let timeout_sleep = tokio::time::sleep(Duration::from_secs(timeout_secs));
        tokio::pin!(timeout_sleep);

        let mut timed_out = false;
        let mut cancelled = false;
        let mut exit_code: i32 = -1;
        let mut wait_err: Option<String> = None;

        tokio::select! {
            status = child.wait() => {
                match status {
                    Ok(st) => exit_code = st.code().unwrap_or(-1),
                    Err(err) => wait_err = Some(format!("wait failed: {err}")),
                }
            }
            _ = &mut timeout_sleep => {
                timed_out = true;
                kill_process_tree(pid, &mut child).await;
            }
            _ = async {
                if let Some(ref mut rx) = local_cancel_rx {
                    wait_for_true(rx).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                cancelled = true;
                kill_process_tree(pid, &mut child).await;
            }
            _ = async {
                if let Some(ref mut rx) = ext_cancel_rx {
                    wait_for_true(rx).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                cancelled = true;
                kill_process_tree(pid, &mut child).await;
            }
        }

        if local_cancel_rx.is_some() {
            self.unregister_cancel_handle(&exec_id);
        }

        let drain_budget = if timed_out || cancelled {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(5)
        };
        if let Some(h) = stdout_reader {
            let ah = h.abort_handle();
            if tokio::time::timeout(drain_budget, h).await.is_err() {
                ah.abort();
            }
        }
        if let Some(h) = stderr_reader {
            let ah = h.abort_handle();
            if tokio::time::timeout(drain_budget, h).await.is_err() {
                ah.abort();
            }
        }
        let (stdout, stderr, truncated) = match tokio::time::timeout(drain_budget, collector).await
        {
            Ok(Ok(tuple)) => tuple,
            _ => (String::new(), String::new(), false),
        };

        drop(temp_script);
        drop(permit);

        let ok = !timed_out && !cancelled && wait_err.is_none() && exit_code == 0;
        let error = if timed_out {
            Some(format!("execution timed out after {timeout_secs}s"))
        } else if cancelled {
            Some("execution cancelled".to_string())
        } else {
            wait_err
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

async fn kill_process_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pgid) = pid.filter(|&p| p > 1) {
        // End option parsing so kill receives the entire negative process group ID, and guard
        // against PID 0/1 which would broadcast to the caller's process group or init.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(not(unix))]
    let _ = pid;
    let _ = child.kill().await;
    let _ = child.wait().await;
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
    tx: mpsc::Sender<(OpsStreamKind, String)>,
) -> Option<tokio::task::JoinHandle<()>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut reader = pipe?;
    Some(tokio::spawn(async move {
        let mut buf = [0u8; STREAM_READ_BUF_BYTES];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if tx.send((stream, text)).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }))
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

fn resolve_cwd(raw: Option<&str>) -> std::result::Result<PathBuf, String> {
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

/// Strip sensitive daemon/auth/provider credentials from the child process environment while
/// preserving normal host tooling variables (`PATH`, `HOME`, `XDG_RUNTIME_DIR`, etc.).
fn apply_scrubbed_env(cmd: &mut Command, node_id: &NodeId, node_label: &str, exec_id: &str) {
    cmd.env_clear();
    for (k, v) in std::env::vars() {
        if !is_sensitive_env_key(&k) {
            cmd.env(k, v);
        }
    }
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
    fn create(exec_id: &str, lang: OpsCodeLanguage, code: &str) -> std::result::Result<Self, String> {
        let dir = std::env::temp_dir().join("anvil-ops-scripts");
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
}
