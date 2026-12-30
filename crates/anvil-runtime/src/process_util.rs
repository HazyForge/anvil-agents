//! Shared hardened subprocess helpers for `anvil-runtime` and `anvil-agentd` (`wi-94`).
//!
//! Centralizes:
//! - [`HeadTailBuffer`] bounded head+tail byte accumulation (preserving startup headers and final
//!   trailing errors without unbounded memory growth).
//! - [`AbortOnDrop`] RAII task handle guard so spawned pipe readers/writers never leak on timeout,
//!   early return, or future cancellation.
//! - [`read_line_bounded`] cancellation-safe bounded line reading with overflow draining.
//! - [`format_exit_status`] / [`exit_signal_info`] explicit Unix signal naming (`SIGKILL`,
//!   `SIGTERM`, `SIGSEGV`, etc.).
//! - [`run_bounded_command_capture`] canonical subprocess execution with Unix process-group
//!   isolation, confirmed descendant reaping on timeout/cancellation/pipe-holder, concurrent
//!   bounded stdout/stderr draining, and bounded concurrent stdin writing.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// Default grace budget to wait for process-group + escaped Linux descendant reaping.
pub const DEFAULT_REAP_TIMEOUT: Duration = Duration::from_secs(3);

/// Default grace budget to drain stdout/stderr pipes after the direct child exits.
pub const DEFAULT_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Bounded head + tail byte accumulator so noisy streams preserve both startup context and final
/// trailing errors without unbounded memory growth.
#[derive(Debug, Clone)]
pub struct HeadTailBuffer {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: bool,
    total_bytes: usize,
}

impl HeadTailBuffer {
    pub fn new(head_cap: usize, tail_cap: usize) -> Self {
        Self {
            head_cap,
            tail_cap,
            head: Vec::new(),
            tail: VecDeque::new(),
            omitted: false,
            total_bytes: 0,
        }
    }

