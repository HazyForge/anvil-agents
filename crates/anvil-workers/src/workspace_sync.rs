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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anvil_projects::{ProjectId, WorkerId};
use anvil_protocol::{
    WorkspaceDirtyFile, WorkspaceSyncConflictDto, WorkspaceSyncConflictFileDto,
};
use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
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
    #[serde(default)]
    pub has_staged_changes: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub integrity_issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_toolchains: Vec<String>,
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
    /// Authoritative source `refs/heads/*` map (`branch -> commit_oid`) for ref preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_branch_refs: BTreeMap<String, String>,
    /// Authoritative source `refs/tags/*` map (`tag -> object_oid`) for tag preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_tag_refs: BTreeMap<String, String>,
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
    /// Authoritative source `refs/heads/*` map (`branch -> commit_oid`) for ref preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_branch_refs: BTreeMap<String, String>,
    /// Authoritative source `refs/tags/*` map (`tag -> object_oid`) for tag preflight even on 0-byte bundles (ANV-26).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_tag_refs: BTreeMap<String, String>,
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

// Only the documented "false" status of a predicate is a negative result.
// Spawn failures, repository errors and invalid objects must stop preflight.
async fn git_predicate(dir: &Path, args: &[&str]) -> Result<bool> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(WorkerError::Process(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ))),
    }
}

async fn inspect_head(dir: &Path) -> Result<(Option<String>, Option<String>, Option<String>)> {
    let branch = if git_predicate(dir, &["symbolic-ref", "-q", "HEAD"]).await? {
        let reference = git_ok(dir, &["symbolic-ref", "HEAD"]).await?;
        let short = git_ok(dir, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim()
            .to_string();
        if !git_predicate(dir, &["show-ref", "--quiet", "--verify", reference.trim()]).await? {
            return Ok((Some(short), None, None));
        }
        Some(short)
    } else {
        None
    };
    let commit = git_ok(dir, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let tree = git_ok(dir, &["rev-parse", "--verify", "HEAD^{tree}"]).await?;
    Ok((branch, Some(commit.trim().into()), Some(tree.trim().into())))
}

async fn is_work_tree(dir: &Path) -> Result<bool> {
    let out = Command::new("git")
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .await?;
    if out.status.success() {
        return Ok(out.stdout.starts_with(b"true"));
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if err.contains("not a git repository") && !dir.join(".git").try_exists()? {
        return Ok(false);
    }
    Err(WorkerError::Process(format!("git preflight: {err}")))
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
            has_staged_changes: false,
            integrity_issues: vec!["workspace directory does not exist".to_string()],
            detected_toolchains: Vec::new(),
        });
    }

    let is_git = is_work_tree(&p).await?;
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
            has_staged_changes: false,
            integrity_issues: vec!["directory is not a valid git working tree".to_string()],
            detected_toolchains: detect_workspace_manifest_toolchains(&p),
        });
    }

    let (branch, head_commit, head_tree) = inspect_head(&p).await?;
    let dirty_files = inspect_dirty_files(&p).await?;
    let staged_files = inspect_staged_files(&p).await?;
    let real_index = inspect_real_index_state(&p, head_tree.as_deref()).await?;
    let has_staged_changes = !staged_files.is_empty() || real_index.differs_from_head;
    let is_dirty = !dirty_files.is_empty() || has_staged_changes;
    let changed_files_count = dirty_files.len();
    let working_tree_oid =
        Some(capture_working_tree_oid_readonly(&p, head_commit.is_some()).await?);
    let integrity_issues = inspect_repo_integrity_issues(&p, head_commit.is_some()).await;

    let mut known_set: BTreeSet<String> = BTreeSet::new();
    let mut latest_sync_commit: Option<String> = None;
    { let refs_raw = git_ok(
        &p,
        &[
            "for-each-ref",
            "--format=%(refname) %(objecttype) %(objectname)",
            "refs/heads",
            "refs/tags",
            "refs/anvil/sync",
        ],
    )
    .await?;
        for line in refs_raw.lines() {
            let mut parts = line.split_whitespace();
            let Some(refname) = parts.next() else {
                continue;
            };
            let Some(obj_type) = parts.next() else {
                continue;
            };
            let Some(oid) = parts.next() else {
                continue;
            };
            if is_valid_oid(oid) {
                if refname.starts_with("refs/anvil/sync/") {
                    latest_sync_commit = Some(oid.to_string());
                }
                // Record commit OIDs AND annotated tag object OIDs so source knows which
                // annotated tag objects already exist on destination (ANV-26).
                if obj_type == "commit" || obj_type == "tag" {
                    known_set.insert(oid.to_string());
                }
            }
        }
    }
    if let Some(ref h) = head_commit {
        known_set.insert(h.clone());
    }

    let detected_toolchains = detect_workspace_manifest_toolchains(&p);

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
        has_staged_changes,
        integrity_issues,
        detected_toolchains,
    })
}

/// Detect build/runtime toolchains required by project manifest files in `repo_dir` (AA-008 / AA-014).
pub fn detect_workspace_manifest_toolchains(repo_dir: &Path) -> Vec<String> {
    let mut tools = BTreeSet::<String>::new();
    if repo_dir.join("Cargo.toml").is_file() {
        tools.insert("rust".to_string());
    }
    if repo_dir.join("package.json").is_file() {
        tools.insert("node".to_string());
    }
    if repo_dir.join("pyproject.toml").is_file()
        || repo_dir.join("requirements.txt").is_file()
        || repo_dir.join("setup.py").is_file()
        || repo_dir.join("setup.cfg").is_file()
        || repo_dir.join("Pipfile").is_file()
    {
        tools.insert("python".to_string());
    }
    if repo_dir.join("go.mod").is_file() {
        tools.insert("go".to_string());
    }
    if repo_dir.join("Package.swift").is_file() {
        tools.insert("swift".to_string());
    }
    if let Ok(entries) = std::fs::read_dir(repo_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".py") {
                tools.insert("python".to_string());
            } else if name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace") {
                tools.insert("xcode".to_string());
                tools.insert("macos".to_string());
            }
        }
    }
    tools.into_iter().collect()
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

    let is_git = is_work_tree(&repo_dir).await?;
    if !is_git {
        return Err(WorkerError::InvalidArgument(format!(
            "source workspace `{resolved_path}` is not a git repository"
        )));
    }

    let (branch, head_commit, head_tree) = inspect_head(&repo_dir).await?;
    inspect_real_index_state(&repo_dir, head_tree.as_deref()).await?;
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

    // Collect all refs + tip OIDs + authoritative ref maps to include in the bundle (ANV-26).
    let mut bundle_refs: Vec<String> = Vec::new();
    let mut tip_oids: BTreeSet<String> = BTreeSet::new();
    let mut source_branch_refs: BTreeMap<String, String> = BTreeMap::new();
    let mut source_tag_refs: BTreeMap<String, String> = BTreeMap::new();
    let mut annotated_tag_oids: BTreeSet<String> = BTreeSet::new();

    { let heads_raw = git_ok(
        &repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objecttype) %(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .await?;
        for line in heads_raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(obj_type), Some(oid)) = (parts.next(), parts.next(), parts.next())
            {
                bundle_refs.push(r.to_string());
                if is_valid_oid(oid) {
                    tip_oids.insert(oid.to_string());
                    if let Some(br) = r.strip_prefix("refs/heads/") {
                        source_branch_refs.insert(br.to_string(), oid.to_string());
                    } else if let Some(tag) = r.strip_prefix("refs/tags/") {
                        source_tag_refs.insert(tag.to_string(), oid.to_string());
                        if obj_type == "tag" {
                            annotated_tag_oids.insert(oid.to_string());
                        }
                    }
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
            source_branch_refs,
            source_tag_refs,
        });
    }

    // Fast-path: if target already holds every single tip commit AND annotated tag object we want to send,
    // skip bundling (0 bytes) while STILL returning authoritative source_branch_refs & source_tag_refs
    // so destination can preflight/apply ref-only updates & catch ref collisions (ANV-26)!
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
            source_branch_refs,
            source_tag_refs,
        });
    }

    // Filter target's exclude_oids strictly to commit objects actually present in our local object DB.
    let mut valid_exclusions: Vec<String> = Vec::new();
    for oid in exclude_oids {
        if is_valid_oid(oid)
            && git_ok(&repo_dir, &["cat-file", "-t", oid])
                .await
                .map(|t| t.trim() == "commit")
                .unwrap_or(false)
        {
            valid_exclusions.push(format!("^{oid}"));
        }
    }

    let missing_annotated_tag = annotated_tag_oids
        .iter()
        .any(|oid| !exclude_set.contains(oid.as_str()));

    let tmp_bundle =
        std::env::temp_dir().join(format!("anvil-repo-{}.bundle", Uuid::new_v4().simple()));
    let _ = std::fs::remove_file(&tmp_bundle);

    let mut incremental = false;
    let mut skipped_up_to_date = false;
    let mut created_ok = false;

    if !valid_exclusions.is_empty() && !missing_annotated_tag {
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
        source_branch_refs,
        source_tag_refs,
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
    tokio::fs::create_dir_all(&p).await?;

    // M10: Serialize concurrent bundle applications targeting the same canonical repo path
    // so git refs, index, and working-tree mutations never race.
    let _repo_sync_guard = repo_sync_mutex(&p).lock_owned().await;

    let existed_dir = p.is_dir();
    let target_existed_git = existed_dir && is_work_tree(&p).await?;

    // Protect pre-existing non-git target directories containing local files from being
    // initialized and wiped by `git clean -fd` (AA-001).
    if existed_dir && !target_existed_git && (!options.force_overwrite || options.create_backup_ref)
    {
        let existing_entries = list_non_git_dir_entries(&p, 64);
        if !existing_entries.is_empty() {
            let resolved_path = std::fs::canonicalize(&p)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned();
            let conflict_files = existing_entries
                .iter()
                .map(|rel| WorkspaceSyncConflictFileDto {
                    path: rel.clone(),
                    conflict_kind: "destination_untracked".to_string(),
                    source_status: None,
                    target_status: Some("preexisting_non_git".to_string()),
                })
                .collect::<Vec<_>>();
            let conflict = WorkspaceSyncConflictDto {
                conflict_id: format!("sync-conflict-{}", Uuid::new_v4().simple()),
                project_id: options.project_id.unwrap_or_default(),
                source_worker: options.source_worker.unwrap_or_default(),
                source_label: options.source_label.unwrap_or_default(),
                source_path: options.source_path.unwrap_or_default(),
                target_worker: options.target_worker.unwrap_or_default(),
                target_label: options.target_label.unwrap_or_default(),
                target_path: resolved_path.clone(),
                source_branch: branch.map(ToString::to_string),
                target_branch: None,
                source_head: head_commit.map(ToString::to_string),
                target_head: None,
                baseline_head: options.baseline_head.clone(),
                baseline_tree_oid: options.baseline_tree_oid.clone(),
                source_tree_oid: options.source_tree_oid.clone(),
                target_tree_oid: None,
                reason: format!(
                    "destination directory already contains {} pre-existing file(s) and is not a git repository",
                    existing_entries.len()
                ),
                destination_commits_ahead: 0,
                files: conflict_files,
                detected_at: Utc::now(),
            };
            return Ok(AppliedRepoBundle {
                resolved_path,
                branch: None,
                head_commit: None,
                sync_commit: None,
                working_tree_oid: None,
                dirty_restored: false,
                restored_files_count: 0,
                skipped_no_op: true,
                backup_ref: None,
                conflict: Some(conflict),
            });
        }
    }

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

    // M10: Recover from any prior interrupted `read-tree --reset -u` -> `reset --mixed` crash
    // before inspecting `.git/index`, so wedged staged entries from a crashed sync are restored
    // cleanly to HEAD without raising false staged-index conflicts.
    if target_existed_git {
        recover_interrupted_sync_sentinel(&repo_dir).await?;
    }

    // M10: Isolate each sync's fetched refs under a unique UUID prefix so concurrent or
    // interrupted syncs never collide or delete each other's incoming refs.
    let incoming_prefix = format!("refs/anvil/incoming/{}", Uuid::new_v4().simple());

    let result = apply_staged_bundle(
        resolved_path,
        target_existed_git,
        branch,
        head_commit,
        sync_ref,
        sync_commit,
        has_dirty_snapshot,
        empty_repo,
        bundle_bytes,
        options,
        &incoming_prefix,
    )
    .await;
    // All error paths (including a partially successful fetch) converge here.
    cleanup_incoming_refs_prefix(&repo_dir, &incoming_prefix).await?;
    result
}

