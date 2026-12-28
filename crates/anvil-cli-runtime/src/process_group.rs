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

/// Terminate an entire process group AND any escaped descendant trees rooted at `pid`
/// (`setsid()` / `setpgid()` tool grandchildren on Linux plus `kill(-pid, SIGKILL)` on Unix).
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        let Ok(root_pid) = i32::try_from(pid) else {
            return;
        };
        if root_pid <= 1 {
            return;
        }

        let my_pid = std::process::id() as i32;
        // SAFETY: `getpgrp` takes no arguments and has no memory-safety preconditions.
        let my_pgid = unsafe { libc::getpgrp() };

        #[cfg(target_os = "linux")]
        let (desc_pids, desc_pgids) = collect_linux_descendants(root_pid);

        // Kill descendant process groups and individual descendant PIDs first (before killing
        // `root_pid`, so children that called `setsid()` / `setpgid(0, 0)` cannot escape by
        // reparenting to PID 1 while their parent dies).
        #[cfg(target_os = "linux")]
        {
            for pgid in &desc_pgids {
                if *pgid > 1 && *pgid != my_pgid {
                    // SAFETY: Sending SIGKILL strictly to discovered descendant process groups
                    // distinct from our own process group.
                    unsafe {
                        libc::kill(-*pgid, libc::SIGKILL);
                    }
                }
            }
            for child_pid in &desc_pids {
                if *child_pid > 1 && *child_pid != my_pid {
                    // SAFETY: Sending SIGKILL strictly to discovered descendant PIDs distinct
                    // from our own PID.
                    unsafe {
                        libc::kill(*child_pid, libc::SIGKILL);
                    }
                }
            }
        }

        // Kill the root child's own process group and PID.
        if root_pid != my_pgid {
            // SAFETY: `libc::kill` with a negative pgid sends SIGKILL strictly to the child
            // process group created via `process_group(0)` above.
            unsafe {
                libc::kill(-root_pid, libc::SIGKILL);
            }
        }
        if root_pid != my_pid {
            // SAFETY: Sending SIGKILL strictly to the spawned child PID.
            unsafe {
                libc::kill(root_pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// Walk Linux `/proc/<pid>/stat` to collect all strict descendant PIDs and distinct PGIDs of
/// `root_pid`, even when a harness child (e.g. `codex` shell tool) calls `setsid()` / `setpgid()`.
#[cfg(target_os = "linux")]
fn collect_linux_descendants(root_pid: i32) -> (Vec<i32>, Vec<i32>) {
    use std::collections::{HashMap, HashSet, VecDeque};

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return (Vec::new(), Vec::new());
    };

    let mut children_by_ppid: HashMap<i32, Vec<(i32, i32)>> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(proc_pid) = name_str.parse::<i32>() else {
            continue;
        };
        if proc_pid <= 1 {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        // Fields after `) `: state (0), ppid (1), pgrp (2), session (3), ...
        let mut fields = stat[rparen + 1..].split_whitespace();
        let _state = fields.next();
        let Some(ppid) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Some(pgrp) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        children_by_ppid
            .entry(ppid)
            .or_default()
            .push((proc_pid, pgrp));
    }

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_pid);
    queue.push_back(root_pid);

    let mut desc_pids = Vec::new();
    let mut desc_pgids = HashSet::new();
    while let Some(parent) = queue.pop_front() {
        if let Some(kids) = children_by_ppid.get(&parent) {
            for &(kid_pid, kid_pgid) in kids {
                if visited.insert(kid_pid) {
                    desc_pids.push(kid_pid);
                    if kid_pgid > 1 {
                        desc_pgids.insert(kid_pgid);
                    }
                    queue.push_back(kid_pid);
                }
            }
        }
    }
    (desc_pids, desc_pgids.into_iter().collect())
}

/// Check whether any non-zombie process still belongs to `pid`'s process group or Linux descendant
/// tree (`wi-68` / H6).
pub fn is_process_group_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(root_pid) = i32::try_from(pid) else {
            return false;
        };
        if root_pid <= 1 {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            if is_linux_pid_non_zombie(root_pid) {
                return true;
            }
            if has_linux_non_zombie_in_pgrp_or_tree(root_pid) {
                return true;
            }
            return false;
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: signal 0 only probes process-group existence without delivering a signal.
            let pgrp_alive = unsafe { libc::kill(-root_pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            let pid_alive = unsafe { libc::kill(root_pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            pgrp_alive || pid_alive
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
fn is_linux_pid_non_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rparen) = stat.rfind(')') else {
        return false;
    };
    let state = stat[rparen + 1..].split_whitespace().next();
    !matches!(state, Some("Z") | Some("X") | None)
}

#[cfg(target_os = "linux")]
fn has_linux_non_zombie_in_pgrp_or_tree(root_pid: i32) -> bool {
    let (desc_pids, _) = collect_linux_descendants(root_pid);
    if desc_pids.into_iter().any(is_linux_pid_non_zombie) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(proc_pid) = name_str.parse::<i32>() else {
            continue;
        };
        if proc_pid <= 1 {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        let mut fields = stat[rparen + 1..].split_whitespace();
        let state = fields.next();
        let _ppid = fields.next();
        let Some(pgrp) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        if pgrp == root_pid && !matches!(state, Some("Z") | Some("X") | None) {
            return true;
        }
    }
    false
}

/// Kill a child process, its Unix process group, and any escaped Linux descendants, then wait
/// until BOTH the child is reaped AND no live non-zombie process remains in the process group.
/// Returns `Ok(())` only once termination is positively confirmed (`wi-68` / H6).
pub async fn kill_and_confirm_process_group(
    child: &mut tokio::process::Child,
    pgid: Option<u32>,
    timeout: std::time::Duration,
) -> Result<(), String> {
    let effective_pgid = pgid.or_else(|| child.id());
    // Save descendants before signalling. A setsid child can be reparented as soon as
    // the root exits and disappear from a later traversal of the original group.
    #[cfg(target_os = "linux")]
    let descendants = effective_pgid
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 1)
        .map(|pid| collect_linux_descendants(pid).0)
        .unwrap_or_default();
    if let Some(pid) = effective_pgid {
        kill_process_group(pid);
    }
    let deadline = tokio::time::Instant::now() + timeout;

    // 1. Ensure the direct child handle is killed and reaped.
    match child.try_wait() {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = child.start_kill();
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(rem, child.wait()).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    return Err(format!("failed waiting for worker child exit: {e}"));
                }
                Err(_) => {
                    return Err(format!(
                        "worker child process (pid={:?}) did not terminate within {}ms",
                        effective_pgid,
                        timeout.as_millis()
                    ));
                }
            }
        }
        Err(e) => {
            return Err(format!("failed polling worker child exit status: {e}"));
        }
    }

    // 2. Confirm no process-group members or escaped descendants remain alive.
    if let Some(pid) = effective_pgid {
        let still_alive = || {
            #[cfg(target_os = "linux")]
            if descendants.iter().copied().any(is_linux_pid_non_zombie) {
                return true;
            }
            is_process_group_alive(pid)
        };
        while still_alive() {
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "worker process group {pid} still has live process(es) after {}ms",
                    timeout.as_millis()
                ));
            }
            kill_process_group(pid);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
    Ok(())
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[tokio::test]
    async fn kill_process_group_reaps_setsid_escaped_grandchildren() {
        let mut cmd = Command::new("python3");
        cmd.arg("-c").arg(
            "import os, subprocess, time\n\
             p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
             print(p.pid, flush=True)\n\
             time.sleep(120)\n",
        );
        cmd.stdout(std::process::Stdio::piped());
        configure_process_group(&mut cmd);

        let mut child = cmd.spawn().expect("spawn python3");
        let child_pid = child.id().expect("child pid");
        let stdout = child.stdout.take().expect("child stdout");
        let mut lines = BufReader::new(stdout).lines();
        let grandchild_pid: i32 = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("grandchild pid timeout")
            .expect("read line")
            .expect("eof")
            .trim()
            .parse()
            .expect("parse grandchild pid");

        // Verify the grandchild is alive and actually in a distinct session/PGID.
        assert_eq!(unsafe { libc::kill(grandchild_pid, 0) }, 0);
        assert_ne!(unsafe { libc::getpgid(grandchild_pid) }, child_pid as i32);

        kill_and_confirm_process_group(&mut child, Some(child_pid), Duration::from_secs(5))
            .await
            .expect("reap the child and confirm its whole tree has stopped");
        assert!(!is_process_group_alive(child_pid));
        assert!(!is_linux_pid_non_zombie(grandchild_pid));

        let mut dead = false;
        for _ in 0..40 {
            let alive = unsafe { libc::kill(grandchild_pid, 0) } == 0;
            if !alive {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !dead {
            unsafe {
                libc::kill(grandchild_pid, libc::SIGKILL);
            }
        }
        assert!(
            dead,
            "setsid() grandchild pid {grandchild_pid} survived kill_process_group({child_pid})"
        );
    }
}
