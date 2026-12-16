//! Unix process-group isolation (`process_group(0)`) and RAII `killpg(SIGKILL)` guard so timed-out
//! or aborted CLI subprocesses never leave orphaned MCP servers, dev servers, or grandchild trees.

use tokio::process::Command;

/// Configure `cmd` to run in its own process group (`process_group(0)` on Unix) and terminate on drop.
pub fn configure_process_group(cmd: &mut Command) -> &mut Command {
    cmd.kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

/// Terminate an entire process group rooted at `pid` (`kill(-pid, SIGKILL)` on Unix).
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = i32::try_from(pid)
            && pgid > 1
        {
            // SAFETY: `libc::kill` with a negative pgid sends SIGKILL strictly to the child process
            // group created via `process_group(0)` above.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// RAII guard that kills the child's entire process group on drop unless explicitly [`disarm`]ed.
pub struct ProcessGroupKillGuard {
    pid: Option<u32>,
}

impl ProcessGroupKillGuard {
    pub fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    pub fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_process_group(pid);
        }
    }
}
