//! Zero-LLM Continuous Worktree Hygiene Watcher & Lossless Auto-Cleaner.
//!
//! Mirrors System Ops' deterministic Telemetry Threshold Watcher:
//! - Periodically scans tracked projects whose git workspace is present locally (**0 LLM tokens**
//!   when every project is clean!).
//! - Automatically runs `git worktree prune` on dead/missing `prunable` worktree registrations.
//! - Automatically removes unleased linked worktrees that are **100% clean** (fresh
//!   `git status --porcelain` empty within timeout) AND **100% merged** (`git merge-base
//!   --is-ancestor HEAD <main_branch>` verified) using non-force `git worktree remove` +
//!   `git branch -d` whenever a `direct-to-master` / `delivery_and_git` Law applies or the
//!   project exceeds its `desired_worktree_limit`.
//! - **NEVER** auto-removes dirty, unmerged (`ahead > 0`), locked, active-workspace, or
//!   lease-owned worktrees. Instead, when leftover unmerged/dirty/over-limit linked worktrees
//!   remain, docks a rate-limited structured `ProjectSignalPacket` (`worktree_hygiene_watch`)
//!   onto that project's PM Docking Pad so the Project Manager can consolidate or ask the
//!   operator cleanly.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anvil_projects::{
    ComposableContext, LeaseAccess, LeaseState, Project, ProjectId, ProjectRegistry,
    ProjectSignalPacket, ProjectSignalSourceKind, StackLease,
};
use anvil_tools::{ContextKind, ContextResponsibility, ContextScope};
use anvil_workers::{WorktreeInfo, inspect_local_worktrees, remove_local_git_worktree};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

/// Default interval between zero-LLM background worktree hygiene scans (30 minutes).
pub const DEFAULT_WORKTREE_HYGIENE_INTERVAL_SECS: u64 = 30 * 60;
/// Cooldown before re-signaling the same project's PM Docking Pad for an unchanged leftover set (12h).
pub const DEFAULT_WORKTREE_HYGIENE_COOLDOWN_SECS: u64 = 12 * 3600;

/// Summary of one linked worktree that still requires Project Manager / operator triage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleWorktreeCandidate {
    pub path: String,
    pub branch: Option<String>,
    pub is_detached: bool,
    pub is_locked: bool,
    pub ahead_of_target: usize,
    pub dirty_count: usize,
    pub reason: String,
}

/// Deterministic hygiene report for a single project workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorktreeHygieneReport {
    pub project_id: String,
    pub workspace_path: String,
    pub main_branch: Option<String>,
    pub desired_worktree_limit: usize,
    pub hygiene_law_active: bool,
    pub total_before: usize,
    pub total_after: usize,
    pub prunable_pruned: usize,
    pub merged_clean_removed: Vec<String>,
    pub branches_deleted: Vec<String>,
    pub leftover_for_triage: Vec<StaleWorktreeCandidate>,
    pub pm_signal_docked: bool,
}

/// Cooldown & fingerprint memory preventing duplicate PM wakeups for unchanged leftover worktrees.
#[derive(Debug, Default)]
pub struct WorktreeHygieneCooldownTracker {
    last_notified: HashMap<ProjectId, (Instant, String)>,
}

impl WorktreeHygieneCooldownTracker {
    pub fn should_notify(
        &self,
        project_id: &ProjectId,
        fingerprint: &str,
        now: Instant,
        cooldown: Duration,
    ) -> bool {
        match self.last_notified.get(project_id) {
            None => true,
            Some((ts, prev_fp)) => {
                prev_fp != fingerprint || now.saturating_duration_since(*ts) >= cooldown
            }
        }
    }

    pub fn record_notified(&mut self, project_id: ProjectId, fingerprint: String, now: Instant) {
        self.last_notified.insert(project_id, (now, fingerprint));
    }
}

