//! Canonical read-only workspace filesystem tree, git worktree, and visual-diff inspector.
//!
//! Shared by `anvil-agentd` (serving `/v1/peer/fs/tree` and `/v1/peer/fs/diff` over the peer mesh),
//! `anvil-runtime` (serving `InspectWorkspaceFsTree` / `InspectWorkspaceFileDiff`), and
//! `anvil-viz-server` (rendering live per-node 3D FS islands and diff modals in Iso Studio).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use anvil_protocol::{
    PeerFileVisualDiff, PeerFsDiffRequest, PeerFsDiffResponse, PeerFsTreeEntry, PeerFsTreeRequest,
    PeerFsTreeResponse, PeerWorktreeInfo,
};

use crate::workspace::summarize_touched_areas;

pub const MAX_SCAN_ENTRIES: usize = 140;
pub const MAX_DIFF_PREVIEW_BYTES: usize = 6 * 1024;
pub const MAX_FULL_DIFF_BYTES: usize = 128 * 1024;
/// Hard pre-read byte cap for `read_local_file_visual_diff` so multi-GB files or special files
/// cannot exhaust daemon memory (`C4`).
pub const MAX_DIFF_READ_BYTES: u64 = 2 * 1024 * 1024;

/// Compact per-file `(status, byte_len, mtime_ms)` fingerprint for live filesystem delta detection.
pub type WorkspaceFingerprint = BTreeMap<String, (String, u64, u64)>;

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'));
    if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

pub fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".worktrees"
            | ".output"
            | ".nitro"
            | ".tanstack"
            | "target"
            | "node_modules"
            | ".next"
            | ".turbo"
            | "dist"
            | "build"
            | "__pycache__"
            | ".venv"
            | ".cache"
            | ".pytest_cache"
            | ".DS_Store"
    )
}

/// Safely resolve a relative POSIX path inside `workspace_root`, rejecting `..`, absolute paths,
/// or symlink escapes outside the workspace. When `allow_root` is true, `""` resolves to `workspace_root`.
pub fn resolve_jailed_path_or_root(
    workspace_root: &Path,
    rel_path: &str,
    allow_root: bool,
) -> Result<PathBuf, String> {
    let clean = rel_path.trim().replace('\\', "/");
    let root_canon = workspace_root
        .canonicalize()
        .map_err(|e| format!("workspace root unavailable: {e}"))?;
    if clean.is_empty() || clean == "." {
        if allow_root {
            return Ok(root_canon);
        }
        return Err("file path must be a non-empty relative path".to_string());
    }
    if clean.starts_with('/') {
        return Err("file path must be a relative path".to_string());
    }
    let rel = Path::new(&clean);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(format!("unsafe path component in '{rel_path}'")),
        }
    }
    let joined = root_canon.join(rel);
    // H10: Walk every path component checking `symlink_metadata` so dangling symlinks and
    // intermediate symlink escapes are rejected even when `joined.exists()` is false.
    let mut cur = root_canon.clone();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target_canon = std::fs::canonicalize(&cur).map_err(|_| {
                        format!("refusing dangling or unreadable symlink in '{rel_path}'")
                    })?;
                    if !target_canon.starts_with(&root_canon) {
                        return Err("path escapes workspace root via symlink".to_string());
                    }
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(format!("cannot inspect path component: {err}")),
            }
        }
    }
    if joined.exists() {
        let canon = joined
            .canonicalize()
            .map_err(|e| format!("cannot resolve file path: {e}"))?;
        if !canon.starts_with(&root_canon) {
            return Err("path escapes workspace root".to_string());
        }
        Ok(canon)
    } else {
        Ok(joined)
    }
}

pub fn resolve_jailed_path(workspace_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    resolve_jailed_path_or_root(workspace_root, rel_path, false)
}

