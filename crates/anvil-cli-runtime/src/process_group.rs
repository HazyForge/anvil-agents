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

/// Walk Linux `/proc/<pid>/stat` to collect all strict descendant `(pid, starttime)` pairs and
/// distinct PGIDs of `root_pid`, even when a harness child (e.g. `codex` shell tool) calls
/// `setsid()` / `setpgid()`.
#[cfg(target_os = "linux")]
fn collect_linux_descendants_with_starttime(root_pid: i32) -> (Vec<(i32, u64)>, Vec<i32>) {
    use std::collections::{HashMap, HashSet, VecDeque};

    let Ok(entries) = std::fs::read_dir("/proc") else {
        return (Vec::new(), Vec::new());
    };

    let mut children_by_ppid: HashMap<i32, Vec<(i32, i32, u64)>> = HashMap::new();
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
        // Fields after `) `: state (0), ppid (1), pgrp (2), ..., starttime (19 = field 22 overall).
        let mut fields = stat[rparen + 1..].split_whitespace();
        let _state = fields.next();
        let Some(ppid) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Some(pgrp) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Some(starttime) = fields.nth(16).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        children_by_ppid
            .entry(ppid)
            .or_default()
            .push((proc_pid, pgrp, starttime));
    }

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_pid);
    queue.push_back(root_pid);

    let mut desc_pids = Vec::new();
    let mut desc_pgids = HashSet::new();
    while let Some(parent) = queue.pop_front() {
        if let Some(kids) = children_by_ppid.get(&parent) {
            for &(kid_pid, kid_pgid, kid_starttime) in kids {
                if visited.insert(kid_pid) {
                    desc_pids.push((kid_pid, kid_starttime));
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

/// Walk Linux `/proc/<pid>/stat` to collect all strict descendant PIDs and distinct PGIDs of
/// `root_pid`, even when a harness child (e.g. `codex` shell tool) calls `setsid()` / `setpgid()`.
#[cfg(target_os = "linux")]
fn collect_linux_descendants(root_pid: i32) -> (Vec<i32>, Vec<i32>) {
    let (pids_with_st, pgids) = collect_linux_descendants_with_starttime(root_pid);
    (
        pids_with_st.into_iter().map(|(pid, _)| pid).collect(),
        pgids,
    )
}

#[cfg(target_os = "linux")]
fn read_linux_pid_state_and_starttime(pid: i32) -> Option<(char, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let mut fields = stat[rparen + 1..].split_whitespace();
    let state = fields.next()?.chars().next()?;
    let _ppid = fields.next()?;
    let _pgrp = fields.next()?;
    let starttime = fields.nth(16)?.parse::<u64>().ok()?;
    Some((state, starttime))
}

#[cfg(target_os = "linux")]
fn is_linux_pid_non_zombie_matching(pid: i32, expected_starttime: u64) -> bool {
    matches!(
        read_linux_pid_state_and_starttime(pid),
        Some((state, st)) if st == expected_starttime && !matches!(state, 'Z' | 'X')
    )
}

/// Re-signal still-alive PIDs from a pre-captured Linux `(pid, starttime)` descendant snapshot
/// (plus any newly spawned sub-descendants and their process groups), pruning dead/reaped entries
/// so PID reuse can never signal an unrelated process.
#[cfg(target_os = "linux")]
fn kill_linux_descendants_list(descendants: &mut Vec<(i32, u64)>) {
    descendants.retain(|&(pid, st)| is_linux_pid_non_zombie_matching(pid, st));
    if descendants.is_empty() {
        return;
    }

    let my_pid = std::process::id() as i32;
    // SAFETY: `getpgrp` takes no arguments and has no memory-safety preconditions.
    let my_pgid = unsafe { libc::getpgrp() };

    let snapshot = descendants.clone();
    for (desc_pid, _) in snapshot {
        let (sub_pids, sub_pgids) = collect_linux_descendants_with_starttime(desc_pid);
        for &(sub_pid, sub_st) in &sub_pids {
            if !descendants.contains(&(sub_pid, sub_st)) {
                descendants.push((sub_pid, sub_st));
            }
        }
        for pgid in sub_pgids {
            if pgid > 1 && pgid != my_pgid {
                // SAFETY: Sending SIGKILL strictly to discovered sub-descendant process groups
                // distinct from our own process group.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
        for (sub_pid, _) in sub_pids {
            if sub_pid > 1 && sub_pid != my_pid {
                // SAFETY: Sending SIGKILL strictly to discovered sub-descendant PIDs distinct
                // from our own PID.
                unsafe {
                    libc::kill(sub_pid, libc::SIGKILL);
                }
            }
        }
        // SAFETY: `getpgid` only inspects the process group ID of a live descendant PID.
        let desc_pgid = unsafe { libc::getpgid(desc_pid) };
        if desc_pgid > 1 && desc_pgid != my_pgid {
            // SAFETY: Sending SIGKILL strictly to the live descendant's process group distinct
            // from our own process group.
            unsafe {
                libc::kill(-desc_pgid, libc::SIGKILL);
            }
        }
        if desc_pid > 1 && desc_pid != my_pid {
            // SAFETY: Sending SIGKILL strictly to the verified live descendant PID distinct from
            // our own PID.
            unsafe {
                libc::kill(desc_pid, libc::SIGKILL);
            }
        }
    }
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
    // Save `(pid, starttime)` descendants before signalling. A setsid child can be reparented as
    // soon as the root exits and disappear from a later `/proc` traversal from `root_pid`.
    #[cfg(target_os = "linux")]
    let mut descendants = effective_pgid
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 1)
        .map(|pid| collect_linux_descendants_with_starttime(pid).0)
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
    // On retries after `root_pid` has been reaped, re-signal still-alive PIDs from the
    // pre-captured `descendants` snapshot in addition to `kill_process_group(pid)` so surviving
    // `setsid()` grandchildren are reliably terminated.
    if let Some(pid) = effective_pgid {
        loop {
            #[cfg(target_os = "linux")]
            descendants.retain(|&(d_pid, d_st)| is_linux_pid_non_zombie_matching(d_pid, d_st));
            #[cfg(target_os = "linux")]
            let any_desc_alive = !descendants.is_empty();
            #[cfg(not(target_os = "linux"))]
            let any_desc_alive = false;

            if !any_desc_alive && !is_process_group_alive(pid) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "worker process group {pid} still has live process(es) after {}ms",
                    timeout.as_millis()
                ));
            }
            #[cfg(target_os = "linux")]
            kill_linux_descendants_list(&mut descendants);
            kill_process_group(pid);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
    Ok(())
}

/// RAII guard that kills the child's entire process group (and any pre-captured escaped Linux
/// descendants) on drop unless explicitly [`disarm`]ed.
pub struct ProcessGroupKillGuard {
    pid: Option<u32>,
    #[cfg(target_os = "linux")]
    descendants: Vec<(i32, u64)>,
}

impl ProcessGroupKillGuard {
    pub fn new(pid: Option<u32>) -> Self {
        Self {
            pid,
            #[cfg(target_os = "linux")]
            descendants: Vec::new(),
        }
    }

    /// Snapshot any currently-attached Linux descendants of `self.pid` while the root child is
    /// still alive, so `setsid()` grandchildren remain tracked even if the root exits soon after.
    pub fn capture_descendants(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(root_pid) = self
            .pid
            .and_then(|pid| i32::try_from(pid).ok())
            .filter(|pid| *pid > 1)
        {
            let (found, _) = collect_linux_descendants_with_starttime(root_pid);
            for item in found {
                if !self.descendants.contains(&item) {
                    self.descendants.push(item);
                }
            }
        }
    }

    /// Immediately signal the process group and any captured escaped descendants while keeping
    /// the guard armed for drop/cancellation safety.
    pub fn kill_now(&mut self) {
        self.capture_descendants();
        #[cfg(target_os = "linux")]
        kill_linux_descendants_list(&mut self.descendants);
        if let Some(pid) = self.pid {
            kill_process_group(pid);
        }
    }

    /// Wait up to `timeout` for the process group and any captured escaped descendants to stop
    /// running, re-signalling survivors on retries. Disarms the guard once termination is
    /// confirmed and returns `true`; returns `false` if processes remain alive at `timeout`.
    pub async fn confirm_gone(mut self, timeout: std::time::Duration) -> bool {
        let Some(pid) = self.pid else {
            return true;
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            #[cfg(target_os = "linux")]
            self.descendants
                .retain(|&(d_pid, d_st)| is_linux_pid_non_zombie_matching(d_pid, d_st));
            #[cfg(target_os = "linux")]
            let any_desc_alive = !self.descendants.is_empty();
            #[cfg(not(target_os = "linux"))]
            let any_desc_alive = false;

            if !any_desc_alive && !is_process_group_alive(pid) {
                self.disarm();
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            #[cfg(target_os = "linux")]
            kill_linux_descendants_list(&mut self.descendants);
            kill_process_group(pid);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    pub fn disarm(&mut self) {
        self.pid = None;
        #[cfg(target_os = "linux")]
        self.descendants.clear();
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        kill_linux_descendants_list(&mut self.descendants);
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

    #[tokio::test]
    async fn kill_linux_descendants_list_kills_setsid_grandchild_after_root_reaped() {
        let self_info = read_linux_pid_state_and_starttime(std::process::id() as i32)
            .expect("must read own /proc/self/stat starttime");
        assert!(self_info.1 > 0, "starttime must be positive");

        let mut cmd = Command::new("python3");
        cmd.arg("-c").arg(
            "import subprocess, sys\n\
             p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
             print(p.pid, flush=True)\n\
             sys.stdin.read()\n",
        );
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        configure_process_group(&mut cmd);

        let mut child = cmd.spawn().expect("spawn python3");
        let child_pid = child.id().expect("child pid");
        let stdin = child.stdin.take().expect("child stdin");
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

        // Pre-capture descendants while root child is still alive.
        let mut pre_captured = collect_linux_descendants_with_starttime(child_pid as i32).0;
        assert!(
            pre_captured.iter().any(|&(pid, _)| pid == grandchild_pid),
            "pre-captured descendants must contain setsid grandchild {grandchild_pid}: {pre_captured:?}"
        );

        // Close stdin so root child exits naturally and gets reaped, reparenting the setsid
        // grandchild to PID 1 before retry signalling occurs.
        drop(stdin);
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("root exit timeout")
            .expect("root wait");
        assert!(status.success());

        // Root is gone, so `/proc` walk from `child_pid` finds nothing, and `kill_process_group`
        // alone cannot reach the reparented `setsid()` grandchild.
        assert!(collect_linux_descendants(child_pid as i32).0.is_empty());
        kill_process_group(child_pid);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            is_linux_pid_non_zombie(grandchild_pid),
            "setsid grandchild should still be alive when root was already reaped"
        );

        // Retry path re-signals the pre-captured descendants list and kills the surviving setsid grandchild.
        kill_linux_descendants_list(&mut pre_captured);

        let mut dead = false;
        for _ in 0..40 {
            if !is_linux_pid_non_zombie(grandchild_pid) {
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
            "kill_linux_descendants_list must kill reparented setsid grandchild {grandchild_pid}"
        );
    }

    #[tokio::test]
    async fn process_group_kill_guard_captures_and_confirms_setsid_descendants_gone() {
        let mut cmd = Command::new("python3");
        cmd.arg("-c").arg(
            "import subprocess, sys\n\
             p = subprocess.Popen(['sleep', '120'], start_new_session=True)\n\
             print(p.pid, flush=True)\n\
             sys.stdin.read()\n",
        );
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        configure_process_group(&mut cmd);

        let mut child = cmd.spawn().expect("spawn python3");
        let child_pid = child.id().expect("child pid");
        let mut pg_guard = ProcessGroupKillGuard::new(Some(child_pid));
        let stdin = child.stdin.take().expect("child stdin");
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

        pg_guard.capture_descendants();
        drop(stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("root exit timeout")
            .expect("root wait");

        pg_guard.kill_now();
        let gone = pg_guard.confirm_gone(Duration::from_secs(3)).await;
        if !gone {
            unsafe {
                libc::kill(grandchild_pid, libc::SIGKILL);
            }
        }
        assert!(gone, "ProcessGroupKillGuard::confirm_gone must wait until setsid grandchild exits");
        assert!(!is_linux_pid_non_zombie(grandchild_pid));
    }
}
