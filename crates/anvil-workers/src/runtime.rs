use std::collections::VecDeque;

use anvil_projects::{EffectiveLaunchPermissions, HarnessKind, ProjectId, WorkerId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::pi_sessions::truncate_line;
use crate::types::ThreadSnapshot;

/// RAII guard that aborts a spawned [`tokio::task::JoinHandle`] when dropped unless explicitly
/// unwrapped via [`Self::into_inner`], preventing detached reader/stderr tasks on early returns.
pub(crate) struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    pub(crate) fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    pub(crate) fn into_inner(mut self) -> tokio::task::JoinHandle<T> {
        self.0
            .take()
            .expect("AbortOnDrop handle taken more than once")
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Summary of an ephemeral subprocess execution driven by [`run_ephemeral_streaming_process`].
#[derive(Debug)]
pub(crate) struct EphemeralProcessRunSummary {
    pub timed_out: bool,
    pub exit_status: Option<std::process::ExitStatus>,
    pub stderr: String,
    pub diag_stdout_excerpt: String,
    pub stdout_read_err: Option<String>,
    pub stdin_write_err: Option<String>,
}

impl EphemeralProcessRunSummary {
    /// A result frame cannot turn a failed CLI invocation into a successful QA run.
    pub(crate) fn check_result_exit(
        &self,
        harness: &str,
        text: Option<&str>,
    ) -> crate::error::Result<()> {
        if let Some(status) = self.exit_status.filter(|s| !s.success()) {
            return Err(crate::error::WorkerError::Process(format!(
                "{harness} ephemeral specialist exited with {status} after result\nstderr: {}\nlast assistant text: {}",
                self.stderr.trim(),
                text.unwrap_or_default(),
            )));
        }
        Ok(())
    }

    /// Keep the exit cause even when the process also printed diagnostics.
    pub(crate) fn failure_detail(
        &self,
        last_text_hint: Option<&str>,
        missing_frame_label: &str,
    ) -> String {
        let mut parts = vec![match self.exit_status.filter(|s| !s.success()) {
            Some(status) => format!("exited with {status} without {missing_frame_label}"),
            None => format!("stream ended without {missing_frame_label}"),
        }];
        parts.extend(
            self.stdin_write_err
                .iter()
                .chain(&self.stdout_read_err)
                .cloned(),
        );
        if !self.stderr.trim().is_empty() {
            parts.push(format!("stderr: {}", self.stderr.trim()));
        }
        if let Some(text) = last_text_hint.filter(|s| !s.trim().is_empty()) {
            parts.push(format!("last assistant text: {text}"));
        } else if !self.diag_stdout_excerpt.trim().is_empty() && self.stderr.trim().is_empty() {
            parts.push(format!("stdout: {}", self.diag_stdout_excerpt.trim()));
        }
        parts.join("\n")
    }
}

/// agy may put an entire structured error in the middle of stderr. Drain it
/// concurrently, retaining bytes even if a descendant keeps the pipe open.
pub(crate) async fn run_agy_streaming_process(
    mut child: tokio::process::Child,
    stdin: Vec<u8>,
    timeout: std::time::Duration,
    on_line: impl FnMut(&str) -> bool,
) -> crate::error::Result<EphemeralProcessRunSummary> {
    use tokio::io::AsyncReadExt;
    let mut pipe = child
        .stderr
        .take()
        .ok_or_else(|| crate::error::WorkerError::Process("agy stderr unavailable".into()))?;
    // Keep the first and last 512 KiB, continuing to drain even after truncation.
    const HALF: usize = 512 * 1024;
    let mut bytes = Vec::new();
    let mut tail = VecDeque::<u8>::new();
    let mut truncated = false;
    let mut summary = {
        let drain = async {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let keep = n.min(HALF - bytes.len());
                bytes.extend_from_slice(&chunk[..keep]);
                tail.extend(&chunk[keep..n]);
                if tail.len() > HALF {
                    truncated = true;
                    tail.drain(..tail.len() - HALF);
                }
            }
        };
        // agy may flush a result before its print-timeout diagnostic and exit.
        let run = drive_ephemeral_process(
            child,
            Some(stdin),
            timeout,
            std::time::Duration::from_secs(3),
            on_line,
        );
        tokio::pin!(drain, run);
        tokio::select! {
            result = &mut run => {
                let _ = tokio::time::timeout(std::time::Duration::from_millis(500), drain).await;
                result?
            }
            _ = &mut drain => run.await?,
        }
    };
    if truncated {
        bytes.extend_from_slice(b"\n[stderr truncated]\n");
    }
    bytes.extend(tail);
    summary.stderr = String::from_utf8_lossy(&bytes).into_owned();
    Ok(summary)
}

/// Drive an ephemeral CLI subprocess (spawned with `configure_process_group`, piped stdout/stderr,
/// and piped stdin when `stdin_payload.is_some()`):
///
/// 1. Keeps [`anvil_cli_runtime::ProcessGroupKillGuard`] armed for the entire run and ALWAYS tears
///    down the process group + Linux `/proc` descendants BEFORE `child.kill()` / `child.wait()` so
///    `setsid()` grandchildren are discovered while `root_pid` is still alive.
/// 2. Spawns bounded stderr draining BEFORE writing stdin, and executes stdin `write_all` +
///    `shutdown` concurrently inside the outer `timeout` alongside stdout reading so >64 KiB
///    prompts never deadlock before the timeout starts.
/// 3. Reads stdout with `BufReader::read_until(b'\n', &mut buf)` + `String::from_utf8_lossy` inside
///    `tokio::select!` against `child.wait()` so non-UTF-8 bytes never truncate the stream and
///    inherited stdout/stderr FDs never stall until `timeout` after the child exits.
/// 4. Captures non-`BrokenPipe` stdin write errors and real stdout I/O errors into diagnostics.
pub(crate) async fn run_ephemeral_streaming_process(
    child: tokio::process::Child,
    stdin_payload: Option<Vec<u8>>,
    timeout: std::time::Duration,
    on_line: impl FnMut(&str) -> bool,
) -> crate::error::Result<EphemeralProcessRunSummary> {
    drive_ephemeral_process(
        child,
        stdin_payload,
        timeout,
        std::time::Duration::from_millis(150),
        on_line,
    )
    .await
}

async fn drive_ephemeral_process<F>(
    mut child: tokio::process::Child,
    stdin_payload: Option<Vec<u8>>,
    timeout: std::time::Duration,
    exit_grace: std::time::Duration,
    mut on_line: F,
) -> crate::error::Result<EphemeralProcessRunSummary>
where
    F: FnMut(&str) -> bool,
{
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let pgid_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());

    let stdout_pipe = child.stdout.take().ok_or_else(|| {
        crate::error::WorkerError::Process("ephemeral subprocess stdout unavailable".into())
    })?;
    let stderr_pipe = child.stderr.take();

    // 1. Spawn bounded stderr reader FIRST so stderr output during stdin writes can never block.
    let stderr_task = AbortOnDrop::new(tokio::spawn(async move {
        // Preserve startup context and the final error even for noisy CLIs.
        const HALF: usize = 16 * 1024;
        let mut buf = Vec::new();
        let mut tail = std::collections::VecDeque::<u8>::new();
        let mut omitted = false;
        if let Some(mut se) = stderr_pipe {
            let mut tmp = [0u8; 4096];
            while let Ok(n) = se.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                let take = (HALF - buf.len()).min(n);
                buf.extend_from_slice(&tmp[..take]);
                tail.extend(&tmp[take..n]);
                if tail.len() > HALF {
                    omitted = true;
                    tail.drain(..tail.len() - HALF);
                }
            }
        }
        if omitted {
            buf.extend_from_slice(b"\n[stderr omitted]\n");
        }
        buf.extend(tail);
        String::from_utf8_lossy(&buf).into_owned()
    }));

    // 2. Write stdin concurrently (inside the outer timeout lifecycle) instead of blocking
    //    synchronously before the timeout starts; record non-BrokenPipe write errors.
    let stdin_err_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
    let stdin_pipe = child.stdin.take();
    let stdin_task = match (stdin_pipe, stdin_payload) {
        (Some(mut stdin), Some(payload)) => {
            let slot = Arc::clone(&stdin_err_slot);
            Some(AbortOnDrop::new(tokio::spawn(async move {
                if let Err(e) = stdin.write_all(&payload).await {
                    if e.kind() != std::io::ErrorKind::BrokenPipe {
                        *slot.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(format!("stdin write failed: {e}"));
                    }
                    return;
                }
                if let Err(e) = stdin.shutdown().await
                    && e.kind() != std::io::ErrorKind::BrokenPipe
                {
                    *slot.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some(format!("stdin shutdown failed: {e}"));
                }
            })))
        }
        (Some(stdin), None) => {
            drop(stdin);
            None
        }
        (None, _) => None,
    };

    // 3. Stream stdout line-by-line via `BufReader::read_until(b'\n', &mut line_buf)` +
    //    `String::from_utf8_lossy` multiplexed with `child.wait()` under `timeout`.
    let mut reader = BufReader::new(stdout_pipe);
    let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut diag_stdout_excerpt = String::new();
    let mut stdout_read_err: Option<String> = None;
    let mut child_exit_status: Option<std::process::ExitStatus> = None;
    let mut saw_terminal = false;

    let mut handle_line_bytes = |bytes: &[u8]| -> bool {
        let decoded = String::from_utf8_lossy(bytes);
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            return false;
        }
        if diag_stdout_excerpt.len() < 8 * 1024usize {
            let remaining = (8 * 1024usize).saturating_sub(diag_stdout_excerpt.len());
            if trimmed.len() <= remaining {
                diag_stdout_excerpt.push_str(trimmed);
                diag_stdout_excerpt.push('\n');
            } else {
                let mut cut = remaining;
                while cut > 0 && !trimmed.is_char_boundary(cut) {
                    cut -= 1;
                }
                diag_stdout_excerpt.push_str(&trimmed[..cut]);
                diag_stdout_excerpt.push('\n');
            }
        }
        on_line(trimmed)
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let timed_out = tokio::time::timeout_at(deadline, async {
        loop {
            tokio::select! {
                biased;
                read_res = reader.read_until(b'\n', &mut line_buf) => {
                    match read_res {
                        Ok(0) => {
                            if !line_buf.is_empty() {
                                let tail = std::mem::take(&mut line_buf);
                                if handle_line_bytes(&tail) {
                                    saw_terminal = true;
                                }
                            }
                            break;
                        }
                        Ok(_) => {
                            let is_done = handle_line_bytes(&line_buf);
                            line_buf.clear();
                            if is_done {
                                saw_terminal = true;
                                break;
                            }
                        }
                        Err(e) => {
                            if !line_buf.is_empty() {
                                let tail = std::mem::take(&mut line_buf);
                                if handle_line_bytes(&tail) {
                                    saw_terminal = true;
                                }
                            }
                            stdout_read_err = Some(format!("stdout read failed: {e}"));
                            break;
                        }
                    }
                }
                wait_res = child.wait(), if child_exit_status.is_none() => {
                    if let Ok(st) = wait_res {
                        child_exit_status = Some(st);
                    }
                    // Direct child exited! Drain any already-buffered stdout briefly without
                    // hanging if a background grandchild inherited stdout/stderr FDs.
                    let _ = tokio::time::timeout(Duration::from_millis(200), async {
                        loop {
                            match reader.read_until(b'\n', &mut line_buf).await {
                                Ok(0) => {
                                    if !line_buf.is_empty() {
                                        let tail = std::mem::take(&mut line_buf);
                                        if handle_line_bytes(&tail) {
                                            saw_terminal = true;
                                        }
                                    }
                                    break;
                                }
                                Ok(_) => {
                                    let is_done = handle_line_bytes(&line_buf);
                                    line_buf.clear();
                                    if is_done {
                                        saw_terminal = true;
                                        break;
                                    }
                                }
                                Err(e) => {
                                    stdout_read_err = Some(format!("stdout read failed: {e}"));
                                    break;
                                }
                            }
                        }
                    })
                    .await;
                    break;
                }
            }
        }
    })
    .await
    .is_err();

    // A cancelled read_until can leave an unterminated final frame.
    if !line_buf.is_empty() {
        handle_line_bytes(&line_buf);
    }

    // 4. Allow a brief natural exit even after a result so an immediate nonzero status
    //    is distinguishable from our own cleanup of persistent stream-json processes.
    //    NEVER call `child.kill()` before `pgid_guard` drops!
    if child_exit_status.is_none()
        && !timed_out
        && let Ok(Ok(st)) = tokio::time::timeout_at(
            deadline.min(tokio::time::Instant::now() + exit_grace),
            child.wait(),
        )
        .await
    {
        child_exit_status = Some(st);
    }

    // 5. ALWAYS tear down the entire process group AND Linux `/proc` descendant tree BEFORE
    //    calling `child.kill()` / `child.wait()` so `setsid()` grandchildren are discovered while
    //    `root_pid` is still their parent. Never disarm `pgid_guard` on ephemeral runs.
    drop(pgid_guard);

    if child_exit_status.is_none() {
        let _ = child.kill().await;
        // A cleanup signal is not a harness failure.
        if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_millis(500), child.wait()).await
            && (timed_out || status.code().is_some())
        {
            child_exit_status = Some(status);
        }
    }

    // 6. Collect any non-BrokenPipe stdin write error (when no terminal frame arrived) and stderr.
    if let Some(task) = stdin_task {
        if !saw_terminal {
            let _ = tokio::time::timeout(Duration::from_millis(100), task.into_inner()).await;
        } else {
            drop(task);
        }
    }
    let stdin_write_err = stdin_err_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    let stderr = tokio::time::timeout(Duration::from_millis(500), stderr_task.into_inner())
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    Ok(EphemeralProcessRunSummary {
        timed_out,
        exit_status: child_exit_status,
        stderr,
        diag_stdout_excerpt,
        stdout_read_err,
        stdin_write_err,
    })
}