#[allow(clippy::too_many_arguments)]
async fn apply_staged_bundle(
    resolved_path: String,
    target_existed_git: bool,
    branch: Option<&str>,
    head_commit: Option<&str>,
    sync_ref: Option<&str>,
    sync_commit: Option<&str>,
    has_dirty_snapshot: bool,
    empty_repo: bool,
    bundle_bytes: &[u8],
    options: ApplyRepoBundleOptions,
    incoming_prefix: &str,
) -> Result<AppliedRepoBundle> {
    let repo_dir = PathBuf::from(&resolved_path);
    // Inspect target's live state BEFORE mutating any branch, ref, index, or working-tree file.
    let (target_branch_before, target_head_before, target_head_tree_before) = if target_existed_git
    {
        inspect_head(&repo_dir).await?
    } else {
        (None, None, None)
    };
    let target_dirty_before = if target_existed_git {
        inspect_dirty_files(&repo_dir).await?
    } else {
        Vec::new()
    };
    let target_staged_before = if target_existed_git {
        inspect_staged_files(&repo_dir).await?
    } else {
        Vec::new()
    };
    // ANV-25: Inspect and compare the REAL Git index separately from HEAD and working disk!
    let target_real_index_before = if target_existed_git {
        inspect_real_index_state(&repo_dir, target_head_tree_before.as_deref()).await?
    } else {
        RealIndexState::default()
    };
    let target_has_unmerged = !target_real_index_before.unmerged_paths.is_empty();
    let target_has_staged_changes =
        !target_staged_before.is_empty() || target_real_index_before.differs_from_head;
    let target_tree_before = if target_existed_git {
        Some(capture_working_tree_oid_readonly(&repo_dir, target_head_before.is_some()).await?)
    } else {
        None
    };

    // Fetch bundle objects into isolated `refs/anvil/incoming/<uuid>/*` namespaces ONLY (zero mutation
    // to HEAD, refs/heads/*, refs/tags/*, index, or working tree).
    let mut fetched = FetchedBundleRefs::default();
    if !empty_repo && !bundle_bytes.is_empty() {
        let tmp_bundle = std::env::temp_dir().join(format!(
            "anvil-apply-{}.bundle",
            Uuid::new_v4().simple()
        ));
        tokio::fs::write(&tmp_bundle, bundle_bytes).await?;

        let apply_res =
            fetch_bundle_into_incoming(&repo_dir, &tmp_bundle, incoming_prefix).await;
        let _ = std::fs::remove_file(&tmp_bundle);
        fetched = match apply_res {
            Ok(f) => f,
            Err(err) => {
                return Err(err);
            }
        };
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
            let incoming_sync_ref = incoming_sync_ref_name(incoming_prefix, sref);
            git_ok(&repo_dir, &["rev-parse", "--verify", &incoming_sync_ref])
                .await
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| is_valid_oid(s))
        } else {
            None
        }
    } else {
        None
    };

    if has_dirty_snapshot && effective_sync_oid.is_none() {
        return Err(WorkerError::Process("missing dirty snapshot object".into()));
    }
    for oid in target_head_oid.iter().chain(effective_sync_oid.iter()) {
        git_ok(&repo_dir, &["cat-file", "-e", &format!("{oid}^{{tree}}")]).await?;
    }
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

    // Merge incoming ref manifest from both bundle refs AND explicit source ref maps so
    // ref-only updates & collisions pointing to already-known commits are always preflighted (ANV-26).
    let mut incoming_heads: BTreeMap<String, String> = BTreeMap::new();
    for (br_name, oid) in &options.source_branch_refs {
        if is_valid_oid(oid) {
            incoming_heads.insert(br_name.clone(), oid.clone());
        }
    }
    for (br_name, oid) in &fetched.heads {
        if is_valid_oid(oid) {
            incoming_heads.insert(br_name.clone(), oid.clone());
        }
    }
    let mut incoming_tags: BTreeMap<String, String> = BTreeMap::new();
    for (tag_name, oid) in &options.source_tag_refs {
        if is_valid_oid(oid) {
            incoming_tags.insert(tag_name.clone(), oid.clone());
        }
    }
    for (tag_name, oid) in &fetched.tags {
        if is_valid_oid(oid) {
            incoming_tags.insert(tag_name.clone(), oid.clone());
        }
    }

    // Collect existing destination branches & tags once for complete preflight + D/F collision checks (ANV-26).
    let mut dest_existing_heads: BTreeMap<String, String> = BTreeMap::new();
    let mut dest_existing_tags: BTreeMap<String, String> = BTreeMap::new();
    if target_existed_git {
        let raw = git_ok(
            &repo_dir,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/tags",
            ],
        )
        .await?;
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next())
                && is_valid_oid(oid)
            {
                if let Some(br) = r.strip_prefix("refs/heads/") {
                    dest_existing_heads.insert(br.to_string(), oid.to_string());
                } else if let Some(tag) = r.strip_prefix("refs/tags/") {
                    dest_existing_tags.insert(tag.to_string(), oid.to_string());
                }
            }
        }
    }

    // Preflight EVERY affected branch & tag BEFORE fast-pathing or mutating ANY ref so local commits
    // on inactive branches (including target_branch when HEAD is elsewhere!) or changed lightweight /
    // annotated tags are never silently moved (ANV-26).
    let mut diverged_other_branches: Vec<(String, String, String, usize)> = Vec::new();
    let mut diverged_tags: Vec<(String, String, String)> = Vec::new();
    let mut df_ref_collisions: Vec<(String, String)> = Vec::new();
    let mut other_refs_need_update = false;
    if target_existed_git {
        for (br_name, incoming_oid) in &incoming_heads {
            // Check D/F ref collision against existing destination branches (e.g. `foo` vs `foo/bar`).
            for existing_br in dest_existing_heads.keys() {
                if refs_have_df_collision(existing_br, br_name) {
                    df_ref_collisions.push((
                        format!("refs/heads/{br_name}"),
                        format!("refs/heads/{existing_br}"),
                    ));
                }
            }
            // Only skip HEAD's currently checked-out branch when it equals target_branch (handled by HEAD check below).
            // If destination HEAD is on a DIFFERENT branch or detached, `refs/heads/{target_branch}` MUST be preflighted!
            let is_currently_checked_out_target = target_branch.as_deref() == Some(br_name.as_str())
                && target_branch_before.as_deref() == Some(br_name.as_str());
            if is_currently_checked_out_target {
                continue;
            }
            match dest_existing_heads.get(br_name) {
                Some(dest_oid) if dest_oid == incoming_oid => {}
                Some(dest_oid) => {
                    let is_ff = git_predicate(
                        &repo_dir,
                        &["merge-base", "--is-ancestor", dest_oid, incoming_oid],
                    )
                    .await?;
                    if is_ff {
                        other_refs_need_update = true;
                    } else {
                        let ahead = git_ok(
                            &repo_dir,
                            &[
                                "rev-list",
                                "--count",
                                &format!("{incoming_oid}..{dest_oid}"),
                            ],
                        )
                        .await?
                        .trim()
                        .parse::<usize>()
                        .map_err(|e| WorkerError::Process(e.to_string()))?
                        .max(1);
                        diverged_other_branches.push((
                            br_name.clone(),
                            dest_oid.clone(),
                            incoming_oid.clone(),
                            ahead,
                        ));
                    }
                }
                None => {
                    other_refs_need_update = true;
                }
            }
        }
        for (tag_name, incoming_oid) in &incoming_tags {
            for existing_tag in dest_existing_tags.keys() {
                if refs_have_df_collision(existing_tag, tag_name) {
                    df_ref_collisions.push((
                        format!("refs/tags/{tag_name}"),
                        format!("refs/tags/{existing_tag}"),
                    ));
                }
            }
            match dest_existing_tags.get(tag_name) {
                Some(dest_oid) if dest_oid == incoming_oid => {}
                Some(dest_oid) => {
                    diverged_tags.push((tag_name.clone(), dest_oid.clone(), incoming_oid.clone()));
                }
                None => {
                    other_refs_need_update = true;
                }
            }
        }
    }

    // Fast-path 0: clean unborn/empty repo matching expected branch with zero local changes.
    if target_existed_git
        && empty_repo
        && target_head_before.is_none()
        && target_dirty_before.is_empty()
        && !target_has_staged_changes
        && !target_has_unmerged
        && (target_branch.is_none() || target_branch_before == target_branch)
    {
        return Ok(AppliedRepoBundle {
            resolved_path,
            branch: target_branch_before.or(target_branch),
            head_commit: None,
            sync_commit: None,
            working_tree_oid: target_tree_before,
            dirty_restored: false,
            restored_files_count: 0,
            skipped_no_op: true,
            backup_ref: None,
            conflict: None,
        });
    }

    // Fast-path 1: destination already matches source commit, working tree, index, branches, and tags identically.
    // Never touch disk or run `git clean -fd` / `git checkout -f` on a true no-op!
    if target_existed_git
        && !empty_repo
        && !target_has_staged_changes
        && !target_has_unmerged
        && !other_refs_need_update
        && diverged_other_branches.is_empty()
        && diverged_tags.is_empty()
        && df_ref_collisions.is_empty()
        && target_head_before == target_head_oid
        && desired_source_tree_oid.is_some()
        && target_tree_before == desired_source_tree_oid
        && (target_branch.is_none() || target_branch_before == target_branch)
    {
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
    let mut head_commits_ahead: usize = 0;
    if target_existed_git {
        // Compute HEAD divergence (used both for conflict detection and branch backup on force-overwrite).
        match (&target_head_before, &target_head_oid) {
            (Some(th), Some(sh)) if th != sh => {
                let is_ancestor =
                    git_predicate(&repo_dir, &["merge-base", "--is-ancestor", th, sh]).await?;
                if !is_ancestor {
                    head_commits_ahead = git_ok(
                        &repo_dir,
                        &["rev-list", "--count", &format!("{sh}..{th}")],
                    )
                    .await?.trim().parse::<usize>().map_err(|e|WorkerError::Process(e.to_string()))?.max(1);
                }
            }
            (Some(_), None) => {
                head_commits_ahead = 1;
            }
            _ => {}
        }
    }

    if target_existed_git && !options.force_overwrite {
        // 1. Detect destination-only commits (target HEAD is not an ancestor of incoming HEAD).
        let mut destination_commits_ahead: usize = head_commits_ahead;
        let target_strictly_behind = match (&target_head_before, &target_head_oid) {
            (Some(th), Some(sh)) if th != sh && head_commits_ahead == 0 => true,
            _ => false,
        };

        for (_, _, _, ahead) in &diverged_other_branches {
            destination_commits_ahead = destination_commits_ahead.saturating_add(*ahead);
        }

        // 2. Detect destination-only working-tree modifications, staged index edits, unmerged entries, untracked files, or deletions.
        let target_is_dirty = !target_dirty_before.is_empty()
            || (target_head_tree_before.is_some()
                && target_tree_before.is_some()
                && target_tree_before != target_head_tree_before);

        let mut target_matches_known_sync_baseline = false;
        if target_is_dirty
            && !target_has_staged_changes
            && !target_has_unmerged
            && let Some(ref t_tree) = target_tree_before
        {
            if desired_source_tree_oid.as_deref() == Some(t_tree.as_str()) {
                target_matches_known_sync_baseline = true;
            } else if options.baseline_tree_oid.as_deref() == Some(t_tree.as_str())
                && (options.baseline_head == target_head_before || target_strictly_behind)
            {
                // Destination still has the exact HEAD and working tree recorded at the last sync
                // (and zero staged changes), so updating from source (new commit OR updated dirty edits
                // on the same HEAD) will not lose any destination-only changes.
                target_matches_known_sync_baseline = true;
            } else if target_strictly_behind
                && let Some(ref th) = target_head_before
                && matches_existing_sync_ref_tree(&repo_dir, th, t_tree).await?
            {
                // Target exported this exact dirty snapshot earlier and source advanced past it.
                target_matches_known_sync_baseline = true;
            }
        }

        let has_dest_only_worktree_edits = target_has_staged_changes
            || target_has_unmerged
            || (target_is_dirty && !target_matches_known_sync_baseline);

        if destination_commits_ahead > 0
            || has_dest_only_worktree_edits
            || !diverged_tags.is_empty()
            || !df_ref_collisions.is_empty()
        {
            let mut conflict_files: Vec<WorkspaceSyncConflictFileDto> = Vec::new();
            let mut seen_paths: BTreeSet<String> = BTreeSet::new();
            let source_changed_set: BTreeSet<String> = options
                .source_changed_files
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let dirty_status_by_path: BTreeMap<String, String> = target_dirty_before
                .iter()
                .map(|d| (d.path.clone(), d.status.clone()))
                .collect();

            for up in &target_real_index_before.unmerged_paths {
                if seen_paths.insert(up.clone()) {
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: up.clone(),
                        conflict_kind: "destination_unmerged".to_string(),
                        source_status: source_changed_set
                            .contains(up)
                            .then(|| "modified".to_string()),
                        target_status: Some("unmerged".to_string()),
                    });
                }
            }

            for sf in &target_staged_before {
                let conflict_kind = if sf.status == "unmerged" {
                    "destination_unmerged".to_string()
                } else if source_changed_set.contains(&sf.path) {
                    "both_modified".to_string()
                } else {
                    "destination_staged".to_string()
                };
                if seen_paths.insert(sf.path.clone()) {
                    let target_status = if sf.status == "unmerged" {
                        "unmerged".to_string()
                    } else if let Some(unstaged_st) = dirty_status_by_path.get(&sf.path)
                        && unstaged_st != "unmerged"
                    {
                        format!("staged_{}, unstaged_{}", sf.status, unstaged_st)
                    } else {
                        format!("staged_{}", sf.status)
                    };
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: sf.path.clone(),
                        conflict_kind,
                        source_status: source_changed_set
                            .contains(&sf.path)
                            .then(|| "modified".to_string()),
                        target_status: Some(target_status),
                    });
                }
            }

            if target_real_index_before.differs_from_head
                && target_staged_before.is_empty()
                && !target_has_unmerged
                && seen_paths.insert(".git/index".to_string())
            {
                conflict_files.push(WorkspaceSyncConflictFileDto {
                    path: ".git/index".to_string(),
                    conflict_kind: "destination_staged".to_string(),
                    source_status: None,
                    target_status: Some("staged_index_modified".to_string()),
                });
            }

            // On unborn branches (or snapshot-synced repos), every tracked-by-snapshot file appears
            // as "untracked" in `git status`, inflating `target_dirty_before` with files whose
            // contents are byte-for-byte identical to the incoming source tree. Narrow to paths
            // that actually differ between `desired_source_tree_oid` and `target_tree_before`
            // whenever both tree objects are available in this repo.
            let actual_tree_diff_paths: Option<BTreeSet<String>> = match (
                desired_source_tree_oid.as_deref(),
                target_tree_before.as_deref(),
            ) {
                (Some(src_tree), Some(dst_tree)) => git_ok(
                    &repo_dir,
                    &[
                        "-c",
                        "core.quotepath=false",
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        src_tree,
                        dst_tree,
                    ],
                )
                .await
                .ok()
                .map(|out| {
                    out.lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(ToString::to_string)
                        .collect::<BTreeSet<String>>()
                }),
                _ => None,
            };

            let effective_dirty_before: Vec<&_> = target_dirty_before
                .iter()
                .filter(|df| {
                    df.status == "unmerged"
                        || actual_tree_diff_paths
                            .as_ref()
                            .is_none_or(|diff_set| diff_set.contains(&df.path))
                })
                .collect();

            for df in &effective_dirty_before {
                let conflict_kind = if df.status == "unmerged" {
                    "destination_unmerged".to_string()
                } else if source_changed_set.contains(&df.path) {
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

            if head_commits_ahead > 0
                && let (Some(th), Some(sh)) = (&target_head_before, &target_head_oid)
                && let Ok(diff_out) =
                    git_ok(&repo_dir, &["-c", "core.quotepath=false", "diff", "--name-status", &format!("{sh}..{th}")]).await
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

            for (br_name, _, _, ahead) in &diverged_other_branches {
                let ref_label = format!("refs/heads/{br_name}");
                if seen_paths.insert(ref_label.clone()) {
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: ref_label,
                        conflict_kind: "branch_diverged".to_string(),
                        source_status: Some("branch_updated".to_string()),
                        target_status: Some(format!("{ahead}_commits_ahead")),
                    });
                }
            }
            for (tag_name, _, _) in &diverged_tags {
                let ref_label = format!("refs/tags/{tag_name}");
                if seen_paths.insert(ref_label.clone()) {
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: ref_label,
                        conflict_kind: "tag_diverged".to_string(),
                        source_status: Some("tag_updated".to_string()),
                        target_status: Some("tag_diverged".to_string()),
                    });
                }
            }
            for (incoming_ref, existing_ref) in &df_ref_collisions {
                if seen_paths.insert(incoming_ref.clone()) {
                    conflict_files.push(WorkspaceSyncConflictFileDto {
                        path: incoming_ref.clone(),
                        conflict_kind: if incoming_ref.starts_with("refs/tags/") {
                            "tag_diverged".to_string()
                        } else {
                            "branch_diverged".to_string()
                        },
                        source_status: Some("ref_name_collision".to_string()),
                        target_status: Some(format!("collides_with_{existing_ref}")),
                    });
                }
            }

            let mut reasons = Vec::new();
            if target_has_unmerged {
                reasons.push(format!(
                    "destination has {} unmerged conflict path(s) in git index",
                    target_real_index_before.unmerged_paths.len()
                ));
            }
            if target_has_staged_changes {
                reasons.push(format!(
                    "destination has {} staged index change(s) not present in source",
                    target_staged_before.len().max(1)
                ));
            }
            if target_is_dirty && !target_matches_known_sync_baseline {
                let dirty_count = effective_dirty_before
                    .len()
                    .max(if conflict_files.is_empty() { 1 } else { 0 });
                if dirty_count > 0 {
                    reasons.push(format!(
                        "destination has {dirty_count} uncommitted local file change(s) not present in source"
                    ));
                }
            }
            if destination_commits_ahead > 0 {
                reasons.push(format!(
                    "destination has {destination_commits_ahead} commit(s) not present in source"
                ));
            }
            if !diverged_other_branches.is_empty() {
                let names = diverged_other_branches
                    .iter()
                    .map(|(b, _, _, n)| format!("{b} (+{n})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                reasons.push(format!("local non-HEAD branch(es) diverged: {names}"));
            }
            if !diverged_tags.is_empty() {
                let names = diverged_tags
                    .iter()
                    .map(|(t, _, _)| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                reasons.push(format!("local tag(s) diverged: {names}"));
            }
            if !df_ref_collisions.is_empty() {
                let names = df_ref_collisions
                    .iter()
                    .map(|(a, b)| format!("{a} vs {b}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                reasons.push(format!("ref namespace collision(s): {names}"));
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
            git_ok(
                &repo_dir,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{br}")],
            )
            .await?;
        }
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

    // Optional recovery backup BEFORE applying an explicit force-overwrite on a divergent repo.
    // ANV-25: Preserves BOTH the unstaged working tree (`<backup_ref>`) AND the exact staged Git index
    // (`<backup_ref>-index`, plus `<backup_ref>-unmerged` for unmerged stages).
    // ANV-26: Preserves EVERY diverged/overwritten local branch (`<backup_ref>-refs/heads/<br>`) and
    // lightweight/annotated tag (`<backup_ref>-refs/tags/<tag>`) so full ref recovery is guaranteed!
    let mut backup_ref: Option<String> = None;
    if target_existed_git && options.force_overwrite && options.create_backup_ref {
        let short_id = &Uuid::new_v4().simple().to_string()[..8];
        let base_ref = format!(
            "refs/anvil/backup/{}-{}",
            Utc::now().format("%Y%m%dT%H%M%SZ"),
            short_id
        );
        let mut backup_updates: Vec<(String, String)> = Vec::new();
        let mut index_backup_oid: Option<String> = None;

        if (target_has_staged_changes
            || target_real_index_before.index_tree_oid != target_tree_before)
            && let Some(ref idx_tree) = target_real_index_before.index_tree_oid
        {
            let mut idx_parents: Vec<&str> = Vec::new();
            if let Some(ref h) = target_head_before {
                idx_parents.push(h.as_str());
            }
            let idx_oid = create_sync_snapshot_commit_with_parents(
                &repo_dir,
                idx_tree,
                &idx_parents,
                "anvil:backup-staged-index",
            )
            .await?;
            {
                backup_updates.push((format!("{base_ref}-index"), idx_oid.clone()));
                index_backup_oid = Some(idx_oid);
            }
        }

        if target_has_unmerged
            { let unmerged_oid =
                create_unmerged_stages_backup_commit(&repo_dir, target_head_before.as_deref()).await?.ok_or_else(|| WorkerError::Process("missing unmerged backup".into()))?;
            backup_updates.push((format!("{base_ref}-unmerged"), unmerged_oid));
        }

        if let Some(ref t_tree) = target_tree_before {
            let mut wt_parents: Vec<&str> = Vec::new();
            if let Some(ref h) = target_head_before {
                wt_parents.push(h.as_str());
            }
            if let Some(ref idx_oid) = index_backup_oid {
                wt_parents.push(idx_oid.as_str());
            }
            let backup_oid = create_sync_snapshot_commit_with_parents(
                &repo_dir,
                t_tree,
                &wt_parents,
                "anvil:backup-working-tree",
            )
            .await?;
            {
                backup_updates.push((base_ref.clone(), backup_oid));
            }
        }

        // ANV-26: Save diverged/overwritten branches and tags under `<base_ref>-refs/...`.
        if head_commits_ahead > 0
            && let (Some(br), Some(h_oid)) = (&target_branch_before, &target_head_before)
        {
            backup_updates.push((format!("{base_ref}-refs/heads/{br}"), h_oid.clone()));
        }
        for (br_name, dest_oid, _, _) in &diverged_other_branches {
            backup_updates.push((
                format!("{base_ref}-refs/heads/{br_name}"),
                dest_oid.clone(),
            ));
        }
        for (tag_name, dest_oid, _) in &diverged_tags {
            backup_updates.push((
                format!("{base_ref}-refs/tags/{tag_name}"),
                dest_oid.clone(),
            ));
        }

        for (_, existing) in &df_ref_collisions {
            let name = format!("{base_ref}-refs/{existing}");
            if !backup_updates.iter().any(|(r, _)| r == &name) {
                let oid = git_ok(&repo_dir, &["rev-parse", "--verify", existing]).await?;
                backup_updates.push((name, oid.trim().to_string()));
            }
        }
        apply_atomic_ref_updates(&repo_dir, &backup_updates, &[]).await?;
        backup_ref = Some(base_ref);
    }

    // Remove any D/F-colliding destination refs ONLY after explicit force_overwrite + backup succeeded.
    let mut refs_to_delete: Vec<String> = Vec::new();
    if options.force_overwrite && !df_ref_collisions.is_empty() {
        for (_, existing_ref) in &df_ref_collisions {
            if !refs_to_delete.contains(existing_ref) {
                refs_to_delete.push(existing_ref.clone());
            }
        }
    }

    // Checkout target branch at exact HEAD commit (or prepare unborn branch), preserving
    // `.gitignore`d build caches (`target/`, `node_modules/`) while cleaning stale untracked files.
    let checkout_branch_opt = target_head_oid
        .as_ref()
        .map(|_| target_branch.as_deref().unwrap_or("main").to_string());

    // Build ONE atomic `git update-ref --stdin` transaction for all tags, sync refs, and non-HEAD branches (ANV-26).
    let mut ref_updates: Vec<(String, String)> = Vec::new();
    for (tag_name, oid) in &incoming_tags {
        {
            git_ok(&repo_dir, &["cat-file", "-e", oid]).await?;
            ref_updates.push((format!("refs/tags/{tag_name}"), oid.clone()));
        }
    }
    for (orig_sync_ref, oid) in &fetched.sync_refs {
        {
            git_ok(&repo_dir, &["cat-file", "-e", oid]).await?;
            ref_updates.push((orig_sync_ref.clone(), oid.clone()));
        }
    }
    for (br_name, oid) in &incoming_heads {
        if checkout_branch_opt.as_deref() != Some(br_name.as_str())
        { git_ok(&repo_dir, &["cat-file", "-e", oid]).await?;
            ref_updates.push((format!("refs/heads/{br_name}"), oid.clone()));
        }
    }

    if !ref_updates.is_empty() || !refs_to_delete.is_empty() {
        apply_atomic_ref_updates(&repo_dir, &ref_updates, &refs_to_delete).await?;
    }

    if let Some(ref head_oid) = target_head_oid {
        let checkout_branch = checkout_branch_opt.as_deref().unwrap_or("main");
        git_ok(
            &repo_dir,
            &["checkout", "-f", "-B", checkout_branch, head_oid],
        )
        .await?;
        // Clean stale non-ignored untracked files from any previous sync (keeps gitignored caches!).
        git_ok(&repo_dir, &["clean", "-fd"]).await?;
    } else {
        // Unborn repository (0 commits yet)
        if let Some(ref br) = target_branch {
            git_ok(
                &repo_dir,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{br}")],
            )
            .await?;
        }
        git_ok(&repo_dir, &["clean", "-fd"]).await?;
    }

    // Materialize dirty working-tree edits transparently without adding any WIP commit to `git log`!
    let mut dirty_restored = false;
    if has_dirty_snapshot
        && let Some(ref sync_oid) = effective_sync_oid
    {
        // M10: Write `.git/anvil-sync-in-progress` BEFORE `read-tree --reset -u` and remove it
        // ONLY after `reset --mixed` restores the index, so a crash mid-window is recovered cleanly.
        let sentinel_path = sync_sentinel_path(&repo_dir)
            .await
            .ok_or_else(|| WorkerError::Process("git dir unavailable".into()))?;
        let sentinel_body = target_head_oid.as_deref().unwrap_or("unborn");
        {
            let sp = &sentinel_path;
            tokio::fs::write(sp, format!("{sentinel_body}\n")).await?;
        }
        // 1. Materialize exact snapshot tree (modifications, additions, AND deletions) onto disk.
        let read_res = git_ok(&repo_dir, &["read-tree", "--reset", "-u", sync_oid]).await;
        if let Err(err) = read_res {
            return Err(err);
        }
        // 2. Restore index & HEAD back to clean HEAD (or unborn empty index) so dirty edits appear
        //    as clean working-tree modifications with ZERO WIP commits in `git log`.
        let reset_res = if let Some(ref head_oid) = target_head_oid {
            git_ok(&repo_dir, &["reset", "--mixed", head_oid]).await
        } else {
            git_ok(&repo_dir, &["rm", "--cached", "-r", "-q", "--ignore-unmatch", "."]).await
        };
        if let Err(err) = reset_res {
            return Err(err);
        }
        {
            let sp = &sentinel_path;
            tokio::fs::remove_file(sp).await?;
        }
        dirty_restored = true;
    }


    let final_ev = inspect_local_workspace_diff(&resolved_path).await?;
    let restored_files_count = final_ev.changed_files.len();
    let final_tree_oid =
        Some(capture_working_tree_oid_readonly(&repo_dir, target_head_oid.is_some()).await?);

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

fn incoming_sync_ref_name(incoming_prefix: &str, orig_ref: &str) -> String {
    let suffix = orig_ref
        .strip_prefix("refs/anvil/sync/")
        .unwrap_or(orig_ref);
    format!("{incoming_prefix}/sync/{}", sanitize_sync_ref_segment(suffix))
}

fn repo_sync_mutex(repo_dir: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    > = std::sync::OnceLock::new();
    let canonical = std::fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf());
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    std::sync::Arc::clone(
        guard
            .entry(canonical)
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))),
    )
}

async fn sync_sentinel_path(repo_dir: &Path) -> Option<PathBuf> {
    let raw = git_ok(repo_dir, &["rev-parse", "--git-dir"]).await.ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let git_dir = PathBuf::from(trimmed);
    let resolved = if git_dir.is_absolute() {
        git_dir
    } else {
        repo_dir.join(git_dir)
    };
    Some(resolved.join("anvil-sync-in-progress"))
}

async fn recover_interrupted_sync_sentinel(repo_dir: &Path) -> Result<()> {
    let Some(sentinel) = sync_sentinel_path(repo_dir).await else {
        return Err(WorkerError::Process("cannot resolve git directory".into()));
    };
    if !sentinel.try_exists()? {
        return Ok(());
    }
    let head_exists = inspect_head(repo_dir).await?.1.is_some();
    if head_exists {
        git_ok(repo_dir, &["reset", "--mixed", "HEAD"]).await?;
    } else {
        git_ok(
            repo_dir,
            &["rm", "--cached", "-r", "-q", "--ignore-unmatch", "."],
        )
        .await?;
    }
    tokio::fs::remove_file(&sentinel).await?;
    Ok(())
}

async fn fetch_bundle_into_incoming(
    repo_dir: &Path,
    bundle_path: &Path,
    incoming_prefix: &str,
) -> Result<FetchedBundleRefs> {
    cleanup_incoming_refs_prefix(repo_dir, incoming_prefix).await?;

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
            sync_refs.push((
                refname.to_string(),
                incoming_sync_ref_name(incoming_prefix, refname),
            ));
        }
    }

    let heads_prefix = format!("{incoming_prefix}/heads");
    let tags_prefix = format!("{incoming_prefix}/tags");
    let mut fetch_args: Vec<String> = vec![
        "fetch".into(),
        "--force".into(),
        "--no-tags".into(),
        bundle_str,
    ];
    if has_heads {
        fetch_args.push(format!("+refs/heads/*:{heads_prefix}/*"));
    }
    if has_tags {
        fetch_args.push(format!("+refs/tags/*:{tags_prefix}/*"));
    }
    for (orig, incoming) in &sync_refs {
        fetch_args.push(format!("+{orig}:{incoming}"));
    }
    if fetch_args.len() == 4 {
        // Only HEAD was in the bundle
        fetch_args.push(format!("+HEAD:{incoming_prefix}/HEAD"));
    }

    if let Err(err_msg) = run_git_owned(repo_dir, &fetch_args).await {
        return Err(WorkerError::Process(format!(
            "git fetch from bundle failed: {err_msg}"
        )));
    }

    let mut result = FetchedBundleRefs::default();
    let heads_strip = format!("{heads_prefix}/");
    { let raw = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &heads_prefix,
        ],
    )
    .await?;
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next())
                && let Some(short) = r.strip_prefix(&heads_strip)
                && is_valid_oid(oid)
            {
                result.heads.push((short.to_string(), oid.to_string()));
            }
        }
    }
    let tags_strip = format!("{tags_prefix}/");
    { let raw = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &tags_prefix,
        ],
    )
    .await?;
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(r), Some(oid)) = (parts.next(), parts.next())
                && let Some(short) = r.strip_prefix(&tags_strip)
                && is_valid_oid(oid)
            {
                result.tags.push((short.to_string(), oid.to_string()));
            }
        }
    }
    for (orig, incoming) in sync_refs {
        {
            let oid = git_ok(repo_dir, &["rev-parse", "--verify", &incoming]).await?;
            let trimmed = oid.trim().to_string();
            if is_valid_oid(&trimmed) {
                result.sync_refs.push((orig, trimmed));
            }
        }
    }

    Ok(result)
}