/// Returns true when an enabled worktree-hygiene / `direct-to-master` Law applies to `project`.
pub fn project_has_worktree_hygiene_law(
    contexts: &[ComposableContext],
    project: &Project,
) -> bool {
    let pid = project.id.as_str();
    contexts.iter().any(|ctx| {
        if !ctx.enabled || ctx.kind != ContextKind::Law {
            return false;
        }
        if project
            .properties
            .disabled_contexts
            .iter()
            .any(|id| id == &ctx.id)
        {
            return false;
        }
        let explicitly_attached = project
            .properties
            .attached_contexts
            .iter()
            .any(|id| id == &ctx.id);
        let in_scope = explicitly_attached
            || match ctx.scope {
                ContextScope::Global => !ctx.excluded_projects.iter().any(|p| p == pid),
                ContextScope::Projects => ctx.bound_projects.iter().any(|p| p == pid),
                ContextScope::AttachedOnly => false,
            };
        if !in_scope {
            return false;
        }
        ctx.id == "direct-to-master"
            || ctx.responsibility == ContextResponsibility::DeliveryAndGit
            || ctx.directive.to_ascii_lowercase().contains("worktree")
    })
}

fn canonicalize_lossy(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn open_leased_paths(leases: &[StackLease], workspace_path: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for lease in leases {
        if !matches!(
            lease.state,
            LeaseState::Active | LeaseState::Negotiating | LeaseState::WaitingForUser
        ) {
            continue;
        }
        if let Some(ref wt) = lease.worktree_path {
            let trimmed = wt.trim();
            if !trimmed.is_empty() {
                set.insert(canonicalize_lossy(Path::new(trimmed)));
                set.insert(trimmed.to_string());
            }
        } else {
            let trimmed = workspace_path.trim();
            if !trimmed.is_empty() {
                set.insert(canonicalize_lossy(Path::new(trimmed)));
            }
        }
    }
    set
}

async fn run_git_checked(dir: &Path, args: &[&str], timeout_secs: u64) -> Option<String> {
    let res = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        Command::new("git").arg("-C").arg(dir).args(args).output(),
    )
    .await;
    match res {
        Ok(Ok(out)) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        _ => None,
    }
}

/// Fail-closed check: returns `true` ONLY when `wt_path` has zero uncommitted/untracked files AND
/// its `HEAD` commit is strictly an ancestor of `main_branch` in `main_path`.
async fn is_verified_clean_and_merged(
    main_path: &Path,
    main_branch: &str,
    wt: &WorktreeInfo,
) -> bool {
    if wt.is_main || wt.is_active_workspace || wt.is_locked || wt.is_prunable {
        return false;
    }
    if wt.dirty_count > 0 || wt.ahead_of_target > 0 {
        return false;
    }
    let wt_pb = PathBuf::from(&wt.path);
    if !wt_pb.is_dir() {
        return false;
    }
    // 1. Fresh porcelain status check (fail closed on timeout or any output).
    let Some(status) = run_git_checked(&wt_pb, &["status", "--porcelain"], 5).await else {
        return false;
    };
    if !status.trim().is_empty() {
        return false;
    }
    // 2. Resolve exact HEAD SHA of linked worktree and verify strict ancestry of main_branch.
    let Some(wt_sha) = run_git_checked(&wt_pb, &["rev-parse", "HEAD"], 5).await else {
        return false;
    };
    let wt_sha = wt_sha.trim();
    if wt_sha.is_empty() {
        return false;
    }
    run_git_checked(
        main_path,
        &["merge-base", "--is-ancestor", wt_sha, main_branch],
        5,
    )
    .await
    .is_some()
}

/// Compute a deterministic fingerprint of the leftover worktrees awaiting triage.
pub fn triage_fingerprint(items: &[StaleWorktreeCandidate]) -> String {
    let mut parts: Vec<String> = items
        .iter()
        .map(|it| {
            format!(
                "{}|{}|{}|{}",
                it.path,
                it.branch.as_deref().unwrap_or("detached"),
                it.ahead_of_target,
                it.dirty_count
            )
        })
        .collect();
    parts.sort();
    parts.join("\n")
}

