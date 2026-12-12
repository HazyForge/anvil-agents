//! Canonical peer-to-peer Git bundle & dirty working-tree synchronization engine.
//!
//! Enables Just-In-Time (JIT) project workspace replication directly between Anvil cluster nodes
//! over Anvil's mesh without requiring any external Git remote or SSH auth:
//! - Captures uncommitted tracked edits, deletions, and new untracked non-ignored files into a
//!   private internal ref (`refs/anvil/sync/<node>`) using an isolated temporary `GIT_INDEX_FILE`
//!   so the source repository's `HEAD`, `.git/index`, and working tree are NEVER mutated.
//! - Generates incremental delta `git bundle` packs using the target peer's `known_oids` (and
//!   skips byte transfer completely when already up-to-date).
//! - Unpacks onto the target node and materializes the exact branch, commit, and dirty working
//!   tree (with ZERO WIP commits in `git log`) while preserving `.gitignore`d build caches
//!   (`target/`, `node_modules/`, `DerivedData/`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anvil_projects::{ProjectId, WorkerId};
use anvil_protocol::{
    WorkspaceDirtyFile, WorkspaceSyncConflictDto, WorkspaceSyncConflictFileDto,
};
use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use uuid::Uuid;

use crate::error::{Result, WorkerError};
use crate::workspace::inspect_local_workspace_diff;

const EMPTY_GIT_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Summary returned after probing one local repository's git state for delta sync planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRepoSyncState {
    pub resolved_path: String,
    pub exists: bool,
    pub is_git_repo: bool,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    pub is_dirty: bool,
    pub changed_files_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files: Vec<WorkspaceDirtyFile>,
    pub known_oids: Vec<String>,
}

/// Portable git bundle payload produced by [`export_local_repo_bundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedRepoBundle {
    pub resolved_path: String,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub sync_ref: Option<String>,
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    pub has_dirty_snapshot: bool,
    pub empty_repo: bool,
    pub incremental: bool,
    pub skipped_up_to_date: bool,
    pub bundle_bytes: Vec<u8>,
    pub changed_files: Vec<String>,
}

impl ExportedRepoBundle {
    pub fn bundle_base64(&self) -> String {
        if self.bundle_bytes.is_empty() {
            String::new()
        } else {
            base64::engine::general_purpose::STANDARD.encode(&self.bundle_bytes)
        }
    }
}

/// Safety, baseline, and conflict-resolution options passed to [`apply_local_repo_bundle_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyRepoBundleOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tree_oid: Option<String>,
    #[serde(default)]
    pub force_overwrite: bool,
    #[serde(default)]
    pub create_backup_ref: bool,
    #[serde(default)]
    pub skipped_up_to_date: bool,
}

/// Options controlling conflict handling for [`WorkspaceReplicationPort::replicate_workspace_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReplicationOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tree_oid: Option<String>,
    #[serde(default)]
    pub force_overwrite: bool,
    #[serde(default)]
    pub create_backup_ref: bool,
}

/// Outcome of applying a git bundle onto a target node via [`apply_local_repo_bundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedRepoBundle {
    pub resolved_path: String,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    pub dirty_restored: bool,
    pub restored_files_count: usize,
    #[serde(default)]
    pub skipped_no_op: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<WorkspaceSyncConflictDto>,
}

/// End-to-end report returned by [`WorkspaceReplicationPort::replicate_workspace`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReplicationReport {
    pub project_id: String,
    pub source_worker: WorkerId,
    pub source_path: String,
    pub target_worker: WorkerId,
    pub target_label: String,
    pub target_path: String,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub sync_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree_oid: Option<String>,
    pub has_dirty_snapshot: bool,
    pub bytes_transferred: usize,
    pub incremental: bool,
    pub skipped_up_to_date: bool,
    pub restored_files_count: usize,
    #[serde(default)]
    pub skipped_no_op: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<WorkspaceSyncConflictDto>,
}

/// End-to-end report returned by [`WorkspaceReplicationPort::sync_path_between_nodes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSyncReport {
    /// Transport used: `"git_bundle"` (for git repos), `"tar_gz"` (for arbitrary dirs/files), or `"local_copy"`.
    pub mode: String,
    pub source_worker: WorkerId,
    pub source_label: String,
    pub source_path: String,
    pub target_worker: WorkerId,
    pub target_label: String,
    pub target_path: String,
    /// `"git_repo"`, `"directory"`, or `"file"`.
    pub entry_kind: String,
    pub files_transferred: usize,
    pub bytes_transferred: usize,
    pub incremental: bool,
    pub skipped_up_to_date: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
}

/// Default maximum compressed tar.gz payload allowed for a single over-the-wire path copy (96 MiB).
pub const DEFAULT_MAX_PATH_ARCHIVE_BYTES: usize = 96 * 1024 * 1024;

/// Compressed tar.gz payload exported from a local file or directory via [`export_local_path_archive`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedPathArchive {
    pub resolved_path: String,
    pub entry_kind: String,
    pub files_count: usize,
    pub uncompressed_bytes: u64,
    pub archive_bytes: Vec<u8>,
}

impl ExportedPathArchive {
    pub fn archive_base64(&self) -> String {
        if self.archive_bytes.is_empty() {
            String::new()
        } else {
            base64::engine::general_purpose::STANDARD.encode(&self.archive_bytes)
        }
    }
}

/// Outcome of unpacking a tar.gz payload onto a target node via [`apply_local_path_archive`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedPathArchive {
    pub resolved_path: String,
    pub entry_kind: String,
    pub files_extracted: usize,
    pub bytes_extracted: u64,
}

/// Pluggable peer-to-peer workspace replication port attached onto [`crate::WorkerRegistry`]
/// by `anvil-agentd::PeerMeshManager` so both `anvil-project-manager` and `anvil-runtime`
/// can trigger Just-In-Time cross-node git sync and arbitrary file/directory copy over the wire
/// without depending on HTTP/mesh transport.
#[async_trait]
pub trait WorkspaceReplicationPort: Send + Sync {
    async fn replicate_workspace(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
    ) -> Result<WorkspaceReplicationReport> {
        self.replicate_workspace_with_options(
            project_id,
            source_worker,
            source_path,
            target_worker,
            target_path,
            WorkspaceReplicationOptions::default(),
        )
        .await
    }

    async fn replicate_workspace_with_options(
        &self,
        project_id: &ProjectId,
        source_worker: &WorkerId,
        source_path: &str,
        target_worker: &WorkerId,
        target_path: Option<&str>,
        options: WorkspaceReplicationOptions,
    ) -> Result<WorkspaceReplicationReport>;

    /// Copy or sync any path (git repo, arbitrary directory, or single file) Just-In-Time from
    /// `source_worker:source_path` to `target_worker:target_path` over Anvil's authenticated mesh.
    async fn sync_path_between_nodes(
        &self,
        _source_worker: &WorkerId,
        _source_path: &str,
        _target_worker: &WorkerId,
        _target_path: &str,
        _exclude_build_artifacts: bool,
    ) -> Result<PathSyncReport> {
        Err(WorkerError::Process(
            "peer-to-peer path sync is unavailable on this WorkspaceReplicationPort".into(),
        ))
    }
}

pub fn decode_bundle_base64(encoded: &str) -> Result<Vec<u8>> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| WorkerError::InvalidArgument(format!("invalid base64 git bundle payload: {e}")))
}

pub fn sanitize_sync_ref_segment(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let clean = out.trim_matches(['-', '.']).to_string();
    if clean.is_empty() {
        "node".to_string()
    } else {
        clean
    }
}

