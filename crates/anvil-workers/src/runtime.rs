use std::collections::VecDeque;

use anvil_projects::{EffectiveLaunchPermissions, HarnessKind, ProjectId, WorkerId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::pi_sessions::truncate_line;
use crate::types::ThreadSnapshot;

/// Default maximum bytes buffered for a single JSONL stdout line before overflow bytes are
/// drained through the next `\n`, preventing OOM from huge single-line payloads while preserving
/// subsequent valid JSONL lines.
pub(crate) const MAX_JSONL_LINE_BYTES: usize = 1024 * 1024;

/// Maximum bytes buffered for a single persistent stderr line before overflow bytes are drained
/// through the next `\n`.
pub(crate) const MAX_STDERR_LINE_BYTES: usize = 256 * 1024;

/// Default timeout for a single persistent subprocess stdin write + flush. Prevents AB-BA pipe
/// deadlocks or wedged children from stalling turn dispatch, RPCs, or shutdown indefinitely.
pub(crate) const DEFAULT_PERSISTENT_STDIN_WRITE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

/// Bounded head + tail byte accumulator so noisy streams preserve both startup context and final
/// trailing errors without unbounded memory growth.
#[derive(Debug)]
pub(crate) struct HeadTailBuffer {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: bool,
}

impl HeadTailBuffer {
    pub(crate) fn new(head_cap: usize, tail_cap: usize) -> Self {
        Self {
            head_cap,
            tail_cap,
            head: Vec::new(),
            tail: VecDeque::new(),
            omitted: false,
        }
    }

    pub(crate) fn push_bytes(&mut self, chunk: &[u8]) {
        let take = self
            .head_cap
            .saturating_sub(self.head.len())
            .min(chunk.len());
        self.head.extend_from_slice(&chunk[..take]);
        let rest = &chunk[take..];
        if rest.is_empty() {
            return;
        }
        if self.tail_cap == 0 {
            self.omitted = true;
            return;
        }
        if rest.len() >= self.tail_cap {
            if !self.tail.is_empty() || rest.len() > self.tail_cap {
                self.omitted = true;
            }
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - self.tail_cap..]);
        } else {
            self.tail.extend(rest);
            if self.tail.len() > self.tail_cap {
                self.omitted = true;
                let excess = self.tail.len() - self.tail_cap;
                self.tail.drain(..excess);
            }
        }
    }

    pub(crate) fn render_lossy(&self, omission_marker: &str) -> String {
        let mut combined = Vec::with_capacity(
            self.head.len()
                + self.tail.len()
                + if self.omitted {
                    omission_marker.len()
                } else {
                    0
                },
        );
        combined.extend_from_slice(&self.head);
        if self.omitted {
            combined.extend_from_slice(omission_marker.as_bytes());
        }
        let (a, b) = self.tail.as_slices();
        combined.extend_from_slice(a);
        combined.extend_from_slice(b);
        String::from_utf8_lossy(&combined).into_owned()
    }
}

/// Format an [`std::process::ExitStatus`] with explicit Unix signal names when killed by signal.
pub(crate) fn format_exit_status(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            let name = match sig {
                1 => Some("SIGHUP"),
                2 => Some("SIGINT"),
                3 => Some("SIGQUIT"),
                4 => Some("SIGILL"),
                6 => Some("SIGABRT"),
                7 => Some("SIGBUS"),
                8 => Some("SIGFPE"),
                9 => Some("SIGKILL"),
                11 => Some("SIGSEGV"),
                13 => Some("SIGPIPE"),
                14 => Some("SIGALRM"),
                15 => Some("SIGTERM"),
                _ => None,
            };
            return match name {
                Some(n) => format!("signal: {sig} ({n})"),
                None => format!("signal: {sig}"),
            };
        }
    }
    status.to_string()
}

/// Combine non-empty diagnostic fragments (stderr, stdout, error messages) so quota/auth
/// classification runs over full bounded diagnostics before any display truncation.
pub(crate) fn combine_diagnostic_signal_text(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Read up to and including `b'\n'` (or EOF) into `buf`, capping `buf.len()` at `max_bytes` while
/// draining overflow bytes through the next `b'\n'` without OOMing and preserving subsequent lines.
///
/// Returns `Ok(total_bytes_consumed)` where `0` signals EOF (matching `AsyncBufReadExt::read_until`).
/// Uses `fill_buf()` + `consume()` directly so it is cancellation-safe inside `tokio::select!`.
pub(crate) async fn read_line_bounded<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    use tokio::io::AsyncBufReadExt;

    let mut total_read = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total_read);
        }
        let (consume_len, found_nl) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        let remaining_cap = max_bytes.saturating_sub(buf.len());
        if remaining_cap > 0 {
            let copy_len = consume_len.min(remaining_cap);
            buf.extend_from_slice(&available[..copy_len]);
        }
        reader.consume(consume_len);
        total_read = total_read.saturating_add(consume_len);
        if found_nl {
            return Ok(total_read);
        }
    }
}

/// RAII guard that ALWAYS aborts a spawned [`tokio::task::JoinHandle`] when dropped, preventing
/// detached reader/writer tasks on early returns or timeouts. Implements `Deref`/`DerefMut` so
/// callers can await `&mut *guard` inside `tokio::time::timeout` without disarming abort-on-drop.
pub(crate) struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> AbortOnDrop<T> {
    pub(crate) fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(handle)
    }
}