/// Format a crisp PM Docking Pad signal summarizing auto-pruned entries and remaining unmerged or
/// dirty linked worktrees requiring PM triage / operator confirmation.
pub fn format_worktree_hygiene_signal_markdown(report: &ProjectWorktreeHygieneReport) -> String {
    let mut out = format!(
        "### Worktree Hygiene Watch (`{}`)\n\
         - **Workspace:** `{}` (main branch: `{}`)\n\
         - **Worktrees:** `{}` live (soft limit: `{}` | `direct-to-master` / hygiene Law active: `{}`)\n",
        report.project_id,
        report.workspace_path,
        report.main_branch.as_deref().unwrap_or("master"),
        report.total_after,
        report.desired_worktree_limit,
        report.hygiene_law_active
    );
    if report.prunable_pruned > 0 || !report.merged_clean_removed.is_empty() {
        out.push_str(&format!(
            "- **Already auto-cleaned safely (0 data loss):** {} dead prunable registration(s), {} clean merged worktree(s)\n",
            report.prunable_pruned,
            report.merged_clean_removed.len()
        ));
    }
    if !report.leftover_for_triage.is_empty() {
        out.push_str(&format!(
            "\n#### Remaining Unleased Linked Worktrees Needing Review ({})\n",
            report.leftover_for_triage.len()
        ));
        for item in &report.leftover_for_triage {
            let br = item.branch.as_deref().unwrap_or("detached HEAD");
            out.push_str(&format!(
                "- `{}` — branch=`{br}` | ahead=`{}` | dirty=`{}` ({})\n",
                item.path, item.ahead_of_target, item.dirty_count, item.reason
            ));
        }
        out.push_str(&format!(
            "\n**Requested PM action:** Respect `direct-to-master` and `pause-when-unsure` Laws. \
             Inspect whether these leftover (possibly pre-Anvil) linked worktrees contain work that \
             should be consolidated onto the main branch, or summarize them concisely and ask the \
             operator in Chat (`publish_update(kind=\"question\", requires_reply=true, topic_key=\"worktree_hygiene:{}\")`) before \
             force-removing any dirty or unmerged worktree via `coordinate_worktrees`. \
             If an open or recently-answered prompt for `worktree_hygiene:{}` already exists, DO NOT re-ask.\n",
            report.project_id, report.project_id
        ));
    }
    out
}