/// Inspect a local workspace directory and return its current git refs, `HEAD`, dirty status,
/// and all existing commit OIDs (`known_oids`) for incremental delta bundle negotiation.
pub async fn inspect_local_repo_state(path: &str) -> Result<LocalRepoSyncState> {
    let trimmed = path.trim();
    let p = PathBuf::from(trimmed);
    let resolved_path = std::fs::canonicalize(&p)
        .unwrap_or_else(|_| p.clone())
        .to_string_lossy()
        .into_owned();

    if !p.is_dir() {
        return Ok(LocalRepoSyncState {
            resolved_path,
            exists: false,
            is_git_repo: false,
            branch: None,
            head_commit: None,
            sync_commit: None,
            working_tree_oid: None,
            is_dirty: false,
            changed_files_count: 0,
            dirty_files: Vec::new(),
            known_oids: Vec::new(),
        });
    }

    let is_git = git_ok(&p, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map(|s| s.trim() == "true")
        .unwrap_or(false);
    if !is_git {
        return Ok(LocalRepoSyncState {
            resolved_path,
            exists: true,
            is_git_repo: false,
            branch: None,
            head_commit: None,
            sync_commit: None,
            working_tree_oid: None,
            is_dirty: false,
            changed_files_count: 0,
            dirty_files: Vec::new(),
            known_oids: Vec::new(),
        });
    }

    let branch = git_ok(&p, &["symbolic-ref", "--short", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_commit = git_ok(&p, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let dirty_files = inspect_dirty_files(&p).await;
    let is_dirty = !dirty_files.is_empty();
    let changed_files_count = dirty_files.len();
    let working_tree_oid = capture_working_tree_oid_readonly(&p, head_commit.is_some()).await.ok();

    let mut known_set: BTreeSet<String> = BTreeSet::new();
    let mut latest_sync_commit: Option<String> = None;
    if let Ok(refs_raw) = git_ok(
        &p,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/tags",
            "refs/anvil/sync",
        ],
    )
    .await
    {
        for line in refs_raw.lines() {
            let mut parts = line.split_whitespace();
            let Some(refname) = parts.next() else {
                continue;
            };
            let Some(oid) = parts.next() else {
                continue;
            };
            if is_valid_oid(oid) {
                if refname.starts_with("refs/anvil/sync/") {
                    latest_sync_commit = Some(oid.to_string());
                }
                // Only include commit objects as valid bundle exclusions
                if git_ok(&p, &["cat-file", "-e", &format!("{oid}^{{commit}}")])
                    .await
                    .is_ok()
                {
                    known_set.insert(oid.to_string());
                }
            }
        }
    }
    if let Some(ref h) = head_commit {
        known_set.insert(h.clone());
    }

    Ok(LocalRepoSyncState {
        resolved_path,
        exists: true,
        is_git_repo: true,
        branch,
        head_commit,
        sync_commit: latest_sync_commit,
        working_tree_oid,
        is_dirty,
        changed_files_count,
        dirty_files,
        known_oids: known_set.into_iter().collect(),
    })
}

/// Export a local git workspace (including optional dirty working-tree changes via an isolated
/// temporary index into `refs/anvil/sync/<node>`) as a portable git bundle.
///
/// Guarantees:
/// - NEVER modifies `HEAD`, `.git/index`, or any file in the source working tree.
/// - Respects `.gitignore` (excludes build artifacts like `target/`, `node_modules/`).
/// - Produces an incremental delta bundle when `exclude_oids` contains commits already on the target,
///   automatically falling back to a full bundle if needed.
pub async fn export_local_repo_bundle(
    path: &str,
    source_node_id: &str,
    exclude_oids: &[String],
    include_dirty: bool,
) -> Result<ExportedRepoBundle> {
    let trimmed = path.trim();
    let p = PathBuf::from(trimmed);
    if !p.is_dir() {
        return Err(WorkerError::InvalidArgument(format!(
            "source workspace path `{trimmed}` does not exist"
        )));
    }
    let resolved_path = std::fs::canonicalize(&p)
        .unwrap_or_else(|_| p.clone())
        .to_string_lossy()
        .into_owned();
    let repo_dir = PathBuf::from(&resolved_path);

    let is_git = git_ok(&repo_dir, &["rev-parse", "--is-inside-work-tree"])
        .await
        .map(|s| s.trim() == "true")
        .unwrap_or(false);
    if !is_git {
        return Err(WorkerError::InvalidArgument(format!(
            "source workspace `{resolved_path}` is not a git repository"
        )));
    }

    let branch = git_ok(&repo_dir, &["symbolic-ref", "--short", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_commit = git_ok(&repo_dir, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head_tree = git_ok(&repo_dir, &["rev-parse", "--verify", "HEAD^{tree}"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let ev = inspect_local_workspace_diff(&resolved_path).await?;
    let changed_files = ev.changed_files;

    let sync_ref_name = format!(
        "refs/anvil/sync/{}",
        sanitize_sync_ref_segment(source_node_id)
    );
    let mut sync_ref: Option<String> = None;
    let mut sync_commit: Option<String> = None;
    let mut has_dirty_snapshot = false;
    let mut working_tree_oid: Option<String> = head_tree.clone();

    if include_dirty {
        let tree_oid = capture_working_tree_oid_readonly(&repo_dir, head_commit.is_some()).await?;
        working_tree_oid = Some(tree_oid.clone());
        let is_empty_tree = tree_oid == EMPTY_GIT_TREE_OID;
        let matches_head_tree = head_tree.as_deref() == Some(tree_oid.as_str());

        if (!matches_head_tree && head_commit.is_some())
            || (head_commit.is_none() && !is_empty_tree)
        {
            // Reuse existing sync commit if its tree & parent already match identically, so
            // repeated syncs without new edits stay 100% idempotent (0-byte delta!).
            let existing_sync_oid = git_ok(&repo_dir, &["rev-parse", "--verify", &sync_ref_name])
                .await
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let reusable = if let Some(ref existing) = existing_sync_oid {
                let existing_tree = git_ok(
                    &repo_dir,
                    &["rev-parse", "--verify", &format!("{existing}^{{tree}}")],
                )
                .await
                .ok()
                .map(|s| s.trim().to_string());
                let existing_parent = git_ok(
                    &repo_dir,
                    &["rev-parse", "--verify", &format!("{existing}^1")],
                )
                .await
                .ok()
                .map(|s| s.trim().to_string());
                existing_tree.as_deref() == Some(tree_oid.as_str())
                    && existing_parent == head_commit
            } else {
                false
            };

            let commit_oid = if reusable {
                existing_sync_oid.unwrap()
            } else {
                let created =
                    create_sync_snapshot_commit(&repo_dir, &tree_oid, head_commit.as_deref())
                        .await?;
                git_ok(&repo_dir, &["update-ref", &sync_ref_name, &created]).await?;
                created
            };

            sync_ref = Some(sync_ref_name.clone());
            sync_commit = Some(commit_oid);
            has_dirty_snapshot = true;
        } else {
            // Tree is clean -> clear any stale internal sync ref so target resets cleanly to HEAD.
            let _ = git_ok(&repo_dir, &["update-ref", "-d", &sync_ref_name]).await;
        }
    }

    // Collect all refs + tip OIDs to include in the bundle.
    let mut bundle_refs: Vec<String> = Vec::new();
    let mut tip_oids: BTreeSet<String> = BTreeSet::new();

    if let Ok(heads_raw) = git_ok(
        &repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .await
    {
        for line in heads_raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next()) {
                bundle_refs.push(r.to_string());
                if is_valid_oid(oid) {
                    tip_oids.insert(oid.to_string());
                }
            }
        }
    }
    if let Some(ref sr) = sync_ref {
        bundle_refs.push(sr.clone());
        if let Some(ref sc) = sync_commit {
            tip_oids.insert(sc.clone());
        }
    }
    if let Some(ref hc) = head_commit {
        bundle_refs.push("HEAD".to_string());
        tip_oids.insert(hc.clone());
    }

    // Completely empty repository (0 commits and 0 non-ignored files).
    if bundle_refs.is_empty() {
        return Ok(ExportedRepoBundle {
            resolved_path,
            branch,
            head_commit: None,
            sync_ref: None,
            sync_commit: None,
            working_tree_oid,
            has_dirty_snapshot: false,
            empty_repo: true,
            incremental: false,
            skipped_up_to_date: true,
            bundle_bytes: Vec::new(),
            changed_files,
        });
    }

    // Fast-path: if target already holds every single tip commit we want to send, skip bundling (0 bytes)!
    let exclude_set: BTreeSet<&str> = exclude_oids.iter().map(String::as_str).collect();
    if !tip_oids.is_empty() && tip_oids.iter().all(|oid| exclude_set.contains(oid.as_str())) {
        return Ok(ExportedRepoBundle {
            resolved_path,
            branch,
            head_commit,
            sync_ref,
            sync_commit,
            working_tree_oid,
            has_dirty_snapshot,
            empty_repo: false,
            incremental: true,
            skipped_up_to_date: true,
            bundle_bytes: Vec::new(),
            changed_files,
        });
    }

    // Filter target's exclude_oids to commit objects actually present in our local object DB.
    let mut valid_exclusions: Vec<String> = Vec::new();
    for oid in exclude_oids {
        if is_valid_oid(oid)
            && git_ok(&repo_dir, &["cat-file", "-e", &format!("{oid}^{{commit}}")])
                .await
                .is_ok()
        {
            valid_exclusions.push(format!("^{oid}"));
        }
    }

    let tmp_bundle =
        std::env::temp_dir().join(format!("anvil-repo-{}.bundle", Uuid::new_v4().simple()));
    let _ = std::fs::remove_file(&tmp_bundle);

    let mut incremental = false;
    let mut skipped_up_to_date = false;
    let mut created_ok = false;

    if !valid_exclusions.is_empty() {
        let mut args: Vec<String> = vec![
            "bundle".into(),
            "create".into(),
            tmp_bundle.to_string_lossy().into_owned(),
        ];
        args.extend(bundle_refs.iter().cloned());
        args.extend(valid_exclusions.iter().cloned());
        match run_git_owned(&repo_dir, &args).await {
            Ok(_) => {
                incremental = true;
                created_ok = true;
            }
            Err(err_msg) if err_msg.to_ascii_lowercase().contains("empty bundle") => {
                incremental = true;
                skipped_up_to_date = true;
                created_ok = true;
            }
            Err(_) => {
                // Fall back to a full bundle cleanly (e.g. rebased or unrelated history).
                let _ = std::fs::remove_file(&tmp_bundle);
            }
        }
    }

    if !created_ok {
        let mut args: Vec<String> = vec![
            "bundle".into(),
            "create".into(),
            tmp_bundle.to_string_lossy().into_owned(),
        ];
        args.extend(bundle_refs.iter().cloned());
        if let Err(err_msg) = run_git_owned(&repo_dir, &args).await {
            let _ = std::fs::remove_file(&tmp_bundle);
            return Err(WorkerError::Process(format!(
                "git bundle create failed for `{resolved_path}`: {err_msg}"
            )));
        }
    }

    let bundle_bytes = if skipped_up_to_date {
        Vec::new()
    } else {
        let bytes = tokio::fs::read(&tmp_bundle).await?;
        let _ = std::fs::remove_file(&tmp_bundle);
        bytes
    };

    Ok(ExportedRepoBundle {
        resolved_path,
        branch,
        head_commit,
        sync_ref,
        sync_commit,
        working_tree_oid,
        has_dirty_snapshot,
        empty_repo: false,
        incremental,
        skipped_up_to_date,
        bundle_bytes,
        changed_files,
    })
}

/// Unpack a git bundle onto a target workspace directory and restore the exact branch, commit,
/// and optional dirty working-tree snapshot cleanly without adding any WIP commits to `git log`.
///
/// Uses default safe conflict-detection options (`force_overwrite: false`): divergent destination
/// commits, modified tracked files, and untracked files are NEVER silently destroyed.
#[allow(clippy::too_many_arguments)]
pub async fn apply_local_repo_bundle(
    target_path: &str,
    branch: Option<&str>,
    head_commit: Option<&str>,
    sync_ref: Option<&str>,
    sync_commit: Option<&str>,
    has_dirty_snapshot: bool,
    empty_repo: bool,
    bundle_bytes: &[u8],
) -> Result<AppliedRepoBundle> {
    apply_local_repo_bundle_with_options(
        target_path,
        branch,
        head_commit,
        sync_ref,
        sync_commit,
        has_dirty_snapshot,
        empty_repo,
        bundle_bytes,
        ApplyRepoBundleOptions::default(),
    )
    .await
}

/// Unpack a git bundle onto a target workspace directory with explicit baseline tracking,
/// divergence/conflict detection, no-op short-circuiting, and optional backup ref creation.
#[allow(clippy::too_many_arguments)]
pub async fn apply_local_repo_bundle_with_options(
    target_path: &str,
    branch: Option<&str>,
    head_commit: Option<&str>,
    sync_ref: Option<&str>,
    sync_commit: Option<&str>,
    has_dirty_snapshot: bool,
    empty_repo: bool,
    bundle_bytes: &[u8],
    options: ApplyRepoBundleOptions,
) -> Result<AppliedRepoBundle> {
    let trimmed = target_path.trim();
    if trimmed.is_empty() {
        return Err(WorkerError::InvalidArgument(
            "target_path cannot be empty".into(),
        ));
    }
    let p = PathBuf::from(trimmed);
    let existed_dir = p.is_dir();
    tokio::fs::create_dir_all(&p).await?;

    let target_existed_git = existed_dir
        && git_ok(&p, &["rev-parse", "--is-inside-work-tree"])
            .await
            .map(|s| s.trim() == "true")
            .unwrap_or(false);
    if !target_existed_git {
        let mut init_args = vec!["init"];
        if let Some(br) = branch.filter(|b| !b.trim().is_empty()) {
            init_args.push("-b");
            init_args.push(br);
        }
        if git_ok(&p, &init_args).await.is_err() {
            git_ok(&p, &["init"]).await?;
        }
    }

    let resolved_path = std::fs::canonicalize(&p)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned();
    let repo_dir = PathBuf::from(&resolved_path);

    // Inspect target's live state BEFORE mutating any branch, ref, index, or working-tree file.
    let target_branch_before = if target_existed_git {
        git_ok(&repo_dir, &["symbolic-ref", "--short", "HEAD"])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let target_head_before = if target_existed_git {
        git_ok(&repo_dir, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let target_head_tree_before = if target_head_before.is_some() {
        git_ok(&repo_dir, &["rev-parse", "--verify", "HEAD^{tree}"])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let target_dirty_before = if target_existed_git {
        inspect_dirty_files(&repo_dir).await
    } else {
        Vec::new()
    };
    let target_tree_before = if target_existed_git {
        capture_working_tree_oid_readonly(&repo_dir, target_head_before.is_some())
            .await
            .ok()
    } else {
        None
    };

    // Fetch bundle objects into isolated `refs/anvil/incoming/*` namespaces ONLY (zero mutation
    // to HEAD, refs/heads/*, refs/tags/*, index, or working tree).
    let mut fetched = FetchedBundleRefs::default();
    if !empty_repo && !bundle_bytes.is_empty() {
        let tmp_bundle = std::env::temp_dir().join(format!(
            "anvil-apply-{}.bundle",
            Uuid::new_v4().simple()
        ));
        tokio::fs::write(&tmp_bundle, bundle_bytes).await?;

        let apply_res = fetch_bundle_into_incoming(&repo_dir, &tmp_bundle).await;
        let _ = std::fs::remove_file(&tmp_bundle);
        fetched = apply_res?;
    }

    // Determine incoming branch, HEAD commit OID, and desired source tree OID.
    let mut target_branch = branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut target_head_oid = head_commit
        .map(str::trim)
        .filter(|s| is_valid_oid(s))
        .map(ToString::to_string);

    if target_head_oid.is_none()
        && let Some(ref br) = target_branch
        && let Some((_, oid)) = fetched.heads.iter().find(|(name, _)| name == br)
    {
        target_head_oid = Some(oid.clone());
    }
    if target_branch.is_none()
        && let Some((first_br, first_oid)) = fetched.heads.first()
    {
        target_branch = Some(first_br.clone());
        if target_head_oid.is_none() {
            target_head_oid = Some(first_oid.clone());
        }
    }

    let resolved_sync_oid = sync_commit
        .map(str::trim)
        .filter(|s| is_valid_oid(s))
        .map(ToString::to_string);
    let effective_sync_oid = if has_dirty_snapshot {
        if let Some(oid) = resolved_sync_oid {
            Some(oid)
        } else if let Some(sref) = sync_ref {
            let incoming_sync_ref = incoming_sync_ref_name(sref);
            git_ok(&repo_dir, &["rev-parse", "--verify", &incoming_sync_ref])
                .await
                .ok()
                .or_else(|| None)
                .map(|s| s.trim().to_string())
                .filter(|s| is_valid_oid(s))
        } else {
            None
        }
    } else {
        None
    };

    let desired_source_tree_oid = if let Some(ref tree) = options.source_tree_oid {
        Some(tree.clone())
    } else if has_dirty_snapshot {
        if let Some(ref soid) = effective_sync_oid {
            git_ok(&repo_dir, &["rev-parse", "--verify", &format!("{soid}^{{tree}}")])
                .await
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| is_valid_oid(s))
        } else {
            None
        }
    } else if let Some(ref hoid) = target_head_oid {
        git_ok(&repo_dir, &["rev-parse", "--verify", &format!("{hoid}^{{tree}}")])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| is_valid_oid(s))
    } else {
        None
    };

    // Fast-path 1: destination already matches source commit, working tree, and branch identically.
    // Never touch disk or run `git clean -fd` / `git checkout -f` on a true no-op!
    if target_existed_git
        && !empty_repo
        && target_head_before == target_head_oid
        && desired_source_tree_oid.is_some()
        && target_tree_before == desired_source_tree_oid
        && (target_branch.is_none() || target_branch_before == target_branch)
    {
        cleanup_incoming_refs(&repo_dir).await;
        return Ok(AppliedRepoBundle {
            resolved_path,
            branch: target_branch_before.or(target_branch),
            head_commit: target_head_before,
            sync_commit: effective_sync_oid,
            working_tree_oid: target_tree_before,
            dirty_restored: has_dirty_snapshot,
            restored_files_count: target_dirty_before.len(),
            skipped_no_op: true,
            backup_ref: None,
            conflict: None,
        });
    }

    // Divergence & destination-only change protection (unless operator explicitly approved overwrite).
    if target_existed_git && !options.force_overwrite {
        // 1. Detect destination-only commits (target HEAD is not an ancestor of incoming HEAD).
        let mut destination_commits_ahead: usize = 0;
        let mut target_strictly_behind = false;
        match (&target_head_before, &target_head_oid) {
            (Some(th), Some(sh)) if th != sh => {
                let is_ancestor = git_ok(&repo_dir, &["merge-base", "--is-ancestor", th, sh])
                    .await
                    .is_ok();
                if is_ancestor {
                    target_strictly_behind = true;
                } else {
                    destination_commits_ahead = git_ok(
                        &repo_dir,
                        &["rev-list", "--count", &format!("{sh}..{th}")],
                    )
                    .await
                    .ok()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(1);
                }
            }
            (Some(_), None) => {
                // Destination has commits while source is unborn/empty.
                destination_commits_ahead = 1;
            }
            _ => {}
        }

        // 2. Detect destination-only working-tree modifications / untracked files / deletions.
        let target_is_dirty = !target_dirty_before.is_empty()
            || (target_head_tree_before.is_some()
                && target_tree_before.is_some()
                && target_tree_before != target_head_tree_before);

        let mut target_matches_known_sync_baseline = false;
        if target_is_dirty && let Some(ref t_tree) = target_tree_before {
            if desired_source_tree_oid.as_deref() == Some(t_tree.as_str()) {
                target_matches_known_sync_baseline = true;
            } else if options.baseline_tree_oid.as_deref() == Some(t_tree.as_str())
                && (target_strictly_behind
                    || (options.baseline_head.is_some()
                        && options.baseline_head != target_head_oid))
            {
                target_matches_known_sync_baseline = true;
            } else if target_strictly_behind
                && let Some(ref th) = target_head_before
                && matches_existing_sync_ref_tree(&repo_dir, th, t_tree).await
            {
                // Target exported this exact dirty snapshot earlier and source advanced past it.
                target_matches_known_sync_baseline = true;
            }
        }

        let has_dest_only_worktree_edits = target_is_dirty && !target_matches_known_sync_baseline;

        if destination_commits_ahead > 0 || has_dest_only_worktree_edits {
            let mut conflict_files: Vec<WorkspaceSyncConflictFileDto> = Vec::new();
            let mut seen_paths: BTreeSet<String> = BTreeSet::new();
            let source_changed_set: BTreeSet<String> = options
                .source_changed_files
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            for df in &target_dirty_before {
                let conflict_kind = if source_changed_set.contains(&df.path) {
                    "both_modified".to_string()
                } else {
                    match df.status.as_str() {
                        "untracked" => "destination_untracked".to_string(),
                        "deleted" => "destination_deleted".to_string(),
                        _ => "destination_modified".to_string(),
                    }
                };
                if seen_paths.insert(df.path.clone()) {
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: df.path.clone(),
                        conflict_kind,
                        source_status: source_changed_set
                            .contains(&df.path)
                            .then(|| "modified".to_string()),
                        target_status: Some(df.status.clone()),
                    });
                }
            }

            if destination_commits_ahead > 0
                && let (Some(th), Some(sh)) = (&target_head_before, &target_head_oid)
                && let Ok(diff_out) =
                    git_ok(&repo_dir, &["diff", "--name-status", &format!("{sh}..{th}")]).await
            {
                for line in diff_out.lines() {
                    let mut parts = line.split('\t');
                    let Some(st) = parts.next() else { continue };
                    let Some(rel_path) = parts.last() else { continue };
                    let rel = rel_path.trim().to_string();
                    if !rel.is_empty() && seen_paths.insert(rel.clone()) {
                        conflict_files.push(WorkspaceSyncConflictFileDto {
                            path: rel,
                            conflict_kind: "commit_diverged".to_string(),
                            source_status: None,
                            target_status: Some(st.trim().to_string()),
                        });
                    }
                }
            }

            let mut reasons = Vec::new();
            if has_dest_only_worktree_edits {
                reasons.push(format!(
                    "destination has {} uncommitted local file change(s) not present in source",
                    target_dirty_before.len().max(1)
                ));
            }
            if destination_commits_ahead > 0 {
                reasons.push(format!(
                    "destination has {destination_commits_ahead} commit(s) not present in source"
                ));
            }
            if options.skipped_up_to_date && bundle_bytes.is_empty() {
                reasons.push(
                    "zero-byte delta sync refused to clean divergent destination files".to_string(),
                );
            }

            let conflict = WorkspaceSyncConflictDto {
                conflict_id: format!("sync-conflict-{}", Uuid::new_v4().simple()),
                project_id: options.project_id.unwrap_or_default(),
                source_worker: options.source_worker.unwrap_or_default(),
                source_label: options.source_label.unwrap_or_default(),
                source_path: options.source_path.unwrap_or_default(),
                target_worker: options.target_worker.unwrap_or_default(),
                target_label: options.target_label.unwrap_or_default(),
                target_path: resolved_path.clone(),
                source_branch: target_branch.clone(),
                target_branch: target_branch_before.clone(),
                source_head: target_head_oid.clone(),
                target_head: target_head_before.clone(),
                baseline_head: options.baseline_head.clone(),
                baseline_tree_oid: options.baseline_tree_oid.clone(),
                source_tree_oid: desired_source_tree_oid.clone(),
                target_tree_oid: target_tree_before.clone(),
                reason: reasons.join("; "),
                destination_commits_ahead,
                files: conflict_files,
                detected_at: Utc::now(),
            };

            cleanup_incoming_refs(&repo_dir).await;
            return Ok(AppliedRepoBundle {
                resolved_path,
                branch: target_branch_before,
                head_commit: target_head_before,
                sync_commit: None,
                working_tree_oid: target_tree_before,
                dirty_restored: false,
                restored_files_count: 0,
                skipped_no_op: true,
                backup_ref: None,
                conflict: Some(conflict),
            });
        }
    }

    if empty_repo {
        if let Some(br) = branch.filter(|b| !b.trim().is_empty()) {
            let _ = git_ok(
                &repo_dir,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{br}")],
            )
            .await;
        }
        cleanup_incoming_refs(&repo_dir).await;
        return Ok(AppliedRepoBundle {
            resolved_path,
            branch: branch.map(ToString::to_string),
            head_commit: None,
            sync_commit: None,
            working_tree_oid: target_tree_before,
            dirty_restored: false,
            restored_files_count: 0,
            skipped_no_op: false,
            backup_ref: None,
            conflict: None,
        });
    }

    // Optional recovery backup ref BEFORE applying an explicit force-overwrite on a divergent repo.
    let mut backup_ref: Option<String> = None;
    if target_existed_git
        && options.force_overwrite
        && options.create_backup_ref
        && let Some(ref t_tree) = target_tree_before
    {
        if let Ok(backup_oid) =
            create_sync_snapshot_commit(&repo_dir, t_tree, target_head_before.as_deref()).await
        {
            let short_id = &Uuid::new_v4().simple().to_string()[..8];
            let ref_name = format!(
                "refs/anvil/backup/{}-{}",
                Utc::now().format("%Y%m%dT%H%M%SZ"),
                short_id
            );
            if git_ok(&repo_dir, &["update-ref", &ref_name, &backup_oid])
                .await
                .is_ok()
            {
                backup_ref = Some(ref_name);
            }
        }
    }

    // Safe to promote incoming tags and sync refs now that conflict checks passed!
    for (tag_name, oid) in &fetched.tags {
        let _ = git_ok(&repo_dir, &["update-ref", &format!("refs/tags/{tag_name}"), oid]).await;
    }
    for (orig_sync_ref, oid) in &fetched.sync_refs {
        let _ = git_ok(&repo_dir, &["update-ref", orig_sync_ref, oid]).await;
    }

    // Checkout target branch at exact HEAD commit (or prepare unborn branch), preserving
    // `.gitignore`d build caches (`target/`, `node_modules/`) while cleaning stale untracked files.
    if let Some(ref head_oid) = target_head_oid {
        let checkout_branch = target_branch.as_deref().unwrap_or("main");
        git_ok(
            &repo_dir,
            &["checkout", "-f", "-B", checkout_branch, head_oid],
        )
        .await?;
        // Update all OTHER local branches fetched from the bundle cleanly.
        for (br_name, oid) in &fetched.heads {
            if br_name != checkout_branch {
                let _ = git_ok(
                    &repo_dir,
                    &["update-ref", &format!("refs/heads/{br_name}"), oid],
                )
                .await;
            }
        }
        // Clean stale non-ignored untracked files from any previous sync (keeps gitignored caches!).
        let _ = git_ok(&repo_dir, &["clean", "-fd"]).await;
    } else {
        // Unborn repository (0 commits yet)
        if let Some(ref br) = target_branch {
            let _ = git_ok(
                &repo_dir,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{br}")],
            )
            .await;
        }
        let _ = git_ok(&repo_dir, &["clean", "-fd"]).await;
    }

    // Materialize dirty working-tree edits transparently without adding any WIP commit to `git log`!
    let mut dirty_restored = false;
    if has_dirty_snapshot
        && let Some(ref sync_oid) = effective_sync_oid
    {
        // 1. Materialize exact snapshot tree (modifications, additions, AND deletions) onto disk.
        git_ok(&repo_dir, &["read-tree", "--reset", "-u", sync_oid]).await?;
        // 2. Restore index & HEAD back to clean HEAD (or unborn empty index) so dirty edits appear
        //    as clean working-tree modifications with ZERO WIP commits in `git log`.
        if let Some(ref head_oid) = target_head_oid {
            git_ok(&repo_dir, &["reset", "--mixed", head_oid]).await?;
        } else {
            let _ =
                git_ok(&repo_dir, &["rm", "--cached", "-r", "-q", "--ignore-unmatch", "."]).await;
        }
        dirty_restored = true;
    }

    // Clean up temporary incoming staging refs.
    cleanup_incoming_refs(&repo_dir).await;

    let final_ev = inspect_local_workspace_diff(&resolved_path).await?;
    let restored_files_count = final_ev.changed_files.len();
    let final_tree_oid =
        capture_working_tree_oid_readonly(&repo_dir, target_head_oid.is_some())
            .await
            .ok();

    Ok(AppliedRepoBundle {
        resolved_path,
        branch: target_branch.or(final_ev.branch),
        head_commit: target_head_oid,
        sync_commit: effective_sync_oid,
        working_tree_oid: final_tree_oid,
        dirty_restored,
        restored_files_count,
        skipped_no_op: false,
        backup_ref,
        conflict: None,
    })
}

#[derive(Default)]
struct FetchedBundleRefs {
    heads: Vec<(String, String)>,
    tags: Vec<(String, String)>,
    sync_refs: Vec<(String, String)>,
}

fn incoming_sync_ref_name(orig_ref: &str) -> String {
    let suffix = orig_ref
        .strip_prefix("refs/anvil/sync/")
        .unwrap_or(orig_ref);
    format!("refs/anvil/incoming/sync/{}", sanitize_sync_ref_segment(suffix))
}

async fn fetch_bundle_into_incoming(repo_dir: &Path, bundle_path: &Path) -> Result<FetchedBundleRefs> {
    cleanup_incoming_refs(repo_dir).await;

    let bundle_str = bundle_path.to_string_lossy().into_owned();
    let heads_listing = git_ok(repo_dir, &["bundle", "list-heads", &bundle_str]).await?;

    let mut has_heads = false;
    let mut has_tags = false;
    let mut sync_refs: Vec<(String, String)> = Vec::new();
    for line in heads_listing.lines() {
        let mut parts = line.split_whitespace();
        let Some(_oid) = parts.next() else {
            continue;
        };
        let Some(refname) = parts.next() else {
            continue;
        };
        if refname.starts_with("refs/heads/") {
            has_heads = true;
        } else if refname.starts_with("refs/tags/") {
            has_tags = true;
        } else if refname.starts_with("refs/anvil/sync/") {
            sync_refs.push((refname.to_string(), incoming_sync_ref_name(refname)));
        }
    }

    let mut fetch_args: Vec<String> = vec![
        "fetch".into(),
        "--force".into(),
        "--no-tags".into(),
        bundle_str,
    ];
    if has_heads {
        fetch_args.push("+refs/heads/*:refs/anvil/incoming/heads/*".into());
    }
    if has_tags {
        fetch_args.push("+refs/tags/*:refs/anvil/incoming/tags/*".into());
    }
    for (orig, incoming) in &sync_refs {
        fetch_args.push(format!("+{orig}:{incoming}"));
    }
    if fetch_args.len() == 4 {
        // Only HEAD was in the bundle
        fetch_args.push("+HEAD:refs/anvil/incoming/HEAD".into());
    }

    if let Err(err_msg) = run_git_owned(repo_dir, &fetch_args).await {
        return Err(WorkerError::Process(format!(
            "git fetch from bundle failed: {err_msg}"
        )));
    }

    let mut result = FetchedBundleRefs::default();
    if let Ok(raw) = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/anvil/incoming/heads",
        ],
    )
    .await
    {
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next())
                && let Some(short) = r.strip_prefix("refs/anvil/incoming/heads/")
                && is_valid_oid(oid)
            {
                result.heads.push((short.to_string(), oid.to_string()));
            }
        }
    }
    if let Ok(raw) = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/anvil/incoming/tags",
        ],
    )
    .await
    {
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next())
                && let Some(short) = r.strip_prefix("refs/anvil/incoming/tags/")
                && is_valid_oid(oid)
            {
                result.tags.push((short.to_string(), oid.to_string()));
            }
        }
    }
    for (orig, incoming) in sync_refs {
        if let Ok(oid) = git_ok(repo_dir, &["rev-parse", "--verify", &incoming]).await {
            let trimmed = oid.trim().to_string();
            if is_valid_oid(&trimmed) {
                result.sync_refs.push((orig, trimmed));
            }
        }
    }

    Ok(result)
}

