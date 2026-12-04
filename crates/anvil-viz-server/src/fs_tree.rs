use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use anvil_categorizer::{AdoptedRepoReport, WorkspaceAdopter};
use anvil_iso::{FileDiffPreviewViz, FsTreeEntryViz, WorktreeViz};
use anvil_projects::WorkspaceBinding;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

const MAX_SCAN_ENTRIES: usize = 140;
const MAX_DIFF_PREVIEW_BYTES: usize = 6 * 1024;
const MAX_FULL_DIFF_BYTES: usize = 128 * 1024;

/// Compact per-file fingerprint used to detect real filesystem mutations across harness tool calls.
pub type WorkspaceFingerprint = BTreeMap<String, (String, u64, u64)>;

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

pub fn inspect_and_adopt_local_repo(raw_path: &str) -> Result<AdoptedRepoReport, String> {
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
    let dir = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => expand_tilde(p),
        None => {
            if let Ok(home) = std::env::var("HOME") {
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
    let parent_path = canon
        .parent()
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
    // Git repos first, then alphabetically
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
    for candidate in ["README.md", "readme.md", "README.txt"] {
        let p = dir.join(candidate);
        if let Ok(content) = std::fs::read_to_string(&p) {
            for line in content.lines().take(24) {
                let t = line.trim().trim_start_matches('#').trim();
                if t.len() >= 12 && !t.starts_with("![") && !t.starts_with("[![") {
                    return Some(truncate_utf8(t, 120));
                }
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

/// Detect locally installed editors available to open workspace folders and files.
pub fn detect_available_editors() -> Vec<EditorOptionDto> {
    let mut out = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    // Respect explicit env overrides first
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

    // Known editors (PATH + standard WSL Windows-host AppData paths)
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
    if matches!(chosen.id.as_str(), "code" | "cursor" | "windsurf" | "antigravity-ide") {
        // Reuse existing window for files; open cleanly for folders
        if !is_dir {
            cmd.arg("--reuse-window");
        }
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

fn canonicalize_lossy(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Discover all real git worktrees belonging to `repo_or_wt_path` via `git worktree list --porcelain`.
/// Marks the primary worktree (`is_main`), active bound workspace (`is_active_workspace`),
/// branch, short HEAD commit, locked/prunable state, and dirty file count.
pub fn list_git_worktrees(repo_or_wt_path: &Path, active_workspace_path: &str) -> Vec<WorktreeViz> {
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

        if exists_dir && !is_prunable && idx < MAX_WORKTREES_DIRTY_SCAN {
            let status_map = read_git_status_map(&raw_pb);
            dirty_count = status_map.len();
            touched_files.extend(status_map.into_keys());

            if let Some(ref target_ref) = target_branch
                && st.head.is_some()
                && branch.as_deref() != Some(target_ref.as_str())
            {
                let rev_range = format!("{target_ref}...HEAD");
                if let Some(counts_out) =
                    run_git_string(&raw_pb, &["rev-list", "--left-right", "--count", &rev_range])
                {
                    let mut parts = counts_out.split_whitespace();
                    if let (Some(behind_s), Some(ahead_s)) = (parts.next(), parts.next()) {
                        behind_count = behind_s.parse::<usize>().unwrap_or(0);
                        ahead_count = ahead_s.parse::<usize>().unwrap_or(0);
                    }
                }
                if ahead_count > 0
                    && let Some(diff_names) =
                        run_git_string(&raw_pb, &["diff", "--name-only", &rev_range])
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

        let touched_areas = anvil_workers::summarize_touched_areas(touched_files, 8);
        let is_active_workspace =
            canon_path == active_canon || st.path == active_workspace_path.trim();

        out.push(WorktreeViz {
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
pub fn resolve_project_worktree_path(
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

    let worktrees = list_git_worktrees(active_workspace, &active_canon);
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
            // Git requires `-f -f` to remove a locked worktree.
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

/// Scan a bound workspace directory + git status/numstat and return sorted tree entries & fingerprint.
pub fn scan_workspace_tree(workspace_root: &Path) -> (Vec<FsTreeEntryViz>, WorkspaceFingerprint) {
    if !workspace_root.exists() {
        return (Vec::new(), BTreeMap::new());
    }

    let git_status = read_git_status_map(workspace_root);
    let git_numstat = read_git_numstat_map(workspace_root);

    let mut entries: Vec<FsTreeEntryViz> = Vec::new();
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

    // Always include ALL dirty files reported by git status (modified, added, renamed, deleted)
    // even on large monorepos where `walk_dir` hit `MAX_SCAN_ENTRIES`, so live edits always light up
    // on the 3D FS tree with real visual diffs and edit beams!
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
                entries.push(FsTreeEntryViz {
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
        entries.push(FsTreeEntryViz {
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

/// Scan workspace and compute exactly which files changed since `previous` (plus optional hinted paths from tool summary).
pub fn scan_workspace_delta(
    workspace_root: &Path,
    previous: Option<&WorkspaceFingerprint>,
    hinted_summary: Option<&str>,
    is_explicit_edit_tool: bool,
) -> WorkspaceScanDelta {
    let (entries, fingerprint) = scan_workspace_tree(workspace_root);
    let mut changed_set: BTreeSet<String> = BTreeSet::new();

    if let Some(prev) = previous {
        for (path, cur_fp) in &fingerprint {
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
        // First scan right after an explicit edit tool: pick non-clean files
        for e in &entries {
            if !e.is_dir && e.status != "clean" {
                changed_set.insert(e.path.clone());
            }
        }
    }

    if is_explicit_edit_tool
        && let Some(summary) = hinted_summary
    {
        for p in extract_hinted_paths(summary, workspace_root) {
            changed_set.insert(p);
        }
    }

    let status_by_path: BTreeMap<&str, &FsTreeEntryViz> = entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.path.as_str(), e))
        .collect();

    let mut changed_paths: Vec<String> = changed_set.into_iter().collect();
    // Sort most impactful changed files first (non-clean first)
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
    let mut diff_previews = Vec::new();

    for (idx, rel) in changed_paths.iter().enumerate() {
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
        changed_statuses.push(status.clone());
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
        } else if let Some(e) = entry {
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
    let new_bytes = if abs.is_file() {
        std::fs::read(&abs).unwrap_or_default()
    } else {
        Vec::new()
    };

    let is_binary = old_bytes.iter().take(4096).any(|&b| b == 0)
        || new_bytes.iter().take(4096).any(|&b| b == 0);
    if is_binary {
        return Ok(FileVisualDiffDto {
            project_id: project_id.to_string(),
            path: norm_rel,
            status,
            added_lines: 0,
            removed_lines: 0,
            is_binary: true,
            truncated: false,
            unified_diff: format!("Binary file ({} bytes)", new_bytes.len()),
            old_content: String::new(),
            new_content: String::new(),
        });
    }

    let raw_old = String::from_utf8_lossy(&old_bytes).to_string();
    let raw_new = String::from_utf8_lossy(&new_bytes).to_string();

    let mut unified = if status == "added" || (!head_exists && abs.is_file()) {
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
    let truncated = unified.len() > MAX_FULL_DIFF_BYTES
        || raw_old.len() > MAX_FULL_DIFF_BYTES
        || raw_new.len() > MAX_FULL_DIFF_BYTES;
    if unified.len() > MAX_FULL_DIFF_BYTES {
        unified = truncate_utf8(&unified, MAX_FULL_DIFF_BYTES);
    }

    Ok(FileVisualDiffDto {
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

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    root: &Path,
    dir: &Path,
    git_status: &BTreeMap<String, String>,
    git_numstat: &BTreeMap<String, (u32, u32)>,
    entries: &mut Vec<FsTreeEntryViz>,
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
                entries.push(FsTreeEntryViz {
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
            entries.push(FsTreeEntryViz {
                path: rel,
                is_dir: false,
                status,
                added_lines: added,
                removed_lines: removed,
            });
        }
    }
}

fn read_git_status_map(root: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(out) = run_git_string(root, &["status", "--porcelain=v1", "-uall"]) else {
        return map;
    };
    for line in out.lines() {
        if line.len() < 4 {
            continue;
        }
        let xy = &line[0..2];
        let raw_path = line[3..].trim();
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

fn run_git_string(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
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

fn sort_entries(entries: &mut [FsTreeEntryViz]) {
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

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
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

        // Simulate a harness modifying src/main.rs and creating src/lib.rs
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

        // Populate > MAX_SCAN_ENTRIES files alphabetically before apps/z-target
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

        // Edit file alphabetically past MAX_SCAN_ENTRIES + create build artifact in .output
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
            !delta
                .entries
                .iter()
                .any(|e| e.path.contains(".output")),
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

        // Make 1 commit in linked worktree + 1 dirty file to verify ahead_count & touched_areas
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

        // Security check: sibling worktree resolves cleanly, unrelated directory is rejected
        assert_eq!(
            resolve_project_worktree_path(&main_dir, Some(&wt_canon)).unwrap(),
            PathBuf::from(&wt_canon)
        );
        assert!(resolve_project_worktree_path(&main_dir, Some(outside_dir.to_str().unwrap())).is_err());

        // Refuses to delete main worktree
        assert!(remove_git_worktree(&main_dir, &main_canon, true).is_err());

        // Non-force removal refuses dirty worktree; force removal succeeds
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
