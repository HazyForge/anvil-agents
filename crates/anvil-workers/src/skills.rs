//! Curated skill composition and host-pollution isolation for coding builder harnesses
//! (`claude`, `codex`, `pi`, `agy`) and lightweight `harness-core` specialist agents.
//!
//! Instead of letting every builder CLI auto-discover all global `~/.agents/skills/`, global MCP
//! servers (e.g., unrelated browser/IDE plugins), and ancestor `AGENTS.md`/`CLAUDE.md` files,
//! Anvil stages only the explicitly composed skills and applies each harness's native isolation
//! flags according to [`ContextPolicy`] and [`LeaseAccess`].

use std::path::{Path, PathBuf};

use anvil_projects::{ContextPolicy, LeaseAccess, ProjectId};
use serde::{Deserialize, Serialize};

use crate::error::{Result, WorkerError};

const MAX_SKILL_CHARS: usize = 6000;

/// Per-project/per-harness launch isolation & skill-composition envelope applied when spawning
/// or reconfiguring a coding builder thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderLaunchScope {
    #[serde(default)]
    pub access: LeaseAccess,
    #[serde(default)]
    pub context_policy: ContextPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
}

impl Default for BuilderLaunchScope {
    fn default() -> Self {
        Self {
            access: LeaseAccess::ReadWrite,
            context_policy: ContextPolicy::ProjectOnly,
            skills: Vec::new(),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
        }
    }
}

impl BuilderLaunchScope {
    /// True if changing from `self` to `other` requires restarting the underlying CLI subprocess
    /// (e.g. switching `ReadWrite` <-> `ReadOnly`, changing `ContextPolicy`, or changing CLI tool allowlists).
    /// Pure `skills` changes are already injected dynamically via `stack-contract.md` and staged dirs.
    pub fn requires_respawn_compared_to(&self, other: &Self) -> bool {
        self.access != other.access
            || self.context_policy != other.context_policy
            || self.allowed_tools != other.allowed_tools
            || self.disallowed_tools != other.disallowed_tools
    }
}

/// One resolved skill document loaded strictly from an explicitly requested skill name or path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSkill {
    pub name: String,
    pub path: PathBuf,
    pub content_md: String,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}\n... (truncated to {max_chars} chars)")
}

fn try_load_skill_at(candidate: &Path, fallback_name: &str) -> Option<ResolvedSkill> {
    let file_path = if candidate.is_dir() {
        let skill_md = candidate.join("SKILL.md");
        if skill_md.is_file() {
            skill_md
        } else {
            return None;
        }
    } else if candidate.is_file() {
        candidate.to_path_buf()
    } else {
        return None;
    };

    let raw = std::fs::read_to_string(&file_path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = if candidate.is_dir() {
        candidate
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(fallback_name)
            .to_string()
    } else {
        file_path
            .parent()
            .filter(|_| file_path.file_name().and_then(|s| s.to_str()) == Some("SKILL.md"))
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .or_else(|| file_path.file_stem().and_then(|s| s.to_str()))
            .unwrap_or(fallback_name)
            .to_string()
    };

    Some(ResolvedSkill {
        name,
        path: file_path,
        content_md: truncate_chars(trimmed, MAX_SKILL_CHARS),
    })
}

/// Resolve ONLY the explicitly requested skill names or file/directory paths.
///
/// Search priority for a bare skill slug `<slug>`:
/// 1. `<workspace>/.anvil/skills/<slug>/SKILL.md` (or `<slug>.md`)
/// 2. `<workspace>/skills/<slug>/SKILL.md` (or `<slug>.md`)
/// 3. `~/.local/share/anvil-agentd/skills/<slug>/SKILL.md` (or `<slug>.md`)
/// 4. `~/.agents/skills/<slug>/SKILL.md`
/// 5. `~/.claude/skills/<slug>/SKILL.md`
///
/// Never scans or auto-loads unrequested skills from global directories.
pub fn resolve_skill_sources(
    workspace_root: Option<&Path>,
    requested: &[String],
) -> Vec<ResolvedSkill> {
    let mut resolved = Vec::new();
    let mut seen_names = std::collections::HashSet::new();

    for raw in requested {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }

        let mut found: Option<ResolvedSkill> = None;

        // 1. Explicit path (absolute or relative to workspace_root)
        if entry.contains('/') || entry.contains('\\') || entry.ends_with(".md") {
            let direct = PathBuf::from(entry);
            if direct.is_absolute() {
                found = try_load_skill_at(&direct, entry);
            } else if let Some(ws) = workspace_root {
                found = try_load_skill_at(&ws.join(&direct), entry);
            }
        }

        // 2. Named skill lookup (strictly allowlisted by exact slug, rejecting traversal)
        if found.is_none()
            && !entry.contains("..")
            && !entry.contains('/')
            && !entry.contains('\\')
        {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(ws) = workspace_root {
                candidates.push(ws.join(".anvil/skills").join(entry));
                candidates.push(ws.join(".anvil/skills").join(format!("{entry}.md")));
                candidates.push(ws.join("skills").join(entry));
                candidates.push(ws.join("skills").join(format!("{entry}.md")));
            }
            if let Some(home) = home_dir() {
                candidates.push(home.join(".local/share/anvil-agentd/skills").join(entry));
                candidates.push(
                    home.join(".local/share/anvil-agentd/skills")
                        .join(format!("{entry}.md")),
                );
                candidates.push(home.join(".agents/skills").join(entry));
                candidates.push(home.join(".claude/skills").join(entry));
            }
            for c in candidates {
                if let Some(skill) = try_load_skill_at(&c, entry) {
                    found = Some(skill);
                    break;
                }
            }
        }

        if let Some(skill) = found
            && seen_names.insert(skill.name.to_ascii_lowercase())
        {
            resolved.push(skill);
        }
    }

    resolved
}

