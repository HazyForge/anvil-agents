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

        kill_process_group(child_pid);
        let _ = child.wait().await;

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
