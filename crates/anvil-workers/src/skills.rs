//! Curated skill composition and host-pollution isolation for coding builder harnesses
//! (`claude`, `codex`, `pi`, `agy`) and lightweight `harness-core` specialist agents.
//!
//! Instead of letting every builder CLI auto-discover global `~/.agents/skills/`, host
//! `~/.codex/AGENTS.md`, `~/.claude/CLAUDE.md`, `~/.pi/agent/AGENTS.md`, installed plugins/hooks,
//! global MCP servers, or ancestor `AGENTS.md`/`CLAUDE.md` files behind Anvil's back, Anvil
//! launches builder harnesses CLEAN by default (`ContextPolicy::Strict`) and injects ONLY Anvil's
//! composed system prompts (`stack-contract.md`) and explicitly composed skills.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anvil_projects::{ContextPolicy, HarnessKind, LeaseAccess, ProjectId};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::error::{Result, WorkerError};

const MAX_SKILL_CHARS: usize = 6000;
const MAX_REPO_DOC_CHARS: usize = 12_000;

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_paths: Vec<String>,
    /// Extra environment variables injected onto the spawned harness subprocess (e.g.
    /// `ANVIL_DRIVER_SOCKET`, `ANVIL_DRIVER_TOKEN`, and `ANVIL_PREPEND_PATH` for `HarnessKind::Master`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_env: BTreeMap<String, String>,
}

impl Default for BuilderLaunchScope {
    fn default() -> Self {
        Self {
            access: LeaseAccess::ReadWrite,
            context_policy: ContextPolicy::Strict,
            skills: Vec::new(),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            owned_paths: Vec::new(),
            extra_env: BTreeMap::new(),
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
            || self.owned_paths != other.owned_paths
            || self.extra_env != other.extra_env
    }
}

/// Apply optional `BuilderLaunchScope::extra_env` entries onto a child harness `Command`.
///
/// The special key `"ANVIL_PREPEND_PATH"` prepends one or more directories onto the inherited
/// `PATH` so Anvil-staged shims (such as `anvil-drive`) are immediately callable without clobbering
/// the user's system `PATH`.
pub fn apply_launch_scope_extra_env(cmd: &mut Command, extra_env: &BTreeMap<String, String>) {
    if extra_env.is_empty() {
        return;
    }
    if let Some(prepend) = extra_env
        .get("ANVIL_PREPEND_PATH")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let existing = std::env::var("PATH").unwrap_or_default();
        let merged = if existing.is_empty() {
            prepend.to_string()
        } else {
            format!("{prepend}:{existing}")
        };
        cmd.env("PATH", merged);
    }
    for (k, v) in extra_env {
        if k != "ANVIL_PREPEND_PATH" {
            cmd.env(k, v);
        }
    }
}

/// One resolved skill document loaded strictly from an explicitly requested skill name or path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSkill {
    pub name: String,
    pub path: PathBuf,
    pub content_md: String,
}

/// Read-only catalog entry returned by [`discover_available_skills`] for Studio UI / CLI pickers.
///
/// Discovering a skill NEVER loads it into any builder harness; skills only enter a harness when
/// explicitly composed onto a Context, Project, Lease, or Specialist Agent profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableSkillInfo {
    pub name: String,
    pub description: String,
    /// Origin bucket (`"project:.anvil/skills"`, `"project:skills"`, `"anvil"`, `"agents"`, `"claude"`).
    pub source: String,
    pub path: String,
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

fn extract_skill_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("---")
        && let Some(end_idx) = rest.find("\n---")
    {
        let fm = &rest[..end_idx];
        for line in fm.lines() {
            let l = line.trim();
            if let Some(val) = l.strip_prefix("description:") {
                let cleaned = val.trim().trim_matches('"').trim_matches('\'').trim();
                if !cleaned.is_empty() {
                    return truncate_chars(cleaned, 180);
                }
            }
        }
    }
    for line in trimmed.lines() {
        let l = line.trim();
        if !l.is_empty() && !l.starts_with('#') && l != "---" {
            return truncate_chars(l, 180);
        }
    }
    String::new()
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