async fn inspect_dirty_files(repo_dir: &Path) -> Vec<WorkspaceDirtyFile> {
    let Ok(raw) = git_ok(repo_dir, &["status", "--porcelain=v1", "-uall"]).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let xy = &line[..2];
        let raw_path = line[3..].trim();
        let path = if let Some((_, rhs)) = raw_path.split_once(" -> ") {
            rhs.trim().trim_matches('"').to_string()
        } else {
            raw_path.trim_matches('"').to_string()
        };
        if path.is_empty() {
            continue;
        }
        let status = if xy == "??" {
            "untracked"
        } else if xy.contains('D') {
            "deleted"
        } else if xy.contains('R') {
            "renamed"
        } else if xy.contains('A') {
            "added"
        } else {
            "modified"
        };
        out.push(WorkspaceDirtyFile {
            path,
            status: status.to_string(),
        });
    }
    out
}

async fn capture_working_tree_oid_readonly(repo_dir: &Path, has_head: bool) -> Result<String> {
    let tmp_index =
        std::env::temp_dir().join(format!("anvil-sync-idx-{}", Uuid::new_v4().simple()));
    let _ = std::fs::remove_file(&tmp_index);
    let res = capture_working_tree_oid(repo_dir, &tmp_index, has_head).await;
    let _ = std::fs::remove_file(&tmp_index);
    res
}