const MAX_ROLLING_LINES: usize = 36;
const MAX_DELTA_LINES: usize = 48;

/// Declares how a specific coding harness implements each universal Anvil coordination seam.
///
/// Surfaces exact capability differences (`native` vs `adapter-emulated`) across `pi`, `codex`,
/// `claude`, and `opencode` so the runtime and Studio UI stay transparent about how each layer works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCapabilities {
    pub harness_kind: HarnessKind,
    /// Wire protocol spoken with the subprocess (e.g. `"pi-rpc-jsonl"`, `"codex-app-server-jsonrpc2"`).
    pub transport: String,
    /// How `stack-contract.md` is injected without adding tools (`"before_agent_start_section"`, `"developer_instructions_and_inject_items"`).
    pub contract_injection: String,
    /// True if the harness buffers follow-up turns natively; false if `anvil-workers` drains a local follow-up queue on `turn_completed`.
    pub native_follow_up_queue: bool,
    /// True if the harness supports mid-turn steering (`steer` / `turn/steer`).
    pub supports_mid_turn_steer: bool,
    /// True if the harness emits structured native plans (`turn/plan/updated`, `TodoWrite`).
    pub native_plan_stream: bool,
    /// How read-only side-thread consultation runs (`"pi --mode json --no-session --tools read,grep,find,ls"`, `"codex exec --json --ephemeral --sandbox read-only"`).
    pub side_thread_strategy: String,
    /// Default model identifier recommended for this harness.
    pub default_model: String,
    /// Whether this harness persists Anvil-managed threads into its external app/CLI session list
    /// (e.g., Codex `thread/start { ephemeral: false }` so projects appear in the Codex app).
    /// `None` for harnesses without an ephemeral visibility toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist_external_sessions: Option<bool>,
}