#[derive(Debug, Clone, Default)]
struct RealIndexState {
    index_tree_oid: Option<String>,
    unmerged_paths: Vec<String>,
    differs_from_head: bool,
}

/// Inspect the REAL `.git/index` separately from `HEAD` and the working tree on disk (ANV-25).
/// Never mutates `.git/index` or the working tree (`git ls-files --unmerged` and `git write-tree`
/// only read the index and hash its exact tree object).
async fn inspect_real_index_state(
    repo_dir: &Path,
    head_tree_oid: Option<&str>,
) -> Result<RealIndexState> {
    let lock = git_ok(repo_dir, &["rev-parse", "--git-path", "index.lock"]).await?;
    if repo_dir.join(lock.trim()).try_exists()? {
        return Err(WorkerError::Process("git index.lock present".into()));
    }
    let mut unmerged_set: BTreeSet<String> = BTreeSet::new();
    {
        let raw = git_ok(
            repo_dir,
            &["-c", "core.quotepath=false", "ls-files", "--unmerged"],
        )
        .await?;
        for line in raw.lines() {
            if let Some((_, path)) = line.split_once('\t') {
                let trimmed = path.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    unmerged_set.insert(trimmed.to_string());
                }
            }
        }
    }
    let unmerged_paths: Vec<String> = unmerged_set.into_iter().collect();
    if !unmerged_paths.is_empty() {
        return Ok(RealIndexState {
            index_tree_oid: None,
            unmerged_paths,
            differs_from_head: true,
        });
    }

    let index_tree_oid = Some(git_ok(repo_dir, &["write-tree"]).await?.trim().to_string());

    let differs_from_head = match (index_tree_oid.as_deref(), head_tree_oid) {
        (Some(idx), Some(head)) => idx != head,
        (Some(idx), None) => idx != EMPTY_GIT_TREE_OID,
        (None, _) => false,
    };

    Ok(RealIndexState {
        index_tree_oid,
        unmerged_paths,
        differs_from_head,
    })
}

