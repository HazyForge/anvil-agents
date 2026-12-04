use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;

use crate::discovery::ports::{
    DiscoveryEntry, DiscoveryGrepHit, ProjectDiscoveryCandidate, ProjectDiscoverySource,
};

const MAX_DIRS_VISITED: usize = 4_000;
const MAX_GREP_FILES_SCANNED: usize = 500;
const MAX_GREP_FILE_BYTES: u64 = 64 * 1024;
const DEFAULT_MAX_DEPTH: usize = 5;
const HARD_MAX_DEPTH: usize = 8;
const HARD_MAX_RESULTS: usize = 40;

/// Read-only local filesystem discovery source rooted at a machine's Home directory (`$HOME`)
/// or an explicit synthetic root for deterministic testing.
///
/// Security invariants:
/// - Strictly read-only, zero shell/subprocess execution.
/// - Confined strictly within `root_canon`; refuses `..`, absolute escapes, and any symlink
///   pointing outside the root (never traverses symlinks during directory walks).
/// - Excludes credential/config directories, secret files, hidden dot-trees, and generated trees.
#[derive(Debug, Clone)]
pub struct LocalHomeDiscoverySource {
    source_id: String,
    root_canon: PathBuf,
}

impl LocalHomeDiscoverySource {
    /// Construct a discovery source rooted at the target machine's `$HOME` directory.
    pub fn from_home() -> std::result::Result<Self, String> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .ok_or_else(|| "HOME environment variable is not set".to_string())?;
        Self::new(home)
    }

    /// Construct a discovery source rooted at `root` (used by tests with synthetic Home fixtures).
    pub fn new(root: impl Into<PathBuf>) -> std::result::Result<Self, String> {
        let raw = root.into();
        if !raw.is_dir() {
            return Err(format!("discovery root is not a directory: {}", raw.display()));
        }
        let root_canon = raw
            .canonicalize()
            .map_err(|e| format!("failed to canonicalize discovery root: {e}"))?;
        Ok(Self {
            source_id: "local-home".to_string(),
            root_canon,
        })
    }

    pub fn with_source_id(mut self, id: impl Into<String>) -> Self {
        self.source_id = id.into();
        self
    }

    pub fn root(&self) -> &Path {
        &self.root_canon
    }

    /// Resolve a relative path strictly inside `self.root_canon`, rejecting any excluded directory,
    /// excluded secret file, path traversal, or symlink escaping the root.
    fn resolve_confined_dir(&self, rel_path: &str) -> std::result::Result<PathBuf, String> {
        let trimmed = rel_path
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
            .replace('\\', "/");
        let clean = trimmed
            .trim_start_matches("~/")
            .trim_start_matches("./")
            .trim_matches('/');

        if clean.is_empty() || clean == "." || clean == "~" {
            return Ok(self.root_canon.clone());
        }

        // Allow passing an already-absolute path ONLY if it falls strictly inside `root_canon`.
        let relative_str = if trimmed.starts_with('/') {
            let root_str = self.root_canon.to_string_lossy().replace('\\', "/");
            let root_trimmed = root_str.trim_end_matches('/');
            if trimmed == root_trimmed {
                return Ok(self.root_canon.clone());
            }
            let prefix = format!("{root_trimmed}/");
            trimmed
                .strip_prefix(&prefix)
                .ok_or_else(|| "path is outside the allowed home search root".to_string())?
                .trim_end_matches('/')
        } else {
            clean
        };

        let mut cursor = self.root_canon.clone();
        for comp in Path::new(relative_str).components() {
            match comp {
                Component::Normal(seg) => {
                    let seg_str = seg
                        .to_str()
                        .ok_or_else(|| "non-UTF8 path segment".to_string())?;
                    if is_excluded_dir_name(seg_str) {
                        return Err(format!("path segment '{seg_str}' is excluded by discovery policy"));
                    }
                    cursor.push(seg);
                    let meta = std::fs::symlink_metadata(&cursor)
                        .map_err(|_| format!("path not found: {relative_str}"))?;
                    if meta.file_type().is_symlink() {
                        let resolved = cursor
                            .canonicalize()
                            .map_err(|_| "symlink target cannot be resolved".to_string())?;
                        if !resolved.starts_with(&self.root_canon) {
                            return Err("symlink escapes discovery search root".to_string());
                        }
                        if resolved
                            .strip_prefix(&self.root_canon)
                            .ok()
                            .is_some_and(path_has_excluded_component)
                        {
                            return Err("symlink target enters excluded directory".to_string());
                        }
                    }
                }
                Component::CurDir => {}
                _ => return Err(format!("unsafe path component in '{rel_path}'")),
            }
        }

        let canon = cursor
            .canonicalize()
            .map_err(|e| format!("cannot resolve path: {e}"))?;
        if !canon.starts_with(&self.root_canon) {
            return Err("resolved path escapes discovery search root".to_string());
        }
        if canon
            .strip_prefix(&self.root_canon)
            .ok()
            .is_some_and(path_has_excluded_component)
        {
            return Err("resolved path enters excluded directory".to_string());
        }
        if !canon.is_dir() {
            return Err(format!("path is not a directory: {relative_str}"));
        }
        Ok(canon)
    }

    fn to_rel_posix(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.root_canon)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default()
    }
}