pub fn canonicalize_lossy(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Discover all real git worktrees belonging to `repo_or_wt_path` via `git worktree list --porcelain`.
pub fn list_local_git_worktrees(
    repo_or_wt_path: &Path,
    active_workspace_path: &str,
) -> Vec<PeerWorktreeInfo> {
    if !repo_or_wt_path.exists() {
        return Vec::new();
    }
    let Some(raw) = run_git_string(repo_or_wt_path, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };

    let active_canon = if active_workspace_path.trim().is_empty() {
        canonicalize_lossy(repo_or_wt_path)
    } else {
        canonicalize_lossy(Path::new(active_workspace_path.trim()))
    };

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
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            if let Some(st) = current.take()
                && !st.path.is_empty()
            {
                stanzas.push(st);
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("worktree ") {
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
            if let Some(sha) = trimmed.strip_prefix("HEAD ") {
                let s = sha.trim();
                if !s.is_empty() && !s.chars().all(|c| c == '0') {
                    st.head = Some(s.chars().take(7).collect());
                }
            } else if let Some(bref) = trimmed.strip_prefix("branch ") {
                let cleaned = bref.trim().strip_prefix("refs/heads/").unwrap_or(bref.trim());
                if !cleaned.is_empty() {
                    st.branch = Some(cleaned.to_string());
                }
            } else if trimmed == "detached" {
                st.detached = true;
            } else if trimmed == "bare" {
                st.bare = true;
            } else if trimmed == "locked" || trimmed.starts_with("locked ") {
                st.locked = true;
            } else if trimmed == "prunable" || trimmed.starts_with("prunable ") {
                st.prunable = true;
            }
        }
    }
    if let Some(st) = current.take()
        && !st.path.is_empty()
    {
        stanzas.push(st);
    }

    const MAX_WORKTREES_DIRTY_SCAN: usize = 24;
    let mut non_bare = Vec::with_capacity(stanzas.len());
    let mut first_non_bare_seen = false;
    let mut target_branch: Option<String> = None;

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
            run_git_string(&raw_pb, &["symbolic-ref", "--short", "HEAD"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        if is_main {
            target_branch = branch.clone();
        }
        non_bare.push((is_main, st, raw_pb, exists_dir, canon_path, branch));
    }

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

        let mut dirty_count = 0usize;
        let mut ahead_count = 0usize;
        let mut behind_count = 0usize;
        let mut touched_files: Vec<String> = Vec::new();

        let is_active_workspace =
            canon_path == active_canon || st.path == active_workspace_path.trim();

        if exists_dir && !is_prunable && idx < MAX_WORKTREES_DIRTY_SCAN {
            // Sibling worktrees located on slow cross-OS mounts (e.g. WSL `/mnt/d/...` drvfs) can
            // take 10-30s for `git status` and stall FS inspection; only run full status on native
            // mounts or when the cross-OS worktree itself is the explicitly active workspace.
            if is_active_workspace || !is_slow_cross_os_mount(&raw_pb) {
                let timeout = if is_active_workspace {
                    std::time::Duration::from_secs(4)
                } else {
                    std::time::Duration::from_secs(2)
                };
                let status_map = read_git_status_map_with_timeout(&raw_pb, timeout);
                dirty_count = status_map.len();
                touched_files.extend(status_map.into_keys());
            }

            if let Some(ref target_ref) = target_branch
                && st.head.is_some()
                && branch.as_deref() != Some(target_ref.as_str())
            {
                let rev_range = format!("{target_ref}...HEAD");
                if let Some(counts_out) = run_git_string_with_timeout(
                    &raw_pb,
                    &["rev-list", "--left-right", "--count", &rev_range],
                    std::time::Duration::from_secs(2),
                ) {
                    let mut parts = counts_out.split_whitespace();
                    if let (Some(behind_s), Some(ahead_s)) = (parts.next(), parts.next()) {
                        behind_count = behind_s.parse::<usize>().unwrap_or(0);
                        ahead_count = ahead_s.parse::<usize>().unwrap_or(0);
                    }
                }
                if ahead_count > 0
                    && let Some(diff_names) = run_git_string_with_timeout(
                        &raw_pb,
                        &["diff", "--name-only", &rev_range],
                        std::time::Duration::from_secs(2),
                    )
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

        out.push(PeerWorktreeInfo {
            path: canon_path,
            name,
            branch,
            head_commit: st.head,
            is_main,
            is_detached: st.detached,
            is_locked: st.locked,
            is_prunable,
            dirty_count,
            is_active_workspace,
            ahead_count,
            behind_count,
            touched_areas,
        });
    }

    out
}

/// Validate that `requested_worktree` belongs to `active_workspace`'s git repository (or is
/// `active_workspace` itself) so callers can never read/diff/open arbitrary paths outside the repo.
pub fn resolve_local_project_worktree_path(
    active_workspace: &Path,
    requested_worktree: Option<&str>,
) -> Result<PathBuf, String> {
    let active_canon = canonicalize_lossy(active_workspace);
    let Some(req) = requested_worktree.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(PathBuf::from(active_canon));
    };
    let req_canon = canonicalize_lossy(Path::new(req));
    if req_canon == active_canon || req == active_workspace.to_string_lossy() {
        return Ok(PathBuf::from(active_canon));
    }

    let worktrees = list_local_git_worktrees(active_workspace, &active_canon);
    let matched = worktrees
        .into_iter()
        .find(|wt| wt.path == req_canon || wt.path == req)
        .ok_or_else(|| format!("worktree '{req}' does not belong to this project's git repository"))?;

    if matched.is_prunable {
        return Err(format!(
            "worktree '{}' is missing on disk (prunable)",
            matched.path
        ));
    }
    Ok(PathBuf::from(matched.path))
}

/// Scan a local workspace directory + git status/numstat and return sorted entries & fingerprint.
pub fn scan_local_workspace_tree(
    workspace_root: &Path,
) -> (Vec<PeerFsTreeEntry>, WorkspaceFingerprint) {
    if !workspace_root.exists() {
        return (Vec::new(), BTreeMap::new());
    }

    let git_status = read_git_status_map(workspace_root);
    let git_numstat = read_git_numstat_map(workspace_root);

    let mut entries: Vec<PeerFsTreeEntry> = Vec::new();
    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let mut fingerprint: WorkspaceFingerprint = BTreeMap::new();

    walk_dir(
        workspace_root,
        workspace_root,
        &git_status,
        &git_numstat,
        &mut entries,
        &mut seen_files,
        &mut seen_dirs,
        &mut fingerprint,
    );

    const MAX_EXTRA_DIRTY_FILES: usize = 60;
    let mut extra_dirty_added = 0usize;
    for (rel, status) in &git_status {
        if seen_files.contains(rel) || extra_dirty_added >= MAX_EXTRA_DIRTY_FILES {
            continue;
        }
        let mut acc = String::new();
        let parts: Vec<&str> = rel.split('/').collect();
        for seg in parts.iter().take(parts.len().saturating_sub(1)) {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            if seen_dirs.insert(acc.clone()) {
                entries.push(PeerFsTreeEntry {
                    path: acc.clone(),
                    is_dir: true,
                    status: "clean".to_string(),
                    added_lines: 0,
                    removed_lines: 0,
                });
            }
        }
        let abs = workspace_root.join(rel);
        let (mut added, removed) = git_numstat.get(rel).copied().unwrap_or((0, 0));
        let (file_len, mtime_ms) = if status == "deleted" {
            (0, 0)
        } else if let Ok(meta) = std::fs::symlink_metadata(&abs)
            && meta.is_file()
        {
            if status == "added"
                && added == 0
                && meta.len() <= 256 * 1024
                && let Ok(bytes) = std::fs::read(&abs)
                && !bytes.iter().take(2048).any(|&b| b == 0)
            {
                added = bytes.iter().filter(|&&b| b == b'\n').count() as u32
                    + u32::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            (meta.len(), mtime)
        } else {
            (0, 0)
        };
        seen_files.insert(rel.clone());
        entries.push(PeerFsTreeEntry {
            path: rel.clone(),
            is_dir: false,
            status: status.clone(),
            added_lines: added,
            removed_lines: removed,
        });
        fingerprint.insert(rel.clone(), (status.clone(), file_len, mtime_ms));
        extra_dirty_added += 1;
    }

    sort_entries(&mut entries);
    (entries, fingerprint)
}

/// Read the real visual diff (`unified_diff`, `old_content`, `new_content`, line counts) for one workspace file.
pub fn read_local_file_visual_diff(
    project_id: &str,
    workspace_root: &Path,
    rel_path: &str,
) -> Result<PeerFileVisualDiff, String> {
    let abs = resolve_jailed_path(workspace_root, rel_path)?;
    let norm_rel = rel_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();

    let status_map = read_git_status_map(workspace_root);
    let status = status_map
        .get(&norm_rel)
        .cloned()
        .unwrap_or_else(|| if abs.exists() { "clean" } else { "deleted" }.to_string());

    let head_exists = git_has_head(workspace_root);
    let old_bytes = if head_exists {
        run_git_bytes(workspace_root, &["show", &format!("HEAD:{norm_rel}")]).unwrap_or_default()
    } else {
        Vec::new()
    };
    let (new_bytes, new_total_bytes, new_was_capped) = match std::fs::metadata(&abs) {
        Ok(meta) if meta.is_file() => {
            use std::io::Read;
            let file_len = meta.len();
            let mut buf = Vec::with_capacity((file_len.min(MAX_DIFF_READ_BYTES)) as usize);
            if let Ok(f) = std::fs::File::open(&abs) {
                let _ = f.take(MAX_DIFF_READ_BYTES.saturating_add(1)).read_to_end(&mut buf);
            }
            let capped = (buf.len() as u64) > MAX_DIFF_READ_BYTES || file_len > MAX_DIFF_READ_BYTES;
            if (buf.len() as u64) > MAX_DIFF_READ_BYTES {
                buf.truncate(MAX_DIFF_READ_BYTES as usize);
            }
            (buf, file_len, capped)
        }
        Ok(_) => {
            return Err(format!(
                "refusing to read non-regular file '{}'",
                norm_rel
            ));
        }
        Err(_) => (Vec::new(), 0, false),
    };

    let is_binary = old_bytes.iter().take(4096).any(|&b| b == 0)
        || new_bytes.iter().take(4096).any(|&b| b == 0);
    if is_binary {
        return Ok(PeerFileVisualDiff {
            project_id: project_id.to_string(),
            path: norm_rel,
            status,
            added_lines: 0,
            removed_lines: 0,
            is_binary: true,
            truncated: new_was_capped,
            unified_diff: format!("Binary file ({} bytes)", new_total_bytes),
            old_content: String::new(),
            new_content: String::new(),
        });
    }

    let raw_old = String::from_utf8_lossy(&old_bytes).to_string();
    let raw_new = String::from_utf8_lossy(&new_bytes).to_string();

    let mut unified = if status == "added" || (!head_exists && new_total_bytes > 0) {
        synthesize_added_diff(&norm_rel, &raw_new)
    } else if status == "deleted" {
        synthesize_deleted_diff(&norm_rel, &raw_old)
    } else {
        let diff_out = if head_exists {
            run_git_string(workspace_root, &["diff", "-U3", "HEAD", "--", &norm_rel])
                .unwrap_or_default()
        } else {
            run_git_string(workspace_root, &["diff", "-U3", "--", &norm_rel]).unwrap_or_default()
        };
        if diff_out.trim().is_empty() && raw_old != raw_new {
            if raw_old.is_empty() {
                synthesize_added_diff(&norm_rel, &raw_new)
            } else {
                diff_out
            }
        } else {
            diff_out
        }
    };

    let (added_lines, removed_lines) = count_unified_diff_lines(&unified);
    let truncated = new_was_capped
        || unified.len() > MAX_FULL_DIFF_BYTES
        || raw_old.len() > MAX_FULL_DIFF_BYTES
        || raw_new.len() > MAX_FULL_DIFF_BYTES;
    if unified.len() > MAX_FULL_DIFF_BYTES {
        unified = truncate_utf8(&unified, MAX_FULL_DIFF_BYTES);
    }

    Ok(PeerFileVisualDiff {
        project_id: project_id.to_string(),
        path: norm_rel,
        status,
        added_lines,
        removed_lines,
        is_binary: false,
        truncated,
        unified_diff: unified,
        old_content: truncate_utf8(&raw_old, MAX_FULL_DIFF_BYTES),
        new_content: truncate_utf8(&raw_new, MAX_FULL_DIFF_BYTES),
    })
}

/// Serve a [`PeerFsTreeRequest`] locally on this node.
pub fn inspect_local_fs_tree(req: &PeerFsTreeRequest) -> PeerFsTreeResponse {
    let expanded = expand_tilde(&req.path);
    if !expanded.exists() || !expanded.is_dir() {
        return PeerFsTreeResponse {
            ok: false,
            resolved_path: expanded.to_string_lossy().to_string(),
            active_workspace_path: expanded.to_string_lossy().to_string(),
            entries: Vec::new(),
            worktrees: Vec::new(),
            fingerprint: BTreeMap::new(),
            error: Some(format!(
                "workspace directory does not exist on this node: {}",
                expanded.display()
            )),
        };
    }

    let active_canon = canonicalize_lossy(&expanded);
    let target_root = match resolve_local_project_worktree_path(
        &expanded,
        req.worktree_path.as_deref(),
    ) {
        Ok(p) => p,
        Err(err) => {
            return PeerFsTreeResponse {
                ok: false,
                resolved_path: active_canon.clone(),
                active_workspace_path: active_canon,
                entries: Vec::new(),
                worktrees: Vec::new(),
                fingerprint: BTreeMap::new(),
                error: Some(err),
            };
        }
    };

    let worktrees = if req.include_worktrees {
        list_local_git_worktrees(&expanded, &active_canon)
    } else {
        Vec::new()
    };
    let (entries, fingerprint) = scan_local_workspace_tree(&target_root);

    PeerFsTreeResponse {
        ok: true,
        resolved_path: target_root.to_string_lossy().to_string(),
        active_workspace_path: active_canon,
        entries,
        worktrees,
        fingerprint,
        error: None,
    }
}

/// Serve a [`PeerFsDiffRequest`] locally on this node.
pub fn inspect_local_fs_diff(req: &PeerFsDiffRequest) -> PeerFsDiffResponse {
    let expanded = expand_tilde(&req.workspace_path);
    if !expanded.exists() || !expanded.is_dir() {
        return PeerFsDiffResponse {
            ok: false,
            diff: None,
            error: Some(format!(
                "workspace directory does not exist on this node: {}",
                expanded.display()
            )),
        };
    }
    let target_root = match resolve_local_project_worktree_path(
        &expanded,
        req.worktree_path.as_deref(),
    ) {
        Ok(p) => p,
        Err(err) => {
            return PeerFsDiffResponse {
                ok: false,
                diff: None,
                error: Some(err),
            };
        }
    };
    match read_local_file_visual_diff(&req.project_id, &target_root, &req.path) {
        Ok(diff) => PeerFsDiffResponse {
            ok: true,
            diff: Some(diff),
            error: None,
        },
        Err(err) => PeerFsDiffResponse {
            ok: false,
            diff: None,
            error: Some(err),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    root: &Path,
    dir: &Path,
    git_status: &BTreeMap<String, String>,
    git_numstat: &BTreeMap<String, (u32, u32)>,
    entries: &mut Vec<PeerFsTreeEntry>,
    seen_files: &mut BTreeSet<String>,
    seen_dirs: &mut BTreeSet<String>,
    fingerprint: &mut WorkspaceFingerprint,
) {
    if entries.len() >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    children.sort_by(|a, b| {
        let a_dir = a.is_dir();
        let b_dir = b.is_dir();
        b_dir.cmp(&a_dir).then_with(|| a.file_name().cmp(&b.file_name()))
    });

    for path in children {
        if entries.len() >= MAX_SCAN_ENTRIES {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_ignored_dir(name) {
            continue;
        }
        let Ok(rel_os) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel_os.to_string_lossy().replace('\\', "/");
        if rel.is_empty() {
            continue;
        }

        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if seen_dirs.insert(rel.clone()) {
                entries.push(PeerFsTreeEntry {
                    path: rel,
                    is_dir: true,
                    status: "clean".to_string(),
                    added_lines: 0,
                    removed_lines: 0,
                });
            }
            walk_dir(
                root,
                &path,
                git_status,
                git_numstat,
                entries,
                seen_files,
                seen_dirs,
                fingerprint,
            );
        } else if meta.is_file() {
            let status = git_status
                .get(&rel)
                .cloned()
                .unwrap_or_else(|| "clean".to_string());
            let (mut added, removed) = git_numstat.get(&rel).copied().unwrap_or((0, 0));
            if status == "added"
                && added == 0
                && meta.len() <= 256 * 1024
                && let Ok(bytes) = std::fs::read(&path)
                && !bytes.iter().take(2048).any(|&b| b == 0)
            {
                added = bytes.iter().filter(|&&b| b == b'\n').count() as u32
                    + u32::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            fingerprint.insert(rel.clone(), (status.clone(), meta.len(), mtime_ms));
            seen_files.insert(rel.clone());
            entries.push(PeerFsTreeEntry {
                path: rel,
                is_dir: false,
                status,
                added_lines: added,
                removed_lines: removed,
            });
        }
    }
}

fn is_slow_cross_os_mount(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let bytes = raw.as_bytes();
    bytes.len() >= 7
        && raw.starts_with("/mnt/")
        && bytes[5].is_ascii_alphabetic()
        && bytes[6] == b'/'
}

pub fn read_git_status_map(root: &Path) -> BTreeMap<String, String> {
    read_git_status_map_with_timeout(root, std::time::Duration::from_secs(4))
}

fn read_git_status_map_with_timeout(
    root: &Path,
    timeout: std::time::Duration,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(out) =
        run_git_string_with_timeout(root, &["status", "--porcelain=v1", "-uall"], timeout)
    else {
        return map;
    };
    for line in out.lines() {
        let (Some(xy), Some(raw_tail)) = (line.get(..2), line.get(3..)) else {
            continue;
        };
        let raw_path = raw_tail.trim();
        let path_part = raw_path
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(raw_path)
            .trim_matches('"')
            .replace('\\', "/");
        if path_part.is_empty() || path_part.split('/').any(is_ignored_dir) {
            continue;
        }
        let status = if xy == "??" || xy.contains('A') {
            "added"
        } else if xy.contains('D') {
            "deleted"
        } else if xy.contains('R') {
            "renamed"
        } else {
            "modified"
        };
        map.insert(path_part, status.to_string());
    }
    map
}

fn read_git_numstat_map(root: &Path) -> BTreeMap<String, (u32, u32)> {
    let mut map = BTreeMap::new();
    let args: &[&str] = if git_has_head(root) {
        &["diff", "--numstat", "HEAD"]
    } else {
        &["diff", "--numstat"]
    };
    let Some(out) = run_git_string(root, args) else {
        return map;
    };
    for line in out.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(a), Some(r), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let added = a.parse::<u32>().unwrap_or(0);
        let removed = r.parse::<u32>().unwrap_or(0);
        let rel = p.trim().trim_matches('"').replace('\\', "/");
        if !rel.is_empty() {
            map.insert(rel, (added, removed));
        }
    }
    map
}

fn git_has_head(root: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(root)
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn run_git_string(root: &Path, args: &[&str]) -> Option<String> {
    run_git_string_with_timeout(root, args, std::time::Duration::from_secs(5))
}

fn run_git_string_with_timeout(
    root: &Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let bytes = rx
                    .recv_timeout(std::time::Duration::from_millis(500))
                    .ok()?;
                return Some(String::from_utf8_lossy(&bytes).to_string());
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run_git_bytes(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(out.stdout)
}

fn synthesize_added_diff(rel_path: &str, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let count = lines.len();
    let mut out = format!("--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{count} @@\n");
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn synthesize_deleted_diff(rel_path: &str, content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let count = lines.len();
    let mut out = format!("--- a/{rel_path}\n+++ /dev/null\n@@ -1,{count} +0,0 @@\n");
    for line in lines {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn count_unified_diff_lines(diff: &str) -> (u32, u32) {
    let mut added = 0u32;
    let mut removed = 0u32;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

fn sort_entries(entries: &mut [PeerFsTreeEntry]) {
    entries.sort_by(|a, b| {
        let a_segs: Vec<&str> = a.path.split('/').collect();
        let b_segs: Vec<&str> = b.path.split('/').collect();
        let common = a_segs.len().min(b_segs.len());
        for i in 0..common {
            if a_segs[i] != b_segs[i] {
                let a_dir = if i + 1 < a_segs.len() { true } else { a.is_dir };
                let b_dir = if i + 1 < b_segs.len() { true } else { b.is_dir };
                return b_dir
                    .cmp(&a_dir)
                    .then_with(|| a_segs[i].to_lowercase().cmp(&b_segs[i].to_lowercase()));
            }
        }
        a_segs.len().cmp(&b_segs.len())
    });
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n... (truncated)", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_local_fs_tree_and_diff_canonically() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-workers-fs-inspect-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let _ = Command::new("git").args(["init", "-q"]).current_dir(&dir).status();
        let _ = Command::new("git")
            .args(["config", "user.email", "test@anvil.local"])
            .current_dir(&dir)
            .status();
        let _ = Command::new("git")
            .args(["config", "user.name", "Anvil Test"])
            .current_dir(&dir)
            .status();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&dir).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&dir)
            .status();

        std::fs::write(dir.join("src/main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();

        let tree = inspect_local_fs_tree(&PeerFsTreeRequest {
            path: dir.to_string_lossy().to_string(),
            worktree_path: None,
            include_worktrees: true,
        });
        assert!(tree.ok, "tree failed: {:?}", tree.error);
        assert!(tree.entries.iter().any(|e| e.path == "src/main.rs" && e.status == "modified"));
        assert!(!tree.worktrees.is_empty());
        assert!(tree.fingerprint.contains_key("src/main.rs"));

        let diff = inspect_local_fs_diff(&PeerFsDiffRequest {
            project_id: "demo".to_string(),
            workspace_path: dir.to_string_lossy().to_string(),
            worktree_path: None,
            path: "src/main.rs".to_string(),
        });
        assert!(diff.ok, "diff failed: {:?}", diff.error);
        let d = diff.diff.unwrap();
        assert_eq!(d.status, "modified");
        assert!(d.unified_diff.contains("println!"));

        // C4: Oversized file is read with bounded `take()` and marked truncated without OOM.
        let huge_size = (MAX_DIFF_READ_BYTES as usize) + 65_536;
        std::fs::write(dir.join("src/huge.txt"), vec![b'A'; huge_size]).unwrap();
        let huge_diff = read_local_file_visual_diff("demo", &dir, "src/huge.txt")
            .expect("oversized file should return truncated diff cleanly");
        assert!(huge_diff.truncated);
        assert!(huge_diff.new_content.len() <= MAX_FULL_DIFF_BYTES + 64);

        // H10: Dangling symlink and escaping symlink MUST be rejected by resolve_jailed_path.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/nonexistent/outside/target", dir.join("src/dangling")).unwrap();
            assert!(
                resolve_jailed_path(&dir, "src/dangling").is_err(),
                "dangling symlink must be rejected"
            );
            std::os::unix::fs::symlink("/etc/hosts", dir.join("src/escape")).unwrap();
            assert!(
                resolve_jailed_path(&dir, "src/escape").is_err(),
                "symlink escaping workspace must be rejected"
            );
        }

        // L6: UTF-8 filename in git status must never panic during porcelain parsing.
        std::fs::write(dir.join("src/café-日本語.txt"), "hello utf8\n").unwrap();
        let status_map = read_git_status_map(&dir);
        assert!(!status_map.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

