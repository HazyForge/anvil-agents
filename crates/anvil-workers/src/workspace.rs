//! Shared Layer 1 (Host / Workspace Operations):
//! Harness-agnostic local filesystem + git inspection shared by `PiLocalAdapter`,
//! `CodexLocalAdapter`, and future `Claude` / `OpenCode` adapters on the same worker host.

use std::path::{Path, PathBuf};

use anvil_projects::{WorkerId, WorkspaceBinding};
use tokio::process::Command;

use crate::error::{Result, WorkerError};
use crate::types::{WorkspaceCheckResult, WorkspaceEvidence};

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

pub async fn inspect_local_workspace_diff(path: &str) -> Result<WorkspaceEvidence> {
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
    let status_short = run_git(&p, &["status", "--short", "--untracked-files=all"])
        .await
        .unwrap_or_default()
        .trim_end()
        .to_string();
    let changed_files = parse_git_status_changed_files(&status_short);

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
    let diff_stat = match (unstaged_stat.is_empty(), staged_stat.is_empty()) {
        (true, true) => String::new(),
        (false, true) => unstaged_stat,
        (true, false) => format!("[staged]\n{staged_stat}"),
        (false, false) => format!("{unstaged_stat}\n[staged]\n{staged_stat}"),
    };

    let recent_commits = run_git(&p, &["log", "-n", "5", "--oneline"])
        .await
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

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

/// Resolve an executable by checking an explicit env override, `$PATH`, `~/.local/bin`, and `~/.nvm`.
pub fn resolve_cli_binary(env_override: &str, bin_name: &str) -> PathBuf {
    if let Ok(explicit) = std::env::var(env_override)
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit.trim());
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local_bin = PathBuf::from(&home).join(".local/bin").join(bin_name);
        if local_bin.is_file() {
            return local_bin;
        }
        let nvm_dir = PathBuf::from(&home).join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_dir) {
            let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            versions.sort();
            for ver in versions.into_iter().rev() {
                let candidate = ver.join("bin").join(bin_name);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(bin_name)
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await?;
    if !out.status.success() {
        return Err(WorkerError::Process(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
