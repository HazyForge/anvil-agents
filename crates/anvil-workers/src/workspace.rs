//! Shared Layer 1 (Host / Workspace Operations):
//! Harness-agnostic local filesystem + git inspection shared by `PiLocalAdapter`,
//! `CodexLocalAdapter`, and future `Claude` / `OpenCode` adapters on the same worker host.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anvil_projects::{WorkerId, WorkspaceBinding};
use tokio::process::Command;

use crate::error::{Result, WorkerError};
use crate::types::{
    RemovedWorktreeResult, WorkspaceCheckResult, WorkspaceEvidence, WorktreeInfo,
};

pub async fn verify_local_workspace(path: &str) -> Result<WorkspaceCheckResult> {
    let p = PathBuf::from(path.trim());
    if !p.is_dir() {
        return Ok(WorkspaceCheckResult {
            exists: false,
            is_git_repo: false,
            default_branch: None,
            git_remote: None,
        });
    }
    let is_git = run_git(&p, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map(|s| s.trim() == "true")
        .unwrap_or(false);
    if !is_git {
        return Ok(WorkspaceCheckResult {
            exists: true,
            is_git_repo: false,
            default_branch: None,
            git_remote: None,
        });
    }
    let branch = run_git(&p, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD");
    let remote = run_git(&p, &["remote", "get-url", "origin"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(WorkspaceCheckResult {
        exists: true,
        is_git_repo: true,
        default_branch: branch,
        git_remote: remote,
    })
}

pub async fn init_local_git_workspace(
    worker_id: &WorkerId,
    path: &str,
) -> Result<WorkspaceBinding> {
    let p = PathBuf::from(path.trim());
    tokio::fs::create_dir_all(&p).await?;
    let check = verify_local_workspace(path).await?;
    if !check.is_git_repo {
        let output = Command::new("git")
            .arg("-C")
            .arg(&p)
            .arg("init")
            .output()
            .await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(WorkerError::Process(format!("git init failed: {stderr}")));
        }
    }
    let verified = verify_local_workspace(path).await?;
    let canonical = std::fs::canonicalize(&p).unwrap_or(p);
    let mut binding = WorkspaceBinding::on_worker(
        worker_id.clone(),
        canonical.to_string_lossy().into_owned(),
    )
    .with_git_verified(verified.is_git_repo);
    if let Some(b) = verified.default_branch {
        binding = binding.with_branch(b);
    }
    if let Some(r) = verified.git_remote {
        binding = binding.with_remote(r);
    }
    Ok(binding)
}

/// Special baseline marker indicating the repository was unborn (0 commits) at turn start.
pub const UNBORN_BASELINE_MARKER: &str = "__anvil_unborn__";

pub async fn inspect_local_workspace_diff(path: &str) -> Result<WorkspaceEvidence> {
    inspect_local_workspace_diff_with_baseline(path, None).await
}

/// Inspect live git workspace changes (uncommitted tracked/staged/untracked PLUS committed changes
/// since `baseline_commit` when provided, or all files in HEAD when `baseline_commit` is
/// [`UNBORN_BASELINE_MARKER`]) so completed work items never miss committed files (Cross-Node #7).
pub async fn inspect_local_workspace_diff_with_baseline(
    path: &str,
    baseline_commit: Option<&str>,
) -> Result<WorkspaceEvidence> {
    let trimmed = path.trim();
    let p = PathBuf::from(trimmed);
    if !p.is_dir() {
        return Ok(WorkspaceEvidence {
            workspace_path: trimmed.to_string(),
            exists: false,
            is_git_repo: false,
            branch: None,
            head_commit: None,
            status_short: String::new(),
            diff_stat: String::new(),
            changed_files: Vec::new(),
            recent_commits: Vec::new(),
            worktrees: Vec::new(),
        });
    }
    let is_git = run_git(&p, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map(|s| s.trim() == "true")
        .unwrap_or(false);
    if !is_git {
        return Ok(WorkspaceEvidence {
            workspace_path: trimmed.to_string(),
            exists: true,
            is_git_repo: false,
            branch: None,
            head_commit: None,
            status_short: String::new(),
            diff_stat: String::new(),
            changed_files: Vec::new(),
            recent_commits: Vec::new(),
            worktrees: Vec::new(),
        });
    }

    let branch = run_git(&p, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "HEAD");
    let head_commit = run_git(&p, &["rev-parse", "--short", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_full = run_git(&p, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let status_short = run_git(
        &p,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--short",
            "--untracked-files=all",
        ],
    )
    .await
    .unwrap_or_default()
    .trim_end()
    .to_string();
    let mut changed_set: BTreeSet<String> = parse_git_status_changed_files(&status_short)
        .into_iter()
        .collect();

    let mut committed_stat = String::new();
    if let (Some(base_raw), Some(cur_full)) = (baseline_commit.map(str::trim), head_full.as_deref()) {
        if base_raw == UNBORN_BASELINE_MARKER {
            if let Ok(files_raw) =
                run_git(&p, &["-c", "core.quotepath=false", "ls-tree", "-r", "--name-only", "HEAD"])
                    .await
            {
                for line in files_raw.lines() {
                    let f = line.trim().trim_matches('"');
                    if !f.is_empty() {
                        changed_set.insert(f.to_string());
                    }
                }
            }
            committed_stat = run_git(&p, &["show", "--stat", "--format=", "HEAD"])
                .await
                .unwrap_or_default()
                .trim()
                .to_string();
        } else if !base_raw.is_empty()
            && let Ok(base_full) =
                run_git(&p, &["rev-parse", "--verify", &format!("{base_raw}^{{commit}}")]).await
        {
            let base_full = base_full.trim();
            if !base_full.is_empty() && base_full != cur_full {
                let range = format!("{base_full}..HEAD");
                if let Ok(files_raw) = run_git(
                    &p,
                    &["-c", "core.quotepath=false", "diff", "--name-only", &range],
                )
                .await
                {
                    for line in files_raw.lines() {
                        let f = line.trim().trim_matches('"');
                        if !f.is_empty() {
                            changed_set.insert(f.to_string());
                        }
                    }
                }
                committed_stat = run_git(&p, &["diff", "--stat", &range])
                    .await
                    .unwrap_or_default()
                    .trim()
                    .to_string();
            }
        }
    }
    let changed_files: Vec<String> = changed_set.into_iter().collect();

    let unstaged_stat = run_git(&p, &["diff", "--stat"])
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    let staged_stat = run_git(&p, &["diff", "--cached", "--stat"])
        .await
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut stat_parts: Vec<String> = Vec::new();
    if !unstaged_stat.is_empty() {
        stat_parts.push(unstaged_stat);
    }
    if !staged_stat.is_empty() {
        stat_parts.push(format!("[staged]\n{staged_stat}"));
    }
    if !committed_stat.is_empty() {
        stat_parts.push(format!("[committed]\n{committed_stat}"));
    }
    let diff_stat = stat_parts.join("\n");

    let recent_commits = run_git(&p, &["log", "-n", "5", "--oneline"])
        .await
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    let worktrees = inspect_local_worktrees(trimmed, None)
        .await
        .unwrap_or_default();

    Ok(WorkspaceEvidence {
        workspace_path: trimmed.to_string(),
        exists: true,
        is_git_repo: true,
        branch,
        head_commit,
        status_short,
        diff_stat,
        changed_files,
        recent_commits,
        worktrees,
    })
}

/// Captured workspace state for an execution checkpoint (`ANV-19` / Cross-Node #1).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceCheckpointSnapshot {
    pub workspace_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    pub git_head: Option<String>,
    pub git_checkpoint_ref: Option<String>,
    pub dirty_files: Vec<String>,
    pub fingerprint: String,
}

/// Deterministic FNV-1a 64-bit hex fingerprint over git HEAD + working tree OID + status.
fn fnv1a64_hex(data: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

struct TemporaryIndex(PathBuf);

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

async fn git_output(cmd: &mut Command) -> Result<std::process::Output> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        cmd.kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| WorkerError::Process("git exceeded 30 seconds".into()))?
    .map_err(Into::into)
}

/// Snapshot through a disposable index, including when cancelled mid-command.
async fn capture_readonly_checkpoint_tree_oid(dir: &Path, has_head: bool) -> Option<String> {
    let index = TemporaryIndex(
        std::env::temp_dir().join(format!("anvil-cp-idx-{}", uuid::Uuid::new_v4().simple())),
    );
    let mut tree = None;
    for args in [&["read-tree", "HEAD"][..], &["add", "-A"], &["write-tree"]] {
        if !has_head && args[0] == "read-tree" {
            continue;
        }
        let output = git_output(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .env("GIT_INDEX_FILE", &index.0)
                .args(args),
        )
        .await
        .ok()?;
        if !output.status.success() {
            return None;
        }
        if args[0] == "write-tree" {
            tree = Some(String::from_utf8_lossy(&output.stdout).trim().to_owned());
        }
    }
    tree.filter(|s| !s.is_empty())
}

async fn workspace_fingerprint_for_evidence(
    dir: &Path,
    evidence: &WorkspaceEvidence,
    working_tree_oid: Option<&str>,
) -> String {
    if !evidence.exists || !evidence.is_git_repo {
        return String::new();
    }
    let diff_body = run_git(dir, &["diff", "HEAD"]).await.unwrap_or_default();
    let payload = format!(
        "head={}\ntree={}\nstatus={}\ndiff_stat={}\ndiff_body={}",
        evidence.head_commit.as_deref().unwrap_or("none"),
        working_tree_oid.unwrap_or("none"),
        evidence.status_short,
        evidence.diff_stat,
        diff_body
    );
    fnv1a64_hex(payload.as_bytes())
}

/// Compute a fast deterministic workspace state fingerprint (`HEAD` + full working-tree OID +
/// `git status --short` + `git diff HEAD`) on the owning node (`ANV-19` / Cross-Node #1).
/// Returns `(exists, is_git_repo, git_head, dirty_files, fingerprint)` where `fingerprint` is empty
/// when the workspace directory is missing or not a git repository.
pub async fn compute_workspace_fingerprint_detailed(
    path: &str,
) -> Result<(bool, bool, Option<String>, Vec<String>, String)> {
    let trimmed = path.trim();
    let p = PathBuf::from(trimmed);
    let evidence = inspect_local_workspace_diff(trimmed).await?;
    if !evidence.exists || !evidence.is_git_repo {
        return Ok((evidence.exists, evidence.is_git_repo, None, Vec::new(), String::new()));
    }
    let tree_oid = capture_readonly_checkpoint_tree_oid(&p, evidence.head_commit.is_some()).await;
    let fp = workspace_fingerprint_for_evidence(&p, &evidence, tree_oid.as_deref()).await;
    Ok((true, true, evidence.head_commit, evidence.changed_files, fp))
}

/// Compute a fast deterministic workspace state fingerprint (`HEAD` + `git status --short` + `git diff HEAD`)
/// so checkpoint recovery can detect whether files changed or prior actions already succeeded (`ANV-19`).
pub async fn compute_workspace_fingerprint(path: &str) -> Result<(Option<String>, Vec<String>, String)> {
    let (_, _, head, dirty, fp) = compute_workspace_fingerprint_detailed(path).await?;
    Ok((head, dirty, fp))
}

/// Inspect committed progress between `since_head` and current `HEAD` on a local workspace
/// (`ANV-19`) so checkpoint recovery detects actions that were already committed (even when the
/// working tree is now clean). Returns `(commit_summaries, committed_files)`.
pub async fn inspect_committed_changes_since(
    path: &str,
    since_head: &str,
) -> (Vec<String>, Vec<String>) {
    let dir = PathBuf::from(path.trim());
    let base = since_head.trim();
    if base.is_empty() || !dir.is_dir() {
        return (Vec::new(), Vec::new());
    }
    let range = format!("{base}..HEAD");
    let commits = run_git(&dir, &["log", "--oneline", "-n", "12", &range])
        .await
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let files = run_git(&dir, &["diff", "--name-only", &range])
        .await
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    (commits, files)
}

/// Capture a non-destructive git checkpoint snapshot (HEAD, dirty files, fingerprint, and
/// `refs/anvil/checkpoints/<id>` capturing BOTH tracked edits AND untracked non-ignored files,
/// including unborn repos) without modifying `HEAD`, `.git/index`, or the working tree (`ANV-19` / Cross-Node #1).
pub async fn capture_local_workspace_checkpoint(
    path: &str,
    checkpoint_id: &str,
) -> Result<WorkspaceCheckpointSnapshot> {
    let trimmed = path.trim();
    let p = PathBuf::from(trimmed);
    let evidence = inspect_local_workspace_diff(trimmed).await?;
    if !evidence.exists || !evidence.is_git_repo {
        return Ok(WorkspaceCheckpointSnapshot {
            workspace_path: trimmed.to_string(),
            exists: evidence.exists,
            is_git_repo: evidence.is_git_repo,
            git_head: None,
            git_checkpoint_ref: None,
            dirty_files: Vec::new(),
            fingerprint: String::new(),
        });
    }

    let head_full = run_git(&p, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tree_oid = capture_readonly_checkpoint_tree_oid(&p, head_full.is_some()).await;
    let fingerprint = workspace_fingerprint_for_evidence(&p, &evidence, tree_oid.as_deref()).await;
    let mut git_checkpoint_ref = None;

    // Preserve uniqueness even when the project name consumes the slug limit.
    let mut safe_id = sanitize_worktree_slug(checkpoint_id);
    if checkpoint_id.len() > 48 {
        safe_id.push_str(&format!("-{}", uuid::Uuid::new_v4().simple()));
    }
    let ref_name = format!("refs/anvil/checkpoints/{safe_id}");
    // Create a full non-destructive snapshot commit from the temp index tree (capturing tracked,
    // staged, AND untracked non-ignored files even on unborn HEAD); if clean and matching HEAD,
    // pin HEAD directly.
    let head_tree = if head_full.is_some() {
        run_git(&p, &["rev-parse", "--verify", "HEAD^{tree}"])
            .await
            .ok()
            .map(|s| s.trim().to_string())
    } else {
        None
    };
    let target_oid = if evidence.changed_files.is_empty()
        && head_full.is_some()
        && head_tree.is_some()
        && head_tree == tree_oid
    {
        head_full.clone()
    } else if let Some(ref tree) = tree_oid {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C")
            .arg(&p)
            .env("GIT_AUTHOR_NAME", "Anvil Checkpoint")
            .env("GIT_AUTHOR_EMAIL", "checkpoint@anvil.local")
            .env("GIT_COMMITTER_NAME", "Anvil Checkpoint")
            .env("GIT_COMMITTER_EMAIL", "checkpoint@anvil.local")
            .arg("commit-tree")
            .arg(tree);
        if let Some(ref parent) = head_full {
            cmd.arg("-p").arg(parent);
        }
        cmd.arg("-m").arg(format!("anvil:checkpoint:{safe_id}"));
        git_output(&mut cmd)
            .await
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        // A failed temporary index must never pin an unrelated clean HEAD as the snapshot.
        None
    };

    if let Some(oid) = target_oid
        && run_git(&p, &["update-ref", &ref_name, &oid]).await.is_ok()
    {
        git_checkpoint_ref = Some(ref_name);
    }

    Ok(WorkspaceCheckpointSnapshot {
        workspace_path: trimmed.to_string(),
        exists: true,
        is_git_repo: true,
        git_head: evidence.head_commit,
        git_checkpoint_ref,
        dirty_files: evidence.changed_files,
        fingerprint,
    })
}

/// Verify that a local git checkpoint ref exists, matches the `refs/anvil/checkpoints/` namespace,
/// and resolves to a valid git commit object without mutating the repository (`wi-68` / H3).
fn valid_checkpoint_ref(name: &str) -> bool {
    name.strip_prefix("refs/anvil/checkpoints/")
        .is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum CheckpointRefs {
    Verify(String),
    Prune {
        expired: BTreeSet<String>,
        retained: BTreeSet<String>,
    },
}

/// Only touch Anvil checkpoint pins. A fresh loose ref may still be awaiting its DB insert.
/// Compare the OID during deletion so a concurrent replacement always wins.
pub async fn manage_checkpoint_refs(path: &str, op: CheckpointRefs) -> Result<bool> {
    let (expired, retained) = match op {
        CheckpointRefs::Verify(name) => return verify_local_checkpoint_ref(path, &name).await,
        CheckpointRefs::Prune { expired, retained } => (expired, retained),
    };
    let dir = Path::new(path);
    let common = run_git(dir, &["rev-parse", "--git-common-dir"]).await?;
    let root = dir.join(common.trim());
    let refs = run_git(
        dir,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/anvil/checkpoints/",
        ],
    )
    .await?;
    let mut sweep_budget = 32;
    for line in refs.lines() {
        let Some((oid, name)) = line.split_once(' ') else {
            continue;
        };
        if !valid_checkpoint_ref(name) || retained.contains(name) {
            continue;
        }
        if !expired.contains(name) {
            if sweep_budget == 0 || !name.starts_with("refs/anvil/checkpoints/cp-") {
                continue;
            }
            let age = std::fs::metadata(root.join(name))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mtime| mtime.elapsed().ok());
            if age.is_none_or(|d| d.as_secs() < 86400) {
                continue;
            }
            sweep_budget -= 1;
        }
        run_git(dir, &["update-ref", "--no-deref", "-d", name, oid]).await?;
    }
    Ok(true)
}

pub async fn verify_local_checkpoint_ref(path: &str, git_ref: &str) -> Result<bool> {
    let trimmed_path = path.trim();
    let trimmed_ref = git_ref.trim();
    if trimmed_path.is_empty() || !valid_checkpoint_ref(trimmed_ref) {
        return Ok(false);
    }
    let p = PathBuf::from(trimmed_path);
    if !p.is_dir() {
        return Ok(false);
    }
    let verified = run_git(&p, &["rev-parse", "--verify", &format!("{trimmed_ref}^{{commit}}")])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(verified.is_some())
}

/// Summarize relative file paths into compact, deterministic app sections / top-level areas
/// so the Project Manager LLM can see at a glance whether two worktrees or tasks touch
/// completely disjoint sections of the codebase.
///
/// Rules:
/// - `>= 3` path segments -> `<seg0>/<seg1>` (e.g. `crates/anvil-iso`, `apps/web`, `src/auth`)
/// - `2` path segments -> `<seg0>` (e.g. `src/main.rs` -> `src`)
/// - `1` path segment -> `<seg0>` (root-level files like `Cargo.toml`, `package.json`)
pub fn summarize_touched_areas<S: AsRef<str>>(
    paths: impl IntoIterator<Item = S>,
    max_areas: usize,
) -> Vec<String> {
    let mut areas: BTreeSet<String> = BTreeSet::new();
    for raw in paths {
        let norm = raw
            .as_ref()
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        if norm.is_empty() {
            continue;
        }
        let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            continue;
        }
        let area = if segs.len() >= 3 {
            format!("{}/{}", segs[0], segs[1])
        } else {
            segs[0].to_string()
        };
        areas.insert(area);
    }
    areas.into_iter().take(max_areas).collect()
}

/// Turn an arbitrary branch or task label into a filesystem-safe directory slug.
pub fn sanitize_worktree_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "worktree".to_string()
    } else {
        trimmed
    }
}

/// Validate a git branch name before passing it to `git worktree add`.
pub fn validate_git_branch_name(branch: &str) -> Result<String> {
    let b = branch.trim();
    if b.is_empty() {
        return Err(WorkerError::InvalidArgument(
            "branch name must not be empty".to_string(),
        ));
    }
    if b.starts_with('-')
        || b.starts_with('/')
        || b.ends_with('/')
        || b.ends_with('.')
        || b.ends_with(".lock")
        || b.contains("..")
        || b.contains("//")
        || b.contains("@{")
        || b.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
    {
        return Err(WorkerError::InvalidArgument(format!(
            "invalid git branch name '{b}'"
        )));
    }
    Ok(b.to_string())
}

fn canonicalize_lossy(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Inspect all git worktrees belonging to `workspace_path`, including dirty counts,
/// ahead/behind counts relative to `target_branch` (or the main worktree's branch),
/// and compact `touched_areas` derived from branch commits + dirty files.
pub async fn inspect_local_worktrees(
    workspace_path: &str,
    target_branch: Option<&str>,
) -> Result<Vec<WorktreeInfo>> {
    let trimmed = workspace_path.trim();
    let p = PathBuf::from(trimmed);
    if !p.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(raw) = run_git(&p, &["worktree", "list", "--porcelain"]).await else {
        return Ok(Vec::new());
    };

    let active_canon = canonicalize_lossy(&p);

    #[derive(Default)]
    struct RawStanza {
        path: String,
        head: Option<String>,
        branch: Option<String>,
        detached: bool,
        bare: bool,
        locked: bool,
        prunable: bool,
    }

    let mut stanzas: Vec<RawStanza> = Vec::new();
    let mut current: Option<RawStanza> = None;

    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(st) = current.take()
                && !st.path.is_empty()
            {
                stanzas.push(st);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(st) = current.take()
                && !st.path.is_empty()
            {
                stanzas.push(st);
            }
            current = Some(RawStanza {
                path: rest.trim().to_string(),
                ..Default::default()
            });
        } else if let Some(st) = current.as_mut() {
            if let Some(sha) = line.strip_prefix("HEAD ") {
                let s = sha.trim();
                if !s.is_empty() && !s.chars().all(|c| c == '0') {
                    st.head = Some(s.chars().take(7).collect());
                }
            } else if let Some(bref) = line.strip_prefix("branch ") {
                let cleaned = bref
                    .trim()
                    .strip_prefix("refs/heads/")
                    .unwrap_or(bref.trim());
                if !cleaned.is_empty() {
                    st.branch = Some(cleaned.to_string());
                }
            } else if line == "detached" {
                st.detached = true;
            } else if line == "bare" {
                st.bare = true;
            } else if line == "locked" || line.starts_with("locked ") {
                st.locked = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                st.prunable = true;
            }
        }
    }
    if let Some(st) = current.take()
        && !st.path.is_empty()
    {
        stanzas.push(st);
    }

    // First pass: resolve main worktree & default target branch.
    let mut non_bare: Vec<(bool, RawStanza, PathBuf, bool, String, Option<String>)> = Vec::new();
    let mut first_non_bare_seen = false;
    let mut detected_main_branch: Option<String> = None;

    for st in stanzas {
        if st.bare {
            continue;
        }
        let is_main = !first_non_bare_seen;
        first_non_bare_seen = true;
        let raw_pb = PathBuf::from(&st.path);
        let exists_dir = raw_pb.is_dir();
        let canon_path = if exists_dir {
            canonicalize_lossy(&raw_pb)
        } else {
            st.path.clone()
        };
        let branch = if st.branch.is_some() {
            st.branch.clone()
        } else if exists_dir && !st.detached {
            run_git(&raw_pb, &["symbolic-ref", "--short", "HEAD"])
                .await
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        if is_main {
            detected_main_branch = branch.clone();
        }
        non_bare.push((is_main, st, raw_pb, exists_dir, canon_path, branch));
    }

    let resolved_target = target_branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(detected_main_branch);

    const MAX_WORKTREES_DETAIL_SCAN: usize = 24;
    let mut out = Vec::with_capacity(non_bare.len());

    for (idx, (is_main, st, raw_pb, exists_dir, canon_path, branch)) in
        non_bare.into_iter().enumerate()
    {
        let is_prunable = st.prunable || !exists_dir;
        let name = Path::new(&canon_path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("worktree")
            .to_string();
        let is_active_workspace = canon_path == active_canon || st.path == trimmed;

        let mut dirty_count = 0usize;
        let mut ahead_of_target = 0usize;
        let mut behind_target = 0usize;
        let mut touched_files: Vec<String> = Vec::new();

        if exists_dir && !is_prunable && idx < MAX_WORKTREES_DETAIL_SCAN {
            match tokio::time::timeout(
                std::time::Duration::from_secs(6),
                run_git(&raw_pb, &["status", "--short", "--untracked-files=all"]),
            )
            .await
            {
                Ok(Ok(status_out)) => {
                    let dirty_files = parse_git_status_changed_files(&status_out);
                    dirty_count = dirty_files.len();
                    touched_files.extend(dirty_files);
                }
                _ => {
                    // Fail closed on timeout/error (e.g. slow Windows DrvFs mount): never report
                    // an unverified worktree as clean so hygiene automation will not auto-remove it.
                    dirty_count = 1;
                    touched_files.push("(status-unverified)".to_string());
                }
            }

            if let Some(ref target_ref) = resolved_target
                && st.head.is_some()
                && branch.as_deref() != Some(target_ref.as_str())
            {
                let rev_range = format!("{target_ref}...HEAD");
                if let Ok(counts_out) =
                    run_git(&raw_pb, &["rev-list", "--left-right", "--count", &rev_range]).await
                {
                    let mut parts = counts_out.split_whitespace();
                    if let (Some(behind_s), Some(ahead_s)) = (parts.next(), parts.next()) {
                        behind_target = behind_s.parse::<usize>().unwrap_or(0);
                        ahead_of_target = ahead_s.parse::<usize>().unwrap_or(0);
                    }
                }
                if ahead_of_target > 0
                    && let Ok(diff_names) =
                        run_git(&raw_pb, &["diff", "--name-only", &rev_range]).await
                {
                    touched_files.extend(
                        diff_names
                            .lines()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty()),
                    );
                }
            }
        }

        let touched_areas = summarize_touched_areas(touched_files, 8);

        out.push(WorktreeInfo {
            path: canon_path,
            name,
            branch,
            head_commit: st.head,
            is_main,
            is_active_workspace,
            is_detached: st.detached,
            is_locked: st.locked,
            is_prunable,
            dirty_count,
            ahead_of_target,
            behind_target,
            touched_areas,
        });
    }

    Ok(out)
}

/// Create a linked git worktree at `target_dir` checked out to `branch_name` (creating the branch
/// from `base_ref` / HEAD if it doesn't already exist).
pub async fn create_local_git_worktree(
    repo_or_wt_path: &str,
    target_dir: &Path,
    branch_name: &str,
    base_ref: Option<&str>,
) -> Result<WorktreeInfo> {
    let branch = validate_git_branch_name(branch_name)?;
    let repo_path = PathBuf::from(repo_or_wt_path.trim());
    if !repo_path.is_dir() {
        return Err(WorkerError::InvalidArgument(format!(
            "workspace directory does not exist: {}",
            repo_path.display()
        )));
    }
    if target_dir.exists() {
        return Err(WorkerError::InvalidArgument(format!(
            "target worktree directory already exists: {}",
            target_dir.display()
        )));
    }
    if let Some(parent) = target_dir.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let ref_name = format!("refs/heads/{branch}");
    let branch_exists = run_git(&repo_path, &["show-ref", "--verify", "--quiet", &ref_name])
        .await
        .is_ok();

    let target_str = target_dir.to_string_lossy().into_owned();
    if branch_exists {
        run_git(&repo_path, &["worktree", "add", &target_str, &branch]).await?;
    } else if let Some(base) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
        run_git(
            &repo_path,
            &["worktree", "add", "-b", &branch, &target_str, base],
        )
        .await?;
    } else {
        run_git(&repo_path, &["worktree", "add", "-b", &branch, &target_str]).await?;
    }

    let created_canon = canonicalize_lossy(target_dir);
    let list = inspect_local_worktrees(repo_or_wt_path, None).await?;
    list.into_iter()
        .find(|wt| wt.path == created_canon || wt.branch.as_deref() == Some(branch.as_str()))
        .ok_or_else(|| {
            WorkerError::Process(format!(
                "git worktree created at '{}' but could not be found via git worktree list",
                target_dir.display()
            ))
        })
}

/// Safely remove a linked git worktree belonging to `repo_or_wt_path`'s repository.
/// Refuses to remove the main/primary worktree. Optionally deletes the local branch after removal.
pub async fn remove_local_git_worktree(
    repo_or_wt_path: &str,
    target_worktree_path: &str,
    force: bool,
    delete_branch: bool,
) -> Result<RemovedWorktreeResult> {
    let req = target_worktree_path.trim();
    if req.is_empty() {
        return Err(WorkerError::InvalidArgument(
            "worktree_path must not be empty".to_string(),
        ));
    }
    let req_canon = canonicalize_lossy(Path::new(req));
    let worktrees = inspect_local_worktrees(repo_or_wt_path, None).await?;
    let target = worktrees
        .iter()
        .find(|wt| wt.path == req_canon || wt.path == req)
        .cloned()
        .ok_or_else(|| {
            WorkerError::InvalidArgument(format!(
                "worktree '{req}' does not belong to this project's git repository"
            ))
        })?;

    if target.is_main {
        return Err(WorkerError::InvalidArgument(
            "Cannot remove the primary (main) repository worktree.".to_string(),
        ));
    }

    let main_path = worktrees
        .iter()
        .find(|wt| wt.is_main)
        .map(|wt| wt.path.clone())
        .unwrap_or_else(|| canonicalize_lossy(Path::new(repo_or_wt_path.trim())));
    let main_pb = PathBuf::from(&main_path);

    if target.is_prunable {
        run_git(&main_pb, &["worktree", "prune"]).await?;
    } else {
        let mut args: Vec<&str> = vec!["worktree", "remove"];
        if force {
            args.push("--force");
            if target.is_locked {
                args.push("--force");
            }
        }
        args.push(&target.path);
        run_git(&main_pb, &args).await?;
    }

    let mut branch_deleted = false;
    let mut branch_delete_note = None;
    if delete_branch
        && let Some(ref b) = target.branch
    {
        let flag = if force { "-D" } else { "-d" };
        match run_git(&main_pb, &["branch", flag, b]).await {
            Ok(_) => branch_deleted = true,
            Err(e) => {
                branch_delete_note = Some(format!("kept branch '{b}': {e}"));
            }
        }
    }

    Ok(RemovedWorktreeResult {
        main_worktree_path: main_path,
        was_active_workspace: target.is_active_workspace,
        removed_branch: target.branch,
        branch_deleted,
        branch_delete_note,
    })
}

/// Extract changed/untracked file paths from `git status --short` output.
pub fn parse_git_status_changed_files(status_short: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in status_short.lines() {
        if line.len() < 4 {
            continue;
        }
        let raw_path = line[3..].trim();
        if raw_path.is_empty() {
            continue;
        }
        let resolved = if let Some((_, dst)) = raw_path.rsplit_once(" -> ") {
            dst.trim()
        } else {
            raw_path
        };
        let unquoted = resolved.trim_matches('"').to_string();
        if !unquoted.is_empty() && !files.contains(&unquoted) {
            files.push(unquoted);
        }
    }
    files
}

/// Resolve an executable via the canonical `anvil-cli-runtime` binary resolver
/// (explicit env override, user-local bins including `~/.nvm`, `$PATH`, system dirs).
pub fn resolve_cli_binary(env_override: &str, bin_name: &str) -> PathBuf {
    anvil_cli_runtime::resolve_cli_binary_or_name(env_override, bin_name)
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git_output(Command::new("git").arg("-C").arg(dir).args(args)).await?;
    if !out.status.success() {
        return Err(WorkerError::Process(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_touched_areas_by_app_section() {
        let areas = summarize_touched_areas(
            [
                "crates/anvil-iso/src/render_scene.rs",
                "crates/anvil-iso/src/events.rs",
                "apps/excalidraw-bridge/src/App.tsx",
                "src/auth/jwt.rs",
                "src/main.rs",
                "Cargo.toml",
            ],
            8,
        );
        assert_eq!(
            areas,
            vec![
                "Cargo.toml",
                "apps/excalidraw-bridge",
                "crates/anvil-iso",
                "src",
                "src/auth",
            ]
        );
    }

    #[tokio::test]
    async fn inspects_creates_and_removes_worktrees_with_ahead_behind_and_touched_areas() {
        let base = std::env::temp_dir().join(format!(
            "anvil-workers-wt-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let main_dir = base.join("main-repo");
        let linked_dir = base.join("worktrees").join("feat-auth");
        std::fs::create_dir_all(&main_dir).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git(&main_dir, &["init", "-b", "master"]);
        git(&main_dir, &["config", "user.email", "test@anvil.local"]);
        git(&main_dir, &["config", "user.name", "Anvil Test"]);
        std::fs::create_dir_all(main_dir.join("src/core")).unwrap();
        std::fs::write(main_dir.join("src/core/mod.rs"), "pub fn init() {}\n").unwrap();
        git(&main_dir, &["add", "."]);
        git(&main_dir, &["commit", "-m", "initial"]);

        // Create linked worktree via helper.
        let created = create_local_git_worktree(
            main_dir.to_str().unwrap(),
            &linked_dir,
            "feat/auth",
            Some("master"),
        )
        .await
        .expect("create linked worktree");
        assert!(!created.is_main);
        assert_eq!(created.branch.as_deref(), Some("feat/auth"));

        // Make 1 commit in linked worktree touching src/auth/jwt.rs + 1 dirty file in docs/auth/spec.md.
        std::fs::create_dir_all(linked_dir.join("src/auth")).unwrap();
        std::fs::write(linked_dir.join("src/auth/jwt.rs"), "pub fn verify() {}\n").unwrap();
        git(&linked_dir, &["add", "."]);
        git(&linked_dir, &["commit", "-m", "add jwt"]);
        std::fs::create_dir_all(linked_dir.join("docs/auth")).unwrap();
        std::fs::write(linked_dir.join("docs/auth/spec.md"), "# Auth\n").unwrap();

        // Advance master by 1 commit so linked worktree is both ahead=1 and behind=1.
        std::fs::create_dir_all(main_dir.join("src/billing")).unwrap();
        std::fs::write(main_dir.join("src/billing/charge.rs"), "pub fn bill() {}\n").unwrap();
        git(&main_dir, &["add", "."]);
        git(&main_dir, &["commit", "-m", "add billing"]);

        let inspected = inspect_local_worktrees(main_dir.to_str().unwrap(), None)
            .await
            .expect("inspect worktrees");
        assert_eq!(inspected.len(), 2);
        let linked = inspected
            .iter()
            .find(|w| w.branch.as_deref() == Some("feat/auth"))
            .expect("linked wt");
        assert_eq!(linked.ahead_of_target, 1);
        assert_eq!(linked.behind_target, 1);
        assert_eq!(linked.dirty_count, 1);
        assert_eq!(linked.touched_areas, vec!["docs/auth", "src/auth"]);

        // Refuses deleting main worktree.
        let err = remove_local_git_worktree(
            main_dir.to_str().unwrap(),
            main_dir.to_str().unwrap(),
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("primary"));

        // Clean up linked worktree (force because of dirty doc, delete_branch=true).
        let removed = remove_local_git_worktree(
            main_dir.to_str().unwrap(),
            &linked.path,
            true,
            true,
        )
        .await
        .expect("remove linked worktree");
        assert!(!removed.was_active_workspace);
        assert_eq!(removed.removed_branch.as_deref(), Some("feat/auth"));
        assert!(removed.branch_deleted);

        let after = inspect_local_worktrees(main_dir.to_str().unwrap(), None)
            .await
            .expect("inspect after remove");
        assert_eq!(after.len(), 1);
        assert!(after[0].is_main);

        let _ = std::fs::remove_dir_all(&base);
    }
}