/// Shared Layer 2 (Managed Thread Runtime State):
/// Identical per-project rolling summary, checkpoint delta buffer, active turn tracking,
/// and adapter-managed follow-up queue shared across `Pi`, `Codex`, `Claude`, and `OpenCode`.
#[derive(Debug)]
pub struct ManagedRuntimeState {
    pub harness_kind: HarnessKind,
    pub thread_id: String,
    pub session_ref: String,
    pub model: String,
    pub requested_model: Option<String>,
    pub effective_permissions: Option<EffectiveLaunchPermissions>,
    pub workspace_path: String,
    pub is_busy: bool,
    pub active_turn_id: Option<String>,
    pub provider_backoff: Option<anvil_projects::ProviderBackoffState>,
    pub paired_state: Option<anvil_projects::PairedHarnessState>,
    pub active_tool: Option<String>,
    pub pending_steering: usize,
    pub pending_follow_up: usize,
    pub queued_follow_ups: VecDeque<String>,
    pub tool_calls_since_start: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub last_reported_total_input: u64,
    pub last_reported_total_output: u64,
    pub last_reported_total_cached: u64,
    pub rolling_lines: VecDeque<String>,
    pub delta_lines: VecDeque<String>,
    pub last_reasoning_summary: Option<String>,
    pub last_assistant_text: Option<String>,
    pub last_injected_contract: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl ManagedRuntimeState {
    pub fn new(
        harness_kind: HarnessKind,
        thread_id: String,
        session_ref: String,
        model: String,
        workspace_path: String,
    ) -> Self {
        Self {
            harness_kind,
            thread_id,
            session_ref,
            requested_model: Some(model.clone()),
            model,
            effective_permissions: None,
            workspace_path,
            is_busy: false,
            active_turn_id: None,
            provider_backoff: None,
            paired_state: None,
            active_tool: None,
            pending_steering: 0,
            pending_follow_up: 0,
            queued_follow_ups: VecDeque::new(),
            tool_calls_since_start: 0,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            last_reported_total_input: 0,
            last_reported_total_output: 0,
            last_reported_total_cached: 0,
            rolling_lines: VecDeque::new(),
            delta_lines: VecDeque::new(),
            last_reasoning_summary: None,
            last_assistant_text: None,
            last_injected_contract: None,
            updated_at: Utc::now(),
        }
    }

    pub fn record_token_delta(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
    ) {
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cached_input_tokens = self.cached_input_tokens.saturating_add(cached_input_tokens);
        self.updated_at = Utc::now();
    }

    /// Compute positive delta from a cumulative thread-total reading (e.g. Codex `thread/tokenUsage/updated`),
    /// advancing the monotonic high-water mark so duplicate notifications never double-count.
    pub fn record_cumulative_totals(
        &mut self,
        total_input: u64,
        total_output: u64,
        total_cached: u64,
    ) -> Option<(u64, u64, u64)> {
        let d_in = total_input.saturating_sub(self.last_reported_total_input);
        let d_out = total_output.saturating_sub(self.last_reported_total_output);
        let d_cached = total_cached.saturating_sub(self.last_reported_total_cached);
        if total_input > self.last_reported_total_input {
            self.last_reported_total_input = total_input;
        }
        if total_output > self.last_reported_total_output {
            self.last_reported_total_output = total_output;
        }
        if total_cached > self.last_reported_total_cached {
            self.last_reported_total_cached = total_cached;
        }
        if d_in == 0 && d_out == 0 && d_cached == 0 {
            return None;
        }
        self.record_token_delta(d_in, d_out, d_cached);
        Some((d_in, d_out, d_cached))
    }

    pub fn push_note(&mut self, note: String) {
        let clean = truncate_line(&note, 220);
        if clean.is_empty() {
            return;
        }
        self.rolling_lines.push_back(clean.clone());
        while self.rolling_lines.len() > MAX_ROLLING_LINES {
            self.rolling_lines.pop_front();
        }
        self.delta_lines.push_back(clean);
        while self.delta_lines.len() > MAX_DELTA_LINES {
            self.delta_lines.pop_front();
        }
        self.updated_at = Utc::now();
    }

    pub fn rolling_summary(&self) -> String {
        if self.rolling_lines.is_empty() {
            return String::new();
        }
        self.rolling_lines
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn drain_delta(&mut self) -> String {
        self.delta_lines.drain(..).collect::<Vec<_>>().join("\n")
    }

    pub fn snapshot(&self, project_id: &ProjectId, worker_id: &WorkerId) -> ThreadSnapshot {
        ThreadSnapshot {
            project_id: project_id.clone(),
            thread_id: self.thread_id.clone(),
            worker_id: worker_id.clone(),
            harness_kind: self.harness_kind,
            model: self.model.clone(),
            requested_model: self.requested_model.clone(),
            effective_permissions: self.effective_permissions.clone(),
            session_ref: self.session_ref.clone(),
            is_busy: self.is_busy,
            active_turn_id: self.active_turn_id.clone(),
            provider_backoff: self.provider_backoff.clone(),
            paired_state: self.paired_state.clone(),
            active_tool: self.active_tool.clone(),
            pending_steering: self.pending_steering,
            pending_follow_up: self.pending_follow_up.max(self.queued_follow_ups.len()),
            tool_calls_since_start: self.tool_calls_since_start,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens: self.cached_input_tokens,
            rolling_summary: self.rolling_summary(),
            last_reasoning_summary: self.last_reasoning_summary.clone(),
            last_assistant_text: self.last_assistant_text.clone(),
            updated_at: self.updated_at,
        }
    }
}

/// Canonical parser for provider retry / backoff lines emitted on worker stderr
/// (e.g. Codex `codex_core::responses_retry`, HTTP 429 Too Many Requests, model capacity /
/// overloaded waits; `ANV-33`).
///
/// Extracts `(reason, attempt, max_attempts, retry_delay_ms, next_retry_at)` while explicitly
/// leaving `next_retry_at = None` whenever no delay/timestamp is present in the log line.
pub fn parse_provider_backoff_stderr_line(
    line: &str,
    now: DateTime<Utc>,
) -> Option<anvil_projects::ProviderBackoffState> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_retry = lower.contains("responses_retry")
        || lower.contains("retrying sampling request")
        || lower.contains("auto_retry")
        || (lower.contains("retry")
            && (lower.contains("429")
                || lower.contains("rate limit")
                || lower.contains("rate_limit")
                || lower.contains("at capacity")
                || lower.contains("overloaded")
                || lower.contains("too many requests")
                || lower.contains("backoff")
                || lower.contains("stream disconnected")))
        || (lower.contains("rate limit") && lower.contains("wait"));
    if !looks_like_retry {
        return None;
    }

    // Parse attempt / max_attempts from `(1/5 ...)` or `retries=1 max_retries=5` or `attempt 1/5`
    let mut attempt: Option<u32> = None;
    let mut max_attempts: Option<u32> = None;
    if let Some(val) = extract_kv_token(trimmed, "retries=")
        && let Ok(n) = val.parse::<u32>()
    {
        attempt = Some(n);
    }
    if let Some(val) = extract_kv_token(trimmed, "max_retries=")
        && let Ok(n) = val.parse::<u32>()
    {
        max_attempts = Some(n);
    }
    if attempt.is_none()
        && let Some((a, m)) = extract_slash_pair(trimmed)
    {
        attempt = Some(a);
        max_attempts = Some(m);
    }

    // Parse delay from `in 363.996052986s`, `in 145s`, `in 1500ms`, or `retry-after: 30`
    let retry_delay_ms = extract_retry_delay_ms(&lower);
    let next_retry_at = retry_delay_ms.and_then(|ms| {
        chrono::Duration::try_milliseconds(ms as i64).map(|d| now + d)
    });

    // Extract human-readable provider reason
    let reason = if let Some(idx) = trimmed.find("sampling_error=") {
        trimmed[idx + "sampling_error=".len()..].trim().to_string()
    } else if lower.contains("429") || lower.contains("too many requests") {
        "HTTP 429 Too Many Requests".to_string()
    } else if lower.contains("at capacity") {
        "Selected model is at capacity".to_string()
    } else if lower.contains("overloaded") {
        "Provider model overloaded".to_string()
    } else if lower.contains("rate limit") || lower.contains("rate_limit") {
        "Provider rate limit reached".to_string()
    } else {
        truncate_line(trimmed, 160)
    };

    Some(anvil_projects::ProviderBackoffState {
        reason,
        attempt,
        max_attempts,
        retry_delay_ms,
        next_retry_at,
        updated_at: now,
    })
}

/// Parse a builder stderr line for retry/backoff AND propagate hard quota / burst cap / final
/// retry-exhausted 429 signals into the shared persisted `anvil_cli_runtime` fleet exhaustion latch.
pub fn parse_and_latch_provider_backoff_stderr_line(
    harness: &str,
    model: Option<&str>,
    line: &str,
    now: DateTime<Utc>,
) -> Option<anvil_projects::ProviderBackoffState> {
    let backoff = parse_provider_backoff_stderr_line(line, now);
    let (attempt, max_attempts) = backoff
        .as_ref()
        .map(|b| (b.attempt, b.max_attempts))
        .unwrap_or((None, None));
    let _ = anvil_cli_runtime::record_builder_quota_signal(
        harness,
        model,
        line,
        attempt,
        max_attempts,
    );
    backoff
}

fn extract_kv_token<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let idx = line.find(key)?;
    let rest = &line[idx + key.len()..];
    let token = rest
        .split(|c: char| c.is_whitespace() || c == ',' || c == ')' || c == ';')
        .next()?;
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn extract_slash_pair(line: &str) -> Option<(u32, u32)> {
    for token in line.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',') {
        if let Some((lhs, rhs)) = token.split_once('/')
            && !lhs.is_empty()
            && !rhs.is_empty()
            && lhs.chars().all(|c| c.is_ascii_digit())
            && rhs.chars().all(|c| c.is_ascii_digit())
            && let (Ok(a), Ok(b)) = (lhs.parse::<u32>(), rhs.parse::<u32>())
            && b >= a
            && b <= 100
        {
            return Some((a, b));
        }
    }
    None
}