async fn matches_existing_sync_ref_tree(
    repo_dir: &Path,
    expected_parent: &str,
    target_tree_oid: &str,
) -> bool {
    let Ok(raw) = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/anvil/sync",
        ],
    )
    .await
    else {
        return false;
    };
    for oid in raw.lines().map(str::trim).filter(|s| is_valid_oid(s)) {
        let tree_ok = git_ok(repo_dir, &["rev-parse", "--verify", &format!("{oid}^{{tree}}")])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .as_deref()
            == Some(target_tree_oid);
        if !tree_ok {
            continue;
        }
        let parent_ok = git_ok(repo_dir, &["rev-parse", "--verify", &format!("{oid}^1")])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .as_deref()
            == Some(expected_parent);
        if parent_ok {
            return true;
        }
    }
    false
}

async fn cleanup_incoming_refs(repo_dir: &Path) {
    if let Ok(raw) = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/anvil/incoming",
        ],
    )
    .await
    {
        for refname in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = git_ok(repo_dir, &["update-ref", "-d", refname]).await;
        }
    }
}

async fn capture_working_tree_oid(
    repo_dir: &Path,
    tmp_index: &Path,
    has_head: bool,
) -> Result<String> {
    if has_head {
        let _ = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .env("GIT_INDEX_FILE", tmp_index)
            .args(["read-tree", "HEAD"])
            .output()
            .await;
    }

    let add_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .env("GIT_INDEX_FILE", tmp_index)
        .args(["add", "-A"])
        .output()
        .await?;
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        return Err(WorkerError::Process(format!(
            "git add -A into temp sync index failed: {stderr}"
        )));
    }

    let tree_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .env("GIT_INDEX_FILE", tmp_index)
        .args(["write-tree"])
        .output()
        .await?;
    if !tree_out.status.success() {
        let stderr = String::from_utf8_lossy(&tree_out.stderr);
        return Err(WorkerError::Process(format!(
            "git write-tree on temp sync index failed: {stderr}"
        )));
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    if !is_valid_oid(&tree_oid) {
        return Err(WorkerError::Process(format!(
            "unexpected git write-tree output: `{tree_oid}`"
        )));
    }
    Ok(tree_oid)
}