#[async_trait]
impl ProjectDiscoverySource for LocalHomeDiscoverySource {
    fn source_id(&self) -> &str {
        &self.source_id
    }

    async fn ls(
        &self,
        rel_path: &str,
        max_entries: usize,
    ) -> std::result::Result<Vec<DiscoveryEntry>, String> {
        let this = self.clone();
        let rel = rel_path.to_string();
        let cap = max_entries.clamp(1, HARD_MAX_RESULTS);
        tokio::task::spawn_blocking(move || {
            let dir = this.resolve_confined_dir(&rel)?;
            let read_dir = std::fs::read_dir(&dir)
                .map_err(|e| format!("unable to read directory: {e}"))?;
            let mut entries = Vec::new();
            for ent in read_dir.flatten() {
                let path = ent.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                // Never traverse or expose symlinks during discovery listing
                if meta.file_type().is_symlink() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string)
                else {
                    continue;
                };
                if meta.is_dir() {
                    if is_excluded_dir_name(&name) {
                        continue;
                    }
                    let is_git = has_git_marker(&path, &this.root_canon);
                    let stack = detect_stack_hint(&path);
                    entries.push(DiscoveryEntry {
                        rel_path: this.to_rel_posix(&path),
                        name,
                        is_dir: true,
                        is_git_repo: is_git,
                        stack_hint: stack,
                    });
                } else if meta.is_file() {
                    if is_excluded_file_name(&name) {
                        continue;
                    }
                    entries.push(DiscoveryEntry {
                        rel_path: this.to_rel_posix(&path),
                        name,
                        is_dir: false,
                        is_git_repo: false,
                        stack_hint: None,
                    });
                }
            }
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| b.is_git_repo.cmp(&a.is_git_repo))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            entries.truncate(cap);
            Ok(entries)
        })
        .await
        .map_err(|e| format!("ls task failed: {e}"))?
    }

    async fn find(
        &self,
        rel_path: &str,
        query: &str,
        max_depth: usize,
        max_results: usize,
    ) -> std::result::Result<Vec<DiscoveryEntry>, String> {
        let this = self.clone();
        let rel = rel_path.to_string();
        let needle = query.trim().to_ascii_lowercase();
        let depth_cap = if max_depth == 0 {
            DEFAULT_MAX_DEPTH
        } else {
            max_depth.min(HARD_MAX_DEPTH)
        };
        let result_cap = max_results.clamp(1, HARD_MAX_RESULTS);

        tokio::task::spawn_blocking(move || {
            let start_dir = this.resolve_confined_dir(&rel)?;
            let mut results = Vec::new();
            let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
            queue.push_back((start_dir, 0));
            let mut visited = 0usize;

            while let Some((dir, depth)) = queue.pop_front() {
                if depth >= depth_cap || visited >= MAX_DIRS_VISITED || results.len() >= result_cap {
                    continue;
                }
                visited += 1;
                let Ok(read_dir) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut children: Vec<PathBuf> = read_dir
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                children.sort();

                for child in children {
                    if results.len() >= result_cap {
                        break;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&child) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    let Some(name) = child.file_name().and_then(|n| n.to_str()).map(str::to_string)
                    else {
                        continue;
                    };
                    if meta.is_dir() {
                        if is_excluded_dir_name(&name) {
                            continue;
                        }
                        let is_git = has_git_marker(&child, &this.root_canon);
                        let stack = detect_stack_hint(&child);
                        let rel_posix = this.to_rel_posix(&child);
                        let name_matches = needle.is_empty()
                            || name.to_ascii_lowercase().contains(&needle)
                            || rel_posix.to_ascii_lowercase().contains(&needle);
                        if name_matches {
                            results.push(DiscoveryEntry {
                                rel_path: rel_posix,
                                name,
                                is_dir: true,
                                is_git_repo: is_git,
                                stack_hint: stack,
                            });
                        }
                        // Still recurse into non-git container dirs (and shallowly into git workspaces for monorepos)
                        if depth + 1 < depth_cap {
                            queue.push_back((child, depth + 1));
                        }
                    } else if meta.is_file() && !needle.is_empty() {
                        if is_excluded_file_name(&name) {
                            continue;
                        }
                        if name.to_ascii_lowercase().contains(&needle) {
                            results.push(DiscoveryEntry {
                                rel_path: this.to_rel_posix(&child),
                                name,
                                is_dir: false,
                                is_git_repo: false,
                                stack_hint: None,
                            });
                        }
                    }
                }
            }

            results.sort_by(|a, b| {
                b.is_git_repo
                    .cmp(&a.is_git_repo)
                    .then_with(|| b.is_dir.cmp(&a.is_dir))
                    .then_with(|| a.rel_path.len().cmp(&b.rel_path.len()))
                    .then_with(|| a.rel_path.cmp(&b.rel_path))
            });
            results.truncate(result_cap);
            Ok(results)
        })
        .await
        .map_err(|e| format!("find task failed: {e}"))?
    }

    async fn grep(
        &self,
        rel_path: &str,
        query: &str,
        max_results: usize,
    ) -> std::result::Result<Vec<DiscoveryGrepHit>, String> {
        let this = self.clone();
        let rel = rel_path.to_string();
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Err("grep query must not be empty".to_string());
        }
        let result_cap = max_results.clamp(1, HARD_MAX_RESULTS);

        tokio::task::spawn_blocking(move || {
            let start_dir = this.resolve_confined_dir(&rel)?;
            let mut hits = Vec::new();
            let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
            queue.push_back((start_dir, 0));
            let mut visited_dirs = 0usize;
            let mut files_scanned = 0usize;

            while let Some((dir, depth)) = queue.pop_front() {
                if depth >= DEFAULT_MAX_DEPTH
                    || visited_dirs >= MAX_DIRS_VISITED
                    || files_scanned >= MAX_GREP_FILES_SCANNED
                    || hits.len() >= result_cap
                {
                    continue;
                }
                visited_dirs += 1;
                let Ok(read_dir) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut children: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
                children.sort();

                for child in children {
                    if hits.len() >= result_cap || files_scanned >= MAX_GREP_FILES_SCANNED {
                        break;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&child) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if meta.is_dir() {
                        if !is_excluded_dir_name(name) && depth + 1 < DEFAULT_MAX_DEPTH {
                            queue.push_back((child, depth + 1));
                        }
                    } else if meta.is_file() {
                        if is_excluded_file_name(name) || meta.len() > MAX_GREP_FILE_BYTES {
                            continue;
                        }
                        let Some(manifest_kind) = safe_grep_manifest_kind(name) else {
                            continue;
                        };
                        files_scanned += 1;
                        let Ok(bytes) = std::fs::read(&child) else {
                            continue;
                        };
                        if bytes.iter().take(2048).any(|&b| b == 0) {
                            continue;
                        }
                        let text = String::from_utf8_lossy(&bytes);
                        for (idx, line) in text.lines().enumerate() {
                            if line.to_ascii_lowercase().contains(&needle) {
                                let project_dir = child
                                    .parent()
                                    .map(|p| this.to_rel_posix(p))
                                    .unwrap_or_default();
                                hits.push(DiscoveryGrepHit {
                                    rel_path: this.to_rel_posix(&child),
                                    project_dir,
                                    line_number: idx + 1,
                                    manifest_kind: manifest_kind.to_string(),
                                });
                                // At most 1 hit per manifest file so results stay minimal and focused
                                break;
                            }
                        }
                    }
                }
            }

            Ok(hits)
        })
        .await
        .map_err(|e| format!("grep task failed: {e}"))?
    }

    async fn inspect_candidate(
        &self,
        rel_path: &str,
    ) -> std::result::Result<ProjectDiscoveryCandidate, String> {
        let this = self.clone();
        let rel = rel_path.to_string();
        tokio::task::spawn_blocking(move || {
            let dir = this.resolve_confined_dir(&rel)?;
            if dir == this.root_canon {
                return Err("home root itself is not a project candidate".to_string());
            }
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_string();
            let is_git_repo = has_git_marker(&dir, &this.root_canon);
            let branch = if is_git_repo {
                read_git_branch_read_only(&dir, &this.root_canon)
            } else {
                None
            };
            let stack_hint = detect_stack_hint(&dir);
            Ok(ProjectDiscoveryCandidate {
                path: dir.to_string_lossy().to_string(),
                name,
                source: this.source_id.clone(),
                is_git_repo,
                branch,
                stack_hint,
            })
        })
        .await
        .map_err(|e| format!("inspect_candidate task failed: {e}"))?
    }
}