fn is_unmerged_xy(xy: &str) -> bool {
    matches!(xy, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU")
}

/// Returns true if two ref short-names (e.g. `foo` and `foo/bar`) collide in Git's file/directory
/// ref namespace.
fn refs_have_df_collision(a: &str, b: &str) -> bool {
    if a == b || a.is_empty() || b.is_empty() {
        return false;
    }
    (a.len() < b.len() && b.starts_with(a) && b.as_bytes()[a.len()] == b'/')
        || (b.len() < a.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'/')
}

/// Atomically apply ref updates and deletions in ONE `git update-ref --stdin` transaction (ANV-26).
async fn apply_atomic_ref_updates(
    repo_dir: &Path,
    updates: &[(String, String)],
    deletes: &[String],
) -> Result<()> {
    if updates.is_empty() && deletes.is_empty() {
        return Ok(());
    }
    let mut script = String::from("start\n");
    for refname in deletes {
        script.push_str(&format!("delete {refname}\n"));
    }
    for (refname, oid) in updates {
        script.push_str(&format!("update {refname} {oid}\n"));
    }
    script.push_str("commit\n");

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(script.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(WorkerError::Process(format!(
            "atomic git update-ref --stdin failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

/// Capture stage 1/2/3 blobs of unmerged index entries into a recoverable backup commit (ANV-25).
async fn create_unmerged_stages_backup_commit(
    repo_dir: &Path,
    parent_commit: Option<&str>,
) -> Result<Option<String>> {
    let raw = git_ok(repo_dir, &["-c", "core.quotepath=false", "ls-files", "--unmerged"]).await?;
    let mut entries: Vec<(String, String, String, String)> = Vec::new();
    for line in raw.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(oid), Some(stage)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if is_valid_oid(oid) {
            entries.push((
                mode.to_string(),
                oid.to_string(),
                stage.to_string(),
                path.trim().trim_matches('"').to_string(),
            ));
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }

    let tmp_index =
        std::env::temp_dir().join(format!("anvil-unmerged-idx-{}", Uuid::new_v4().simple()));
    let _ = std::fs::remove_file(&tmp_index);

    for (mode, oid, stage, path) in &entries {
        let backup_path = format!("stage-{stage}/{path}");
        let out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{oid},{backup_path}"),
            ])
            .output()
            .await?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&tmp_index);
            return Err(WorkerError::Process(format!(
                "git update-index failed for unmerged backup: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }

    let tree_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .env("GIT_INDEX_FILE", &tmp_index)
        .args(["write-tree"])
        .output()
        .await?;
    let _ = std::fs::remove_file(&tmp_index);
    if !tree_out.status.success() {
        return Err(WorkerError::Process(format!(
            "git write-tree failed for unmerged backup: {}",
            String::from_utf8_lossy(&tree_out.stderr).trim()
        )));
    }
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    let parents: Vec<&str> = parent_commit.into_iter().collect();
    let oid = create_sync_snapshot_commit_with_parents(
        repo_dir,
        &tree_oid,
        &parents,
        "anvil:backup-unmerged-stages",
    )
    .await?;
    Ok(Some(oid))
}

async fn inspect_dirty_files(repo_dir: &Path) -> Result<Vec<WorkspaceDirtyFile>> {
    let raw = git_ok(
        repo_dir,
        &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-uall"],
    )
    .await?;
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
        let status = if is_unmerged_xy(xy) {
            "unmerged"
        } else if xy == "??" {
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
    Ok(out)
}

async fn inspect_staged_files(repo_dir: &Path) -> Result<Vec<WorkspaceDirtyFile>> {
    let raw = git_ok(
        repo_dir,
        &["-c", "core.quotepath=false", "status", "--porcelain=v1", "-uall"],
    )
    .await?;
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.len() < 4 {
            continue;
        }
        let xy = &line[..2];
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        if !is_unmerged_xy(xy) && (x == ' ' || x == '?' || x == '!') {
            continue;
        }
        let raw_path = line[3..].trim();
        let path = if let Some((_, rhs)) = raw_path.split_once(" -> ") {
            rhs.trim().trim_matches('"').to_string()
        } else {
            raw_path.trim_matches('"').to_string()
        };
        if path.is_empty() {
            continue;
        }
        let status = if is_unmerged_xy(xy) {
            "unmerged"
        } else {
            match x {
                'A' => "added",
                'D' => "deleted",
                'R' => "renamed",
                'C' => "copied",
                'U' => "unmerged",
                _ => "modified",
            }
        };
        out.push(WorkspaceDirtyFile {
            path,
            status: status.to_string(),
        });
    }
    Ok(out)
}

async fn inspect_repo_integrity_issues(repo_dir: &Path, has_head: bool) -> Vec<String> {
    let mut issues = Vec::new();
    let git_dir_path = git_ok(repo_dir, &["rev-parse", "--git-dir"])
        .await
        .ok()
        .map(|s| {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() { p } else { repo_dir.join(p) }
        });

    if let Some(gd) = git_dir_path {
        if gd.join("index.lock").exists() {
            issues.push("stale .git/index.lock detected".to_string());
        }
        if gd.join("MERGE_HEAD").exists() {
            issues.push("merge in progress (MERGE_HEAD present)".to_string());
        }
        if gd.join("REBASE_HEAD").exists()
            || gd.join("rebase-merge").exists()
            || gd.join("rebase-apply").exists()
        {
            issues.push("rebase in progress".to_string());
        }
        if gd.join("CHERRY_PICK_HEAD").exists() {
            issues.push("cherry-pick in progress".to_string());
        }
    } else {
        issues.push("unable to resolve .git directory".to_string());
    }

    if let Ok(raw) = git_ok(repo_dir, &["status", "--porcelain=v1", "-uall"]).await {
        let mut unmerged = 0usize;
        for line in raw.lines() {
            if line.len() >= 2 {
                let xy = &line[..2];
                if matches!(xy, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU") {
                    unmerged += 1;
                }
            }
        }
        if unmerged > 0 {
            issues.push(format!("{unmerged} unmerged conflict path(s) in git index"));
        }
    } else {
        issues.push("git status failed on workspace".to_string());
    }

    if has_head
        && git_ok(repo_dir, &["rev-parse", "--verify", "HEAD^{tree}"])
            .await
            .is_err()
    {
        issues.push("HEAD commit tree object is corrupt or missing".to_string());
    }

    issues
}

fn list_non_git_dir_entries(dir: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name.is_empty() {
            continue;
        }
        out.push(name);
        if out.len() >= limit {
            break;
        }
    }
    out.sort();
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
) -> Result<bool> {
    let raw = git_ok(
        repo_dir,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/anvil/sync",
        ],
    )
    .await?;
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
            return Ok(true);
        }
    }
    Ok(false)
}

async fn cleanup_incoming_refs_prefix(repo_dir: &Path, prefix: &str) -> Result<()> {
    { let raw = git_ok(
        repo_dir,
        &["for-each-ref", "--format=%(refname)", prefix],
    )
    .await?;
        for refname in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
            git_ok(repo_dir, &["update-ref", "-d", refname]).await?;
        }
    }
    Ok(())
}

async fn capture_working_tree_oid(
    repo_dir: &Path,
    tmp_index: &Path,
    has_head: bool,
) -> Result<String> {
    if has_head {
        let read = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .env("GIT_INDEX_FILE", tmp_index)
            .args(["read-tree", "HEAD"])
            .output()
            .await?;
        if !read.status.success() {
            return Err(WorkerError::Process(format!(
                "git read-tree HEAD: {}",
                String::from_utf8_lossy(&read.stderr)
            )));
        }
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
    let parents: Vec<&str> = parent_commit.into_iter().collect();
    create_sync_snapshot_commit_with_parents(repo_dir, tree_oid, &parents, "anvil:sync-snapshot")
        .await
}

async fn create_sync_snapshot_commit_with_parents(
    repo_dir: &Path,
    tree_oid: &str,
    parents: &[&str],
    message: &str,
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
    for parent in parents {
        cmd.arg("-p").arg(parent);
    }
    cmd.arg("-m").arg(message);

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
                    let entry = entry_res?;
                    let ft = entry.file_type()?;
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

/// Hard cap on cumulative decompressed bytes extracted by [`apply_local_path_archive`] (512 MiB).
pub const MAX_PATH_ARCHIVE_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
/// Hard cap on total tar entries inspected by [`apply_local_path_archive`].
pub const MAX_PATH_ARCHIVE_ENTRIES: usize = 20_000;

fn ensure_no_symlinks_under_root(canon_root: &Path, clean_rel: &Path) -> Result<()> {
    let mut cur = canon_root.to_path_buf();
    for comp in clean_rel.components() {
        if let std::path::Component::Normal(seg) = comp {
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(WorkerError::InvalidArgument(format!(
                        "refusing to extract through symlink '{}'",
                        cur.display()
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => {
                    return Err(WorkerError::Process(format!(
                        "failed inspecting extraction path '{}': {e}",
                        cur.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Safely unpack a gzip-compressed tar archive exported by [`export_local_path_archive`] onto the
/// local filesystem at `target_path`, strictly rejecting any path traversal, unsafe link/special
/// entries, canonical parent escapes, or tar/gzip-bomb expansion beyond default safety limits.
pub async fn apply_local_path_archive(
    target_path: &str,
    entry_kind: &str,
    archive_bytes: &[u8],
) -> Result<AppliedPathArchive> {
    apply_local_path_archive_with_limits(
        target_path,
        entry_kind,
        archive_bytes,
        MAX_PATH_ARCHIVE_EXTRACTED_BYTES,
        MAX_PATH_ARCHIVE_ENTRIES,
    )
    .await
}

/// Bounded variant of [`apply_local_path_archive`] enforcing explicit decompressed byte and entry
/// count ceilings (`H10`).
// Preserve unrelated destination entries without linking staged files to live inodes.
fn copy_archive_base(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_archive_base(&entry.path(), &path)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), path)?;
        } else {
            return Err(WorkerError::InvalidArgument(
                "refusing symlink or special destination entry".into(),
            ));
        }
    }
    std::fs::set_permissions(to, std::fs::metadata(from)?.permissions())?;
    Ok(())
}

pub async fn apply_local_path_archive_with_limits(
    target_path: &str,
    entry_kind: &str,
    archive_bytes: &[u8],
    max_extracted_bytes: u64,
    max_entries: usize,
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
        use std::io::Read;

        let dst = expand_home_prefix(&trimmed);
        if dst == Path::new("/") {
            return Err(WorkerError::InvalidArgument(
                "refusing to unpack into filesystem root '/'".into(),
            ));
        }

        let target = dst;
        if target.file_name().is_none() {
            return Err(WorkerError::InvalidArgument(
                "invalid archive target".into(),
            ));
        }
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let stage = tempfile::Builder::new()
            .prefix(".anvil-stage-")
            .tempdir_in(parent)?;
        let dst = stage.path().join("payload");
        let existing = match std::fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.is_symlink()
                    || (kind == "file" && !meta.is_file())
                    || (kind != "file" && !meta.is_dir())
                {
                    return Err(WorkerError::InvalidArgument(
                        "refusing symlink or mismatched archive target".into(),
                    ));
                }
                if meta.is_dir() {
                    copy_archive_base(&target, &dst)?;
                }
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        // Bound the raw decompressed tar stream itself so padding/header gzip bombs cannot expand
        // unboundedly before entry extraction limits trigger.
        let max_decompressed_stream = max_extracted_bytes
            .saturating_add((max_entries as u64).saturating_mul(4096))
            .saturating_add(1024 * 1024);
        let decoder =
            flate2::read::GzDecoder::new(std::io::Cursor::new(bytes)).take(max_decompressed_stream);
        let mut archive = tar::Archive::new(decoder);
        let mut files_extracted = 0usize;
        let mut entries_seen = 0usize;
        let mut bytes_extracted = 0u64;

        if kind == "file" {
            let Some(parent) = dst.parent() else {
                return Err(WorkerError::InvalidArgument(
                    "target file path must have a parent directory".into(),
                ));
            };
            std::fs::create_dir_all(parent).map_err(|e| {
                WorkerError::Process(format!(
                    "failed creating parent dir '{}': {e}",
                    parent.display()
                ))
            })?;
            let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
                WorkerError::Process(format!(
                    "failed canonicalizing parent dir '{}': {e}",
                    parent.display()
                ))
            })?;
            let Some(file_name) = dst.file_name() else {
                return Err(WorkerError::InvalidArgument(
                    "target file path must include a file name".into(),
                ));
            };
            let safe_dst = canon_parent.join(file_name);
            if let Ok(meta) = std::fs::symlink_metadata(&safe_dst)
                && meta.file_type().is_symlink()
            {
                return Err(WorkerError::InvalidArgument(format!(
                    "refusing to overwrite symlink '{}'",
                    safe_dst.display()
                )));
            }
            let entries = archive
                .entries()
                .map_err(|e| WorkerError::Process(format!("read tar entries failed: {e}")))?;
            for entry_res in entries {
                entries_seen += 1;
                if entries_seen > max_entries {
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive exceeds maximum entry count ({max_entries})"
                    )));
                }
                let mut entry = entry_res
                    .map_err(|e| WorkerError::Process(format!("tar entry error: {e}")))?;
                let etype = entry.header().entry_type();
                if etype.is_symlink()
                    || etype.is_hard_link()
                    || etype.is_fifo()
                    || etype.is_character_special()
                    || etype.is_block_special()
                {
                    return Err(WorkerError::InvalidArgument(
                        "symlinks/hardlinks/special entries are rejected in path sync archives"
                            .into(),
                    ));
                }
                if !etype.is_file() {
                    continue;
                }
                let raw_path = entry
                    .path()
                    .map_err(|e| WorkerError::Process(format!("tar entry path error: {e}")))?;
                let _ = validate_safe_archive_rel_path(&raw_path)?;
                let remaining = max_extracted_bytes.saturating_sub(bytes_extracted);
                if entry.size() > remaining {
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive decompressed size exceeds limit ({max_extracted_bytes} bytes)"
                    )));
                }
                let mode = entry.header().mode().ok();
                let mut out_file = std::fs::File::create(&safe_dst).map_err(|e| {
                    WorkerError::Process(format!("create target file '{}': {e}", safe_dst.display()))
                })?;
                let mut limited = (&mut entry).take(remaining.saturating_add(1));
                let copied = std::io::copy(&mut limited, &mut out_file).map_err(|e| {
                    WorkerError::Process(format!("write target file '{}': {e}", safe_dst.display()))
                })?;
                if copied > remaining {
                    drop(out_file);
                    let _ = std::fs::remove_file(&safe_dst);
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive decompressed size exceeds limit ({max_extracted_bytes} bytes)"
                    )));
                }
                #[cfg(unix)]
                if let Some(m) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&safe_dst, std::fs::Permissions::from_mode(m & 0o777));
                }
                bytes_extracted = bytes_extracted.saturating_add(copied);
                files_extracted += 1;
                if files_extracted > 1 {
                    return Err(WorkerError::InvalidArgument("multiple file entries".into()));
                }
            }
        } else {
            std::fs::create_dir_all(&dst).map_err(|e| {
                WorkerError::Process(format!("create target dir '{}': {e}", dst.display()))
            })?;
            let canon_dst = std::fs::canonicalize(&dst).map_err(|e| {
                WorkerError::Process(format!("canonicalize target dir '{}': {e}", dst.display()))
            })?;
            let entries = archive
                .entries()
                .map_err(|e| WorkerError::Process(format!("read tar entries failed: {e}")))?;
            for entry_res in entries {
                entries_seen += 1;
                if entries_seen > max_entries {
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive exceeds maximum entry count ({max_entries})"
                    )));
                }
                let mut entry = entry_res
                    .map_err(|e| WorkerError::Process(format!("tar entry error: {e}")))?;
                let etype = entry.header().entry_type();
                if etype.is_symlink()
                    || etype.is_hard_link()
                    || etype.is_fifo()
                    || etype.is_character_special()
                    || etype.is_block_special()
                {
                    return Err(WorkerError::InvalidArgument(
                        "symlinks/hardlinks/special entries are rejected in path sync archives"
                            .into(),
                    ));
                }
                let raw_path = entry
                    .path()
                    .map_err(|e| WorkerError::Process(format!("tar entry path error: {e}")))?;
                let clean_rel = validate_safe_archive_rel_path(&raw_path)?;
                ensure_no_symlinks_under_root(&canon_dst, &clean_rel)?;
                let out_path = canon_dst.join(&clean_rel);
                if etype.is_dir() {
                    std::fs::create_dir_all(&out_path).map_err(|e| {
                        WorkerError::Process(format!("create subdir '{}': {e}", out_path.display()))
                    })?;
                    let canon_dir = std::fs::canonicalize(&out_path).map_err(|e| {
                        WorkerError::Process(format!(
                            "canonicalize subdir '{}': {e}",
                            out_path.display()
                        ))
                    })?;
                    if !canon_dir.starts_with(&canon_dst) {
                        return Err(WorkerError::InvalidArgument(
                            "archive directory escapes destination root".into(),
                        ));
                    }
                    continue;
                }
                if !etype.is_file() {
                    continue;
                }
                if let Some(parent) = out_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        WorkerError::Process(format!("create parent '{}': {e}", parent.display()))
                    })?;
                    let canon_parent = std::fs::canonicalize(parent).map_err(|e| {
                        WorkerError::Process(format!(
                            "canonicalize parent '{}': {e}",
                            parent.display()
                        ))
                    })?;
                    if !canon_parent.starts_with(&canon_dst) {
                        return Err(WorkerError::InvalidArgument(
                            "archive parent directory escapes destination root".into(),
                        ));
                    }
                }
                if let Ok(meta) = std::fs::symlink_metadata(&out_path)
                    && meta.file_type().is_symlink()
                {
                    return Err(WorkerError::InvalidArgument(format!(
                        "refusing to overwrite symlink '{}'",
                        out_path.display()
                    )));
                }
                let remaining = max_extracted_bytes.saturating_sub(bytes_extracted);
                if entry.size() > remaining {
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive decompressed size exceeds limit ({max_extracted_bytes} bytes)"
                    )));
                }
                let mode = entry.header().mode().ok();
                let mut out_file = std::fs::File::create(&out_path).map_err(|e| {
                    WorkerError::Process(format!("create file '{}': {e}", out_path.display()))
                })?;
                let mut limited = (&mut entry).take(remaining.saturating_add(1));
                let copied = std::io::copy(&mut limited, &mut out_file).map_err(|e| {
                    WorkerError::Process(format!("write file '{}': {e}", out_path.display()))
                })?;
                if copied > remaining {
                    drop(out_file);
                    let _ = std::fs::remove_file(&out_path);
                    return Err(WorkerError::InvalidArgument(format!(
                        "archive decompressed size exceeds limit ({max_extracted_bytes} bytes)"
                    )));
                }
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

        // Consume the trailer too, validating gzip CRC before exposing any bytes.
        let mut stream = archive.into_inner();
        std::io::copy(&mut stream, &mut std::io::sink())?;
        if stream.limit() == 0 {
            return Err(WorkerError::InvalidArgument(
                "archive stream exceeds limit".into(),
            ));
        }
        if existing {
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                renameat_with(CWD, &dst, CWD, &target, RenameFlags::EXCHANGE)
                    .map_err(std::io::Error::from)?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                let backup = stage.path().join("previous");
                std::fs::rename(&target, &backup)?;
                if let Err(err) = std::fs::rename(&dst, &target) {
                    if let Err(rollback) = std::fs::rename(&backup, &target) {
                        return Err(WorkerError::Process(format!(
                            "{err}; rollback failed: {rollback}; retained {:?}",
                            stage.keep()
                        )));
                    }
                    return Err(err.into());
                }
            }
        } else {
            std::fs::rename(&dst, &target)?;
        }
        let dst = target;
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

    #[tokio::test]
    async fn aa001_protects_staged_changes_non_head_branches_non_git_dirs_and_same_head_dirty_updates() {
        let src = temp_repo_dir("aa001-src");
        let dst = temp_repo_dir("aa001-dst");
        let nongit_dst = temp_repo_dir("aa001-nongit");

        // Setup source repo
        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(src.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(src.join("app.rs"), "pub fn v1() {}\n").unwrap();
        git_commit_all(&src, "initial").await;
        let c1 = git_ok(&src, &["rev-parse", "HEAD"]).await.unwrap().trim().to_string();

        // 1. Pre-existing non-git directory with local files MUST raise a conflict without wiping files.
        std::fs::write(nongit_dst.join("precious.txt"), "do-not-delete\n").unwrap();
        let exp0 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &[], true)
            .await
            .unwrap();
        let ng_apply = apply_local_repo_bundle_with_options(
            &nongit_dst.to_string_lossy(),
            exp0.branch.as_deref(),
            exp0.head_commit.as_deref(),
            exp0.sync_ref.as_deref(),
            exp0.sync_commit.as_deref(),
            exp0.has_dirty_snapshot,
            exp0.empty_repo,
            &exp0.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp0.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            ng_apply.conflict.is_some(),
            "AA-001: pre-existing non-git target dir with files MUST return conflict"
        );
        assert_eq!(
            std::fs::read_to_string(nongit_dst.join("precious.txt")).unwrap(),
            "do-not-delete\n"
        );
        assert!(
            !nongit_dst.join(".git").exists(),
            "AA-001: non-git target dir must not be initialized on conflict"
        );

        // 2. Initial clean sync src -> dst
        let applied1 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp0.branch.as_deref(),
            exp0.head_commit.as_deref(),
            exp0.sync_ref.as_deref(),
            exp0.sync_commit.as_deref(),
            exp0.has_dirty_snapshot,
            exp0.empty_repo,
            &exp0.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp0.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(applied1.conflict.is_none());

        // 3. Staged-only change on dst (`git rm --cached app.rs`, working file untouched so tree == HEAD!)
        //    MUST be protected when source commits C2!
        git_ok(&dst, &["rm", "--cached", "app.rs"]).await.unwrap();
        std::fs::write(src.join("app.rs"), "pub fn v2() {}\n").unwrap();
        git_commit_all(&src, "commit v2").await;
        let dst_state = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        assert!(dst_state.has_staged_changes);
        let exp2 = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-a",
            &dst_state.known_oids,
            true,
        )
        .await
        .unwrap();
        let staged_guard = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp2.branch.as_deref(),
            exp2.head_commit.as_deref(),
            exp2.sync_ref.as_deref(),
            exp2.sync_commit.as_deref(),
            exp2.has_dirty_snapshot,
            exp2.empty_repo,
            &exp2.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp2.working_tree_oid.clone(),
                source_changed_files: exp2.changed_files.clone(),
                baseline_head: Some(c1.clone()),
                baseline_tree_oid: applied1.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let staged_conflict = staged_guard
            .conflict
            .expect("AA-001: staged index change (`git rm --cached`) MUST trigger conflict");
        assert!(
            staged_conflict
                .files
                .iter()
                .any(|f| f.path == "app.rs" && f.conflict_kind == "destination_staged"),
            "AA-001: expected destination_staged conflict for app.rs, got {:?}",
            staged_conflict.files
        );
        // Verify staged state on dst was NOT wiped!
        let dst_state_after = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        assert!(
            dst_state_after.has_staged_changes,
            "AA-001: staged index on destination must remain untouched"
        );

        // Restore dst index so we can test non-HEAD branch protection & dirty-same-HEAD update
        git_ok(&dst, &["reset", "--mixed", "HEAD"]).await.unwrap();

        // 4. Non-HEAD local branch protection: create `feature` on both with diverged commits while
        //    both sit on `main`. Sync MUST NOT rewind dst's `feature` branch!
        git_ok(&src, &["branch", "feature", &c1]).await.unwrap();
        git_ok(&dst, &["checkout", "-b", "feature", &c1]).await.unwrap();
        std::fs::write(dst.join("feat_dst.txt"), "dst-feature-commit\n").unwrap();
        git_commit_all(&dst, "dst local feature commit").await;
        let dst_feat_oid = git_ok(&dst, &["rev-parse", "refs/heads/feature"])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&dst, &["checkout", "main"]).await.unwrap();

        git_ok(&src, &["checkout", "feature"]).await.unwrap();
        std::fs::write(src.join("feat_src.txt"), "src-feature-commit\n").unwrap();
        git_commit_all(&src, "src feature commit").await;
        git_ok(&src, &["checkout", "main"]).await.unwrap();

        let dst_state2 = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        let exp3 = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-a",
            &dst_state2.known_oids,
            true,
        )
        .await
        .unwrap();
        let branch_guard = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp3.branch.as_deref(),
            exp3.head_commit.as_deref(),
            exp3.sync_ref.as_deref(),
            exp3.sync_commit.as_deref(),
            exp3.has_dirty_snapshot,
            exp3.empty_repo,
            &exp3.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp3.working_tree_oid.clone(),
                baseline_head: Some(c1.clone()),
                baseline_tree_oid: applied1.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let br_conflict = branch_guard
            .conflict
            .expect("AA-001: diverged non-HEAD branch MUST return conflict");
        assert!(
            br_conflict
                .files
                .iter()
                .any(|f| f.path == "refs/heads/feature" && f.conflict_kind == "branch_diverged"),
            "AA-001: expected branch_diverged for refs/heads/feature, got {:?}",
            br_conflict.files
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", "refs/heads/feature"])
                .await
                .unwrap()
                .trim(),
            dst_feat_oid,
            "AA-001: non-HEAD local branch must NOT be rewound"
        );

        // Delete diverged feature branch on dst & sync cleanly to C2
        git_ok(&dst, &["branch", "-D", "feature"]).await.unwrap();
        let applied_c2 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp3.branch.as_deref(),
            exp3.head_commit.as_deref(),
            exp3.sync_ref.as_deref(),
            exp3.sync_commit.as_deref(),
            exp3.has_dirty_snapshot,
            exp3.empty_repo,
            &exp3.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp3.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(applied_c2.conflict.is_none());

        // 5. Same-HEAD dirty update without destination edits MUST NOT falsely conflict!
        std::fs::write(src.join("app.rs"), "pub fn v2_dirty1() {}\n").unwrap();
        let st_before_d1 = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        let exp_d1 = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-a",
            &st_before_d1.known_oids,
            true,
        )
        .await
        .unwrap();
        let applied_d1 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp_d1.branch.as_deref(),
            exp_d1.head_commit.as_deref(),
            exp_d1.sync_ref.as_deref(),
            exp_d1.sync_commit.as_deref(),
            exp_d1.has_dirty_snapshot,
            exp_d1.empty_repo,
            &exp_d1.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp_d1.working_tree_oid.clone(),
                baseline_head: applied_c2.head_commit.clone(),
                baseline_tree_oid: applied_c2.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(applied_d1.conflict.is_none());
        assert_eq!(
            std::fs::read_to_string(dst.join("app.rs")).unwrap(),
            "pub fn v2_dirty1() {}\n"
        );

        // Source edits dirty file again on the SAME HEAD commit; destination stayed untouched.
        std::fs::write(src.join("app.rs"), "pub fn v2_dirty2() {}\n").unwrap();
        let st_before_d2 = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        let exp_d2 = export_local_repo_bundle(
            &src.to_string_lossy(),
            "node-a",
            &st_before_d2.known_oids,
            true,
        )
        .await
        .unwrap();
        let applied_d2 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp_d2.branch.as_deref(),
            exp_d2.head_commit.as_deref(),
            exp_d2.sync_ref.as_deref(),
            exp_d2.sync_commit.as_deref(),
            exp_d2.has_dirty_snapshot,
            exp_d2.empty_repo,
            &exp_d2.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp_d2.working_tree_oid.clone(),
                baseline_head: applied_d1.head_commit.clone(),
                baseline_tree_oid: applied_d1.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            applied_d2.conflict.is_none(),
            "AA-001: updating dirty edits on same HEAD with untouched destination must NOT falsely conflict: {:?}",
            applied_d2.conflict
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("app.rs")).unwrap(),
            "pub fn v2_dirty2() {}\n"
        );

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
        let _ = std::fs::remove_dir_all(&nongit_dst);
    }

    #[tokio::test]
    async fn archive_late_failure_preserves_live_tree() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        for dir in [&src, &dst] {
            std::fs::create_dir(dir).unwrap();
        }
        for name in ["a", "b"] {
            std::fs::write(src.join(name), "new").unwrap();
            std::fs::write(dst.join(name), "old").unwrap();
        }
        let mut arc = export_local_path_archive(src.to_str().unwrap(), false, 4096)
            .await
            .unwrap();
        assert!(
            apply_local_path_archive_with_limits(
                dst.to_str().unwrap(),
                "directory",
                &arc.archive_bytes,
                3,
                4
            )
            .await
            .is_err()
        );
        arc.archive_bytes.pop();
        assert!(
            apply_local_path_archive_with_limits(
                dst.to_str().unwrap(),
                "directory",
                &arc.archive_bytes,
                100,
                4
            )
            .await
            .is_err()
        );
        for name in ["a", "b"] {
            assert_eq!(std::fs::read(dst.join(name)).unwrap(), b"old");
        }
    }

    #[tokio::test]
    async fn locked_index_and_backup_failure_preserve_target_and_cleanup_staging() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        for dir in [&src, &dst] {
            std::fs::create_dir(dir).unwrap();
            git_ok(dir, &["init", "-b", "main"]).await.unwrap();
            std::fs::write(dir.join("tracked"), dir.to_string_lossy().as_bytes()).unwrap();
            git_commit_all(dir, "base").await;
        }
        let lock = dst.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        assert!(
            inspect_local_repo_state(dst.to_str().unwrap())
                .await
                .is_err()
        );
        let sentinel = dst.join(".git/anvil-sync-in-progress");
        std::fs::write(&sentinel, "HEAD").unwrap();
        assert!(recover_interrupted_sync_sentinel(&dst).await.is_err());
        assert!(sentinel.exists());
        std::fs::remove_file(lock).unwrap();
        let exp = export_local_repo_bundle(src.to_str().unwrap(), "source", &[], true)
            .await
            .unwrap();
        std::fs::write(dst.join("mine"), "local").unwrap();
        git_ok(&dst, &["update-ref", "refs/anvil/backup", "HEAD"])
            .await
            .unwrap();
        let result = apply_local_repo_bundle_with_options(
            dst.to_str().unwrap(),
            exp.branch.as_deref(),
            exp.head_commit.as_deref(),
            exp.sync_ref.as_deref(),
            exp.sync_commit.as_deref(),
            exp.has_dirty_snapshot,
            exp.empty_repo,
            &exp.bundle_bytes,
            ApplyRepoBundleOptions {
                force_overwrite: true,
                create_backup_ref: true,
                ..Default::default()
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read(dst.join("mine")).unwrap(), b"local");
        assert!(
            git_ok(&dst, &["for-each-ref", "refs/anvil/incoming"])
                .await
                .unwrap()
                .trim()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn anv25_preserves_staged_content_when_working_file_matches_head_and_backs_up_both() {
        let base = std::env::temp_dir().join(format!("anvil-anv25-{}", Uuid::new_v4().simple()));
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src).unwrap();

        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(src.join("README.md"), "# Minutejar\nbase line\n").unwrap();
        std::fs::write(src.join("partial.txt"), "base\n").unwrap();
        std::fs::write(src.join("to_remove.txt"), "keep on disk\n").unwrap();
        git_commit_all(&src, "initial").await;

        // Initial clean sync into disposable destination
        let exp0 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &[], true)
            .await
            .unwrap();
        let app0 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp0.branch.as_deref(),
            exp0.head_commit.as_deref(),
            exp0.sync_ref.as_deref(),
            exp0.sync_commit.as_deref(),
            exp0.has_dirty_snapshot,
            exp0.empty_repo,
            &exp0.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp0.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(app0.conflict.is_none());

        // Step 1-2: Append marker to README.md, stage it, save index blob ID, then restore ONLY working file from HEAD.
        std::fs::write(
            dst.join("README.md"),
            "# Minutejar\nbase line\nstaged-marker\n",
        )
        .unwrap();
        git_ok(&dst, &["add", "README.md"]).await.unwrap();
        let staged_readme_blob = git_ok(&dst, &["rev-parse", ":README.md"])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&dst, &["restore", "--worktree", "--source=HEAD", "README.md"])
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join("README.md")).unwrap(),
            "# Minutejar\nbase line\n"
        );
        let status_before = git_ok(&dst, &["status", "--porcelain=v1"]).await.unwrap();
        assert!(
            status_before.contains("MM README.md"),
            "expected MM README.md, got: {status_before}"
        );

        // Step 3: Sync once WITHOUT source changes (no-op) -> must preserve staged blob, working file, and status.
        let st1 = inspect_local_repo_state(&dst.to_string_lossy())
            .await
            .unwrap();
        let exp1 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st1.known_oids, true)
            .await
            .unwrap();
        assert!(exp1.skipped_up_to_date);
        let app1 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp1.branch.as_deref(),
            exp1.head_commit.as_deref(),
            exp1.sync_ref.as_deref(),
            exp1.sync_commit.as_deref(),
            exp1.has_dirty_snapshot,
            exp1.empty_repo,
            &exp1.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp1.working_tree_oid.clone(),
                baseline_head: app0.head_commit.clone(),
                baseline_tree_oid: app0.working_tree_oid.clone(),
                skipped_up_to_date: exp1.skipped_up_to_date,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(app1.skipped_no_op, "no-op sync must not mutate replica");
        assert_eq!(
            git_ok(&dst, &["rev-parse", ":README.md"])
                .await
                .unwrap()
                .trim(),
            staged_readme_blob
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("README.md")).unwrap(),
            "# Minutejar\nbase line\n"
        );
        assert_eq!(
            git_ok(&dst, &["status", "--porcelain=v1"]).await.unwrap(),
            status_before
        );

        // Also add a partially staged file and a staged delete (git rm --cached) on dst.
        std::fs::write(dst.join("partial.txt"), "base\nstaged-only\n").unwrap();
        git_ok(&dst, &["add", "partial.txt"]).await.unwrap();
        let staged_partial_blob = git_ok(&dst, &["rev-parse", ":partial.txt"])
            .await
            .unwrap()
            .trim()
            .to_string();
        std::fs::write(dst.join("partial.txt"), "base\nunstaged-disk\n").unwrap();
        git_ok(&dst, &["rm", "--cached", "to_remove.txt"])
            .await
            .unwrap();

        let status_all_before = git_ok(&dst, &["status", "--porcelain=v1"]).await.unwrap();

        // Step 4: Commit ONLY .gitignore change on source and sync -> must report conflict BEFORE mutation.
        std::fs::write(src.join(".gitignore"), "*.log\n").unwrap();
        git_commit_all(&src, "add gitignore").await;

        let st2 = inspect_local_repo_state(&dst.to_string_lossy())
            .await
            .unwrap();
        let exp2 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st2.known_oids, true)
            .await
            .unwrap();
        let app2 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp2.branch.as_deref(),
            exp2.head_commit.as_deref(),
            exp2.sync_ref.as_deref(),
            exp2.sync_commit.as_deref(),
            exp2.has_dirty_snapshot,
            exp2.empty_repo,
            &exp2.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp2.working_tree_oid.clone(),
                baseline_head: app0.head_commit.clone(),
                baseline_tree_oid: app0.working_tree_oid.clone(),
                skipped_up_to_date: exp2.skipped_up_to_date,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            app2.conflict.is_some(),
            "ANV-25: incoming .gitignore commit must conflict rather than clobber staged index"
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", ":README.md"])
                .await
                .unwrap()
                .trim(),
            staged_readme_blob
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", ":partial.txt"])
                .await
                .unwrap()
                .trim(),
            staged_partial_blob
        );
        assert_eq!(
            git_ok(&dst, &["status", "--porcelain=v1"]).await.unwrap(),
            status_all_before
        );

        // Step 5: Backup & apply MUST preserve BOTH staged index versions AND unstaged working tree versions!
        let app_backup = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp2.branch.as_deref(),
            exp2.head_commit.as_deref(),
            exp2.sync_ref.as_deref(),
            exp2.sync_commit.as_deref(),
            exp2.has_dirty_snapshot,
            exp2.empty_repo,
            &exp2.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp2.working_tree_oid.clone(),
                baseline_head: app0.head_commit.clone(),
                baseline_tree_oid: app0.working_tree_oid.clone(),
                force_overwrite: true,
                create_backup_ref: true,
                skipped_up_to_date: exp2.skipped_up_to_date,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let backup_ref = app_backup
            .backup_ref
            .expect("ANV-25: backup_ref must be created");
        // Unstaged working tree in main backup_ref:
        assert_eq!(
            git_ok(&dst, &["show", &format!("{backup_ref}:README.md")])
                .await
                .unwrap(),
            "# Minutejar\nbase line\n"
        );
        assert_eq!(
            git_ok(&dst, &["show", &format!("{backup_ref}:partial.txt")])
                .await
                .unwrap(),
            "base\nunstaged-disk\n"
        );
        assert_eq!(
            git_ok(&dst, &["show", &format!("{backup_ref}:to_remove.txt")])
                .await
                .unwrap(),
            "keep on disk\n"
        );
        // Staged index tree in `<backup_ref>-index`:
        let index_backup_ref = format!("{backup_ref}-index");
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("{index_backup_ref}:README.md")])
                .await
                .unwrap()
                .trim(),
            staged_readme_blob,
            "ANV-25: backup must preserve exact staged README.md blob"
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("{index_backup_ref}:partial.txt")])
                .await
                .unwrap()
                .trim(),
            staged_partial_blob,
            "ANV-25: backup must preserve exact staged partial.txt blob"
        );
        assert!(
            git_ok(
                &dst,
                &["rev-parse", "--verify", &format!("{index_backup_ref}:to_remove.txt")]
            )
            .await
            .is_err(),
            "ANV-25: staged delete must be absent from index backup tree"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn anv26_protects_local_branches_and_tags_atomically_and_backs_up_overwritten_refs() {
        let base = std::env::temp_dir().join(format!("anvil-anv26-{}", Uuid::new_v4().simple()));
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src).unwrap();

        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        std::fs::write(src.join("app.txt"), "v1\n").unwrap();
        git_commit_all(&src, "v1").await;
        git_ok(&src, &["branch", "ff_branch"]).await.unwrap();

        // Sync initial state to dst
        let exp0 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &[], true)
            .await
            .unwrap();
        let app0 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp0.branch.as_deref(),
            exp0.head_commit.as_deref(),
            exp0.sync_ref.as_deref(),
            exp0.sync_commit.as_deref(),
            exp0.has_dirty_snapshot,
            exp0.empty_repo,
            &exp0.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp0.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(app0.conflict.is_none());

        // On dst: create a destination-only commit on inactive branch `side`, plus lightweight tag `v-light` and annotated tag `v-ann`.
        let main_br = app0.branch.clone().unwrap();
        git_ok(&dst, &["checkout", "-b", "side"]).await.unwrap();
        std::fs::write(dst.join("side.txt"), "dest-side\n").unwrap();
        git_commit_all(&dst, "dest side commit").await;
        let dst_side_oid = git_ok(&dst, &["rev-parse", "refs/heads/side"])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&dst, &["tag", "v-light", &dst_side_oid]).await.unwrap();
        let mut tag_cmd = Command::new("git");
        tag_cmd
            .arg("-C")
            .arg(&dst)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(["tag", "-a", "v-ann", "-m", "dest annotated", &dst_side_oid]);
        assert!(tag_cmd.output().await.unwrap().status.success());
        let dst_ann_oid = git_ok(&dst, &["rev-parse", "refs/tags/v-ann"])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&dst, &["checkout", &main_br]).await.unwrap();

        // On src: advance main AND advance ff_branch (fast-forwardable!) AND create colliding side/v-light/v-ann pointing elsewhere.
        std::fs::write(src.join("app.txt"), "v2\n").unwrap();
        git_commit_all(&src, "v2 on main").await;
        let src_main_oid = git_ok(&src, &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&src, &["branch", "-f", "ff_branch", &src_main_oid])
            .await
            .unwrap();
        git_ok(&src, &["branch", "-f", "side", &src_main_oid])
            .await
            .unwrap();
        git_ok(&src, &["tag", "v-light", &src_main_oid]).await.unwrap();
        let mut src_tag_cmd = Command::new("git");
        src_tag_cmd
            .arg("-C")
            .arg(&src)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(["tag", "-a", "v-ann", "-m", "src annotated", &src_main_oid]);
        assert!(src_tag_cmd.output().await.unwrap().status.success());

        // Snapshot ALL destination refs + HEAD before refusal.
        let refs_before = git_ok(
            &dst,
            &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads", "refs/tags"],
        )
        .await
        .unwrap();
        let head_before = git_ok(&dst, &["rev-parse", "HEAD"]).await.unwrap();

        let st1 = inspect_local_repo_state(&dst.to_string_lossy())
            .await
            .unwrap();
        let exp1 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st1.known_oids, true)
            .await
            .unwrap();
        let app1 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp1.branch.as_deref(),
            exp1.head_commit.as_deref(),
            exp1.sync_ref.as_deref(),
            exp1.sync_commit.as_deref(),
            exp1.has_dirty_snapshot,
            exp1.empty_repo,
            &exp1.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp1.working_tree_oid.clone(),
                baseline_head: app0.head_commit.clone(),
                baseline_tree_oid: app0.working_tree_oid.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            app1.conflict.is_some(),
            "ANV-26: divergent branch and tags must conflict before mutating any ref"
        );
        // Atomic refusal: EVERY ref and HEAD on dst must be 100% identical before & after!
        assert_eq!(
            git_ok(
                &dst,
                &["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads", "refs/tags"],
            )
            .await
            .unwrap(),
            refs_before,
            "ANV-26: one collision cannot leave partially applied refs (e.g. ff_branch)"
        );
        assert_eq!(git_ok(&dst, &["rev-parse", "HEAD"]).await.unwrap(), head_before);

        // Backup & apply MUST back up overwritten branches & tags so they can be recovered!
        let app_backup = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp1.branch.as_deref(),
            exp1.head_commit.as_deref(),
            exp1.sync_ref.as_deref(),
            exp1.sync_commit.as_deref(),
            exp1.has_dirty_snapshot,
            exp1.empty_repo,
            &exp1.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp1.working_tree_oid.clone(),
                baseline_head: app0.head_commit.clone(),
                baseline_tree_oid: app0.working_tree_oid.clone(),
                force_overwrite: true,
                create_backup_ref: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let backup_ref = app_backup
            .backup_ref
            .expect("ANV-26: backup_ref must be created");
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("{backup_ref}-refs/heads/side")])
                .await
                .unwrap()
                .trim(),
            dst_side_oid,
            "ANV-26: backup must preserve overwritten divergent branch ref"
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("{backup_ref}-refs/tags/v-light")])
                .await
                .unwrap()
                .trim(),
            dst_side_oid,
            "ANV-26: backup must preserve overwritten lightweight tag ref"
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("{backup_ref}-refs/tags/v-ann")])
                .await
                .unwrap()
                .trim(),
            dst_ann_oid,
            "ANV-26: backup must preserve overwritten annotated tag ref"
        );

        // Also verify zero-new-commit ref-only update (e.g. source moves lightweight tag `v-light` to an existing commit)
        // when dst already has the commit OID in known_oids!
        let v1_oid = app0.head_commit.clone().unwrap();
        git_ok(&src, &["tag", "-f", "v-light", &v1_oid]).await.unwrap();
        let st2 = inspect_local_repo_state(&dst.to_string_lossy())
            .await
            .unwrap();
        let exp2 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st2.known_oids, true)
            .await
            .unwrap();
        let app2 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp2.branch.as_deref(),
            exp2.head_commit.as_deref(),
            exp2.sync_ref.as_deref(),
            exp2.sync_commit.as_deref(),
            exp2.has_dirty_snapshot,
            exp2.empty_repo,
            &exp2.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp2.working_tree_oid.clone(),
                baseline_head: app_backup.head_commit.clone(),
                baseline_tree_oid: app_backup.working_tree_oid.clone(),
                skipped_up_to_date: exp2.skipped_up_to_date,
                source_branch_refs: exp2.source_branch_refs.clone(),
                source_tag_refs: exp2.source_tag_refs.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            app2.conflict.is_some(),
            "ANV-26: tag collision pointing to an already-known commit must STILL be detected"
        );

        // Verify ordinary clean fast-forward + new lightweight & annotated tags apply cleanly!
        git_ok(&src, &["tag", "-f", "v-light", &src_main_oid]).await.unwrap();
        std::fs::write(src.join("app.txt"), "v3\n").unwrap();
        git_commit_all(&src, "v3 on main").await;
        let src_v3_oid = git_ok(&src, &["rev-parse", "HEAD"]).await.unwrap().trim().to_string();
        git_ok(&src, &["branch", "-f", "ff_branch", &src_v3_oid]).await.unwrap();
        git_ok(&src, &["tag", "v-new-light", &src_v3_oid]).await.unwrap();
        let mut new_ann_cmd = Command::new("git");
        new_ann_cmd
            .arg("-C")
            .arg(&src)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@anvil.local")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@anvil.local")
            .args(["tag", "-a", "v-new-ann", "-m", "new annotated on v3", &src_v3_oid]);
        assert!(new_ann_cmd.output().await.unwrap().status.success());
        let src_new_ann_oid = git_ok(&src, &["rev-parse", "refs/tags/v-new-ann"])
            .await
            .unwrap()
            .trim()
            .to_string();

        let st3 = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        let exp3 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st3.known_oids, true)
            .await
            .unwrap();
        let app3 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp3.branch.as_deref(),
            exp3.head_commit.as_deref(),
            exp3.sync_ref.as_deref(),
            exp3.sync_commit.as_deref(),
            exp3.has_dirty_snapshot,
            exp3.empty_repo,
            &exp3.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp3.working_tree_oid.clone(),
                baseline_head: app_backup.head_commit.clone(),
                baseline_tree_oid: app_backup.working_tree_oid.clone(),
                skipped_up_to_date: exp3.skipped_up_to_date,
                source_branch_refs: exp3.source_branch_refs.clone(),
                source_tag_refs: exp3.source_tag_refs.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            app3.conflict.is_none(),
            "ANV-26: clean fast-forward + new tags must succeed: {:?}",
            app3.conflict
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", "refs/heads/ff_branch"]).await.unwrap().trim(),
            src_v3_oid
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", "refs/tags/v-new-light"]).await.unwrap().trim(),
            src_v3_oid
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", "refs/tags/v-new-ann"]).await.unwrap().trim(),
            src_new_ann_oid
        );

        // Verify destination checked out on DIFFERENT branch (`other`) still protects diverged inactive `refs/heads/main`!
        git_ok(&dst, &["checkout", "-b", "other"]).await.unwrap();
        git_ok(&dst, &["checkout", &main_br]).await.unwrap();
        std::fs::write(dst.join("local_main.txt"), "only on dst main\n").unwrap();
        git_commit_all(&dst, "dst-only main commit").await;
        let dst_main_diverged = git_ok(&dst, &["rev-parse", &format!("refs/heads/{main_br}")])
            .await
            .unwrap()
            .trim()
            .to_string();
        git_ok(&dst, &["checkout", "other"]).await.unwrap();
        // Now dst HEAD is on `other` (which IS an ancestor of src's new main commit!),
        // while inactive `refs/heads/main` has a destination-only commit!
        std::fs::write(src.join("app.txt"), "v4\n").unwrap();
        git_commit_all(&src, "v4 on main").await;
        let st4 = inspect_local_repo_state(&dst.to_string_lossy()).await.unwrap();
        let exp4 = export_local_repo_bundle(&src.to_string_lossy(), "node-a", &st4.known_oids, true)
            .await
            .unwrap();
        let app4 = apply_local_repo_bundle_with_options(
            &dst.to_string_lossy(),
            exp4.branch.as_deref(),
            exp4.head_commit.as_deref(),
            exp4.sync_ref.as_deref(),
            exp4.sync_commit.as_deref(),
            exp4.has_dirty_snapshot,
            exp4.empty_repo,
            &exp4.bundle_bytes,
            ApplyRepoBundleOptions {
                source_tree_oid: exp4.working_tree_oid.clone(),
                baseline_head: app3.head_commit.clone(),
                baseline_tree_oid: app3.working_tree_oid.clone(),
                skipped_up_to_date: exp4.skipped_up_to_date,
                source_branch_refs: exp4.source_branch_refs.clone(),
                source_tag_refs: exp4.source_tag_refs.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            app4.conflict.is_some(),
            "ANV-26: diverged inactive target_branch must conflict even when dst HEAD is on another branch"
        );
        assert_eq!(
            git_ok(&dst, &["rev-parse", &format!("refs/heads/{main_br}")])
                .await
                .unwrap()
                .trim(),
            dst_main_diverged
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn apply_local_path_archive_rejects_gzip_bomb_entry_cap_and_symlinks() {
        use flate2::Compression;
        use flate2::write::GzEncoder;

        // 1. Gzip bomb / cumulative byte limit exceeded (highly compressible zeroes).
        let mut gz_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut gz_buf, Compression::best());
            let mut builder = tar::Builder::new(enc);
            let data = vec![0u8; 256 * 1024];
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "bomb.bin", data.as_slice())
                .unwrap();
            let enc = builder.into_inner().unwrap();
            enc.finish().unwrap();
        }
        let dst_bomb = temp_repo_dir("gz-bomb");
        let bomb_err = apply_local_path_archive_with_limits(
            &dst_bomb.to_string_lossy(),
            "directory",
            &gz_buf,
            16 * 1024, // 16 KiB limit vs 256 KiB payload
            100,
        )
        .await
        .unwrap_err();
        assert!(
            bomb_err.to_string().contains("exceeds limit"),
            "gzip bomb must be rejected, got {bomb_err}"
        );
        let _ = std::fs::remove_dir_all(&dst_bomb);

        // 2. Entry-count cap exceeded.
        let mut many_buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut many_buf, Compression::fast());
            let mut builder = tar::Builder::new(enc);
            for i in 0..12 {
                let data = b"x";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, format!("f{i}.txt"), data.as_slice())
                    .unwrap();
            }
            let enc = builder.into_inner().unwrap();
            enc.finish().unwrap();
        }
        let dst_many = temp_repo_dir("gz-many");
        let many_err = apply_local_path_archive_with_limits(
            &dst_many.to_string_lossy(),
            "directory",
            &many_buf,
            1024 * 1024,
            5, // max 5 entries vs 12 in archive
        )
        .await
        .unwrap_err();
        assert!(
            many_err.to_string().contains("maximum entry count"),
            "entry count overflow must be rejected, got {many_err}"
        );
        let _ = std::fs::remove_dir_all(&dst_many);

        // 3. Existing symlink inside destination directory cannot be traversed during extraction.
        #[cfg(unix)]
        {
            let dst_sym = temp_repo_dir("gz-sym");
            let outside = temp_repo_dir("gz-outside");
            std::os::unix::fs::symlink(&outside, dst_sym.join("sub")).unwrap();
            let mut sym_buf = Vec::new();
            {
                let enc = GzEncoder::new(&mut sym_buf, Compression::fast());
                let mut builder = tar::Builder::new(enc);
                let data = b"pwned";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, "sub/escape.txt", data.as_slice())
                    .unwrap();
                let enc = builder.into_inner().unwrap();
                enc.finish().unwrap();
            }
            let sym_err = apply_local_path_archive_with_limits(
                &dst_sym.to_string_lossy(),
                "directory",
                &sym_buf,
                1024 * 1024,
                100,
            )
            .await
            .unwrap_err();
            assert!(
                sym_err.to_string().contains("symlink"),
                "extracting through symlink must be rejected, got {sym_err}"
            );
            assert!(!outside.join("escape.txt").exists());
            let _ = std::fs::remove_dir_all(&dst_sym);
            let _ = std::fs::remove_dir_all(&outside);
        }
    }

    #[tokio::test]
    async fn m10_concurrent_apply_serialized_uuid_refs_cleaned_and_sentinel_recovers_index() {
        let src = temp_repo_dir("m10-src");
        let dst = temp_repo_dir("m10-dst");

        git_ok(&src, &["init", "-b", "main"]).await.unwrap();
        git_ok(&src, &["config", "user.email", "t@example.com"])
            .await
            .unwrap();
        git_ok(&src, &["config", "user.name", "Test"])
            .await
            .unwrap();
        std::fs::write(src.join("app.txt"), "v1\n").unwrap();
        git_ok(&src, &["add", "."]).await.unwrap();
        git_ok(&src, &["commit", "-m", "init"]).await.unwrap();
        std::fs::write(src.join("app.txt"), "v1-dirty\n").unwrap();

        let exported = export_local_repo_bundle(&src.to_string_lossy(), "src-node", &[], true)
            .await
            .unwrap();
        let bytes = exported.bundle_bytes.clone();

        // 1. Two concurrent applies to the same canonical destination repo serialize cleanly
        //    and leave zero `refs/anvil/incoming/*` refs behind.
        let dst_str = dst.to_string_lossy().into_owned();
        let (r1, r2) = tokio::join!(
            apply_local_repo_bundle_with_options(
                &dst_str,
                exported.branch.as_deref(),
                exported.head_commit.as_deref(),
                exported.sync_ref.as_deref(),
                exported.sync_commit.as_deref(),
                exported.has_dirty_snapshot,
                exported.empty_repo,
                &bytes,
                ApplyRepoBundleOptions::default(),
            ),
            apply_local_repo_bundle_with_options(
                &dst_str,
                exported.branch.as_deref(),
                exported.head_commit.as_deref(),
                exported.sync_ref.as_deref(),
                exported.sync_commit.as_deref(),
                exported.has_dirty_snapshot,
                exported.empty_repo,
                &bytes,
                ApplyRepoBundleOptions::default(),
            ),
        );
        let r1 = r1.expect("concurrent apply 1");
        let r2 = r2.expect("concurrent apply 2");
        assert!(r1.conflict.is_none());
        assert!(r2.conflict.is_none());
        assert_eq!(std::fs::read_to_string(dst.join("app.txt")).unwrap(), "v1-dirty\n");
        let lingering = git_ok(
            &dst,
            &["for-each-ref", "--format=%(refname)", "refs/anvil/incoming"],
        )
        .await
        .unwrap();
        assert!(
            lingering.trim().is_empty(),
            "M10: no lingering refs/anvil/incoming/* should remain, got: {lingering}"
        );

        // 2. Simulate a crash between `read-tree --reset -u` and `reset --mixed` by staging a
        //    dirty edit into `.git/index` and leaving `.git/anvil-sync-in-progress` on disk.
        git_ok(&dst, &["add", "app.txt"]).await.unwrap();
        let sentinel = dst.join(".git/anvil-sync-in-progress");
        std::fs::write(&sentinel, "interrupted\n").unwrap();
        assert!(sentinel.is_file());

        // Next sync MUST automatically recover the wedged index, remove the sentinel, and succeed
        // without reporting a false staged-index conflict!
        let recovered = apply_local_repo_bundle_with_options(
            &dst_str,
            exported.branch.as_deref(),
            exported.head_commit.as_deref(),
            exported.sync_ref.as_deref(),
            exported.sync_commit.as_deref(),
            exported.has_dirty_snapshot,
            exported.empty_repo,
            &bytes,
            ApplyRepoBundleOptions::default(),
        )
        .await
        .expect("sentinel recovery apply");
        assert!(
            recovered.conflict.is_none(),
            "M10: sentinel recovery must clear wedged index instead of raising conflict: {:?}",
            recovered.conflict
        );
        assert!(!sentinel.exists(), "M10: sentinel must be removed after recovery");

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }
}