async fn create_sync_snapshot_commit(
    repo_dir: &Path,
    tree_oid: &str,
    parent_commit: Option<&str>,
) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo_dir)
        .env("GIT_AUTHOR_NAME", "Anvil Sync")
        .env("GIT_AUTHOR_EMAIL", "sync@anvil.local")
        .env("GIT_COMMITTER_NAME", "Anvil Sync")
        .env("GIT_COMMITTER_EMAIL", "sync@anvil.local")
        .arg("commit-tree")
        .arg(tree_oid);
    if let Some(parent) = parent_commit {
        cmd.arg("-p").arg(parent);
    }
    cmd.arg("-m").arg("anvil:sync-snapshot");

    let out = cmd.output().await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(WorkerError::Process(format!(
            "git commit-tree failed: {stderr}"
        )));
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !is_valid_oid(&oid) {
        return Err(WorkerError::Process(format!(
            "unexpected git commit-tree output: `{oid}`"
        )));
    }
    Ok(oid)
}

fn is_valid_oid(s: &str) -> bool {
    let t = s.trim();
    (t.len() == 40 || t.len() == 64) && t.chars().all(|c| c.is_ascii_hexdigit())
}

async fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(WorkerError::Process(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn run_git_owned(dir: &Path, args: &[String]) -> std::result::Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

const DEFAULT_EXCLUDED_DIR_NAMES: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "__pycache__",
    "DerivedData",
    ".next",
    ".turbo",
    ".cargo-target",
];

fn expand_home_prefix(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn validate_safe_archive_rel_path(rel: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(WorkerError::InvalidArgument(format!(
                    "unsafe archive entry path '{}' rejected (path traversal)",
                    rel.display()
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(WorkerError::InvalidArgument(
            "archive entry path must not be empty".into(),
        ));
    }
    Ok(clean)
}

/// Package any local file or directory as a gzip-compressed tar archive in pure Rust (`tar` + `flate2`),
/// suitable for authenticated peer-to-peer transfer over Anvil's cluster mesh.
pub async fn export_local_path_archive(
    path: &str,
    exclude_build_artifacts: bool,
    max_compressed_bytes: usize,
) -> Result<ExportedPathArchive> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err(WorkerError::InvalidArgument(
            "source path must not be empty".into(),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let p = expand_home_prefix(&trimmed);
        if p == Path::new("/") {
            return Err(WorkerError::InvalidArgument(
                "refusing to archive filesystem root '/'".into(),
            ));
        }
        let canonical = std::fs::canonicalize(&p).map_err(|e| {
            WorkerError::Process(format!("source path '{}' not found: {e}", p.display()))
        })?;
        let meta = std::fs::metadata(&canonical).map_err(|e| {
            WorkerError::Process(format!("failed stat on '{}': {e}", canonical.display()))
        })?;

        let mut gz_buf = Vec::new();
        let encoder = flate2::write::GzEncoder::new(&mut gz_buf, flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        tar.follow_symlinks(false);

        let mut files_count = 0usize;
        let mut uncompressed_bytes = 0u64;
        let entry_kind: String;

        if meta.is_file() {
            entry_kind = "file".to_string();
            uncompressed_bytes = meta.len();
            files_count = 1;
            tar.append_path_with_name(&canonical, "__file__")
                .map_err(|e| WorkerError::Process(format!("tar pack file failed: {e}")))?;
        } else if meta.is_dir() {
            entry_kind = "directory".to_string();
            let mut stack = vec![canonical.clone()];
            while let Some(dir) = stack.pop() {
                let entries = std::fs::read_dir(&dir).map_err(|e| {
                    WorkerError::Process(format!("failed reading dir '{}': {e}", dir.display()))
                })?;
                for entry_res in entries {
                    let entry = match entry_res {
                        Ok(e) => e,
                        Err(_) => continue,
                    };
                    let ft = match entry.file_type() {
                        Ok(ft) => ft,
                        Err(_) => continue,
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    let full = entry.path();
                    if ft.is_dir() {
                        if exclude_build_artifacts
                            && entry
                                .file_name()
                                .to_str()
                                .is_some_and(|n| DEFAULT_EXCLUDED_DIR_NAMES.contains(&n))
                        {
                            continue;
                        }
                        stack.push(full);
                    } else if ft.is_file() {
                        let rel = full.strip_prefix(&canonical).map_err(|e| {
                            WorkerError::Process(format!("failed computing relative path: {e}"))
                        })?;
                        let fmeta = std::fs::metadata(&full).map_err(|e| {
                            WorkerError::Process(format!("stat '{}': {e}", full.display()))
                        })?;
                        uncompressed_bytes = uncompressed_bytes.saturating_add(fmeta.len());
                        files_count += 1;
                        tar.append_path_with_name(&full, rel).map_err(|e| {
                            WorkerError::Process(format!("tar pack '{}': {e}", rel.display()))
                        })?;
                    }
                }
            }
        } else {
            return Err(WorkerError::InvalidArgument(format!(
                "unsupported source path type at '{}'",
                canonical.display()
            )));
        }

        let encoder = tar
            .into_inner()
            .map_err(|e| WorkerError::Process(format!("finalize tar failed: {e}")))?;
        encoder
            .finish()
            .map_err(|e| WorkerError::Process(format!("finalize gzip failed: {e}")))?;

        if gz_buf.len() > max_compressed_bytes {
            return Err(WorkerError::Process(format!(
                "compressed archive for '{}' ({} bytes) exceeds limit ({} bytes); narrow the source path or exclude large artifacts",
                canonical.display(),
                gz_buf.len(),
                max_compressed_bytes
            )));
        }

        Ok(ExportedPathArchive {
            resolved_path: canonical.to_string_lossy().into_owned(),
            entry_kind,
            files_count,
            uncompressed_bytes,
            archive_bytes: gz_buf,
        })
    })
    .await
    .map_err(|e| WorkerError::Process(format!("export_local_path_archive join failed: {e}")))?
}

/// Safely unpack a gzip-compressed tar archive exported by [`export_local_path_archive`] onto the
/// local filesystem at `target_path`, strictly rejecting any path traversal or unsafe link entries.
pub async fn apply_local_path_archive(
    target_path: &str,
    entry_kind: &str,
    archive_bytes: &[u8],
) -> Result<AppliedPathArchive> {
    let trimmed = target_path.trim().to_string();
    if trimmed.is_empty() {
        return Err(WorkerError::InvalidArgument(
            "target_path must not be empty".into(),
        ));
    }
    let kind = entry_kind.trim().to_ascii_lowercase();
    let bytes = archive_bytes.to_vec();

    tokio::task::spawn_blocking(move || {
        let dst = expand_home_prefix(&trimmed);
        if dst == Path::new("/") {
            return Err(WorkerError::InvalidArgument(
                "refusing to unpack into filesystem root '/'".into(),
            ));
        }

        let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
        let mut archive = tar::Archive::new(decoder);
        let mut files_extracted = 0usize;
        let mut bytes_extracted = 0u64;

        if kind == "file" {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    WorkerError::Process(format!(
                        "failed creating parent dir '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
            let entries = archive
                .entries()
                .map_err(|e| WorkerError::Process(format!("read tar entries failed: {e}")))?;
            for entry_res in entries {
                let mut entry = entry_res
                    .map_err(|e| WorkerError::Process(format!("tar entry error: {e}")))?;
                let etype = entry.header().entry_type();
                if !etype.is_file() {
                    continue;
                }
                let raw_path = entry
                    .path()
                    .map_err(|e| WorkerError::Process(format!("tar entry path error: {e}")))?;
                let _ = validate_safe_archive_rel_path(&raw_path)?;
                let mode = entry.header().mode().ok();
                let mut out_file = std::fs::File::create(&dst).map_err(|e| {
                    WorkerError::Process(format!("create target file '{}': {e}", dst.display()))
                })?;
                let copied = std::io::copy(&mut entry, &mut out_file).map_err(|e| {
                    WorkerError::Process(format!("write target file '{}': {e}", dst.display()))
                })?;
                #[cfg(unix)]
                if let Some(m) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(m & 0o777));
                }
                bytes_extracted = bytes_extracted.saturating_add(copied);
                files_extracted += 1;
                break;
            }
        } else {
            std::fs::create_dir_all(&dst).map_err(|e| {
                WorkerError::Process(format!("create target dir '{}': {e}", dst.display()))
            })?;
            let entries = archive
                .entries()
                .map_err(|e| WorkerError::Process(format!("read tar entries failed: {e}")))?;
            for entry_res in entries {
                let mut entry = entry_res
                    .map_err(|e| WorkerError::Process(format!("tar entry error: {e}")))?;
                let etype = entry.header().entry_type();
                if etype.is_symlink() || etype.is_hard_link() {
                    return Err(WorkerError::InvalidArgument(
                        "symlinks/hardlinks are rejected in path sync archives".into(),
                    ));
                }
                let raw_path = entry
                    .path()
                    .map_err(|e| WorkerError::Process(format!("tar entry path error: {e}")))?;
                let clean_rel = validate_safe_archive_rel_path(&raw_path)?;
                let out_path = dst.join(clean_rel);
                if etype.is_dir() {
                    std::fs::create_dir_all(&out_path).map_err(|e| {
                        WorkerError::Process(format!("create subdir '{}': {e}", out_path.display()))
                    })?;
                    continue;
                }
                if !etype.is_file() {
                    continue;
                }
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        WorkerError::Process(format!("create parent '{}': {e}", parent.display()))
                    })?;
                }
                let mode = entry.header().mode().ok();
                let mut out_file = std::fs::File::create(&out_path).map_err(|e| {
                    WorkerError::Process(format!("create file '{}': {e}", out_path.display()))
                })?;
                let copied = std::io::copy(&mut entry, &mut out_file).map_err(|e| {
                    WorkerError::Process(format!("write file '{}': {e}", out_path.display()))
                })?;
                #[cfg(unix)]
                if let Some(m) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(m & 0o777));
                }
                bytes_extracted = bytes_extracted.saturating_add(copied);
                files_extracted += 1;
            }
        }

        let resolved_path = std::fs::canonicalize(&dst)
            .unwrap_or(dst)
            .to_string_lossy()
            .into_owned();
        Ok(AppliedPathArchive {
            resolved_path,
            entry_kind: if kind == "file" {
                "file".to_string()
            } else {
                "directory".to_string()
            },
            files_extracted,
            bytes_extracted,
        })
    })
    .await
    .map_err(|e| WorkerError::Process(format!("apply_local_path_archive join failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo_dir(prefix: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "anvil-sync-test-{prefix}-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    async fn git_commit_all(dir: &Path, msg: &str) {
        git_ok(dir, &["add", "-A"]).await.unwrap();
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .args(["commit", "-m", msg])
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn full_and_incremental_bundle_sync_preserves_dirty_edits_history_and_gitignored_caches() {
        let src = temp_repo_dir("src");
        let dst = temp_repo_dir("dst");

        // 1. Initialize source repo on `main` with tracked files + `.gitignore`
        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(src.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(src.join("README.md"), "v1\n").unwrap();
        std::fs::write(src.join("keep.txt"), "initial\n").unwrap();
        std::fs::write(src.join("delete_me.txt"), "will be deleted\n").unwrap();
        git_commit_all(&src, "initial commit").await;
        let orig_head = git_ok(&src, &["rev-parse", "HEAD"]).await.unwrap().trim().to_string();

        // 2. Make dirty working-tree edits: modify tracked, delete tracked, add untracked, AND add gitignored build cache!
        std::fs::write(src.join("README.md"), "v2 dirty edit\n").unwrap();
        std::fs::remove_file(src.join("delete_me.txt")).unwrap();
        std::fs::write(src.join("untracked_feature.rs"), "pub fn hi() {}\n").unwrap();
        std::fs::create_dir_all(src.join("target")).unwrap();
        std::fs::write(src.join("target/big_cache.bin"), "ignored-build-artifact").unwrap();

        let src_status_before = git_ok(&src, &["status", "--short", "--untracked-files=all"])
            .await
            .unwrap();

        // 3. Export bundle from source -> MUST NOT touch source HEAD or git status!
        let exported = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-wsl",
            &[],
            true,
        )
        .await
        .expect("export bundle");
        assert!(!exported.empty_repo);
        assert!(exported.has_dirty_snapshot);
        assert!(!exported.bundle_bytes.is_empty());
        assert_eq!(exported.branch.as_deref(), Some("main"));
        assert_eq!(exported.head_commit.as_deref(), Some(orig_head.as_str()));

        let src_head_after = git_ok(&src, &["rev-parse", "HEAD"]).await.unwrap().trim().to_string();
        let src_status_after = git_ok(&src, &["status", "--short", "--untracked-files=all"])
            .await
            .unwrap();
        assert_eq!(src_head_after, orig_head, "export must never move source HEAD");
        assert_eq!(src_status_after, src_status_before, "export must never alter source index or working tree");

        // 4. Apply bundle onto fresh target node!
        let applied = apply_local_repo_bundle(
            &dst.to_string_lossy(),
            exported.branch.as_deref(),
            exported.head_commit.as_deref(),
            exported.sync_ref.as_deref(),
            exported.sync_commit.as_deref(),
            exported.has_dirty_snapshot,
            exported.empty_repo,
            &exported.bundle_bytes,
        )
        .await
        .expect("apply bundle on dst");

        assert!(applied.dirty_restored);
        assert_eq!(applied.branch.as_deref(), Some("main"));
        assert_eq!(applied.head_commit.as_deref(), Some(orig_head.as_str()));
        assert_eq!(std::fs::read_to_string(dst.join("README.md")).unwrap(), "v2 dirty edit\n");
        assert_eq!(std::fs::read_to_string(dst.join("untracked_feature.rs")).unwrap(), "pub fn hi() {}\n");
        assert!(!dst.join("delete_me.txt").exists(), "deleted tracked file must stay deleted on target");
        assert!(!dst.join("target/big_cache.bin").exists(), "gitignored artifacts must NOT be transferred");

        // Verify target git log has ZERO WIP commits (exact same single commit as source)!
        let dst_log = git_ok(&dst, &["log", "--oneline"]).await.unwrap();
        assert_eq!(dst_log.lines().count(), 1, "target git log must stay clean: {dst_log}");

        // 5. Put a local gitignored cache on target, then run an unchanged repeat sync -> 0 bytes transferred & cache preserved!
        std::fs::create_dir_all(dst.join("target")).unwrap();
        std::fs::write(dst.join("target/dst_cached.o"), "keep-me").unwrap();
        let dst_state = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        assert!(!dst_state.known_oids.is_empty());

        let noop_export = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-wsl",
            &dst_state.known_oids,
            true,
        )
        .await
        .expect("noop incremental export");
        assert!(noop_export.skipped_up_to_date, "unchanged sync should transfer 0 bytes");
        assert!(noop_export.bundle_bytes.is_empty());

        // 6. Now make a NEW edit on dst (simulating builder running on archlinux/mac) and sync BACK to src!
        std::fs::write(dst.join("ios_view.swift"), "struct AppView {}\n").unwrap();
        git_commit_all(&dst, "add ios view on target").await;

        let src_state = inspect_local_repo_state(&src.to_string_lossy()).await.unwrap();
        let back_export = export_local_repo_bundle(
            &dst.to_string_lossy(),
            "node-mac",
            &src_state.known_oids,
            true,
        )
        .await
        .expect("incremental return bundle");
        assert!(back_export.incremental, "return sync must use incremental delta bundle");
        assert!(!back_export.has_dirty_snapshot);
        assert!(!back_export.bundle_bytes.is_empty());

        let back_applied = apply_local_repo_bundle(
            &src.to_string_lossy(),
            back_export.branch.as_deref(),
            back_export.head_commit.as_deref(),
            back_export.sync_ref.as_deref(),
            back_export.sync_commit.as_deref(),
            back_export.has_dirty_snapshot,
            back_export.empty_repo,
            &back_export.bundle_bytes,
        )
        .await
        .expect("apply return bundle on src");
        assert!(!back_applied.dirty_restored);
        assert_eq!(std::fs::read_to_string(src.join("ios_view.swift")).unwrap(), "struct AppView {}\n");
        assert_eq!(
            std::fs::read_to_string(src.join("target/big_cache.bin")).unwrap(),
            "ignored-build-artifact",
            "gitignored local build cache must survive round-trip sync!"
        );

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[tokio::test]
    async fn unborn_and_empty_repos_replicate_cleanly() {
        let src_empty = temp_repo_dir("empty-src");
        let dst_empty = temp_repo_dir("empty-dst");
        git_ok(&src_empty, &["init", "-b", "main"]).await.unwrap();

        let exp_empty = export_local_repo_bundle(&src_empty.to_string_lossy(), "node-a", &[], true)
            .await
            .unwrap();
        assert!(exp_empty.empty_repo);
        let app_empty = apply_local_repo_bundle(
            &dst_empty.to_string_lossy(),
            exp_empty.branch.as_deref(),
            None,
            None,
            None,
            false,
            true,
            &[],
        )
        .await
        .unwrap();
        assert!(Path::new(&app_empty.resolved_path).join(".git").is_dir());

        // Now add an uncommitted file to the unborn repo (still 0 commits!) and replicate!
        std::fs::write(src_empty.join("draft.txt"), "hello unborn\n").unwrap();
        let exp_unborn = export_local_repo_bundle(&src_empty.to_string_lossy(), "node-a", &[], true)
            .await
            .unwrap();
        assert!(!exp_unborn.empty_repo);
        assert!(exp_unborn.head_commit.is_none());
        assert!(exp_unborn.has_dirty_snapshot);
        assert!(!exp_unborn.bundle_bytes.is_empty());

        let app_unborn = apply_local_repo_bundle(
            &dst_empty.to_string_lossy(),
            exp_unborn.branch.as_deref(),
            exp_unborn.head_commit.as_deref(),
            exp_unborn.sync_ref.as_deref(),
            exp_unborn.sync_commit.as_deref(),
            exp_unborn.has_dirty_snapshot,
            exp_unborn.empty_repo,
            &exp_unborn.bundle_bytes,
        )
        .await
        .unwrap();
        assert!(app_unborn.dirty_restored);
        assert_eq!(std::fs::read_to_string(dst_empty.join("draft.txt")).unwrap(), "hello unborn\n");
        // HEAD on dst remains unborn (no fake commit!)
        assert!(git_ok(&dst_empty, &["rev-parse", "--verify", "HEAD"]).await.is_err());

        let _ = std::fs::remove_dir_all(&src_empty);
        let _ = std::fs::remove_dir_all(&dst_empty);
    }

    #[tokio::test]
    async fn tar_gz_path_archive_roundtrips_dirs_and_files_and_skips_build_artifacts() {
        let src = temp_repo_dir("archive-src");
        let dst = temp_repo_dir("archive-dst");
        let _ = std::fs::remove_dir_all(&dst);

        std::fs::create_dir_all(src.join("crates/demo/src")).unwrap();
        std::fs::create_dir_all(src.join("target/debug")).unwrap();
        std::fs::write(src.join("crates/demo/src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        std::fs::write(src.join("target/debug/huge.bin"), "skip-me").unwrap();

        let exported = export_local_path_archive(
            &src.to_string_lossy(),
            true,
            DEFAULT_MAX_PATH_ARCHIVE_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(exported.entry_kind, "directory");
        assert_eq!(exported.files_count, 1);
        assert!(!exported.archive_bytes.is_empty());

        let applied = apply_local_path_archive(
            &dst.to_string_lossy(),
            &exported.entry_kind,
            &exported.archive_bytes,
        )
        .await
        .unwrap();
        assert_eq!(applied.files_extracted, 1);
        assert_eq!(
            std::fs::read_to_string(dst.join("crates/demo/src/lib.rs")).unwrap(),
            "pub fn ok() -> bool { true }\n"
        );
        assert!(
            !dst.join("target/debug/huge.bin").exists(),
            "build artifact directory must be excluded when exclude_build_artifacts=true"
        );

        // Single-file roundtrip
        let single_src = src.join("crates/demo/src/lib.rs");
        let single_dst = dst.join("copied/lib_copy.rs");
        let exp_file = export_local_path_archive(
            &single_src.to_string_lossy(),
            true,
            DEFAULT_MAX_PATH_ARCHIVE_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(exp_file.entry_kind, "file");
        let app_file = apply_local_path_archive(
            &single_dst.to_string_lossy(),
            &exp_file.entry_kind,
            &exp_file.archive_bytes,
        )
        .await
        .unwrap();
        assert_eq!(app_file.files_extracted, 1);
        assert_eq!(
            std::fs::read_to_string(&single_dst).unwrap(),
            "pub fn ok() -> bool { true }\n"
        );

        // Path traversal guard check
        assert!(validate_safe_archive_rel_path(Path::new("../escape.txt")).is_err());
        assert!(validate_safe_archive_rel_path(Path::new("/etc/passwd")).is_err());

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[tokio::test]
    async fn anv02_zero_byte_sync_preserves_destination_edits_and_surfaces_conflicts() {
        let src = temp_repo_dir("anv02-src");
        let dst = temp_repo_dir("anv02-dst");

        // 1. Initialize source repo and perform clean initial sync to destination.
        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(src.join("tracked.txt"), "baseline-v1\n").unwrap();
        git_commit_all(&src, "initial commit").await;

        let init_exp = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &[], true)
            .await
            .expect("initial export");
        let init_app = apply_local_repo_bundle(
            &dst.to_string_lossy(),
            init_exp.branch.as_deref(),
            init_exp.head_commit.as_deref(),
            init_exp.sync_ref.as_deref(),
            init_exp.sync_commit.as_deref(),
            init_exp.has_dirty_snapshot,
            init_exp.empty_repo,
            &init_exp.bundle_bytes,
        )
        .await
        .expect("initial apply");
        assert!(init_app.conflict.is_none());
        let baseline_head = init_app.head_commit.clone();
        let baseline_tree_oid = init_app.working_tree_oid.clone();

        // 2. Make destination-only modifications (modified tracked file + brand new untracked file).
        std::fs::write(dst.join("tracked.txt"), "destination-only-change\n").unwrap();
        std::fs::write(dst.join("dst_untracked.txt"), "precious-local-draft\n").unwrap();

        // 3. Source is UNCHANGED -> incremental bundle transfers ZERO bytes!
        let dst_state = inspect_local_repo_state(&dst.to_string_lossy())
            .await
            .expect("inspect dst");
        let zero_exp = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-a",
            &dst_state.known_oids,
            true,
        )
        .await
        .expect("zero-byte export");
        assert!(
            zero_exp.bundle_bytes.is_empty() && zero_exp.skipped_up_to_date,
            "ANV-02 repro: unchanged source must produce a 0-byte bundle"
        );

        let src_state = inspect_local_repo_state(&src.to_string_lossy())
            .await
            .expect("inspect src");
        let opts = ApplyRepoBundleOptions {
            project_id: Some("anv02-proj".into()),
            source_worker: Some("node-a".into()),
            source_label: Some("wsl".into()),
            source_path: Some(src.to_string_lossy().to_string()),
            target_worker: Some("node-b".into()),
            target_label: Some("arch".into()),
            source_tree_oid: src_state.working_tree_oid.clone(),
            baseline_head: baseline_head.clone(),
            baseline_tree_oid: baseline_tree_oid.clone(),
            force_overwrite: false,
            create_backup_ref: false,
            skipped_up_to_date: true,
            ..ApplyRepoBundleOptions::default()
        };

        let guarded = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            zero_exp.branch.as_deref(),
            zero_exp.head_commit.as_deref(),
            zero_exp.sync_ref.as_deref(),
            zero_exp.sync_commit.as_deref(),
            zero_exp.has_dirty_snapshot,
            zero_exp.empty_repo,
            &zero_exp.bundle_bytes,
            opts.clone(),
        )
        .await
        .expect("conflict-guarded apply");

        let conflict = guarded
            .conflict
            .expect("ANV-02: 0-byte sync over dirty destination MUST surface a conflict");
        assert!(
            conflict.files.iter().any(|f| f.path == "tracked.txt"),
            "ANV-02: conflict must report modified tracked.txt: {:?}",
            conflict.files
        );
        assert!(
            conflict.files.iter().any(|f| f.path == "dst_untracked.txt"),
            "ANV-02: conflict must report untracked dst_untracked.txt: {:?}",
            conflict.files
        );
        // Destination work MUST be 100% preserved!
        assert_eq!(
            std::fs::read_to_string(dst.join("tracked.txt")).unwrap(),
            "destination-only-change\n",
            "ANV-02: destination tracked edit must NOT be destroyed"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("dst_untracked.txt")).unwrap(),
            "precious-local-draft\n",
            "ANV-02: destination untracked file must NOT be deleted"
        );

        // 4. Explicit resolution (`force_overwrite + create_backup_ref`) preserves backup ref before overwriting.
        let mut resolve_opts = opts;
        resolve_opts.force_overwrite = true;
        resolve_opts.create_backup_ref = true;
        let resolved = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            zero_exp.branch.as_deref(),
            zero_exp.head_commit.as_deref(),
            zero_exp.sync_ref.as_deref(),
            zero_exp.sync_commit.as_deref(),
            zero_exp.has_dirty_snapshot,
            zero_exp.empty_repo,
            &zero_exp.bundle_bytes,
            resolve_opts,
        )
        .await
        .expect("backup and apply resolution");
        assert!(resolved.conflict.is_none());
        let backup_ref = resolved
            .backup_ref
            .expect("ANV-02: explicit resolution must save refs/anvil/backup/* ref");
        assert!(backup_ref.starts_with("refs/anvil/backup/"));
        let backup_files = git_ok(&dst, &["ls-tree", "-r", "--name-only", &backup_ref])
            .await
            .expect("inspect backup ref tree");
        assert!(backup_files.contains("dst_untracked.txt"));
        assert_eq!(
            std::fs::read_to_string(dst.join("tracked.txt")).unwrap(),
            "baseline-v1\n"
        );

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }
}
