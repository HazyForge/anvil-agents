use std::path::Path;

use async_trait::async_trait;
use tokio::process::Command;

use crate::error::Result;
use crate::ports::GitLogReader;
use crate::types::{GitCommitSummary, GitRepoSnapshot};

/// Local Git log reader executing `git -C <repo_path>` asynchronously.
#[derive(Debug, Default, Clone)]
pub struct LocalGitLogReader;

impl LocalGitLogReader {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl GitLogReader for LocalGitLogReader {
    async fn read_repo_snapshot(
        &self,
        repo_path: &Path,
        max_commits: usize,
    ) -> Result<GitRepoSnapshot> {
        if !repo_path.exists() {
            return Ok(GitRepoSnapshot::default());
        }

        let branch_out = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .await;

        let branch = match branch_out {
            Ok(out) if out.status.success() => {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if s.is_empty() { None } else { Some(s) }
            }
            _ => return Ok(GitRepoSnapshot::default()),
        };

        let dirty = match Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["status", "--porcelain"])
            .output()
            .await
        {
            Ok(out) if out.status.success() => !out.stdout.is_empty(),
            _ => false,
        };

        let limit = max_commits.max(1).to_string();
        let mut recent_commits = Vec::new();
        if let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(repo_path)
            .args(["log", "-n", &limit, "--format=%H%x1f%h%x1f%s%x1f%an%x1f%cI"])
            .output()
            .await
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let parts: Vec<&str> = line.split('\x1f').collect();
                if parts.len() == 5 {
                    recent_commits.push(GitCommitSummary {
                        hash: parts[0].to_string(),
                        short_hash: parts[1].to_string(),
                        subject: parts[2].to_string(),
                        author: parts[3].to_string(),
                        timestamp: parts[4].to_string(),
                    });
                }
            }
        }

        Ok(GitRepoSnapshot {
            branch,
            dirty,
            recent_commits,
        })
    }
}

/// No-op [`GitLogReader`] useful for offline or non-Git unit tests.
#[derive(Debug, Default, Clone)]
pub struct NoopGitLogReader;

#[async_trait]
impl GitLogReader for NoopGitLogReader {
    async fn read_repo_snapshot(
        &self,
        _repo_path: &Path,
        _max_commits: usize,
    ) -> Result<GitRepoSnapshot> {
        Ok(GitRepoSnapshot::default())
    }
}
