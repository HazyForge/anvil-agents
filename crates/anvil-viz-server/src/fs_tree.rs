use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anvil_categorizer::{AdoptedRepoReport, WorkspaceAdopter};
use anvil_iso::{FileDiffPreviewViz, FsTreeEntryViz, WorktreeViz};
use anvil_projects::WorkspaceBinding;
use anvil_protocol::{PeerFileVisualDiff, PeerFsTreeEntry, PeerWorktreeInfo};
use anvil_workers::fs_inspect::{
    self, MAX_DIFF_PREVIEW_BYTES, WorkspaceFingerprint as CanonicalFingerprint, canonicalize_lossy,
    read_git_status_map, run_git_string, truncate_utf8,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Compact per-file fingerprint used to detect real filesystem mutations across harness tool calls.
pub type WorkspaceFingerprint = CanonicalFingerprint;

pub use anvil_workers::fs_inspect::{
    expand_tilde, is_ignored_dir, resolve_jailed_path, resolve_jailed_path_or_root,
    resolve_local_project_worktree_path as resolve_project_worktree_path,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileVisualDiffDto {
    pub project_id: String,
    pub path: String,
    pub status: String,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub is_binary: bool,
    pub truncated: bool,
    pub unified_diff: String,
    pub old_content: String,
    pub new_content: String,
}

pub fn peer_tree_entry_to_viz(e: PeerFsTreeEntry) -> FsTreeEntryViz {
    FsTreeEntryViz {
        path: e.path,
        is_dir: e.is_dir,
        status: e.status,
        added_lines: e.added_lines,
        removed_lines: e.removed_lines,
    }
}

pub fn peer_worktree_to_viz(w: PeerWorktreeInfo) -> WorktreeViz {
    WorktreeViz {
        path: w.path,
        name: w.name,
        branch: w.branch,
        head_commit: w.head_commit,
        is_main: w.is_main,
        is_detached: w.is_detached,
        is_locked: w.is_locked,
        is_prunable: w.is_prunable,
        dirty_count: w.dirty_count,
        is_active_workspace: w.is_active_workspace,
        ahead_count: w.ahead_count,
        behind_count: w.behind_count,
        touched_areas: w.touched_areas,
    }
}

pub fn peer_diff_to_dto(d: PeerFileVisualDiff) -> FileVisualDiffDto {
    FileVisualDiffDto {
        project_id: d.project_id,
        path: d.path,
        status: d.status,
        added_lines: d.added_lines,
        removed_lines: d.removed_lines,
        is_binary: d.is_binary,
        truncated: d.truncated,
        unified_diff: d.unified_diff,
        old_content: d.old_content,
        new_content: d.new_content,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorOptionDto {
    pub id: String,
    pub label: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenInEditorResultDto {
    pub editor_id: String,
    pub editor_label: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDirEntryDto {
    pub name: String,
    pub path: String,
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDirBrowseDto {
    pub current_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    pub current_is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_stack_hint: Option<String>,
    pub entries: Vec<LocalDirEntryDto>,
}

/// Real read-only local filesystem adopter wired into `BurstPipeline` so Burst Belt clauses
/// referencing an existing folder/git repo verify, adopt, and bind it cleanly with zero mutations.
pub struct LocalWorkspaceAdopter;

#[async_trait]
impl WorkspaceAdopter for LocalWorkspaceAdopter {
    async fn adopt_existing_repo(&self, raw_path: &str) -> Result<AdoptedRepoReport, String> {
        let raw = raw_path.to_string();
        tokio::task::spawn_blocking(move || inspect_and_adopt_local_repo(&raw))
            .await
            .map_err(|e| format!("adopt task failed: {e}"))?
    }
}

fn configured_sandbox_root() -> Option<PathBuf> {
    std::env::var("ANVIL_SANDBOX_ROOT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn enforce_viz_sandbox_if_configured(canon_path: &Path) -> Result<(), String> {
    let Some(root) = configured_sandbox_root() else {
        return Ok(());
    };
    let canon_root = std::fs::canonicalize(&root)
        .map_err(|e| format!("sandbox root unavailable ({}): {e}", root.display()))?;
    if !canon_path.starts_with(&canon_root) {
        return Err(format!(
            "path '{}' is outside configured ANVIL_SANDBOX_ROOT '{}'",
            canon_path.display(),
            canon_root.display()
        ));
    }
    Ok(())
}

pub fn inspect_and_adopt_local_repo(raw_path: &str) -> Result<AdoptedRepoReport, String> {
    if raw_path.contains('\0') {
        return Err("path must not contain null bytes".to_string());
    }
    let expanded = expand_tilde(raw_path);
    if !expanded.exists() {
        return Err(format!("directory does not exist: {}", expanded.display()));
    }
    if !expanded.is_dir() {
        return Err(format!("path is not a directory: {}", expanded.display()));
    }
    let canon = expanded
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize path: {e}"))?;
    enforce_viz_sandbox_if_configured(&canon)?;
    let canon_str = canon.to_string_lossy().to_string();

    let verified_git = is_git_work_tree(&canon);
    let branch = if verified_git {
        run_git_string(&canon, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let head_commit = if verified_git {
        run_git_string(&canon, &["rev-parse", "--short", "HEAD"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let dirty_files = if verified_git {
        read_git_status_map(&canon).len()
    } else {
        0
    };
    let detected_stack = detect_stack_hint(&canon);
    let readme_summary = read_readme_first_line(&canon);
    let mut binding = WorkspaceBinding::local(canon_str.clone()).with_git_verified(verified_git);
    if let Some(ref b) = branch {
        binding = binding.with_branch(b.clone());
    }

    Ok(AdoptedRepoReport {
        canonical_path: canon_str,
        verified_git,
        branch,
        head_commit,
        dirty_files,
        detected_stack,
        readme_summary,
        binding,
    })
}

pub fn browse_local_directories(requested: Option<&str>) -> Result<LocalDirBrowseDto, String> {
    if requested.is_some_and(|p| p.contains('\0')) {
        return Err("path must not contain null bytes".to_string());
    }
    let sandbox_canon = configured_sandbox_root()
        .map(|r| {
            std::fs::canonicalize(&r)
                .map_err(|e| format!("sandbox root unavailable ({}): {e}", r.display()))
        })
        .transpose()?;
    let dir = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => expand_tilde(p),
        None => {
            if let Some(ref sb) = sandbox_canon {
                sb.clone()
            } else if let Ok(home) = std::env::var("HOME") {
                let coding = PathBuf::from(&home).join("CodingFiles");
                if coding.is_dir() {
                    coding
                } else {
                    PathBuf::from(home)
                }
            } else {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
            }
        }
    };
    if !dir.is_dir() {
        return Err(format!("not a directory: {}", dir.display()));
    }
    let canon = dir
        .canonicalize()
        .map_err(|e| format!("cannot read directory: {e}"))?;
    if let Some(ref sb) = sandbox_canon
        && !canon.starts_with(sb)
    {
        return Err(format!(
            "directory '{}' is outside configured ANVIL_SANDBOX_ROOT '{}'",
            canon.display(),
            sb.display()
        ));
    }
    let parent_path = canon
        .parent()
        .filter(|p| sandbox_canon.as_ref().is_none_or(|sb| p.starts_with(sb)))
        .map(|p| p.to_string_lossy().to_string());
    let current_is_git_repo = is_git_work_tree(&canon);
    let current_branch = if current_is_git_repo {
        run_git_string(&canon, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let current_stack_hint = detect_stack_hint(&canon);

    let read_dir = std::fs::read_dir(&canon)
        .map_err(|e| format!("cannot list {}: {e}", canon.display()))?;
    let mut entries = Vec::new();
    for ent in read_dir.flatten() {
        let p = ent.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') || is_ignored_dir(&name) {
            continue;
        }
        let is_git_repo = p.join(".git").exists();
        let branch = if is_git_repo {
            run_git_string(&p, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let stack_hint = detect_stack_hint(&p);
        entries.push(LocalDirEntryDto {
            name,
            path: p.to_string_lossy().to_string(),
            is_git_repo,
            branch,
            stack_hint,
        });
    }
    entries.sort_by(|a, b| {
        b.is_git_repo
            .cmp(&a.is_git_repo)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries.truncate(120);

    Ok(LocalDirBrowseDto {
        current_path: canon.to_string_lossy().to_string(),
        parent_path,
        current_is_git_repo,
        current_branch,
        current_stack_hint,
        entries,
    })
}

fn is_git_work_tree(dir: &Path) -> bool {
    if dir.join(".git").exists() {
        return true;
    }
    run_git_string(dir, &["rev-parse", "--is-inside-work-tree"])
        .is_some_and(|s| s.trim() == "true")
}

fn detect_stack_hint(dir: &Path) -> Option<String> {
    if dir.join("Cargo.toml").is_file() {
        Some("Rust".to_string())
    } else if dir.join("package.json").is_file() {
        Some("TypeScript/Node".to_string())
    } else if dir.join("pyproject.toml").is_file() || dir.join("requirements.txt").is_file() {
        Some("Python".to_string())
    } else if dir.join("go.mod").is_file() {
        Some("Go".to_string())
    } else if dir.join("pubspec.yaml").is_file() {
        Some("Flutter/Dart".to_string())
    } else {
        None
    }
}

fn read_readme_first_line(dir: &Path) -> Option<String> {
    use std::io::Read;
    const MAX_README_PREVIEW_BYTES: u64 = 16 * 1024;
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    for candidate in ["README.md", "readme.md", "README.txt"] {
        let p = dir.join(candidate);
        let Ok(link_meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if link_meta.file_type().is_symlink() || !link_meta.is_file() {
            continue;
        }
        let Ok(canon_file) = std::fs::canonicalize(&p) else {
            continue;
        };
        if !canon_file.starts_with(&canon_dir) {
            continue;
        }
        let Ok(file) = std::fs::File::open(&canon_file) else {
            continue;
        };
        let mut buf = Vec::new();
        if file
            .take(MAX_README_PREVIEW_BYTES)
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        let content = String::from_utf8_lossy(&buf);
        for line in content.lines().take(24) {
            let t = line.trim().trim_start_matches('#').trim();
            if t.len() >= 12 && !t.starts_with("![") && !t.starts_with("[![") {
                return Some(truncate_utf8(t, 120));
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct WorkspaceScanDelta {
    pub entries: Vec<FsTreeEntryViz>,
    pub fingerprint: WorkspaceFingerprint,
    pub changed_paths: Vec<String>,
    pub changed_statuses: Vec<String>,
    pub total_added: u32,
    pub total_removed: u32,
    pub diff_previews: Vec<FileDiffPreviewViz>,
}

pub fn is_file_edit_tool(tool_name: &str) -> bool {
    let t = tool_name.to_ascii_lowercase();
    matches!(
        t.as_str(),
        "file_change"
            | "write"
            | "edit"
            | "multi_edit"
            | "apply_patch"
            | "create_file"
            | "delete_file"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
    )
}

pub fn should_check_workspace_after_tool(tool_name: &str) -> bool {
    if is_file_edit_tool(tool_name) {
        return true;
    }
    let t = tool_name.to_ascii_lowercase();
    matches!(
        t.as_str(),
        "bash" | "shell" | "run_command" | "command" | "terminal"
    )
}

/// Detect locally installed editors available to open workspace folders and files.
pub fn detect_available_editors() -> Vec<EditorOptionDto> {
    let mut out = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    for var in ["ANVIL_EDITOR", "VISUAL", "EDITOR"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty()
                && let Some(cmd_bin) = trimmed.split_whitespace().next()
                && let Some(resolved) = find_executable(cmd_bin)
                && seen_ids.insert("env".to_string())
            {
                out.push(EditorOptionDto {
                    id: "env".to_string(),
                    label: format!("{cmd_bin} (${var})"),
                    command: resolved,
                });
            }
        }
    }

    let candidates: &[(&str, &str, &[&str])] = &[
        ("antigravity-ide", "Antigravity IDE", &["antigravity-ide", "antigravity", "agy"]),
        ("code", "VS Code", &["code", "code-insiders"]),
        ("cursor", "Cursor", &["cursor"]),
        ("windsurf", "Windsurf", &["windsurf"]),
        ("zed", "Zed", &["zed"]),
        ("xdg-open", "System Default", &["xdg-open"]),
    ];

    for (id, label, bins) in candidates {
        if seen_ids.contains(*id) {
            continue;
        }
        let mut found = bins.iter().find_map(|b| find_executable(b));
        if found.is_none() && *id == "antigravity-ide" {
            found = find_wsl_program_bin("Antigravity IDE/bin/antigravity-ide")
                .or_else(|| find_wsl_program_bin("Antigravity/bin/antigravity"));
        }
        if let Some(cmd_path) = found {
            seen_ids.insert((*id).to_string());
            out.push(EditorOptionDto {
                id: (*id).to_string(),
                label: (*label).to_string(),
                command: cmd_path,
            });
        }
    }

    out
}

/// Launch the chosen (or auto-detected) local editor on a workspace file or folder without blocking.
pub fn open_path_in_editor(
    workspace_root: &Path,
    rel_path: &str,
    preferred_editor: Option<&str>,
) -> Result<OpenInEditorResultDto, String> {
    let abs = resolve_jailed_path_or_root(workspace_root, rel_path, true)?;
    if !abs.exists() {
        return Err(format!("path does not exist on disk: {}", abs.display()));
    }
    let editors = detect_available_editors();
    if editors.is_empty() {
        return Err(
            "No local editor CLI found (set ANVIL_EDITOR or install code / cursor / antigravity-ide)."
                .to_string(),
        );
    }
    let chosen = match preferred_editor.map(str::trim).filter(|s| !s.is_empty() && *s != "auto") {
        Some(req_id) => editors
            .iter()
            .find(|e| e.id == req_id)
            .ok_or_else(|| format!("requested editor '{req_id}' is not available on this machine"))?,
        None => &editors[0],
    };

    let is_dir = abs.is_dir();
    let mut cmd = Command::new(&chosen.command);
    if matches!(chosen.id.as_str(), "code" | "cursor" | "windsurf" | "antigravity-ide") && !is_dir {
        cmd.arg("--reuse-window");
    }
    cmd.arg(&abs)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch {} ({}): {e}", chosen.label, chosen.command))?;

    Ok(OpenInEditorResultDto {
        editor_id: chosen.id.clone(),
        editor_label: chosen.label.clone(),
        path: abs.to_string_lossy().to_string(),
        is_dir,
    })
}

/// Discover all real git worktrees belonging to `repo_or_wt_path` via canonical `anvil_workers::fs_inspect`.
pub fn list_git_worktrees(repo_or_wt_path: &Path, active_workspace_path: &str) -> Vec<WorktreeViz> {
    fs_inspect::list_local_git_worktrees(repo_or_wt_path, active_workspace_path)
        .into_iter()
        .map(peer_worktree_to_viz)
        .collect()
}

/// Safely remove a linked git worktree belonging to `active_workspace`'s repository.
/// Never removes the main/primary worktree. Returns `(main_worktree_path, was_active_workspace)`.
pub fn remove_git_worktree(
    active_workspace: &Path,
    target_worktree_path: &str,
    force: bool,
) -> Result<(String, bool), String> {
    let active_canon = canonicalize_lossy(active_workspace);
    let req = target_worktree_path.trim();
    if req.is_empty() {
        return Err("worktree_path must not be empty".to_string());
    }
    let req_canon = canonicalize_lossy(Path::new(req));

    let worktrees = list_git_worktrees(active_workspace, &active_canon);
    let target = worktrees
        .iter()
        .find(|wt| wt.path == req_canon || wt.path == req)
        .cloned()
        .ok_or_else(|| format!("worktree '{req}' does not belong to this project's git repository"))?;

    if target.is_main {
        return Err("Cannot delete the primary (main) repository worktree.".to_string());
    }

    let main_path = worktrees
        .iter()
        .find(|wt| wt.is_main)
        .map(|wt| wt.path.clone())
        .unwrap_or_else(|| active_canon.clone());
    let main_pb = PathBuf::from(&main_path);

    if target.is_prunable {
        let out = Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(&main_pb)
            .output()
            .map_err(|e| format!("failed to run git worktree prune: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                "git worktree prune failed".to_string()
            } else {
                stderr
            });
        }
        return Ok((main_path, target.is_active_workspace));
    }

    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
        if target.is_locked {
            args.push("--force");
        }
    }
    args.push(&target.path);

    let out = Command::new("git")
        .args(&args)
        .current_dir(&main_pb)
        .output()
        .map_err(|e| format!("failed to run git worktree remove: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "git worktree remove failed".to_string()
        } else {
            stderr
        });
    }

    Ok((main_path, target.is_active_workspace))
}

fn find_executable(bin: &str) -> Option<String> {
    let p = Path::new(bin);
    if p.is_absolute() && p.is_file() {
        return Some(bin.to_string());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn find_wsl_program_bin(rel_under_programs: &str) -> Option<String> {
    let users_dir = Path::new("/mnt/c/Users");
    let entries = std::fs::read_dir(users_dir).ok()?;
    for ent in entries.flatten() {
        let candidate = ent
            .path()
            .join("AppData/Local/Programs")
            .join(rel_under_programs);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

/// Scan a bound workspace directory + git status/numstat via canonical `anvil_workers::fs_inspect`.
pub fn scan_workspace_tree(workspace_root: &Path) -> (Vec<FsTreeEntryViz>, WorkspaceFingerprint) {
    let (entries, fp) = fs_inspect::scan_local_workspace_tree(workspace_root);
    (
        entries.into_iter().map(peer_tree_entry_to_viz).collect(),
        fp,
    )
}

/// Compute changed file paths & statuses between `previous` and `current` fingerprints (works for
/// both local scans and remote peer `/v1/peer/fs/tree` scans!).
pub fn compute_changed_paths_from_fingerprint(
    entries: &[FsTreeEntryViz],
    fingerprint: &WorkspaceFingerprint,
    previous: Option<&WorkspaceFingerprint>,
    workspace_root_str: &str,
    hinted_summary: Option<&str>,
    is_explicit_edit_tool: bool,
) -> (Vec<String>, Vec<String>, u32, u32) {
    let mut changed_set: BTreeSet<String> = BTreeSet::new();

    if let Some(prev) = previous {
        for (path, cur_fp) in fingerprint {
            if prev.get(path) != Some(cur_fp) {
                changed_set.insert(path.clone());
            }
        }
        for path in prev.keys() {
            if !fingerprint.contains_key(path) {
                changed_set.insert(path.clone());
            }
        }
    } else if is_explicit_edit_tool {
        for e in entries {
            if !e.is_dir && e.status != "clean" {
                changed_set.insert(e.path.clone());
            }
        }
    }

    if is_explicit_edit_tool
        && let Some(summary) = hinted_summary
    {
        for p in extract_hinted_paths(summary, Path::new(workspace_root_str)) {
            changed_set.insert(p);
        }
    }

    let status_by_path: BTreeMap<&str, &FsTreeEntryViz> = entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.path.as_str(), e))
        .collect();

    let mut changed_paths: Vec<String> = changed_set.into_iter().collect();
    changed_paths.sort_by(|a, b| {
        let a_dirty = status_by_path
            .get(a.as_str())
            .is_some_and(|e| e.status != "clean");
        let b_dirty = status_by_path
            .get(b.as_str())
            .is_some_and(|e| e.status != "clean");
        b_dirty.cmp(&a_dirty).then_with(|| a.cmp(b))
    });

    let mut changed_statuses = Vec::with_capacity(changed_paths.len());
    let mut total_added = 0u32;
    let mut total_removed = 0u32;
    for rel in &changed_paths {
        let entry = status_by_path.get(rel.as_str()).copied();
        let status = entry
            .map(|e| {
                if e.status == "clean" {
                    "modified".to_string()
                } else {
                    e.status.clone()
                }
            })
            .unwrap_or_else(|| "deleted".to_string());
        changed_statuses.push(status);
        if let Some(e) = entry {
            total_added = total_added.saturating_add(e.added_lines);
            total_removed = total_removed.saturating_add(e.removed_lines);
        }
    }
    (changed_paths, changed_statuses, total_added, total_removed)
}

/// Scan workspace and compute exactly which files changed since `previous` (plus optional hinted paths from tool summary).
pub fn scan_workspace_delta(
    workspace_root: &Path,
    previous: Option<&WorkspaceFingerprint>,
    hinted_summary: Option<&str>,
    is_explicit_edit_tool: bool,
) -> WorkspaceScanDelta {
    let (entries, fingerprint) = scan_workspace_tree(workspace_root);
    let ws_str = workspace_root.to_string_lossy();
    let (changed_paths, changed_statuses, _, _) = compute_changed_paths_from_fingerprint(
        &entries,
        &fingerprint,
        previous,
        &ws_str,
        hinted_summary,
        is_explicit_edit_tool,
    );

    let status_by_path: BTreeMap<&str, &FsTreeEntryViz> = entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.path.as_str(), e))
        .collect();

    let mut total_added = 0u32;
    let mut total_removed = 0u32;
    let mut diff_previews = Vec::new();

    for (idx, rel) in changed_paths.iter().enumerate() {
        let status = changed_statuses
            .get(idx)
            .cloned()
            .unwrap_or_else(|| "modified".to_string());
        if idx < 4 {
            if let Ok(diff) = read_file_visual_diff("", workspace_root, rel) {
                total_added = total_added.saturating_add(diff.added_lines);
                total_removed = total_removed.saturating_add(diff.removed_lines);
                diff_previews.push(FileDiffPreviewViz {
                    path: rel.clone(),
                    status: if diff.status == "clean" {
                        status
                    } else {
                        diff.status
                    },
                    added_lines: diff.added_lines,
                    removed_lines: diff.removed_lines,
                    unified_diff: truncate_utf8(&diff.unified_diff, MAX_DIFF_PREVIEW_BYTES),
                });
            }
        } else if let Some(e) = status_by_path.get(rel.as_str()).copied() {
            total_added = total_added.saturating_add(e.added_lines);
            total_removed = total_removed.saturating_add(e.removed_lines);
        }
    }

    WorkspaceScanDelta {
        entries,
        fingerprint,
        changed_paths,
        changed_statuses,
        total_added,
        total_removed,
        diff_previews,
    }
}

/// Read the real visual diff (`unified_diff`, `old_content`, `new_content`, line counts) for one workspace file.
pub fn read_file_visual_diff(
    project_id: &str,
    workspace_root: &Path,
    rel_path: &str,
) -> Result<FileVisualDiffDto, String> {
    fs_inspect::read_local_file_visual_diff(project_id, workspace_root, rel_path)
        .map(peer_diff_to_dto)
}

fn extract_hinted_paths(summary: &str, workspace_root: &Path) -> Vec<String> {
    let root_str = workspace_root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let root_prefix = format!("{root_str}/");
    let mut out = Vec::new();
    for chunk in summary.split([',', '\n']) {
        let token = chunk
            .split_whitespace()
            .find(|w| w.contains('/') || w.contains('.'))
            .unwrap_or(chunk.trim())
            .trim_matches(|c| matches!(c, '"' | '\'' | '`' | ','));
        let rel = if let Some(stripped) = token.strip_prefix(&root_prefix) {
            stripped.to_string()
        } else if !token.starts_with('/') && (token.contains('/') || token.contains('.')) {
            token.trim_start_matches("./").to_string()
        } else {
            continue;
        };
        if !rel.is_empty() && !rel.split('/').any(|s| s == ".." || is_ignored_dir(s)) {
            out.push(rel);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_git_workspace_detects_edits_and_computes_visual_diff() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-fs-tree-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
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

        std::fs::write(dir.join("src/main.rs"), "fn main() {\n    println!(\"v1\");\n}\n").unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&dir).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&dir)
            .status();

        let (initial_entries, initial_fp) = scan_workspace_tree(&dir);
        assert!(initial_entries.iter().any(|e| e.path == "src" && e.is_dir));
        assert!(initial_entries.iter().any(|e| e.path == "src/main.rs" && e.status == "clean"));

        std::fs::write(
            dir.join("src/main.rs"),
            "fn main() {\n    println!(\"v2\");\n    println!(\"extra\");\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();

        let delta = scan_workspace_delta(&dir, Some(&initial_fp), None, true);
        assert!(delta.changed_paths.contains(&"src/main.rs".to_string()));
        assert!(delta.changed_paths.contains(&"src/lib.rs".to_string()));
        assert!(delta.total_added >= 2);
        assert!(delta.total_removed >= 1);

        let diff = read_file_visual_diff("demo", &dir, "src/main.rs").unwrap();
        assert_eq!(diff.status, "modified");
        assert_eq!(diff.added_lines, 2);
        assert_eq!(diff.removed_lines, 1);
        assert!(diff.unified_diff.contains("+    println!(\"v2\");"));

        let added_diff = read_file_visual_diff("demo", &dir, "src/lib.rs").unwrap();
        assert_eq!(added_diff.status, "added");
        assert_eq!(added_diff.added_lines, 1);
        assert!(added_diff.unified_diff.contains("+pub fn ok() -> bool { true }"));

        assert!(resolve_jailed_path(&dir, "../etc/passwd").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn monorepo_dirty_files_surface_past_scan_cap_and_build_dirs_ignored() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-fs-monorepo-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("apps/a-filler")).unwrap();
        std::fs::create_dir_all(dir.join("apps/z-target/src")).unwrap();
        std::fs::create_dir_all(dir.join("apps/z-target/.output/server")).unwrap();
        let _ = Command::new("git").args(["init", "-q"]).current_dir(&dir).status();
        let _ = Command::new("git")
            .args(["config", "user.email", "test@anvil.local"])
            .current_dir(&dir)
            .status();
        let _ = Command::new("git")
            .args(["config", "user.name", "Anvil Test"])
            .current_dir(&dir)
            .status();

        for i in 0..160 {
            std::fs::write(
                dir.join(format!("apps/a-filler/f_{i:03}.txt")),
                format!("filler {i}\n"),
            )
            .unwrap();
        }
        std::fs::write(dir.join("apps/z-target/src/HomePage.tsx"), "export const v = 1;\n")
            .unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&dir).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "init monorepo"])
            .current_dir(&dir)
            .status();

        let (_, initial_fp) = scan_workspace_tree(&dir);

        std::fs::write(
            dir.join("apps/z-target/src/HomePage.tsx"),
            "export const v = 2;\nexport const title = \"Anvil Agents\";\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("apps/z-target/.output/server/index.mjs"),
            "console.log('ignored build output');\n",
        )
        .unwrap();

        let delta = scan_workspace_delta(&dir, Some(&initial_fp), None, true);
        assert!(
            delta
                .changed_paths
                .contains(&"apps/z-target/src/HomePage.tsx".to_string()),
            "dirty file beyond MAX_SCAN_ENTRIES must still appear in delta"
        );
        assert!(
            !delta.entries.iter().any(|e| e.path.contains(".output")),
            ".output build directory must be ignored"
        );
        assert!(
            delta
                .entries
                .iter()
                .any(|e| e.path == "apps/z-target/src/HomePage.tsx" && e.status == "modified")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_validates_and_removes_real_git_worktrees_safely() {
        let base = std::env::temp_dir().join(format!(
            "anvil-wt-test-{}",
            std::process::id()
        ));
        let main_dir = base.join("main-repo");
        let wt_dir = base.join("wt-feature");
        let outside_dir = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&main_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let _ = Command::new("git").args(["init", "-q"]).current_dir(&main_dir).status();
        let _ = Command::new("git")
            .args(["config", "user.email", "test@anvil.local"])
            .current_dir(&main_dir)
            .status();
        let _ = Command::new("git")
            .args(["config", "user.name", "Anvil Test"])
            .current_dir(&main_dir)
            .status();
        std::fs::write(main_dir.join("README.md"), "hello\n").unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&main_dir).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "initial"])
            .current_dir(&main_dir)
            .status();

        let status = Command::new("git")
            .args([
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/worktree-ui",
                wt_dir.to_str().unwrap(),
            ])
            .current_dir(&main_dir)
            .status()
            .unwrap();
        assert!(status.success(), "git worktree add should succeed");

        std::fs::create_dir_all(wt_dir.join("src/ui")).unwrap();
        std::fs::write(wt_dir.join("src/ui/board.rs"), "pub fn draw() {}\n").unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&wt_dir).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "ui board"])
            .current_dir(&wt_dir)
            .status();
        std::fs::write(wt_dir.join("notes.txt"), "wip change\n").unwrap();

        let main_canon = canonicalize_lossy(&main_dir);
        let wt_canon = canonicalize_lossy(&wt_dir);
        let listed = list_git_worktrees(&main_dir, &main_canon);
        assert_eq!(listed.len(), 2, "expected main + linked worktree, got {listed:?}");
        assert!(listed[0].is_main);
        assert!(listed[0].is_active_workspace);
        assert_eq!(listed[0].dirty_count, 0);

        let linked = listed.iter().find(|w| w.path == wt_canon).expect("linked worktree found");
        assert!(!linked.is_main);
        assert!(!linked.is_active_workspace);
        assert_eq!(linked.branch.as_deref(), Some("feat/worktree-ui"));
        assert_eq!(linked.dirty_count, 1);
        assert_eq!(linked.ahead_count, 1);
        assert_eq!(linked.behind_count, 0);
        assert_eq!(linked.touched_areas, vec!["notes.txt", "src/ui"]);

        assert_eq!(
            resolve_project_worktree_path(&main_dir, Some(&wt_canon)).unwrap(),
            PathBuf::from(&wt_canon)
        );
        assert!(resolve_project_worktree_path(&main_dir, Some(outside_dir.to_str().unwrap())).is_err());

        assert!(remove_git_worktree(&main_dir, &main_canon, true).is_err());
        assert!(remove_git_worktree(&main_dir, &wt_canon, false).is_err());
        let (returned_main, was_active) = remove_git_worktree(&main_dir, &wt_canon, true).unwrap();
        assert_eq!(returned_main, main_canon);
        assert!(!was_active);

        let after_delete = list_git_worktrees(&main_dir, &main_canon);
        assert_eq!(after_delete.len(), 1);
        assert!(after_delete[0].is_main);

        let _ = std::fs::remove_dir_all(&base);
    }
}