/// Hard-excluded directory names: all hidden dot-trees (`.ssh`, `.gnupg`, `.aws`, `.config`, `.git`,
/// `.local`, `.cache`, etc.), credential/secret folders, and generated/dependency trees.
pub fn is_excluded_dir_name(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        // Credentials, secrets & OS/user config trees
        "secrets"
            | "secret"
            | "credentials"
            | "credential"
            | "private"
            | "keys"
            | "keychain"
            | "keychains"
            | "certs"
            | "certificates"
            | "vault"
            | "tokens"
            | "auth"
            | "library"
            | "appdata"
            | "snap"
            | "proc"
            | "sys"
            | "dev"
            // Generated, dependency & build trees
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | "out"
            | "vendor"
            | "__pycache__"
            | "venv"
            | "env"
            | "pkg"
            | "coverage"
            | "tmp"
            | "temp"
            | "logs"
            | "log"
            | "cache"
            | "caches"
            | "deriveddata"
            | "pods"
            | "bin"
            | "obj"
            | "artifacts"
            | "cmake-build-debug"
            | "cmake-build-release"
            | "bazel-bin"
            | "bazel-out"
            | "bazel-testlogs"
            | "_build"
            | "deps"
            | "site-packages"
            | "eggs"
            | "wheels"
    )
}