    /// Construct a balanced head+tail buffer whose retained bytes never exceed `max_bytes`.
    pub fn with_total_cap(max_bytes: usize) -> Self {
        let head_cap = max_bytes / 2;
        let tail_cap = max_bytes.saturating_sub(head_cap);
        Self::new(head_cap, tail_cap)
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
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

    pub fn is_truncated(&self) -> bool {
        self.omitted
    }

    pub fn is_empty(&self) -> bool {
        self.head.is_empty() && self.tail.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn render_lossy(&self, omission_marker: &str) -> String {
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

/// RAII guard that ALWAYS aborts a spawned [`tokio::task::JoinHandle`] when dropped, preventing
/// detached reader/writer tasks on early returns, timeouts, or future cancellations.
pub struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> AbortOnDrop<T> {
    pub fn new(handle: tokio::task::JoinHandle<T>) -> Self {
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

/// Extract `(signal_number, optional_signal_name)` when `status` terminated due to a Unix signal.
pub fn exit_signal_info(status: ExitStatus) -> Option<(i32, Option<&'static str>)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|sig| (sig, unix_signal_name(sig)))
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

/// Map standard Unix signal numbers to human-readable POSIX names.
pub fn unix_signal_name(sig: i32) -> Option<&'static str> {
    match sig {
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
    }
}

/// Format an [`ExitStatus`] with explicit Unix signal names when killed by signal.
pub fn format_exit_status(status: ExitStatus) -> String {
    if let Some((sig, name)) = exit_signal_info(status) {
        return match name {
            Some(n) => format!("signal: {sig} ({n})"),
            None => format!("signal: {sig}"),
        };
    }
    if let Some(code) = status.code() {
        return format!("exit code: {code}");
    }
    status.to_string()
}

/// Combine non-empty diagnostic fragments (stderr, stdout, error messages) so quota/auth
/// classification runs over full bounded diagnostics before any display truncation.
pub fn combine_diagnostic_signal_text(parts: &[&str]) -> String {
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
/// Returns `Ok(total_bytes_consumed)` where `0` signals EOF. Uses `fill_buf()` + `consume()`
/// directly so it is cancellation-safe inside `tokio::select!`.
pub async fn read_line_bounded<R>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<usize>
where
    R: AsyncBufRead + Unpin,
{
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

/// Structured result of [`run_bounded_command_capture`].
#[derive(Debug, Clone)]
pub struct BoundedCommandOutput {
    pub success: bool,
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub signal_name: Option<&'static str>,
    pub exit_status_detail: String,
    pub stdout: String,
    pub stdout_truncated: bool,
    pub stderr: String,
    pub stderr_truncated: bool,
    pub stdin_write_error: Option<String>,
    pub reap_error: Option<String>,
}

impl BoundedCommandOutput {
    /// Format combined stdout + stderr diagnostics cleanly for error/timeout reporting.
    pub fn combined_diagnostics(&self) -> String {
        combine_diagnostic_signal_text(&[&self.stdout, &self.stderr])
    }
}

fn spawn_head_tail_reader<R>(
    mut reader: R,
    shared: Arc<StdMutex<HeadTailBuffer>>,
) -> AbortOnDrop<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    AbortOnDrop::new(tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    shared
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_bytes(&buf[..n]);
                }
                Err(_) => break,
            }
        }
    }))
}

/// Execute `cmd` inside an isolated Unix process group with confirmed descendant reaping on
/// timeout/error/cancellation/pipe-holding grandchildren, concurrent bounded head+tail stdout &
/// stderr draining, and optional concurrent bounded stdin delivery.
pub async fn run_bounded_command_capture(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
    max_stream_bytes: usize,
    stdin_payload: Option<Vec<u8>>,
) -> std::result::Result<BoundedCommandOutput, String> {
    anvil_cli_runtime::configure_process_group(cmd);
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run {label}: {e}"))?;
    let child_pid = child.id();
    let mut pg_guard = Some(anvil_cli_runtime::ProcessGroupKillGuard::new(child_pid));

    let stdout_buf = Arc::new(StdMutex::new(HeadTailBuffer::with_total_cap(
        max_stream_bytes,
    )));
    let stderr_buf = Arc::new(StdMutex::new(HeadTailBuffer::with_total_cap(
        max_stream_bytes,
    )));

    let mut stdout_task = child
        .stdout
        .take()
        .map(|out| spawn_head_tail_reader(out, Arc::clone(&stdout_buf)));
    let mut stderr_task = child
        .stderr
        .take()
        .map(|err| spawn_head_tail_reader(err, Arc::clone(&stderr_buf)));

    let stdin_err_slot: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(None));
    let mut stdin_task = match (child.stdin.take(), stdin_payload) {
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

    let wait_outcome = tokio::time::timeout(timeout, child.wait()).await;
    let mut timed_out = false;
    let mut reap_error: Option<String> = None;
    let mut exit_status: Option<ExitStatus> = None;

    match wait_outcome {
        Ok(Ok(status)) => {
            // Snapshot any escaped descendants before deciding whether pipes drained cleanly.
            if let Some(ref mut g) = pg_guard {
                g.capture_descendants();
            }
            exit_status = Some(status);
        }
        Ok(Err(e)) => {
            if let Some(ref mut g) = pg_guard {
                g.capture_descendants();
            }
            let reap_res = anvil_cli_runtime::kill_and_confirm_process_group(
                &mut child,
                child_pid,
                DEFAULT_REAP_TIMEOUT,
            )
            .await;
            let confirmed = match pg_guard.take() {
                Some(mut g) => {
                    if reap_res.is_err() {
                        g.kill_now();
                    }
                    g.confirm_gone(Duration::from_millis(500)).await
                }
                None => true,
            };
            drop(stdin_task.take());
            drop(stdout_task.take());
            drop(stderr_task.take());
            let mut msg = format!("wait failed for {label}: {e}");
            if let Err(re) = reap_res {
                msg.push_str(&format!(" (cleanup failed: {re})"));
            } else if !confirmed {
                msg.push_str(" (cleanup warning: descendant process group still alive)");
            }
            return Err(msg);
        }
        Err(_) => {
            timed_out = true;
            if let Some(ref mut g) = pg_guard {
                g.capture_descendants();
            }
            // Stop writing stdin immediately so a wedged child doesn't keep our writer alive.
            drop(stdin_task.take());
            let reap_res = anvil_cli_runtime::kill_and_confirm_process_group(
                &mut child,
                child_pid,
                DEFAULT_REAP_TIMEOUT,
            )
            .await;
            let confirmed = match pg_guard.take() {
                Some(mut g) => {
                    if reap_res.is_err() {
                        g.kill_now();
                    }
                    g.confirm_gone(Duration::from_millis(500)).await
                }
                None => true,
            };
            if let Err(re) = reap_res {
                reap_error = Some(re);
            } else if !confirmed {
                reap_error = Some(format!(
                    "process group {:?} still had live descendants after cleanup",
                    child_pid
                ));
            }
        }
    }

    if let Some(mut task) = stdin_task.take() {
        let _ = tokio::time::timeout(Duration::from_millis(100), &mut *task).await;
        drop(task);
    }

    let drain_budget = if timed_out {
        Duration::from_millis(250)
    } else {
        DEFAULT_PIPE_DRAIN_TIMEOUT
    };
    let drain_deadline = tokio::time::Instant::now() + drain_budget;
    let mut drain_hung = false;
    if let Some(mut task) = stdout_task.take() {
        if tokio::time::timeout_at(drain_deadline, &mut *task)
            .await
            .is_err()
        {
            drain_hung = true;
        }
        drop(task);
    }
    if let Some(mut task) = stderr_task.take() {
        if tokio::time::timeout_at(drain_deadline, &mut *task)
            .await
            .is_err()
        {
            drain_hung = true;
        }
        drop(task);
    }

    if !timed_out
        && let Some(mut g) = pg_guard.take()
    {
        if drain_hung {
            // A surviving child/grandchild kept stdout or stderr open after the root exited;
            // kill and confirm the entire process group + pre-captured descendants.
            g.kill_now();
            if !g.confirm_gone(DEFAULT_REAP_TIMEOUT).await {
                reap_error = Some(format!(
                    "surviving pipe-holding process group {:?} did not exit within {}ms",
                    child_pid,
                    DEFAULT_REAP_TIMEOUT.as_millis()
                ));
            }
        } else {
            g.disarm();
        }
    }

    let (stdout, stdout_truncated) = {
        let guard = stdout_buf.lock().unwrap_or_else(|p| p.into_inner());
        (
            guard.render_lossy("\n…[stdout truncated]…\n"),
            guard.is_truncated(),
        )
    };
    let (stderr, stderr_truncated) = {
        let guard = stderr_buf.lock().unwrap_or_else(|p| p.into_inner());
        (
            guard.render_lossy("\n…[stderr truncated]…\n"),
            guard.is_truncated(),
        )
    };
    let stdin_write_error = stdin_err_slot
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    let (success, exit_code, signal, signal_name, exit_status_detail) = if timed_out {
        (
            false,
            None,
            None,
            None,
            format!("timed out after {}s", timeout.as_secs()),
        )
    } else if let Some(st) = exit_status {
        let sig_info = exit_signal_info(st);
        (
            st.success(),
            st.code(),
            sig_info.map(|(s, _)| s),
            sig_info.and_then(|(_, n)| n),
            format_exit_status(st),
        )
    } else {
        (false, None, None, None, "unknown exit status".to_string())
    };

    Ok(BoundedCommandOutput {
        success,
        timed_out,
        exit_code,
        signal,
        signal_name,
        exit_status_detail,
        stdout,
        stdout_truncated,
        stderr,
        stderr_truncated,
        stdin_write_error,
        reap_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_tail_buffer_preserves_head_and_tail_under_cap() {
        let mut buf = HeadTailBuffer::new(10, 10);
        buf.push_bytes(b"HEADER_012");
        buf.push_bytes(b"middle_noise_that_should_be_dropped_completely");
        buf.push_bytes(b"TAIL_ERROR");
        assert!(buf.is_truncated());
        let rendered = buf.render_lossy("|OMITTED|");
        assert_eq!(rendered, "HEADER_012|OMITTED|TAIL_ERROR");
    }

    #[tokio::test]
    async fn read_line_bounded_caps_oversized_line_and_preserves_following_lines() {
        let data = format!("{}END\nsecond-line\n", "A".repeat(128));
        let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(data.into_bytes()));
        let mut buf = Vec::new();
        let n1 = read_line_bounded(&mut reader, &mut buf, 16).await.unwrap();
        assert_eq!(n1, 128 + 4);
        assert_eq!(buf.len(), 16);
        assert_eq!(&buf, b"AAAAAAAAAAAAAAAA");

        buf.clear();
        let n2 = read_line_bounded(&mut reader, &mut buf, 64).await.unwrap();
        assert_eq!(n2, "second-line\n".len());
        assert_eq!(String::from_utf8_lossy(&buf), "second-line\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_command_formats_unix_signal_termination() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo diag-err >&2; kill -KILL $$"]);
        let out = run_bounded_command_capture(&mut cmd, "sigkill-test", Duration::from_secs(5), 4096, None)
            .await
            .expect("command capture");
        assert!(!out.success);
        assert!(!out.timed_out);
        assert_eq!(out.exit_code, None);
        assert_eq!(out.signal, Some(9));
        assert_eq!(out.signal_name, Some("SIGKILL"));
        assert!(
            out.exit_status_detail.contains("SIGKILL"),
            "expected SIGKILL in detail, got {}",
            out.exit_status_detail
        );
        assert!(out.stderr.contains("diag-err"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_command_drains_large_stdout_and_stderr_concurrently_without_deadlock() {
        // Emit >256 KiB to BOTH stdout and stderr simultaneously (well above 64 KiB OS pipe buffer).
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            "import sys\n\
             sys.stdout.write('STDOUT_HEAD\\n' + ('x' * 200000) + '\\nSTDOUT_TAIL\\n')\n\
             sys.stderr.write('STDERR_HEAD\\n' + ('y' * 200000) + '\\nSTDERR_TAIL\\n')\n\
             sys.stdout.flush(); sys.stderr.flush()\n",
        ]);
        let out = run_bounded_command_capture(&mut cmd, "pipe-pressure", Duration::from_secs(10), 4096, None)
            .await
            .expect("pipe pressure capture");
        assert!(out.success);
        assert!(out.stdout_truncated);
        assert!(out.stderr_truncated);
        assert!(out.stdout.contains("STDOUT_HEAD"));
        assert!(out.stdout.contains("STDOUT_TAIL"));
        assert!(out.stderr.contains("STDERR_HEAD"));
        assert!(out.stderr.contains("STDERR_TAIL"));
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn bounded_command_reaps_setsid_descendants_on_timeout_and_preserves_partial_stderr() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-procutil-setsid-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            &format!(
                "import os, subprocess, sys, time\n\
                 p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
                 open({:?}, 'w').write(str(p.pid))\n\
                 print('before-timeout-stderr', file=sys.stderr, flush=True)\n\
                 time.sleep(120)\n",
                pid_file.to_string_lossy()
            ),
        ]);

        let out = run_bounded_command_capture(
            &mut cmd,
            "setsid-timeout",
            Duration::from_millis(1200),
            4096,
            None,
        )
        .await
        .expect("timeout capture");
        assert!(!out.success);
        assert!(out.timed_out);
        assert!(out.reap_error.is_none(), "reap error: {:?}", out.reap_error);
        assert!(
            out.stderr.contains("before-timeout-stderr"),
            "partial stderr should be preserved on timeout: {:?}",
            out.stderr
        );

        let gpid: u32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file written")
            .trim()
            .parse()
            .expect("parse grandchild pid");
        let _ = std::fs::remove_file(&pid_file);
        assert!(
            !anvil_cli_runtime::is_process_group_alive(gpid),
            "setsid grandchild {gpid} must be reaped on timeout"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn bounded_command_reaps_pipe_holding_grandchild_and_preserves_output() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-procutil-pipeholder-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            &format!(
                "import subprocess, sys\n\
                 p = subprocess.Popen(['sleep', '120'])\n\
                 open({:?}, 'w').write(str(p.pid))\n\
                 print('root-emitted-output', flush=True)\n",
                pid_file.to_string_lossy()
            ),
        ]);
        let out = run_bounded_command_capture(
            &mut cmd,
            "pipe-holder",
            Duration::from_secs(5),
            4096,
            None,
        )
        .await
        .expect("pipe holder capture");
        assert!(out.success);
        assert!(
            out.stdout.contains("root-emitted-output"),
            "captured stdout must be preserved even when pipe-holding descendant times out drain: {:?}",
            out.stdout
        );
        let gpid: u32 = std::fs::read_to_string(&pid_file)
            .expect("grandchild pid file")
            .trim()
            .parse()
            .expect("parse grandchild pid");
        let _ = std::fs::remove_file(&pid_file);
        assert!(
            !anvil_cli_runtime::is_process_group_alive(gpid),
            "pipe-holding grandchild {gpid} must be reaped when drain times out"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn bounded_command_future_drop_reaps_process_group_and_setsid_descendants() {
        let pid_file = std::env::temp_dir().join(format!(
            "anvil-procutil-drop-{}.pid",
            uuid::Uuid::new_v4().simple()
        ));
        let pid_file_c = pid_file.clone();
        let handle = tokio::spawn(async move {
            let mut cmd = Command::new("python3");
            cmd.args([
                "-c",
                &format!(
                    "import subprocess, time\n\
                     p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
                     open({:?}, 'w').write(str(p.pid))\n\
                     time.sleep(120)\n",
                    pid_file_c.to_string_lossy()
                ),
            ]);
            let _ = run_bounded_command_capture(
                &mut cmd,
                "drop-cancel",
                Duration::from_secs(30),
                4096,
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
        assert!(
            anvil_cli_runtime::is_process_group_alive(gpid),
            "grandchild {gpid} should be alive before future drop"
        );

        handle.abort();
        let _ = handle.await;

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
            "aborting/dropping run_bounded_command_capture future must reap setsid grandchild {gpid}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_command_handles_large_concurrent_stdin_and_wedged_stdin_timeout() {
        // 1. >128 KiB stdin + >128 KiB stdout/stderr must complete without AB-BA pipe deadlock.
        let payload = vec![b'z'; 160 * 1024];
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            "import sys\n\
             sys.stderr.write('E' * 150000)\n\
             sys.stderr.flush()\n\
             data = sys.stdin.read()\n\
             sys.stdout.write(f'READ={len(data)}')\n",
        ]);
        let out = run_bounded_command_capture(
            &mut cmd,
            "large-stdin-concurrent",
            Duration::from_secs(10),
            4096,
            Some(payload),
        )
        .await
        .expect("concurrent large stdin/stderr");
        assert!(out.success, "expected success, got: {out:?}");
        assert_eq!(out.stdout.trim(), format!("READ={}", 160 * 1024));
        assert!(out.stderr_truncated);

        // 2. Child that ignores stdin while blocking must time out cleanly and not deadlock.
        let big_payload = vec![b'q'; 256 * 1024];
        let mut wedged = Command::new("sh");
        wedged.args(["-c", "sleep 30"]);
        let out2 = run_bounded_command_capture(
            &mut wedged,
            "wedged-stdin",
            Duration::from_millis(400),
            4096,
            Some(big_payload),
        )
        .await
        .expect("wedged stdin timeout");
        assert!(!out2.success);
        assert!(out2.timed_out);
        assert!(out2.reap_error.is_none());
    }
}