/// Render a clean, compact Markdown section containing ONLY the resolved skills composed for
/// the current lease or specialist agent.
pub fn render_composed_skills_markdown(skills: &[ResolvedSkill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut md = String::new();
    md.push_str("## COMPOSED SKILLS (Explicitly Granted For This Job)\n");
    for s in skills {
        md.push_str(&format!("### Skill: `{}`\n", s.name));
        md.push_str(&s.content_md);
        md.push_str("\n\n");
    }
    md
}

/// Stage an isolated `CODEX_HOME` directory for one `(project_id, scope)` so Codex inherits ONLY
/// `~/.codex/auth.json` (OAuth credentials) plus the explicitly composed skills and a minimal
/// `config.toml` — zero leaking global MCP servers, zero unrelated global skills, and zero
/// ancestor `AGENTS.md` auto-discovery in `Strict` mode.
pub fn stage_codex_isolated_home(
    managed_root: &Path,
    project_id: &ProjectId,
    scope: &BuilderLaunchScope,
    workspace_root: &Path,
) -> Result<PathBuf> {
    let staged = managed_root.join(project_id.as_str()).join("codex-home");
    std::fs::create_dir_all(&staged)?;

    // Symlink auth.json (and version.json if present) from the user's real CODEX_HOME so login works cleanly.
    let source_codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")));

    if let Some(src_home) = source_codex_home {
        for fname in ["auth.json", "version.json"] {
            let src = src_home.join(fname);
            let dst = staged.join(fname);
            if src.exists() && !dst.exists() {
                #[cfg(unix)]
                {
                    let _ = std::os::unix::fs::symlink(&src, &dst);
                }
                #[cfg(not(unix))]
                {
                    let _ = std::fs::copy(&src, &dst);
                }
            }
        }
    }

    // Recreate staged skills/ directory with ONLY the explicitly composed skills.
    let skills_dir = staged.join("skills");
    if skills_dir.exists() {
        let _ = std::fs::remove_dir_all(&skills_dir);
    }
    std::fs::create_dir_all(&skills_dir)?;
    let resolved = resolve_skill_sources(Some(workspace_root), &scope.skills);
    for skill in &resolved {
        let target_dir = skills_dir.join(&skill.name);
        std::fs::create_dir_all(&target_dir)?;
        std::fs::write(target_dir.join("SKILL.md"), &skill.content_md)?;
    }

    // Minimal clean config.toml: no inherited global MCP servers, explicit project_doc policy.
    let mut cfg = String::from("# Generated by Anvil Agents — isolated per-lease CODEX_HOME\n");
    match scope.context_policy {
        ContextPolicy::Strict => {
            cfg.push_str("project_doc_max_bytes = 0\n");
            cfg.push_str("project_doc_fallback_filenames = []\n");
        }
        ContextPolicy::ProjectOnly => {
            cfg.push_str("project_doc_max_bytes = 16384\n");
            cfg.push_str("project_doc_fallback_filenames = []\n");
        }
        ContextPolicy::HostDefault => {}
    }
    std::fs::write(staged.join("config.toml"), cfg).map_err(WorkerError::Io)?;

    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_explicitly_requested_project_skills_and_stages_codex_home() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-skills-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("repo");
        let managed = tmp.join("managed");
        std::fs::create_dir_all(ws.join(".anvil/skills/lean4-spec")).unwrap();
        std::fs::create_dir_all(ws.join(".anvil/skills/unrequested-noise")).unwrap();
        std::fs::write(
            ws.join(".anvil/skills/lean4-spec/SKILL.md"),
            "# Lean 4 Spec\nNever leave `sorry`.",
        )
        .unwrap();
        std::fs::write(
            ws.join(".anvil/skills/unrequested-noise/SKILL.md"),
            "# Noise\nShould never be loaded.",
        )
        .unwrap();

        let skills = resolve_skill_sources(Some(&ws), &["lean4-spec".into()]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "lean4-spec");
        assert!(skills[0].content_md.contains("Never leave `sorry`"));

        let scope = BuilderLaunchScope {
            access: LeaseAccess::ReadOnly,
            context_policy: ContextPolicy::Strict,
            skills: vec!["lean4-spec".into()],
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
        };
        let staged =
            stage_codex_isolated_home(&managed, &ProjectId::new("demo"), &scope, &ws).unwrap();
        let cfg = std::fs::read_to_string(staged.join("config.toml")).unwrap();
        assert!(cfg.contains("project_doc_max_bytes = 0"));
        assert!(staged.join("skills/lean4-spec/SKILL.md").is_file());
        assert!(!staged.join("skills/unrequested-noise").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