impl<T> std::ops::Deref for AbortOnDrop<T> {
    type Target = tokio::task::JoinHandle<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for AbortOnDrop<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Shared handle tracking auxiliary background tasks spawned by a managed worker process (such as
/// queued follow-up writers or post-compaction contract re-injectors) so `shutdown()` and `Drop`
/// never leak detached tasks.
#[derive(Clone, Default)]
pub(crate) struct TrackedTasks {
    handles: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl TrackedTasks {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(fut);
        let mut guard = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }

    pub(crate) fn abort_all(&self) {
        let mut guard = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }
    }
}

/// Synchronously orders `TurnStarted` strictly before any reader-emitted turn event
/// (`ToolStarted`, `AssistantMessage`, `AgentSettled`, `Error`) without holding
/// `ManagedRuntimeState`'s write lock across stdin pipe I/O (`wi-91` C-1 + `wi-88` ordering).
#[derive(Clone, Default)]
pub(crate) struct PendingTurnStart {
    slot: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl PendingTurnStart {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn arm(&self, thread_id: String) {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(thread_id);
    }

    pub(crate) fn cancel(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .is_some()
    }

    /// Atomically emit `TurnStarted` once (while holding the micro-lock so a concurrent caller
    /// cannot emit a subsequent `AgentSettled` before `TurnStarted` lands in `events_tx`).
    pub(crate) fn flush_if_pending(
        &self,
        events_tx: &tokio::sync::broadcast::Sender<crate::types::CanonicalThreadEvent>,
        project_id: &ProjectId,
        current_thread_id: Option<&str>,
    ) {
        let mut guard = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(armed_tid) = guard.take() {
            let thread_id = current_thread_id
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or(armed_tid);
            let _ = events_tx.send(crate::types::CanonicalThreadEvent::TurnStarted {
                project_id: project_id.clone(),
                thread_id,
            });
        }
    }
}

struct StdinWriteCommand {
    payload: Vec<u8>,
    deadline: tokio::time::Instant,
    timeout: std::time::Duration,
    reply: Option<tokio::sync::oneshot::Sender<crate::error::Result<()>>>,
}

/// Dedicated bounded-timeout async stdin writer for persistent worker subprocesses (`wi-91` C-1).
///
/// Decouples stdin pipe writes from stdout readers and `ManagedRuntimeState` locks so large
/// payloads can never AB-BA deadlock against a child writing to stdout/stderr, and enforces an
/// explicit write/flush timeout with immediate process-group teardown on wedge so partial JSONL
/// frames can never corrupt the stream.
#[derive(Clone)]
pub(crate) struct PersistentStdinWriter {
    harness: &'static str,
    tx: tokio::sync::mpsc::Sender<StdinWriteCommand>,
    default_timeout: std::time::Duration,
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    writer_task: std::sync::Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl PersistentStdinWriter {
    pub(crate) fn spawn(
        harness: &'static str,
        mut stdin: tokio::process::ChildStdin,
        pgid_guard: std::sync::Arc<std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>>,
        default_timeout: std::time::Duration,
    ) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::AsyncWriteExt;

        let (tx, mut rx) = tokio::sync::mpsc::channel::<StdinWriteCommand>(64);
        let closed = std::sync::Arc::new(AtomicBool::new(false));
        let closed_c = std::sync::Arc::clone(&closed);
        let handle = tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                let res = tokio::time::timeout_at(cmd.deadline, async {
                    stdin.write_all(&cmd.payload).await.map_err(|e| {
                        crate::error::WorkerError::Process(format!(
                            "{harness} stdin write failed: {e}"
                        ))
                    })?;
                    stdin.flush().await.map_err(|e| {
                        crate::error::WorkerError::Process(format!(
                            "{harness} stdin flush failed: {e}"
                        ))
                    })?;
                    Ok(())
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        if let Some(reply) = cmd.reply {
                            let _ = reply.send(Ok(()));
                        }
                    }
                    Ok(Err(err)) => {
                        closed_c.store(true, Ordering::SeqCst);
                        if let Some(reply) = cmd.reply {
                            let _ = reply.send(Err(err));
                        }
                        break;
                    }
                    Err(_) => {
                        closed_c.store(true, Ordering::SeqCst);
                        // A cancelled write_all may have left a partial JSONL frame on the pipe
                        // while the child is wedged; kill the process group BEFORE notifying the
                        // caller so the teardown has already started when the timeout error returns.
                        pgid_guard
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .kill_now();
                        let err = crate::error::WorkerError::Process(format!(
                            "{harness} stdin write timed out after {}ms (child stopped reading stdin)",
                            cmd.timeout.as_millis()
                        ));
                        if let Some(reply) = cmd.reply {
                            let _ = reply.send(Err(err));
                        }
                        break;
                    }
                }
            }
            closed_c.store(true, Ordering::SeqCst);
        });
        Self {
            harness,
            tx,
            default_timeout,
            closed,
            writer_task: std::sync::Arc::new(std::sync::Mutex::new(Some(handle))),
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst) || self.tx.is_closed()
    }

    pub(crate) async fn write_json_line(&self, msg: &serde_json::Value) -> crate::error::Result<()> {
        self.write_json_line_with_timeout(msg, self.default_timeout)
            .await
    }

    pub(crate) async fn write_json_line_with_timeout(
        &self,
        msg: &serde_json::Value,
        timeout: std::time::Duration,
    ) -> crate::error::Result<()> {
        let mut payload = serde_json::to_vec(msg)?;
        payload.push(b'\n');
        self.write_raw_bytes_with_timeout(payload, timeout).await
    }

    pub(crate) async fn write_raw_bytes_with_timeout(
        &self,
        payload: Vec<u8>,
        timeout: std::time::Duration,
    ) -> crate::error::Result<()> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let deadline = tokio::time::Instant::now() + timeout;
        let cmd = StdinWriteCommand {
            payload,
            deadline,
            timeout,
            reply: Some(reply_tx),
        };
        match tokio::time::timeout_at(deadline, self.tx.send(cmd)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                return Err(crate::error::WorkerError::Process(format!(
                    "{} stdin writer is closed",
                    self.harness
                )));
            }
            Err(_) => {
                return Err(crate::error::WorkerError::Process(format!(
                    "{} stdin write queue timed out after {}ms",
                    self.harness,
                    timeout.as_millis()
                )));
            }
        }
        // Allow a tiny slack beyond `cmd.deadline` so the writer task's own timeout fires first,
        // marks `closed = true`, kills the wedged process group, and replies deterministically,
        // while still bounding callers queued behind an earlier long write (e.g. `abort()`).
        let caller_backstop = deadline + std::time::Duration::from_millis(50);
        match tokio::time::timeout_at(caller_backstop, reply_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(crate::error::WorkerError::Process(format!(
                "{} stdin writer terminated before completing write",
                self.harness
            ))),
            Err(_) => Err(crate::error::WorkerError::Process(format!(
                "{} stdin write timed out after {}ms",
                self.harness,
                timeout.as_millis()
            ))),
        }
    }

    /// Non-blocking enqueue for replies initiated directly inside stdout reader tasks (such as
    /// Claude `control_request` or Codex server-request approvals) so the stdout reader NEVER
    /// stalls on stdin pipe backpressure.
    pub(crate) fn try_enqueue_json_line(&self, msg: &serde_json::Value) -> crate::error::Result<()> {
        let mut payload = serde_json::to_vec(msg)?;
        payload.push(b'\n');
        let cmd = StdinWriteCommand {
            payload,
            deadline: tokio::time::Instant::now() + self.default_timeout,
            timeout: self.default_timeout,
            reply: None,
        };
        self.tx.try_send(cmd).map_err(|e| match e {
            tokio::sync::mpsc::error::TrySendError::Full(_) => crate::error::WorkerError::Process(
                format!("{} stdin write queue full (child stopped reading stdin)", self.harness),
            ),
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                crate::error::WorkerError::Process(format!("{} stdin writer is closed", self.harness))
            }
        })
    }

    /// Abort the dedicated writer task immediately, dropping `ChildStdin` and unblocking waiters.
    pub(crate) fn abort(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self
            .writer_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
    }
}