/// Read-only discovery of available skills across Anvil's skill roots (for Studio UI & CLI pickers).
///
/// Order matches [`resolve_skill_sources`] precedence; deduplicated by skill name (first wins).
pub fn discover_available_skills(workspace_root: Option<&Path>) -> Vec<AvailableSkillInfo> {
    let mut roots: Vec<(String, PathBuf)> = Vec::new();
    if let Some(ws) = workspace_root {
        roots.push(("project:.anvil/skills".to_string(), ws.join(".anvil/skills")));
        roots.push(("project:skills".to_string(), ws.join("skills")));
    }
    if let Some(home) = home_dir() {
        roots.push((
            "anvil".to_string(),
            home.join(".local/share/anvil-agentd/skills"),
        ));
        roots.push(("agents".to_string(), home.join(".agents/skills")));
        roots.push(("claude".to_string(), home.join(".claude/skills")));
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (source, dir) in roots {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let fallback = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("skill")
                .to_string();
            let Some(resolved) = try_load_skill_at(&path, &fallback) else {
                continue;
            };
            let key = resolved.name.to_ascii_lowercase();
            if seen.insert(key) {
                let desc = extract_skill_description(&resolved.content_md);
                out.push(AvailableSkillInfo {
                    name: resolved.name,
                    description: desc,
                    source: source.clone(),
                    path: resolved.path.to_string_lossy().into_owned(),
                });
            }
        }
    }

    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

/// Deterministically read ONLY the bound workspace root's `AGENTS.md` / `CLAUDE.md` files
/// (never walking ancestor directories!) for `ContextPolicy::ProjectOnly`.
///
/// Because every builder CLI starts clean without ambient file discovery, Anvil uses this helper
/// to inject the repo root instructions inside `stack-contract.md` at controlled precedence.
pub fn read_project_root_instructions(workspace_root: &Path) -> Option<String> {
    let mut sections: Vec<String> = Vec::new();
    let mut seen_canonical: Vec<PathBuf> = Vec::new();
    let mut seen_bodies: Vec<String> = Vec::new();

    for fname in ["AGENTS.md", "CLAUDE.md"] {
        let candidate = workspace_root.join(fname);
        if !candidate.is_file() {
            continue;
        }
        let canon = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        if seen_canonical.contains(&canon) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen_bodies.iter().any(|b| b == trimmed) {
            seen_canonical.push(canon);
            continue;
        }
        seen_canonical.push(canon);
        seen_bodies.push(trimmed.to_string());
        sections.push(format!(
            "### Repo Root `{fname}`\n{}",
            truncate_chars(trimmed, MAX_REPO_DOC_CHARS)
        ));
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

/// Human-readable summary of the exact isolation measures Anvil applies for `(harness, policy)`.
pub fn describe_harness_isolation(harness: HarnessKind, policy: ContextPolicy) -> String {
    match policy {
        ContextPolicy::HostDefault => format!(
            "{}: host_default (inherits local host CLI prompts, skills, plugins, and MCP config unchanged)",
            harness.as_str()
        ),
        ContextPolicy::Strict | ContextPolicy::ProjectOnly => {
            let repo_note = if policy == ContextPolicy::ProjectOnly {
                "; Anvil itself injects ONLY the bound repo root AGENTS.md/CLAUDE.md below Guardrails"
            } else {
                "; ambient repo & host AGENTS.md/CLAUDE.md suppressed (Anvil contexts + skills only)"
            };
            match harness {
                HarnessKind::Claude => format!(
                    "claude: --safe-mode --setting-sources \"\" --strict-mcp-config --disable-slash-commands (blocks CLAUDE.md, plugins, hooks, global skills & MCPs; Anvil injects stack-contract.md via --append-system-prompt){repo_note}"
                ),
                HarnessKind::Codex => format!(
                    "codex: isolated CODEX_HOME (project_doc_max_bytes=0, plugins=false, apps=false, skip_host_skill_discovery=true, only Anvil-staged skills; Anvil injects stack-contract.md via developerInstructions){repo_note}"
                ),
                HarnessKind::Pi => format!(
                    "pi: isolated --agent-dir + --no-context-files --no-skills --no-mcp --no-extensions --no-prompt-templates (only explicit Anvil --skill paths; Anvil injects stack-contract.md via before_agent_start){repo_note}"
                ),
                HarnessKind::Agy => format!(
                    "agy: --disable-slash-commands (Anvil injects authoritative stack-contract.md turn prefix & composed skills){repo_note}"
                ),
                HarnessKind::OpenCode => format!(
                    "opencode: Anvil-managed stack-contract.md{repo_note}"
                ),
                HarnessKind::Master => format!(
                    "master: paired Master -> Subordinate isolation (Master receives MasterDriver protocol + auto-matched model playbooks & scoped anvil-drive bridge; Subordinate runs with full Anvil lease isolation){repo_note}"
                ),
            }
        }
    }
}

/// Render a clean, compact Markdown section containing ONLY the resolved skills composed for
/// the current lease or specialist agent.
pub fn render_composed_skills_markdown(skills: &[ResolvedSkill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut md = String::new();
    md.push_str("## COMPOSED SKILLS (Explicitly Granted By Anvil For This Job)\n");
    for s in skills {
        md.push_str(&format!("### Skill: `{}`\n", s.name));
        md.push_str(&s.content_md);
        md.push_str("\n\n");
    }
    md
}

fn symlink_or_copy(src: &Path, dst: &Path) {
    if !src.exists() {
        return;
    }
    if dst.exists() || dst.symlink_metadata().is_ok() {
        return;
    }
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(src, dst);
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::copy(src, dst);
    }
}

/// Stage an isolated `CODEX_HOME` directory for one `(project_id, scope)` so Codex inherits ONLY
/// `~/.codex/auth.json` (and `version.json`) plus Anvil's explicitly composed skills and a clean
/// `config.toml` — zero host `~/.codex/AGENTS.md`, zero global MCP servers, zero plugins/apps,
/// zero host skill auto-discovery, and zero ancestor `AGENTS.md` auto-discovery.
pub fn stage_codex_isolated_home(
    managed_root: &Path,
    project_id: &ProjectId,
    scope: &BuilderLaunchScope,
    workspace_root: &Path,
) -> Result<PathBuf> {
    let staged = managed_root.join(project_id.as_str()).join("codex-home");
    stage_codex_isolated_home_at(&staged, scope, Some(workspace_root))
}

/// Stage a zero-skill, zero-prompt isolated `CODEX_HOME` for ephemeral read-only side consultations.
pub fn stage_codex_ephemeral_isolated_home(managed_root: &Path) -> Result<PathBuf> {
    stage_codex_ephemeral_isolated_home_with_options(managed_root, "_side_consult", false, false)
}

/// Stage an isolated ephemeral `CODEX_HOME` for read-only specialist runs with optional live web
/// search and vetted BrowserOS neo MCP (`credentials`, `payment_cards`, `upload` disabled).
pub fn stage_codex_ephemeral_isolated_home_with_options(
    managed_root: &Path,
    bucket: &str,
    allow_web_search: bool,
    allow_browseros: bool,
) -> Result<PathBuf> {
    let staged = managed_root.join(bucket).join("codex-home");
    std::fs::create_dir_all(&staged)?;

    let source_codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")));

    if let Some(src_home) = source_codex_home {
        for fname in ["auth.json", "version.json"] {
            symlink_or_copy(&src_home.join(fname), &staged.join(fname));
        }
    }

    let skills_dir = staged.join("skills");
    if skills_dir.exists() {
        let _ = std::fs::remove_dir_all(&skills_dir);
    }
    std::fs::create_dir_all(&skills_dir)?;

    let mut cfg = String::from("# Generated by Anvil Agents — isolated ephemeral CODEX_HOME\n");
    // Ephemeral read-only specialists & Human Trier runs execute non-interactively via `codex exec`
    // under `--sandbox read-only` with sensitive BrowserOS tools already disabled; never block
    // vetted MCP tool calls on unavailable interactive approval prompts.
    cfg.push_str("approval_policy = \"never\"\n");
    if allow_web_search {
        cfg.push_str("web_search = \"live\"\n");
    }
    cfg.push_str("project_doc_max_bytes = 0\n");
    cfg.push_str("project_doc_fallback_filenames = []\n\n");
    cfg.push_str("[features]\n");
    cfg.push_str("plugins = false\n");
    cfg.push_str("apps = false\n");
    cfg.push_str("skip_host_skill_discovery = true\n");
    if allow_browseros
        && let Some(browseros) = crate::browseros::detect_local_browseros_neo()
    {
        cfg.push_str(&browseros.to_codex_config_toml_section(true));
    }
    std::fs::write(staged.join("config.toml"), cfg).map_err(WorkerError::Io)?;
    Ok(staged)
}

fn stage_codex_isolated_home_at(
    staged: &Path,
    scope: &BuilderLaunchScope,
    workspace_root: Option<&Path>,
) -> Result<PathBuf> {
    std::fs::create_dir_all(staged)?;

    // Symlink auth.json (and version.json if present) from the user's real CODEX_HOME so login works cleanly.
    let source_codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")));

    if let Some(src_home) = source_codex_home {
        for fname in ["auth.json", "version.json"] {
            symlink_or_copy(&src_home.join(fname), &staged.join(fname));
        }
    }

    // Recreate staged skills/ directory with ONLY the explicitly composed skills.
    let skills_dir = staged.join("skills");
    if skills_dir.exists() {
        let _ = std::fs::remove_dir_all(&skills_dir);
    }
    std::fs::create_dir_all(&skills_dir)?;
    let resolved = resolve_skill_sources(workspace_root, &scope.skills);
    for skill in &resolved {
        let target_dir = skills_dir.join(&skill.name);
        std::fs::create_dir_all(&target_dir)?;
        std::fs::write(target_dir.join("SKILL.md"), &skill.content_md)?;
    }

    // Minimal clean config.toml: in both Strict and ProjectOnly, keep Codex CLI 100% clean
    // (no host AGENTS.md, no repo auto-walk, no plugins/apps, no host skills). In ProjectOnly,
    // Anvil itself deterministically reads ONLY the bound repo root AGENTS.md/CLAUDE.md into stack-contract.md.
    let mut cfg = String::from("# Generated by Anvil Agents — isolated per-lease CODEX_HOME\n");
    if scope.access.is_read_only() {
        cfg.push_str("web_search = \"live\"\n");
    }
    if scope.context_policy != ContextPolicy::HostDefault {
        cfg.push_str("project_doc_max_bytes = 0\n");
        cfg.push_str("project_doc_fallback_filenames = []\n\n");
        cfg.push_str("[features]\n");
        cfg.push_str("plugins = false\n");
        cfg.push_str("apps = false\n");
        cfg.push_str("skip_host_skill_discovery = true\n");
    }
    if scope.access.is_read_only()
        && let Some(browseros) = crate::browseros::detect_local_browseros_neo()
    {
        cfg.push_str(&browseros.to_codex_config_toml_section(true));
    }
    std::fs::write(staged.join("config.toml"), cfg).map_err(WorkerError::Io)?;

    Ok(staged.to_path_buf())
}

/// Stage an isolated `PI_CODING_AGENT_DIR` (`--agent-dir`) so `pi` inherits ONLY auth & model
/// catalogs from `~/.pi/agent`, with an empty `settings.json` (`{}`) and zero host `AGENTS.md`,
/// `SYSTEM.md`, global npm packages, global extensions, or global skills.
pub fn stage_pi_isolated_agent_dir(managed_root: &Path, bucket: &str) -> Result<PathBuf> {
    stage_pi_isolated_agent_dir_with_mcp(managed_root, bucket, None).map(|(p, _)| p)
}

/// Stage an isolated `PI_CODING_AGENT_DIR` optionally writing an Anvil-vetted `mcp.json` containing
/// ONLY local BrowserOS neo MCP (with credentials/payments/upload hidden) for read-only research.
pub fn stage_pi_isolated_agent_dir_with_mcp(
    managed_root: &Path,
    bucket: &str,
    browseros_endpoint: Option<&crate::browseros::LocalBrowserOsEndpoint>,
) -> Result<(PathBuf, bool)> {
    let staged = managed_root.join(bucket).join("pi-agent-dir");
    std::fs::create_dir_all(&staged)?;

    let source_pi_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".pi/agent")));

    if let Some(src_dir) = source_pi_dir {
        for fname in ["auth.json", "models.json", "models-store.json", "trust.json"] {
            symlink_or_copy(&src_dir.join(fname), &staged.join(fname));
        }
    }

    // Empty settings.json prevents auto-loading user-level pi npm packages/extensions.
    std::fs::write(staged.join("settings.json"), "{}\n").map_err(WorkerError::Io)?;

    let mcp_path = staged.join("mcp.json");
    let mcp_written = if let Some(ep) = browseros_endpoint {
        std::fs::write(&mcp_path, ep.to_pi_mcp_json(true)).map_err(WorkerError::Io)?;
        true
    } else {
        let _ = std::fs::remove_file(&mcp_path);
        false
    };
    Ok((staged, mcp_written))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_explicitly_requested_project_skills_and_stages_clean_homes() {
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
            "---\nname: lean4-spec\ndescription: Verify Lean 4 proofs cleanly\n---\n# Lean 4 Spec\nNever leave `sorry`.",
        )
        .unwrap();
        std::fs::write(
            ws.join(".anvil/skills/unrequested-noise/SKILL.md"),
            "# Noise\nShould never be loaded.",
        )
        .unwrap();
        std::fs::write(ws.join("AGENTS.md"), "# Repo Root Law\nUse cargo test.").unwrap();

        let skills = resolve_skill_sources(Some(&ws), &["lean4-spec".into()]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "lean4-spec");
        assert!(skills[0].content_md.contains("Never leave `sorry`"));

        let discovered = discover_available_skills(Some(&ws));
        let lean_entry = discovered
            .iter()
            .find(|s| s.name == "lean4-spec")
            .expect("should discover project skill");
        assert_eq!(lean_entry.source, "project:.anvil/skills");
        assert!(lean_entry.description.contains("Verify Lean 4 proofs"));

        let root_doc = read_project_root_instructions(&ws).expect("should read root AGENTS.md");
        assert!(root_doc.contains("Repo Root `AGENTS.md`"));
        assert!(root_doc.contains("Use cargo test."));

        // Both Strict and ProjectOnly keep Codex CLI 100% isolated (Anvil handles repo docs in ProjectOnly).
        for policy in [ContextPolicy::Strict, ContextPolicy::ProjectOnly] {
            let scope = BuilderLaunchScope {
                access: LeaseAccess::ReadOnly,
                context_policy: policy,
                skills: vec!["lean4-spec".into()],
                allowed_tools: Vec::new(),
                disallowed_tools: Vec::new(),
                owned_paths: Vec::new(),
                extra_env: BTreeMap::new(),
            };
            let staged =
                stage_codex_isolated_home(&managed, &ProjectId::new("demo"), &scope, &ws).unwrap();
            let cfg = std::fs::read_to_string(staged.join("config.toml")).unwrap();
            assert!(cfg.contains("project_doc_max_bytes = 0"));
            assert!(cfg.contains("plugins = false"));
            assert!(cfg.contains("apps = false"));
            assert!(cfg.contains("skip_host_skill_discovery = true"));
            assert!(staged.join("skills/lean4-spec/SKILL.md").is_file());
            assert!(!staged.join("skills/unrequested-noise").exists());
        }

        let pi_dir = stage_pi_isolated_agent_dir(&managed, "demo").unwrap();
        assert_eq!(
            std::fs::read_to_string(pi_dir.join("settings.json")).unwrap(),
            "{}\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