/// Hard-excluded file names: hidden files (`.env`, `.netrc`, etc.), private keys, credentials,
/// tokens, and database/binary secret containers.
pub fn is_excluded_file_name(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    if [
        "secret",
        "credential",
        "token",
        "password",
        "passwd",
        "private_key",
        "private-key",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        "authorized_keys",
        "known_hosts",
        "kubeconfig",
        "auth.json",
        "master.key",
        "service-account",
        "keystore",
        "truststore",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return true;
    }
    [
        ".pem", ".key", ".p12", ".pfx", ".jks", ".kdbx", ".ovpn", ".der", ".crt", ".cer", ".p8",
        ".gpg", ".asc", ".sqlite", ".sqlite3", ".db", ".env",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn path_has_excluded_component(rel: &Path) -> bool {
    for comp in rel.components() {
        if let Component::Normal(seg) = comp
            && let Some(s) = seg.to_str()
            && is_excluded_dir_name(s)
        {
            return true;
        }
    }
    false
}

/// Allowlist of safe project-identifying manifest & README files scanned by `grep`.
fn safe_grep_manifest_kind(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "cargo.toml" => Some("cargo"),
        "package.json" => Some("package_json"),
        "pyproject.toml" => Some("pyproject"),
        "go.mod" => Some("go_mod"),
        "pubspec.yaml" => Some("pubspec"),
        "readme.md" | "readme.txt" | "readme" => Some("readme"),
        "makefile" => Some("makefile"),
        "cmakelists.txt" => Some("cmake"),
        "flake.nix" => Some("nix"),
        "composer.json" => Some("composer"),
        "pom.xml" | "build.gradle" | "build.gradle.kts" => Some("jvm"),
        _ => None,
    }
}

fn has_git_marker(dir: &Path, root_canon: &Path) -> bool {
    let git_path = dir.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&git_path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return git_path
            .canonicalize()
            .is_ok_and(|resolved| resolved.starts_with(root_canon));
    }
    meta.is_dir() || meta.is_file()
}

/// Pure-Rust read-only `.git/HEAD` parser (zero subprocess or shell spawning, confined to `root_canon`).
fn read_git_branch_read_only(dir: &Path, root_canon: &Path) -> Option<String> {
    let git_path = dir.join(".git");
    let meta = std::fs::symlink_metadata(&git_path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let head_path = if meta.is_dir() {
        git_path.join("HEAD")
    } else if meta.is_file() {
        // Git worktree `.git` file contains `gitdir: <path>`
        let pointer = std::fs::read_to_string(&git_path).ok()?;
        let gitdir = pointer.trim().strip_prefix("gitdir:")?.trim();
        let resolved = if Path::new(gitdir).is_absolute() {
            PathBuf::from(gitdir)
        } else {
            dir.join(gitdir)
        };
        resolved.join("HEAD")
    } else {
        return None;
    };
    let head_canon = head_path.canonicalize().ok()?;
    if !head_canon.starts_with(root_canon) || !head_canon.is_file() {
        return None;
    }
    let head = std::fs::read_to_string(head_canon).ok()?;
    let trimmed = head.trim();
    if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
        Some(branch.to_string())
    } else if trimmed.len() >= 7 {
        Some(trimmed[..7].to_string())
    } else {
        None
    }
}

fn is_regular_file(path: PathBuf) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn detect_stack_hint(dir: &Path) -> Option<String> {
    if is_regular_file(dir.join("Cargo.toml")) {
        Some("Rust".to_string())
    } else if is_regular_file(dir.join("package.json")) {
        Some("TypeScript/Node".to_string())
    } else if is_regular_file(dir.join("pyproject.toml"))
        || is_regular_file(dir.join("requirements.txt"))
    {
        Some("Python".to_string())
    } else if is_regular_file(dir.join("go.mod")) {
        Some("Go".to_string())
    } else if is_regular_file(dir.join("pubspec.yaml")) {
        Some("Flutter/Dart".to_string())
    } else {
        None
    }
}