/// Cloneable handle to a persistent subprocess's bounded head+tail stderr accumulator and EOF
/// completion signal, eliminating stdout/stderr EOF drain races without unbounded memory growth.
#[derive(Clone)]
pub(crate) struct PersistentStderrHandle {
    buf: std::sync::Arc<std::sync::Mutex<HeadTailBuffer>>,
    done_rx: tokio::sync::watch::Receiver<bool>,
}

impl PersistentStderrHandle {
    pub(crate) async fn drain_and_render(&self, wait: std::time::Duration) -> String {
        let mut rx = self.done_rx.clone();
        if !*rx.borrow() {
            let _ = tokio::time::timeout(wait, rx.wait_for(|done| *done)).await;
        }
        self.snapshot_lossy()
    }

    pub(crate) fn snapshot_lossy(&self) -> String {
        self.buf
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .render_lossy("\n[stderr omitted]\n")
    }
}

/// Spawn a bounded persistent stderr reader using [`read_line_bounded`] + [`HeadTailBuffer`],
/// returning `(AbortOnDrop<()>, PersistentStderrHandle)` so the reader is always aborted on drop
/// and stdout EOF handlers can drain trailing stderr cleanly.
pub(crate) fn spawn_persistent_stderr_reader(
    err_pipe: tokio::process::ChildStderr,
    harness: &'static str,
    project_id: ProjectId,
    state: std::sync::Arc<tokio::sync::RwLock<ManagedRuntimeState>>,
    events_tx: tokio::sync::broadcast::Sender<crate::types::CanonicalThreadEvent>,
    mark_busy_on_backoff: bool,
) -> (AbortOnDrop<()>, PersistentStderrHandle) {
    use tokio::io::BufReader;

    const STDERR_HALF: usize = 16 * 1024;
    let buf_shared = std::sync::Arc::new(std::sync::Mutex::new(HeadTailBuffer::new(
        STDERR_HALF,
        STDERR_HALF,
    )));
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let buf_c = std::sync::Arc::clone(&buf_shared);
    let pid_str = project_id.to_string();

    let task = AbortOnDrop::new(tokio::spawn(async move {
        let mut reader = BufReader::new(err_pipe);
        let mut line_buf = Vec::with_capacity(1024);
        loop {
            match read_line_bounded(&mut reader, &mut line_buf, MAX_STDERR_LINE_BYTES).await {
                Ok(0) => {
                    if !line_buf.is_empty() {
                        buf_c
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push_bytes(&line_buf);
                        let line = String::from_utf8_lossy(&line_buf);
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            handle_persistent_stderr_line(
                                harness,
                                &pid_str,
                                &project_id,
                                &state,
                                &events_tx,
                                mark_busy_on_backoff,
                                trimmed,
                            )
                            .await;
                        }
                        line_buf.clear();
                    }
                    break;
                }
                Ok(_) => {
                    buf_c
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_bytes(&line_buf);
                    let line = String::from_utf8_lossy(&line_buf);
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        handle_persistent_stderr_line(
                            harness,
                            &pid_str,
                            &project_id,
                            &state,
                            &events_tx,
                            mark_busy_on_backoff,
                            trimmed,
                        )
                        .await;
                    }
                    line_buf.clear();
                }
                Err(_) => break,
            }
        }
        let _ = done_tx.send(true);
    }));

    (
        task,
        PersistentStderrHandle {
            buf: buf_shared,
            done_rx,
        },
    )
}