fn extract_retry_delay_ms(lower: &str) -> Option<u64> {
    // Match `in <num>ms`, `in <num>s`, `in <num>m`, or `retry-after: <num>`.
    // Scan every occurrence of each marker so earlier prose containing `" in "` (e.g.
    // `"rate limit in api call; retrying in 30s"`) does not mask the actual delay token.
    for marker in [" in ", "retry-after:", "retry-after=", "retry_after="] {
        for (idx, _) in lower.match_indices(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let num_end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            if num_end > 0
                && let Ok(val) = rest[..num_end].parse::<f64>()
                && val.is_finite()
                && val >= 0.0
            {
                let unit = &rest[num_end..];
                if unit.starts_with("ms") {
                    return Some(val.round() as u64);
                } else if unit.starts_with('m') && !unit.starts_with("ms") {
                    return Some((val * 60_000.0).round() as u64);
                } else if unit.starts_with('s')
                    || unit.is_empty()
                    || unit.starts_with(')')
                    || unit.starts_with('.')
                    || unit.starts_with(',')
                    || unit.starts_with(char::is_whitespace)
                {
                    return Some((val * 1000.0).round() as u64);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod anv33_backoff_tests {
    use super::*;

    #[test]
    fn anv33_parses_recorded_codex_capacity_and_429_retry_lines_and_unknown_delay() {
        let now = Utc::now();

        // Exact recorded model-capacity retry (364s delay) from evidence/retries.txt
        let cap_line = "2026-12-12T10:00:00Z WARN codex_core::responses_retry: stream disconnected - retrying sampling request (1/5 in 363.996052986s) turn_id=turn-cap-1 retries=1 max_retries=5 sampling_error=Selected model is at capacity. Please try a different model.";
        let cap = parse_provider_backoff_stderr_line(cap_line, now).expect("must parse capacity retry");
        assert_eq!(cap.attempt, Some(1));
        assert_eq!(cap.max_attempts, Some(5));
        assert!(
            cap.reason.contains("Selected model is at capacity"),
            "unexpected reason: {}",
            cap.reason
        );
        let cap_delay = cap.retry_delay_ms.expect("delay must be parsed");
        assert!((363_900..=364_100).contains(&cap_delay), "got {cap_delay}");
        assert!(cap.next_retry_at.is_some());

        // Exact recorded HTTP 429 retry (145s delay) from evidence/retries.txt
        let r429_line = "2026-12-12T10:06:10Z WARN codex_core::responses_retry: stream disconnected - retrying sampling request (2/5 in 144.999649024s) turn_id=turn-429-1 retries=2 max_retries=5 sampling_error=exceeded retry limit, last status: 429 Too Many Requests";
        let r429 = parse_provider_backoff_stderr_line(r429_line, now).expect("must parse 429 retry");
        assert_eq!(r429.attempt, Some(2));
        assert_eq!(r429.max_attempts, Some(5));
        assert!(r429.reason.contains("429 Too Many Requests"), "got {}", r429.reason);
        let d429 = r429.retry_delay_ms.expect("delay must be parsed");
        assert!((144_900..=145_100).contains(&d429), "got {d429}");
        assert!(r429.next_retry_at.is_some());

        // Unknown retry timing must stay explicitly None (`next_retry_at == None`)
        let unknown_line = "WARN provider retry after 429 Too Many Requests (attempt 3/5)";
        let unk = parse_provider_backoff_stderr_line(unknown_line, now).expect("must parse unknown-delay retry");
        assert_eq!(unk.attempt, Some(3));
        assert_eq!(unk.max_attempts, Some(5));
        assert!(unk.retry_delay_ms.is_none());
        assert!(unk.next_retry_at.is_none());

        // Earlier prose `" in "` must not prevent parsing `" in 30s"` later in the same line.
        let multi_in = "WARN rate limit in upstream api call; retrying in 30s (attempt 1/5)";
        let parsed = parse_provider_backoff_stderr_line(multi_in, now)
            .expect("must parse retry delay even when prose contains ' in '");
        assert_eq!(parsed.retry_delay_ms, Some(30_000));
        assert!(parsed.next_retry_at.is_some());
    }
}