/// Audit one project's local git workspace, safely auto-prune dead & clean+merged unleased
/// worktrees, and return `(report, optional_pm_signal)` when leftover unmerged/dirty/over-limit
/// linked worktrees warrant PM triage.
pub async fn sweep_project_worktrees(
    registry: &ProjectRegistry,
    project: &Project,
    contexts: &[ComposableContext],
    cooldown_tracker: Option<&mut WorktreeHygieneCooldownTracker>,
    now: Instant,
    cooldown: Duration,
) -> Option<(ProjectWorktreeHygieneReport, Option<ProjectSignalPacket>)> {
    let binding = project.properties.git_repo.as_acquired()?;
    let ws_path = binding.path.trim();
    if ws_path.is_empty() || !Path::new(ws_path).is_dir() {
        return None;
    }

    let desired_limit = (project.properties.desired_worktree_limit as usize).max(1);
    let hygiene_law_active = project_has_worktree_hygiene_law(contexts, project);
    let leases = registry.list_leases(&project.id, 64).await.unwrap_or_default();
    let leased_paths = open_leased_paths(&leases, ws_path);
    let has_active_rw = leases.iter().any(|l| {
        l.access == LeaseAccess::ReadWrite
            && matches!(
                l.state,
                LeaseState::Active | LeaseState::Negotiating | LeaseState::WaitingForUser
            )
    });

    let mut worktrees = inspect_local_worktrees(ws_path, binding.default_branch.as_deref())
        .await
        .ok()?;
    if worktrees.is_empty() {
        return None;
    }

    let total_before = worktrees.len();
    let main_wt = worktrees.iter().find(|w| w.is_main).cloned();
    let main_path_str = main_wt
        .as_ref()
        .map(|w| w.path.clone())
        .unwrap_or_else(|| canonicalize_lossy(Path::new(ws_path)));
    let main_pb = PathBuf::from(&main_path_str);
    let main_branch = main_wt
        .as_ref()
        .and_then(|w| w.branch.clone())
        .or_else(|| binding.default_branch.clone());

    let mut report = ProjectWorktreeHygieneReport {
        project_id: project.id.to_string(),
        workspace_path: ws_path.to_string(),
        main_branch: main_branch.clone(),
        desired_worktree_limit: desired_limit,
        hygiene_law_active,
        total_before,
        total_after: total_before,
        ..Default::default()
    };

    // 1. Lossless prune of missing/dead prunable registrations (`git worktree prune`).
    let prunable_count = worktrees
        .iter()
        .filter(|w| !w.is_main && w.is_prunable)
        .count();
    if prunable_count > 0
        && run_git_checked(&main_pb, &["worktree", "prune"], 10)
            .await
            .is_some()
    {
        report.prunable_pruned = prunable_count;
        worktrees = inspect_local_worktrees(&main_path_str, main_branch.as_deref())
            .await
            .unwrap_or(worktrees);
    }

    // 2. Lossless auto-remove of 100%-clean, 100%-merged, unleased linked worktrees when
    //    `direct-to-master` / hygiene Law is active OR worktrees exceed `desired_worktree_limit`.
    let should_auto_clean = hygiene_law_active || worktrees.len() > desired_limit;
    if should_auto_clean && let Some(ref target_br) = main_branch {
        let candidates: Vec<WorktreeInfo> = worktrees
            .iter()
            .filter(|w| {
                !w.is_main
                    && !w.is_active_workspace
                    && !w.is_locked
                    && !w.is_prunable
                    && !leased_paths.contains(&w.path)
            })
            .cloned()
            .collect();
        for wt in candidates {
            if is_verified_clean_and_merged(&main_pb, target_br, &wt).await
                && let Ok(removed) =
                    remove_local_git_worktree(&main_path_str, &wt.path, false, true).await
            {
                report.merged_clean_removed.push(wt.path.clone());
                if removed.branch_deleted
                    && let Some(br) = removed.removed_branch
                {
                    report.branches_deleted.push(br);
                }
            }
        }
        if !report.merged_clean_removed.is_empty() {
            worktrees = inspect_local_worktrees(&main_path_str, main_branch.as_deref())
                .await
                .unwrap_or(worktrees);
        }
    }

    report.total_after = worktrees.len();

    // 3. Collect remaining unleased linked worktrees that still require human/PM triage.
    for wt in &worktrees {
        if wt.is_main || wt.is_active_workspace || leased_paths.contains(&wt.path) {
            continue;
        }
        let reason = if wt.is_locked {
            "locked worktree".to_string()
        } else if wt.ahead_of_target > 0 && wt.dirty_count > 0 {
            format!(
                "{} unmerged commit(s) + {} uncommitted/unverified change(s)",
                wt.ahead_of_target, wt.dirty_count
            )
        } else if wt.ahead_of_target > 0 {
            format!("{} unmerged commit(s) ahead of main", wt.ahead_of_target)
        } else if wt.dirty_count > 0 {
            format!("{} uncommitted or unverified change(s)", wt.dirty_count)
        } else {
            "idle linked worktree".to_string()
        };
        report.leftover_for_triage.push(StaleWorktreeCandidate {
            path: wt.path.clone(),
            branch: wt.branch.clone(),
            is_detached: wt.is_detached,
            is_locked: wt.is_locked,
            ahead_of_target: wt.ahead_of_target,
            dirty_count: wt.dirty_count,
            reason,
        });
    }

    let needs_triage = !report.leftover_for_triage.is_empty()
        && (report.total_after > desired_limit || hygiene_law_active)
        && !project.properties.builder_paused
        && !has_active_rw;

    let mut signal_out = None;
    if needs_triage {
        let fp = triage_fingerprint(&report.leftover_for_triage);
        let allowed = match cooldown_tracker {
            Some(ref tracker) => tracker.should_notify(&project.id, &fp, now, cooldown),
            None => true,
        };
        if allowed {
            if let Some(tracker) = cooldown_tracker {
                tracker.record_notified(project.id.clone(), fp, now);
            }
            let pkt_id = format!(
                "wt-hygiene-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            );
            let body = format_worktree_hygiene_signal_markdown(&report);
            let packet = ProjectSignalPacket::new(
                pkt_id,
                project.id.clone(),
                ProjectSignalSourceKind::Timer,
                "worktree_hygiene_watch".to_string(),
                format!(
                    "Worktree Hygiene ({} leftover linked)",
                    report.leftover_for_triage.len()
                ),
                format!(
                    "worktree_hygiene:{}:{}",
                    report.total_after, desired_limit
                ),
                body,
            );
            report.pm_signal_docked = true;
            signal_out = Some(packet);
        }
    }

    Some((report, signal_out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_projects::{
        HarnessKind, InMemoryKnowledgeBase, InMemoryProjectStore, NoopGitLogReader, WorkerId,
        WorkspaceBinding,
    };
    use anvil_tools::starter_context_templates;
    use std::sync::Arc;

    async fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .await
            .expect("git spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn worktree_hygiene_auto_prunes_dead_and_merged_clean_worktrees_but_preserves_dirty_unmerged_and_leased()
    {
        let root = std::env::temp_dir().join(format!(
            "anvil-wt-hygiene-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let main_dir = root.join("repo");
        tokio::fs::create_dir_all(&main_dir).await.unwrap();

        git(&main_dir, &["init", "-b", "master"]).await;
        git(&main_dir, &["config", "user.email", "test@anvil.local"]).await;
        git(&main_dir, &["config", "user.name", "Anvil Test"]).await;
        tokio::fs::write(main_dir.join("README.md"), "hello\n")
            .await
            .unwrap();
        git(&main_dir, &["add", "."]).await;
        git(&main_dir, &["commit", "-m", "initial"]).await;

        // 1. Clean & merged worktree (MUST be auto-removed along with its branch!).
        let wt_merged = root.join("wt-merged");
        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/already-merged",
                wt_merged.to_str().unwrap(),
            ],
        )
        .await;

        // 2. Dead prunable worktree (directory deleted; MUST be auto-pruned!).
        let wt_dead = root.join("wt-dead");
        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/dead-tmp",
                wt_dead.to_str().unwrap(),
            ],
        )
        .await;
        tokio::fs::remove_dir_all(&wt_dead).await.unwrap();

        // 3. Unmerged worktree (`ahead = 1`, MUST be preserved & flagged for PM triage!).
        let wt_unmerged = root.join("wt-unmerged");
        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/unmerged-work",
                wt_unmerged.to_str().unwrap(),
            ],
        )
        .await;
        tokio::fs::write(wt_unmerged.join("feature.txt"), "wip\n")
            .await
            .unwrap();
        git(&wt_unmerged, &["add", "."]).await;
        git(&wt_unmerged, &["commit", "-m", "unmerged feature"]).await;

        // 4. Dirty worktree (`ahead = 0, dirty = 1`, MUST be preserved & flagged!).
        let wt_dirty = root.join("wt-dirty");
        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/dirty-work",
                wt_dirty.to_str().unwrap(),
            ],
        )
        .await;
        tokio::fs::write(wt_dirty.join("untracked.tmp"), "unsaved\n")
            .await
            .unwrap();

        // 5. Clean & merged worktree HELD BY AN ACTIVE LEASE (MUST NEVER be touched!).
        let wt_leased = root.join("wt-leased");
        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/active-lease",
                wt_leased.to_str().unwrap(),
            ],
        )
        .await;

        let registry = ProjectRegistry::new(
            Arc::new(InMemoryProjectStore::new()),
            Arc::new(InMemoryKnowledgeBase::new()),
            Arc::new(NoopGitLogReader),
        );
        let pid = ProjectId::new("demo-hygiene");
        let mut proj = Project::new(pid.clone(), "Demo Hygiene");
        proj.properties.git_repo = anvil_projects::PropertyState::Acquired(WorkspaceBinding {
            worker_id: WorkerId::new("node-test-1"),
            path: main_dir.to_string_lossy().into_owned(),
            verified_git: true,
            default_branch: Some("master".to_string()),
            git_remote: None,
        });
        registry.register_project(proj.clone()).await.unwrap();

        // Attach a read-only active lease on `wt_leased` so it is protected, while keeping
        // `has_active_rw = false` so PM triage signal fires for the unmerged/dirty leftovers!
        let mut lease = StackLease::new(
            "lease-ro-1",
            pid.clone(),
            "thread-ro-1",
            WorkerId::new("node-test-1"),
            HarnessKind::Codex,
            1,
            Vec::new(),
        );
        lease.access = LeaseAccess::ReadOnly;
        lease.worktree_path = Some(canonicalize_lossy(&wt_leased));
        registry.upsert_lease(lease).await.unwrap();

        let contexts = starter_context_templates(); // includes enabled `direct-to-master` Law!
        let mut tracker = WorktreeHygieneCooldownTracker::default();
        let now = Instant::now();

        let (report, signal) = sweep_project_worktrees(
            &registry,
            &proj,
            &contexts,
            Some(&mut tracker),
            now,
            Duration::from_secs(3600),
        )
        .await
        .expect("sweep ran");

        assert!(report.hygiene_law_active);
        assert_eq!(report.prunable_pruned, 1, "dead worktree must be auto-pruned");
        assert_eq!(
            report.merged_clean_removed.len(),
            1,
            "clean merged unleased worktree must be auto-removed"
        );
        assert!(
            !wt_merged.exists(),
            "merged clean worktree dir must be removed from disk"
        );
        assert!(
            report.branches_deleted.iter().any(|b| b == "feat/already-merged"),
            "merged branch must be safely deleted with git branch -d"
        );
        // Unmerged, dirty, and leased worktrees MUST ALL remain untouched on disk!
        assert!(wt_unmerged.exists(), "unmerged worktree MUST stay intact");
        assert!(wt_dirty.exists(), "dirty worktree MUST stay intact");
        assert!(wt_leased.exists(), "leased worktree MUST stay intact");

        // Leftover triage should list ONLY unmerged + dirty (not the leased one!).
        assert_eq!(report.leftover_for_triage.len(), 2);
        assert!(report.pm_signal_docked);
        let sig = signal.expect("PM Docking Pad signal expected for unmerged/dirty leftovers");
        assert_eq!(sig.source_id, "worktree_hygiene_watch");
        assert!(sig.summary.contains("feat/unmerged-work"));
        assert!(sig.summary.contains("feat/dirty-work"));
        assert!(!sig.summary.contains("feat/active-lease"));

        // Second sweep immediately after with unchanged leftovers MUST honor cooldown (0 signals).
        let (_report2, signal2) = sweep_project_worktrees(
            &registry,
            &proj,
            &contexts,
            Some(&mut tracker),
            now + Duration::from_secs(60),
            Duration::from_secs(3600),
        )
        .await
        .expect("second sweep ran");
        assert!(
            signal2.is_none(),
            "cooldown must suppress duplicate PM signals for unchanged leftovers"
        );

        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