async fn handle_persistent_stderr_line(
    harness: &'static str,
    pid_str: &str,
    project_id: &ProjectId,
    state: &std::sync::Arc<tokio::sync::RwLock<ManagedRuntimeState>>,
    events_tx: &tokio::sync::broadcast::Sender<crate::types::CanonicalThreadEvent>,
    mark_busy_on_backoff: bool,
    trimmed: &str,
) {
    tracing::debug!(project = %pid_str, "{harness} stderr: {trimmed}");
    let (cur_model, spawn_stamp) = {
        let st = state.read().await;
        (st.model.clone(), st.spawn_credential_stamp.clone())
    };
    if let Some(backoff) = parse_and_latch_provider_backoff_stderr_line_with_spawn_stamp(
        harness,
        (!cur_model.trim().is_empty()).then_some(cur_model.as_str()),
        trimmed,
        Utc::now(),
        spawn_stamp.as_deref(),
    ) {
        let tid = {
            let mut st = state.write().await;
            if mark_busy_on_backoff {
                st.is_busy = true;
            }
            st.provider_backoff = Some(backoff.clone());
            st.updated_at = Utc::now();
            let attempt_tag = match (backoff.attempt, backoff.max_attempts) {
                (Some(a), Some(m)) => format!(" ({a}/{m})"),
                (Some(a), None) => format!(" (attempt {a})"),
                _ => String::new(),
            };
            st.push_note(format!("provider backoff{attempt_tag}: {}", backoff.reason));
            st.thread_id.clone()
        };
        let _ = events_tx.send(crate::types::CanonicalThreadEvent::ProviderBackoff {
            project_id: project_id.clone(),
            thread_id: tid,
            backoff,
        });
    }
}

/// Tear down and reap a managed subprocess + its process group + pre-captured Linux descendants,
/// disarming `pgid_guard` once termination is confirmed so `Drop` never re-signals a reaped PID.
pub(crate) async fn reap_managed_process_group(
    child: &tokio::sync::Mutex<tokio::process::Child>,
    pgid_guard: &std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>,
    pgid: Option<u32>,
    timeout: std::time::Duration,
) -> crate::error::Result<()> {
    let mut child_guard = child.lock().await;
    let already_reaped = matches!(child_guard.try_wait(), Ok(Some(_)));
    {
        let mut guard = pgid_guard.lock().unwrap_or_else(|p| p.into_inner());
        guard.capture_descendants();
        if already_reaped {
            guard.kill_now();
        }
    }
    anvil_cli_runtime::kill_and_confirm_process_group(&mut child_guard, pgid, timeout)
        .await
        .map_err(crate::error::WorkerError::Process)?;
    pgid_guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .disarm();
    Ok(())
}

/// Collect exit code / Unix signal + drained bounded stderr on unexpected persistent subprocess
/// stdout EOF, classifying quota/auth errors against the full bounded stderr before display.
pub(crate) async fn collect_persistent_eof_diagnostics(
    harness: &str,
    model: &str,
    child: &tokio::sync::Mutex<tokio::process::Child>,
    pgid_guard: &std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>,
    stderr: Option<&PersistentStderrHandle>,
    stdout_read_err: Option<&str>,
    spawn_credential_stamp: Option<&str>,
) -> String {
    let stderr_text = match stderr {
        Some(handle) => {
            handle
                .drain_and_render(std::time::Duration::from_millis(250))
                .await
        }
        None => String::new(),
    };

    // Snapshot Linux descendants before reaping `child` so `setsid()` grandchildren remain tracked.
    pgid_guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .capture_descendants();

    let exit_status = match tokio::time::timeout(
        std::time::Duration::from_millis(250),
        child.lock(),
    )
    .await
    {
        Ok(mut child_guard) => match child_guard.try_wait() {
            Ok(Some(st)) => Some(st),
            Ok(None) => tokio::time::timeout(
                std::time::Duration::from_millis(250),
                child_guard.wait(),
            )
            .await
            .ok()
            .and_then(std::result::Result::ok),
            Err(_) => None,
        },
        Err(_) => None,
    };

    let mut msg = format!("{harness} builder subprocess terminated unexpectedly mid-turn");
    if let Some(st) = exit_status {
        msg.push_str(&format!(" ({})", format_exit_status(st)));
    }
    if let Some(read_err) = stdout_read_err.filter(|s| !s.trim().is_empty()) {
        msg.push_str(&format!("\nstdout read error: {}", read_err.trim()));
    }

    let full_signal = combine_diagnostic_signal_text(&[&stderr_text, &msg]);
    if !full_signal.is_empty() {
        let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
            harness,
            (!model.trim().is_empty()).then_some(model),
            &full_signal,
            Some(1),
            Some(1),
            spawn_credential_stamp,
        );
    }

    let trimmed_stderr = stderr_text.trim();
    if !trimmed_stderr.is_empty() {
        msg.push_str(&format!("\nstderr: {trimmed_stderr}"));
    }
    msg
}

/// Best-effort non-blocking reap when a persistent worker subprocess hits stdout EOF while idle
/// so exited children do not linger as zombies until the next `thread_snapshot` or `shutdown`.
/// Captures Linux descendants into `pgid_guard` before polling `try_wait()` so `setsid()`
/// grandchildren remain tracked for subsequent `shutdown()` / `Drop`.
pub(crate) async fn reap_idle_eof_child(
    child: &tokio::sync::Mutex<tokio::process::Child>,
    pgid_guard: &std::sync::Mutex<anvil_cli_runtime::ProcessGroupKillGuard>,
) {
    pgid_guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .capture_descendants();
    if let Ok(mut child_guard) =
        tokio::time::timeout(std::time::Duration::from_millis(50), child.lock()).await
    {
        let _ = child_guard.try_wait();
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
                "{harness} ephemeral specialist exited with {} after result\nstderr: {}\nlast assistant text: {}",
                format_exit_status(status),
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
            Some(status) => format!(
                "exited with {} without {missing_frame_label}",
                format_exit_status(status)
            ),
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
        }
        if !self.diag_stdout_excerpt.trim().is_empty() {
            let stdout_trimmed = self.diag_stdout_excerpt.trim();
            let redundant_with_hint = last_text_hint
                .map(str::trim)
                .is_some_and(|h| !h.is_empty() && stdout_trimmed == h);
            if !redundant_with_hint {
                parts.push(format!("stdout: {stdout_trimmed}"));
            }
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
    let mut stderr_buf = HeadTailBuffer::new(HALF, HALF);
    let mut summary = {
        let drain = async {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                stderr_buf.push_bytes(&chunk[..n]);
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
    summary.stderr = stderr_buf.render_lossy("\n[stderr truncated]\n");
    Ok(summary)
}

/// Drive an ephemeral CLI subprocess (spawned with `configure_process_group`, piped stdout/stderr,
/// and piped stdin when `stdin_payload.is_some()`):
///
/// 1. Keeps [`anvil_cli_runtime::ProcessGroupKillGuard`] armed for the entire run and ALWAYS tears
///    down the process group + Linux `/proc` descendants BEFORE `child.start_kill()` / `child.wait()`
///    so `setsid()` grandchildren are discovered while `root_pid` is still alive.
/// 2. Spawns bounded stderr draining BEFORE writing stdin, and executes stdin `write_all` +
///    `shutdown` concurrently inside the outer `timeout` alongside stdout reading so >64 KiB
///    prompts never deadlock before the timeout starts.
/// 3. Reads stdout with [`read_line_bounded`] + `String::from_utf8_lossy` inside
///    `tokio::select!` against `child.wait()` so non-UTF-8 bytes never truncate the stream,
///    huge single-line payloads cannot OOM, and inherited stdout/stderr FDs never stall until
///    `timeout` after the child exits.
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

    let mut pgid_guard = anvil_cli_runtime::ProcessGroupKillGuard::new(child.id());

    let stdout_pipe = child.stdout.take().ok_or_else(|| {
        crate::error::WorkerError::Process("ephemeral subprocess stdout unavailable".into())
    })?;
    let stderr_pipe = child.stderr.take();

    // 1. Spawn bounded stderr reader FIRST into a shared head+tail buffer so stderr output during
    //    stdin writes can never block AND hitting the 500ms drain timeout aborts the reader while
    //    preserving 100% of already-collected stderr bytes.
    const STDERR_HALF: usize = 16 * 1024;
    let stderr_buf = Arc::new(StdMutex::new(HeadTailBuffer::new(STDERR_HALF, STDERR_HALF)));
    let mut stderr_task = stderr_pipe.map(|mut se| {
        let shared = Arc::clone(&stderr_buf);
        AbortOnDrop::new(tokio::spawn(async move {
            let mut tmp = [0u8; 4096];
            while let Ok(n) = se.read(&mut tmp).await {
                if n == 0 {
                    break;
                }
                shared
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_bytes(&tmp[..n]);
            }
        }))
    });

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

    // 3. Stream stdout line-by-line via `read_line_bounded` + `String::from_utf8_lossy`
    //    multiplexed with `child.wait()` under `timeout`.
    const DIAG_STDOUT_HALF: usize = 4 * 1024;
    let mut reader = BufReader::new(stdout_pipe);
    let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut diag_stdout_buf = HeadTailBuffer::new(DIAG_STDOUT_HALF, DIAG_STDOUT_HALF);
    let mut stdout_read_err: Option<String> = None;
    let mut child_exit_status: Option<std::process::ExitStatus> = None;
    let mut saw_terminal = false;

    let mut handle_line_bytes = |bytes: &[u8]| -> bool {
        let decoded = String::from_utf8_lossy(bytes);
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            return false;
        }
        diag_stdout_buf.push_bytes(trimmed.as_bytes());
        diag_stdout_buf.push_bytes(b"\n");
        on_line(trimmed)
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let timed_out = tokio::time::timeout_at(deadline, async {
        loop {
            tokio::select! {
                biased;
                read_res = read_line_bounded(&mut reader, &mut line_buf, MAX_JSONL_LINE_BYTES) => {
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
                            match read_line_bounded(&mut reader, &mut line_buf, MAX_JSONL_LINE_BYTES).await {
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

    // A cancelled bounded read can leave an unterminated final frame; propagate terminal status.
    if !line_buf.is_empty() && handle_line_bytes(&line_buf) {
        saw_terminal = true;
    }

    // Snapshot any escaped descendants before `exit_grace` in case `child` exits during grace.
    pgid_guard.capture_descendants();

    // 4. Allow a brief natural exit even after a result so an immediate nonzero status or signal
    //    crash is distinguishable from our own cleanup of persistent stream-json processes.
    //    NEVER kill `child` before signalling the process group!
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

    // Capture any already-exited status (including genuine OOM/signal crashes) BEFORE signalling
    // the process group.
    if child_exit_status.is_none()
        && let Ok(Some(st)) = child.try_wait()
    {
        child_exit_status = Some(st);
    }

    // 5. ALWAYS tear down the entire process group AND captured Linux `/proc` descendant tree
    //    BEFORE calling `child.start_kill()` / `child.wait()` so `setsid()` grandchildren are
    //    discovered while `root_pid` is still alive.
    pgid_guard.kill_now();

    if child_exit_status.is_none() {
        let _ = child.start_kill();
        if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_millis(500), child.wait()).await
        {
            #[cfg(unix)]
            let is_sigkill = {
                const UNIX_SIGKILL: i32 = 9;
                std::os::unix::process::ExitStatusExt::signal(&status) == Some(UNIX_SIGKILL)
            };
            #[cfg(not(unix))]
            let is_sigkill = false;
            // Never attribute our own timeout or cleanup SIGKILL as a child OOM/signal crash.
            if !timed_out && (status.code().is_some() || !is_sigkill) {
                child_exit_status = Some(status);
            }
        }
    }

    // Wait briefly (<= 250ms) for the process group and any captured escaped descendants to stop
    // running (even when `child_exit_status.is_some()`) so callers like `StagedEphemeralHome::drop`
    // do not race dying grandchildren (`ENOTEMPTY`).
    let _ = pgid_guard.confirm_gone(Duration::from_millis(250)).await;

    // 6. Collect any non-BrokenPipe stdin write error (when no terminal frame arrived) and stderr,
    //    keeping `AbortOnDrop` armed so timed-out reader/writer tasks are always aborted on drop.
    if let Some(mut task) = stdin_task {
        if !saw_terminal {
            let _ = tokio::time::timeout(Duration::from_millis(100), &mut *task).await;
        }
        drop(task);
    }
    let stdin_write_err = stdin_err_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    if let Some(mut task) = stderr_task.take() {
        let _ = tokio::time::timeout(Duration::from_millis(500), &mut *task).await;
        drop(task);
    }
    let stderr = stderr_buf
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .render_lossy("\n[stderr omitted]\n");
    let diag_stdout_excerpt = diag_stdout_buf.render_lossy("\n[stdout omitted]\n");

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
    /// Credential file stamp captured when this persistent subprocess was spawned, used to
    /// prevent a stale pre-login subprocess from poisoning fresh credentials after re-auth
    /// and to recycle idle processes once credentials change on disk.
    pub spawn_credential_stamp: Option<String>,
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
        let spawn_credential_stamp = anvil_cli_runtime::credential_stamp_for_harness_model(
            harness_kind.as_str(),
            (!model.trim().is_empty()).then_some(model.as_str()),
        );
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
            spawn_credential_stamp,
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
    parse_and_latch_provider_backoff_stderr_line_with_spawn_stamp(harness, model, line, now, None)
}

pub fn parse_and_latch_provider_backoff_stderr_line_with_spawn_stamp(
    harness: &str,
    model: Option<&str>,
    line: &str,
    now: DateTime<Utc>,
    spawn_credential_stamp: Option<&str>,
) -> Option<anvil_projects::ProviderBackoffState> {
    let backoff = parse_provider_backoff_stderr_line(line, now);
    let (attempt, max_attempts) = backoff
        .as_ref()
        .map(|b| (b.attempt, b.max_attempts))
        .unwrap_or((None, None));
    let _ = anvil_cli_runtime::record_builder_quota_signal_with_spawn_stamp(
        harness,
        model,
        line,
        attempt,
        max_attempts,
        spawn_credential_stamp,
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

#[cfg(all(test, unix))]
mod wi92_ephemeral_runtime_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use tokio::process::Command;

    fn spawn_python(code: &str, extra_env: &[(&str, &str)]) -> tokio::process::Child {
        let mut cmd = Command::new("python3");
        cmd.arg("-c").arg(code);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        anvil_cli_runtime::configure_process_group(&mut cmd);
        cmd.spawn().expect("spawn python3")
    }

    #[cfg(target_os = "linux")]
    fn pid_is_alive_non_zombie(pid: i32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(rparen) = stat.rfind(')') else {
            return false;
        };
        let state = stat[rparen + 1..].split_whitespace().next();
        !matches!(state, Some("Z") | Some("X") | None)
    }

    #[tokio::test]
    async fn detached_stderr_fd_holder_returns_under_1_5s_preserves_stderr_and_aborts_reader() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-wi92-detached-stderr-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("daemon.pid");
        let probe_file = dir.join("epipe.probe");

        let script = format!(
            concat!(
                "import os, sys, time\n",
                "sys.stderr.write('CAPTURED_EARLY_STDERR_LINE\\n')\n",
                "sys.stderr.flush()\n",
                "if os.fork() == 0:\n",
                "    os.setsid()\n",
                "    if os.fork() == 0:\n",
                "        os.close(0)\n",
                "        os.close(1)\n",
                "        with open({pid_file:?}, 'w') as f:\n",
                "            f.write(str(os.getpid()))\n",
                "        time.sleep(1.0)\n",
                "        try:\n",
                "            os.write(2, b'AFTER_ABORT_PROBE\\n')\n",
                "            res = 'STILL_OPEN'\n",
                "        except OSError:\n",
                "            res = 'ABORTED_EPIPE'\n",
                "        with open({probe_file:?}, 'w') as f:\n",
                "            f.write(res)\n",
                "        os._exit(0)\n",
                "    os._exit(0)\n",
                "time.sleep(0.05)\n",
                "print('{{\"event\":\"result\",\"ok\":true}}', flush=True)\n",
            ),
            pid_file = pid_file.to_string_lossy(),
            probe_file = probe_file.to_string_lossy(),
        );

        let child = spawn_python(&script, &[]);
        let start = Instant::now();
        let summary = run_ephemeral_streaming_process(
            child,
            None,
            Duration::from_secs(10),
            |line| line.contains("\"event\":\"result\""),
        )
        .await
        .expect("run_ephemeral_streaming_process should succeed");
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(1500),
            "detached stderr FD holder must return <1.5s, took {elapsed:?}"
        );
        assert!(
            summary.stderr.contains("CAPTURED_EARLY_STDERR_LINE"),
            "already-captured stderr bytes must be preserved on drain timeout; got: {:?}",
            summary.stderr
        );

        // Give the detached daemon up to 2s to hit its post-return probe write and verify the
        // aborted `stderr_task` dropped the pipe read end (causing EPIPE).
        let mut probe_result = None;
        for _ in 0..80 {
            if let Ok(content) = std::fs::read_to_string(&probe_file)
                && !content.is_empty()
            {
                probe_result = Some(content);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if let Ok(raw_pid) = std::fs::read_to_string(&pid_file)
            && let Ok(dpid) = raw_pid.trim().parse::<u32>()
        {
            anvil_cli_runtime::kill_process_group(dpid);
        }
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            probe_result.as_deref(),
            Some("ABORTED_EPIPE"),
            "timed-out stderr reader task must be aborted and close the read end of stderr pipe"
        );
    }

    #[tokio::test]
    async fn post_result_sigabrt_crash_is_detected_as_signal_6() {
        let script = "import os, signal, sys\n\
             print('{\"event\":\"result\",\"ok\":true}', flush=True)\n\
             os.kill(os.getpid(), signal.SIGABRT)\n";
        let child = spawn_python(script, &[]);
        let summary = run_ephemeral_streaming_process(
            child,
            None,
            Duration::from_secs(5),
            |line| line.contains("\"event\":\"result\""),
        )
        .await
        .expect("run_ephemeral_streaming_process");

        assert!(!summary.timed_out);
        let status = summary
            .exit_status
            .expect("post-result SIGABRT exit status must be captured");
        assert_eq!(status.signal(), Some(6), "expected SIGABRT (signal 6), got {status}");
        let err = summary
            .check_result_exit("claude", Some("partial"))
            .expect_err("post-result SIGABRT must fail check_result_exit");
        let msg = err.to_string();
        assert!(
            msg.contains("6") || msg.contains("SIGABRT"),
            "error should surface signal 6 / SIGABRT: {msg}"
        );
    }

    #[tokio::test]
    async fn timeout_error_does_not_report_cleanup_sigkill() {
        let script = "import time\ntime.sleep(30)\n";
        let child = spawn_python(script, &[]);
        let summary = run_ephemeral_streaming_process(
            child,
            None,
            Duration::from_millis(250),
            |_| false,
        )
        .await
        .expect("run_ephemeral_streaming_process");

        assert!(summary.timed_out, "expected timeout");
        assert!(
            summary.exit_status.is_none(),
            "timeout cleanup SIGKILL must not be recorded as child exit_status: {:?}",
            summary.exit_status
        );
        let detail = summary.failure_detail(None, "a final result");
        assert!(
            !detail.contains("SIGKILL") && !detail.contains("signal: 9"),
            "timeout failure_detail must not report signal: 9 (SIGKILL): {detail}"
        );
    }

    #[tokio::test]
    async fn diag_stdout_excerpt_keeps_head_and_tail_and_combines_with_benign_stderr() {
        let script = "import sys\n\
             sys.stderr.write('benign deprecation warning on stderr\\n')\n\
             sys.stderr.flush()\n\
             print('{\"type\":\"system.init\",\"blob\":\"' + ('A' * 16384) + '\"}', flush=True)\n\
             print('{\"type\":\"error\",\"detail\":\"FATAL_TAIL\"}', flush=True)\n\
             sys.exit(1)\n";
        let child = spawn_python(script, &[]);
        let summary = run_ephemeral_streaming_process(child, None, Duration::from_secs(5), |_| false)
            .await
            .expect("run_ephemeral_streaming_process");

        assert!(
            summary.diag_stdout_excerpt.contains("system.init"),
            "head of diag_stdout_excerpt must be preserved"
        );
        assert!(
            summary.diag_stdout_excerpt.contains("FATAL_TAIL"),
            "tail of diag_stdout_excerpt must preserve trailing FATAL_TAIL"
        );
        assert!(
            summary.diag_stdout_excerpt.contains("[stdout omitted]"),
            "middle of >8 KiB stdout excerpt should be omitted"
        );

        let detail = summary.failure_detail(None, "a final result");
        assert!(
            detail.contains("benign deprecation warning on stderr"),
            "stderr must remain visible: {detail}"
        );
        assert!(
            detail.contains("FATAL_TAIL"),
            "benign stderr must NOT suppress stdout FATAL_TAIL in failure_detail: {detail}"
        );
    }

    #[tokio::test]
    async fn two_mib_single_line_output_is_bounded_without_losing_next_jsonl_line() {
        let script = "import sys\n\
             sys.stdout.write('{\"type\":\"giant\",\"data\":\"' + ('X' * (2 * 1024 * 1024)) + '\"}\\n')\n\
             sys.stdout.write('{\"event\":\"result\",\"answer\":\"NEXT_JSONL_INTACT\"}\\n')\n\
             sys.stdout.flush()\n";
        let child = spawn_python(script, &[]);
        let mut seen_lens = Vec::new();
        let mut saw_next = false;
        let summary = run_ephemeral_streaming_process(child, None, Duration::from_secs(10), |line| {
            seen_lens.push(line.len());
            if line == r#"{"event":"result","answer":"NEXT_JSONL_INTACT"}"# {
                saw_next = true;
                return true;
            }
            false
        })
        .await
        .expect("run_ephemeral_streaming_process");

        assert!(!summary.timed_out);
        assert_eq!(seen_lens.len(), 2, "expected giant line + next valid JSONL line");
        assert!(
            seen_lens[0] <= MAX_JSONL_LINE_BYTES,
            "2 MiB line must be capped to MAX_JSONL_LINE_BYTES ({MAX_JSONL_LINE_BYTES}), got {}",
            seen_lens[0]
        );
        assert!(saw_next, "subsequent valid JSONL line must be preserved intact");
    }

    #[tokio::test]
    async fn read_line_bounded_drains_overflow_and_preserves_following_lines() {
        let mut input = Vec::new();
        input.extend_from_slice(&vec![b'A'; 4096]);
        input.push(b'\n');
        input.extend_from_slice(b"{\"ok\":true}\n");
        input.extend_from_slice(b"trailing_no_newline");

        let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(input));
        let mut buf = Vec::new();

        let n1 = read_line_bounded(&mut reader, &mut buf, 128).await.unwrap();
        assert_eq!(n1, 4097);
        assert_eq!(buf.len(), 128);
        assert!(buf.iter().all(|&b| b == b'A'));

        buf.clear();
        let n2 = read_line_bounded(&mut reader, &mut buf, 128).await.unwrap();
        assert_eq!(n2, 12);
        assert_eq!(buf, b"{\"ok\":true}\n");

        buf.clear();
        let n3 = read_line_bounded(&mut reader, &mut buf, 128).await.unwrap();
        assert_eq!(n3, b"trailing_no_newline".len());
        assert_eq!(buf, b"trailing_no_newline");

        buf.clear();
        let n4 = read_line_bounded(&mut reader, &mut buf, 128).await.unwrap();
        assert_eq!(n4, 0);
    }

    #[tokio::test]
    async fn staged_ephemeral_home_cleans_up_without_enotempty_race_on_setsid_grandchild() {
        let managed_root = std::env::temp_dir().join(format!(
            "anvil-wi92-staged-home-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&managed_root).unwrap();
        let staged = crate::skills::stage_codex_ephemeral_run_home(&managed_root, false, false)
            .expect("stage ephemeral home");
        let run_dir = staged.run_dir().to_path_buf();
        let pid_file = managed_root.join("grandchild.pid");

        let script = format!(
            concat!(
                "import os, subprocess, sys, time\n",
                "writer_code = (\n",
                "    'import os, time\\n'\n",
                "    'd = os.environ[\"TMPDIR\"]\\n'\n",
                "    'i = 0\\n'\n",
                "    'while True:\\n'\n",
                "    '    p = os.path.join(d, f\"churn_{{i % 8}}\")\\n'\n",
                "    '    try:\\n'\n",
                "    '        with open(p, \"w\") as f: f.write(\"x\")\\n'\n",
                "    '    except OSError:\\n'\n",
                "    '        pass\\n'\n",
                "    '    i += 1\\n'\n",
                "    '    time.sleep(0.002)\\n'\n",
                ")\n",
                "p = subprocess.Popen([sys.executable, '-c', writer_code], start_new_session=True)\n",
                "with open({pid_file:?}, 'w') as f:\n",
                "    f.write(str(p.pid))\n",
                "time.sleep(0.05)\n",
                "print('{{\"event\":\"result\",\"ok\":true}}', flush=True)\n",
                "time.sleep(0.5)\n",
            ),
            pid_file = pid_file.to_string_lossy(),
        );

        let run_dir_str = run_dir.to_string_lossy().to_string();
        let child = spawn_python(&script, &[("TMPDIR", &run_dir_str)]);
        let summary = run_ephemeral_streaming_process(
            child,
            None,
            Duration::from_secs(5),
            |line| line.contains("\"event\":\"result\""),
        )
        .await
        .expect("run_ephemeral_streaming_process");
        assert!(!summary.timed_out);

        // Immediately drop `StagedEphemeralHome` after `run_ephemeral_streaming_process` returns;
        // because `confirm_gone` waited for the process group + setsid grandchild to exit,
        // `remove_dir_all` must succeed cleanly without ENOTEMPTY.
        drop(staged);
        let run_dir_exists = run_dir.exists();

        #[cfg(target_os = "linux")]
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(gpid) = raw.trim().parse::<i32>()
        {
            let still_alive = pid_is_alive_non_zombie(gpid);
            if still_alive {
                anvil_cli_runtime::kill_process_group(gpid as u32);
            }
            assert!(
                !still_alive,
                "setsid grandchild pid {gpid} must be dead before run_ephemeral_streaming_process returns"
            );
        }

        let _ = std::fs::remove_dir_all(&managed_root);
        assert!(
            !run_dir_exists,
            "StagedEphemeralHome::drop must cleanly remove run_dir without ENOTEMPTY race"
        );
    }

    #[tokio::test]
    async fn wi93_format_exit_status_names_unix_signals_and_exit_codes() {
        let sig_status = std::process::ExitStatus::from_raw(6);
        let formatted_sig = format_exit_status(sig_status);
        assert!(
            formatted_sig.contains("signal: 6") && formatted_sig.contains("SIGABRT"),
            "unexpected signal format: {formatted_sig}"
        );

        let code_status = std::process::ExitStatus::from_raw(42 << 8);
        let formatted_code = format_exit_status(code_status);
        assert!(
            formatted_code.contains("42"),
            "unexpected exit code format: {formatted_code}"
        );
    }

    #[test]
    fn wi93_combine_diagnostic_signal_text_classifies_stdout_quota_despite_benign_stderr() {
        let combined = combine_diagnostic_signal_text(&[
            "DeprecationWarning: experimental loader flag",
            "HTTP 429 Too Many Requests: You have reached your 5-hour usage limit",
        ]);
        let sev = anvil_cli_runtime::classify_quota_exhaustion_error(&combined);
        assert!(
            sev.is_some(),
            "benign stderr must not mask stdout/error quota classification: {combined}"
        );
    }

    #[tokio::test]
    async fn wi93_persistent_stdin_writer_times_out_and_kills_wedged_process_group() {
        let mut child = spawn_python("import time\ntime.sleep(30)\n", &[]);
        let pgid = child.id();
        let pgid_guard = std::sync::Arc::new(std::sync::Mutex::new(
            anvil_cli_runtime::ProcessGroupKillGuard::new(pgid),
        ));
        let stdin = child.stdin.take().expect("stdin");
        let writer = PersistentStdinWriter::spawn(
            "test-harness",
            stdin,
            std::sync::Arc::clone(&pgid_guard),
            Duration::from_millis(200),
        );

        let payload = serde_json::json!({"blob": "X".repeat(512 * 1024)});
        let start = Instant::now();
        let err = writer
            .write_json_line(&payload)
            .await
            .expect_err("wedged stdin write must time out");
        assert!(err.to_string().contains("timed out"), "got: {err}");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(writer.is_closed(), "writer must close after partial-write timeout");

        let child_mutex = tokio::sync::Mutex::new(child);
        reap_managed_process_group(&child_mutex, &pgid_guard, pgid, Duration::from_secs(3))
            .await
            .expect("reap wedged process group");
        if let Some(pid) = pgid {
            assert!(!anvil_cli_runtime::is_process_group_alive(pid));
        }
    }
}
