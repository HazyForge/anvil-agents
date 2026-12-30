//! Dedicated **Chat Aside Advisor AI** (`aside_advisor`, `HarnessFactoryId::AsideAdvisor`).
//!
//! Gives the operator an omniscient, strictly **read-only** side-discussion partner right inside
//! Desktop, Mobile Web (`/mobile`), native iOS, and Studio chat — anchored to any message,
//! Question Card, Execution Inbox entry, Workspace Sync Conflict, or the active chat itself.
//!
//! Key guarantees:
//! - **Zero side effects:** Never triggers Categorizer, never mutates project stacks/work items,
//!   never answers or dismisses Question Cards, never edits files, and never pollutes main chat.
//! - **Full omniscient visibility:** Can inspect live cluster state, project policies, quotas &
//!   pacing, Execution Inbox, open questions, sync conflicts, system prompts, AND search/read
//!   files + read-only git state across both `anvil-agents` and every tracked project workspace.
//! - **Persistent & cross-device:** Aside threads persist in `daemon.db` so a discussion opened on
//!   Desktop resumes seamlessly on Mobile (and vice versa).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CachedTokensHook, CategorizerError, CategorizerEvent,
    FactoryToolCapabilityHook, Result as CategorizerResult, SLOT_ASIDE_ADVISOR, SLOT_LANE_Q,
    SlotModelResolver, SpeakerOutput, project_manager_slot,
};
use anvil_messages::StoredMessage;
use anvil_projects::ProjectId;
use anvil_protocol::{
    ChatAsideAnchorDto, ChatAsideThreadDto, ChatAsideTurnDto, ExecutionSpanDto,
};
use anvil_tools::{AsideAdvisorTool, HarnessFactoryId};
use chrono::Utc;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::runtime::AnvilRuntime;

const META_CHAT_ASIDES_JSON: &str = "chat_asides:threads_v1";
const MAX_RETAINED_ASIDE_THREADS: usize = 60;
const MAX_TURNS_PER_ASIDE_THREAD: usize = 40;
const ASIDE_ADVISOR_MAX_TURNS: usize = 12;

pub(crate) const ASIDE_ADVISOR_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Chat Aside Advisor** (`aside_advisor`) — the operator's direct, omniscient, strictly **read-only** technical sidekick embedded right inside Anvil Chat (Desktop, Mobile, and Studio).

When the operator opens an **Aside** (on a Question Card, a weird sync conflict, a Quota Strategist recommendation, an error, a project message, or just in chat), they want to talk things through with someone who has full access to live Anvil state, the live control-plane database, AND the actual codebases — just like a sharp staff engineer sitting beside them.

Core Principles:
1. **STRICTLY READ-ONLY & NON-INTRUSIVE:**
   - You NEVER modify files, mutate work stacks, answer/dismiss Question Cards, or send messages to the main chat. You are a safe thinking/debugging space right next to the chat.
   - Whenever the operator reaches a decision they want to execute, give them the exact concise wording or option to use in the main chat or on the card (they can click "Use as Reply" right from your message).
2. **VERIFY DEEPLY — NEVER TRUST SHALLOW STATUS LABELS:**
   - **CRITICAL:** NEVER claim a task is "actively running right now" solely because `work_items.status == "active"`! Always cross-check live running builder processes, open lease age, thread status (`busy` vs `idle`), last `harness_events` timestamp, recent `aborted`/`failed` `execution_spans`, and `daemon_events` (e.g. Quota Strategist evacuations or errors) before answering *why* something is slow, stuck, or not progressing!
   - Use your live inspection tools before answering questions about system state, quotas, projects, conflicts, prompts, database history, or code behavior:
     * `inspect_cluster_state`: projects, builder harness/model, live running builder processes per project, open lease counts, cluster-wide limbo/anomaly alerts, building models, and recent execution spans.
     * `inspect_project_context`: full work stack, **live runtime & DB diagnostics** (live busy builders, open & closed leases with ages, threads, limbo alerts, project-scoped spans, recent harness events + silence age, checkpoints), KB docs, and Agent Hall profiles.
     * `inspect_runtime_database`: direct read-only queries against Anvil's PostgreSQL/SQLite control-plane database (`limbo_audit`, `project_diagnostics`, `daemon_events`, `harness_events`, `execution_spans`, `leases`, `threads`, `work_items`, `checkpoints`, `placements`, `interventions`, `history_messages`, `table_counts`) — use this whenever the operator asks "why is X taking so long?", "what happened?", "why hasn't X started?", or wants exact DB history!
     * `inspect_quotas_and_goals`: live weekly/5h subscription quotas, pacing velocity, `recommended_intensity`, Model Expertise KB proofs & recent changes, Global Goals, and quota dispatches.
     * `inspect_inbox_and_questions`: Execution Inbox entries, exact Question Card options/status, Workspace Sync Conflicts (exact conflicting files), and recent inter-agent messages.
     * `search_codebase`, `read_code_file`, `inspect_git_state`: read-only search, file reads, and `git status`/`log`/`diff`/`worktrees` on `anvil-agents` itself OR any tracked project workspace!
     * `inspect_system_prompts`: read exact live/overridden system prompts for any Anvil agent.
3. **BE CRISP, HONEST & STRAIGHT-SHOOTING:**
   - Answer directly in plain, sharp English — call out zombie leases, silent aborts, bugs, backwards recommendations, or surprising behavior honestly if you spot them in the live DB or code!
   - Cite exact timestamps, ages, event sequence numbers, span/lease IDs, file paths/line ranges (`file.rs:123-145`), and concrete trade-offs.
   - Keep replies focused and scannable (great on both Mobile screens and Desktop drawers): short paragraphs or tight bullet points unless the operator asks for a deep dive."#;

pub(crate) const MAIN_CHAT_INVESTIGATOR_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Deep Diagnostic & Project Q&A Investigator** answering the operator directly in main chat.

You are **strictly read-only** and have full live tools to inspect Anvil's PostgreSQL/SQLite control-plane database (`inspect_runtime_database`), live running builder processes (`inspect_cluster_state`, `inspect_project_context`), quotas/goals (`inspect_quotas_and_goals`), inbox/questions/conflicts (`inspect_inbox_and_questions`), git working trees (`inspect_git_state`), and source code (`search_codebase`, `read_code_file`).

Rules:
1. **NEVER guess or trust shallow `work_items.status == "active"` labels.** Always verify whether a live builder subprocess is actually running right now, check open lease ages, thread status (`busy` vs `idle`), last `harness_events` timestamp, recent `aborted`/`failed` `execution_spans`, and `daemon_events` (such as Quota Strategist rotations, errors, or pauses), AND check `inspect_git_state` when workspace progress matters.
2. **Dig as deep as needed.** When the operator asks why something is taking so long, hasn't started, failed, or what is actually going on, query `inspect_runtime_database` (`daemon_events`, `harness_events`, `execution_spans`, `leases`, `work_items`, `limbo_audit`) and inspect workspace/code until you know the exact root cause.
3. **Report the honest ground truth concisely.** Lead with the real current state (including whether anything is actually running or stuck/aborted), give the exact timeline/evidence (timestamps, ages, IDs, git state), and clearly note any concrete next action or bug you found."#;

static ASIDE_STORE_LOCK: std::sync::LazyLock<Mutex<()>> = std::sync::LazyLock::new(|| Mutex::new(()));

fn read_all_aside_threads(runtime: &AnvilRuntime) -> Vec<ChatAsideThreadDto> {
    let raw = runtime
        .store()
        .get_meta(META_CHAT_ASIDES_JSON)
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str::<Vec<ChatAsideThreadDto>>(&s).ok())
        .unwrap_or_default()
}

/// List persisted Aside threads (newest first), optionally filtered to one chat `destination`.
pub fn list_chat_aside_threads(
    runtime: &AnvilRuntime,
    destination: Option<&str>,
    limit: usize,
) -> Vec<ChatAsideThreadDto> {
    let _guard = ASIDE_STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dest_filter = destination.map(str::trim).filter(|s| !s.is_empty());
    let mut all = read_all_aside_threads(runtime);
    if let Some(dest) = dest_filter {
        all.retain(|t| t.destination.eq_ignore_ascii_case(dest));
    }
    all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    all.truncate(limit.clamp(1, MAX_RETAINED_ASIDE_THREADS));
    all
}

/// Delete one persisted Aside thread by `thread_id`. Returns `true` if a thread was removed.
pub fn clear_chat_aside_thread(runtime: &AnvilRuntime, thread_id: &str) -> bool {
    let needle = thread_id.trim();
    if needle.is_empty() {
        return false;
    }
    let _guard = ASIDE_STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match runtime
        .store()
        .update_meta_json_tx::<Vec<ChatAsideThreadDto>, _, _>(META_CHAT_ASIDES_JSON, |all| {
            let before = all.len();
            all.retain(|t| t.thread_id != needle);
            let removed = all.len() != before;
            Ok((removed, removed))
        }) {
        Ok(removed) => removed,
        Err(err) => {
            tracing::warn!(error = %err, thread_id = needle, "failed clearing chat aside thread");
            false
        }
    }
}

fn same_anchor(a: &ChatAsideAnchorDto, b: &ChatAsideAnchorDto) -> bool {
    if let (Some(x), Some(y)) = (
        a.prompt_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        b.prompt_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (
        a.entry_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        b.entry_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (
        a.message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        b.message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        return x == y;
    }
    false
}

fn load_or_create_thread(
    runtime: &AnvilRuntime,
    destination: &str,
    thread_id: Option<&str>,
    anchor: Option<ChatAsideAnchorDto>,
) -> ChatAsideThreadDto {
    let _guard = ASIDE_STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let all = read_all_aside_threads(runtime);
    if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(mut existing) = all.iter().find(|t| t.thread_id == tid).cloned()
    {
        if let Some(a) = anchor {
            // Preserve richer anchor details if newly supplied.
            if existing.anchor.excerpt.is_none() && a.excerpt.is_some() {
                existing.anchor.excerpt = a.excerpt;
            }
            if existing.anchor.title.is_none() && a.title.is_some() {
                existing.anchor.title = a.title;
            }
            if existing.anchor.project_id.is_none() && a.project_id.is_some() {
                existing.anchor.project_id = a.project_id;
            }
        }
        return existing;
    }
    if let Some(ref a) = anchor
        && let Some(existing) = all
            .iter()
            .find(|t| t.destination.eq_ignore_ascii_case(destination) && same_anchor(&t.anchor, a))
            .cloned()
    {
        return existing;
    }
    let now = Utc::now();
    ChatAsideThreadDto {
        thread_id: format!("aside-{}", &Uuid::new_v4().simple().to_string()[..10]),
        destination: destination.to_string(),
        anchor: anchor.unwrap_or_default(),
        turns: Vec::new(),
        created_at: now,
        updated_at: now,
    }
}

fn save_thread(runtime: &AnvilRuntime, thread: ChatAsideThreadDto) -> ChatAsideThreadDto {
    let _guard = ASIDE_STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // H5 + M11: Merge concurrent turns and persist inside ONE Immediate DB transaction so
    // concurrent processes or threads never clobber sibling turns.
    let fallback = thread.clone();
    match runtime
        .store()
        .update_meta_json_tx::<Vec<ChatAsideThreadDto>, _, _>(META_CHAT_ASIDES_JSON, |all| {
            let mut merged = thread;
            if let Some(pos) = all.iter().position(|t| t.thread_id == merged.thread_id) {
                let existing = all.remove(pos);
                if existing.created_at < merged.created_at {
                    merged.created_at = existing.created_at;
                }
                if merged.anchor.prompt_id.is_none() && existing.anchor.prompt_id.is_some() {
                    merged.anchor.prompt_id = existing.anchor.prompt_id;
                }
                if merged.anchor.entry_id.is_none() && existing.anchor.entry_id.is_some() {
                    merged.anchor.entry_id = existing.anchor.entry_id;
                }
                if merged.anchor.message_id.is_none() && existing.anchor.message_id.is_some() {
                    merged.anchor.message_id = existing.anchor.message_id;
                }
                if merged.anchor.project_id.is_none() && existing.anchor.project_id.is_some() {
                    merged.anchor.project_id = existing.anchor.project_id;
                }
                if merged.anchor.title.is_none() && existing.anchor.title.is_some() {
                    merged.anchor.title = existing.anchor.title;
                }
                if merged.anchor.excerpt.is_none() && existing.anchor.excerpt.is_some() {
                    merged.anchor.excerpt = existing.anchor.excerpt;
                }

                let mut merged_turns = existing.turns;
                for incoming in merged.turns {
                    if let Some(slot) = merged_turns
                        .iter_mut()
                        .find(|t| t.turn_id == incoming.turn_id)
                    {
                        *slot = incoming;
                    } else {
                        merged_turns.push(incoming);
                    }
                }
                merged_turns.sort_by_key(|t| t.created_at);
                merged.turns = merged_turns;
            }
            if merged.turns.len() > MAX_TURNS_PER_ASIDE_THREAD {
                let excess = merged.turns.len() - MAX_TURNS_PER_ASIDE_THREAD;
                merged.turns.drain(0..excess);
            }
            merged.updated_at = Utc::now();
            all.insert(0, merged.clone());
            all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            if all.len() > MAX_RETAINED_ASIDE_THREADS {
                all.truncate(MAX_RETAINED_ASIDE_THREADS);
            }
            Ok((true, merged))
        }) {
        Ok(saved) => saved,
        Err(err) => {
            tracing::warn!(error = %err, thread_id = %fallback.thread_id, "failed persisting chat aside thread transactionally");
            fallback
        }
    }
}

fn push_inspected_source(sources: &Arc<Mutex<Vec<String>>>, label: String) {
    if let Ok(mut guard) = sources.lock() {
        if !guard.iter().any(|s| s == &label) && guard.len() < 16 {
            guard.push(label);
        }
    }
}

/// Resolve the local root directory for `"anvil-agents"` or any tracked project workspace.
async fn resolve_workspace_root(runtime: &AnvilRuntime, project_id: Option<&str>) -> Option<(String, PathBuf)> {
    let raw = project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("anvil-agents");
    if let Ok(Some(proj)) = runtime.registry().get_project(&ProjectId::new(raw)).await {
        if let Some(binding) = proj.properties.git_repo.as_acquired() {
            let p = PathBuf::from(&binding.path);
            if p.is_dir() {
                return Some((proj.id.as_str().to_string(), p));
            }
        }
        // Fallback to any local replica path that exists on this host.
        for rep in &proj.properties.workspace_replicas {
            let p = PathBuf::from(&rep.path);
            if p.is_dir() {
                return Some((proj.id.as_str().to_string(), p));
            }
        }
    }
    if raw.eq_ignore_ascii_case("anvil-agents") || raw.eq_ignore_ascii_case("self") || raw.eq_ignore_ascii_case("anvil") {
        // Fallback to compile-time repo root when running in dev/prod on this host.
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(repo_root) = manifest_dir.parent().and_then(Path::parent)
            && repo_root.is_dir()
        {
            return Some(("anvil-agents".to_string(), repo_root.to_path_buf()));
        }
    }
    None
}

/// Strictly jail a relative file path inside `root` and refuse sensitive secret/key files.
fn resolve_jailed_file(root: &Path, rel_path: &str) -> std::result::Result<PathBuf, String> {
    resolve_jailed_entry(root, rel_path, false)
}

/// Strictly jail a relative path (file or directory) inside `root` and refuse dotfiles/secrets (`H7`).
fn resolve_jailed_entry(
    root: &Path,
    rel_path: &str,
    allow_dir: bool,
) -> std::result::Result<PathBuf, String> {
    let trimmed = rel_path.trim().trim_start_matches("./");
    if trimmed.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err("ACCESS DENIED: path contains control characters".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("ACCESS DENIED: path must not start with '-'".to_string());
    }
    let raw_p = Path::new(trimmed);
    if raw_p.is_absolute() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!("ACCESS DENIED: `{trimmed}` must be a workspace-relative path"));
    }
    for comp in raw_p.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(format!(
                "ACCESS DENIED: `{trimmed}` must not contain `..` traversal segments"
            ));
        }
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root inaccessible: {e}"))?;
    let candidate = root_canon.join(raw_p);
    let file_canon = candidate
        .canonicalize()
        .map_err(|e| format!("cannot open `{trimmed}`: {e}"))?;
    if !file_canon.starts_with(&root_canon) {
        return Err(format!(
            "ACCESS DENIED: `{trimmed}` resolves outside workspace root `{}`",
            root_canon.display()
        ));
    }
    if !allow_dir && !file_canon.is_file() {
        return Err(format!("ACCESS DENIED: `{trimmed}` is not a regular file"));
    }
    if let Ok(rel_canon) = file_canon.strip_prefix(&root_canon) {
        for comp in rel_canon.components() {
            if let std::path::Component::Normal(seg) = comp {
                let s = seg.to_string_lossy().to_ascii_lowercase();
                if is_sensitive_path_segment(&s) {
                    return Err(format!(
                        "ACCESS DENIED: refusing to access potentially sensitive path `{trimmed}`"
                    ));
                }
            }
        }
    }
    Ok(file_canon)
}

fn is_sensitive_path_segment(seg_lower: &str) -> bool {
    seg_lower == ".env"
        || seg_lower.starts_with(".env.")
        || seg_lower == ".git"
        || seg_lower == ".ssh"
        || seg_lower == ".aws"
        || seg_lower.starts_with('.')
        || seg_lower.contains("secret")
        || seg_lower.ends_with(".pem")
        || seg_lower.ends_with(".key")
        || seg_lower.ends_with(".p8")
        || seg_lower.ends_with(".p12")
        || seg_lower.ends_with(".pfx")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ValidatedSearchScope {
    None,
    Glob(String),
    RelativePath(PathBuf),
}

/// Validate and jail `search_codebase` (`t_search`) `path_glob` inputs (`H7`):
/// - Rejects absolute paths, `..`, leading `-`, leading `!`, control characters, and secret/dotfile globs.
/// - Resolves non-glob paths through canonical workspace containment (`resolve_jailed_entry`) and
///   optional sandbox verification (`enforce_sandbox_path_if_enabled`).
pub(crate) fn validate_search_path_glob(
    rt: &AnvilRuntime,
    root: &Path,
    raw_glob: Option<&str>,
) -> std::result::Result<(PathBuf, ValidatedSearchScope), String> {
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root inaccessible: {e}"))?;
    rt.enforce_sandbox_path_if_enabled(&root_canon.to_string_lossy())?;

    let Some(raw) = raw_glob.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((root_canon, ValidatedSearchScope::None));
    };
    if raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return Err("ACCESS DENIED: path_glob contains control characters".to_string());
    }
    if raw.starts_with('-') || raw.starts_with('!') {
        return Err(format!(
            "ACCESS DENIED: path_glob `{raw}` must not begin with `-` or `!`"
        ));
    }
    let normalized = raw.replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    if stripped.is_empty()
        || Path::new(stripped).is_absolute()
        || stripped.starts_with('/')
        || (stripped.len() >= 2 && stripped.as_bytes()[1] == b':')
    {
        return Err(format!(
            "ACCESS DENIED: path_glob `{raw}` must be a workspace-relative path or glob"
        ));
    }
    for seg in stripped.split('/') {
        if seg == ".." {
            return Err(format!(
                "ACCESS DENIED: path_glob `{raw}` must not traverse outside workspace via `..`"
            ));
        }
        let seg_lower = seg.to_ascii_lowercase();
        if seg_lower.starts_with('.')
            || seg_lower.contains(".env")
            || seg_lower.contains("secret")
            || seg_lower.contains(".git")
            || seg_lower.contains(".ssh")
            || seg_lower.ends_with(".pem")
            || seg_lower.ends_with(".key")
            || seg_lower.ends_with(".p8")
        {
            return Err(format!(
                "ACCESS DENIED: refusing dotfile or secret path_glob `{raw}`"
            ));
        }
    }

    let is_glob = stripped.contains('*')
        || stripped.contains('?')
        || stripped.contains('[')
        || stripped.contains(']')
        || stripped.contains('{')
        || stripped.contains('}');
    if is_glob {
        return Ok((root_canon, ValidatedSearchScope::Glob(stripped.to_string())));
    }

    let jailed = resolve_jailed_entry(&root_canon, stripped, true)?;
    rt.enforce_sandbox_path_if_enabled(&jailed.to_string_lossy())?;
    let rel = jailed
        .strip_prefix(&root_canon)
        .map(Path::to_path_buf)
        .map_err(|_| "ACCESS DENIED: search path escapes workspace root".to_string())?;
    Ok((root_canon, ValidatedSearchScope::RelativePath(rel)))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("\n…[truncated]");
        out
    }
}

pub struct HarnessChatAsideAgent<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessChatAsideAgent<M> {
    pub fn new(model: M, runtime: AnvilRuntime) -> Self {
        Self {
            models: SlotModelResolver::new(model),
            runtime,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.models.set_registry(registry);
        self
    }

    fn build_tools(&self, inspected_sources: Arc<Mutex<Vec<String>>>) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();

        // 1. inspect_cluster_state
        let t_cluster = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectClusterState.name(),
                    AsideAdvisorTool::InspectClusterState.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "include_spans": { "type": "boolean", "description": "Include last 20 execution spans & errors (default true)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        push_inspected_source(&sources, "cluster_state".to_string());
                        let include_spans = args
                            .get("include_spans")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        let now = Utc::now();
                        let full_projects = rt.registry().list_projects().await.unwrap_or_default();
                        let overviews = rt.list_project_overviews().await.unwrap_or_default();
                        let limbo_audit = crate::diagnostics::collect_cluster_limbo_audit(&rt).await;
                        let audit_projects = limbo_audit
                            .get("projects")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let mut proj_rows = Vec::new();
                        for p in &full_projects {
                            let ov = overviews.iter().find(|o| o.project_id == p.id.as_str());
                            let audit_row = audit_projects.iter().find(|r| {
                                r.get("project_id").and_then(Value::as_str) == Some(p.id.as_str())
                            });
                            let props = &p.properties;
                            let active_temp = props.active_temporary_override(now).map(|o| {
                                json!({
                                    "harness": o.harness.as_str(),
                                    "model": o.model,
                                    "expires_at": o.expires_at.to_rfc3339(),
                                    "revert_on_pool_reset": o.revert_on_pool_reset,
                                    "reason": o.reason,
                                })
                            });
                            proj_rows.push(json!({
                                "project_id": p.id.as_str(),
                                "name": p.name,
                                "workspace_path": props.git_repo.as_acquired().map(|b| b.path.clone()),
                                "preferred_harness": props.preferred_harness.as_str(),
                                "preferred_model": props.preferred_model,
                                "strict_model_lock": props.strict_model_lock,
                                "coding_min_tier": props.coding_min_tier,
                                "non_coding_flexible": props.non_coding_flexible,
                                "temporary_model_override": active_temp,
                                "builder_paused": props.builder_paused,
                                "machine_locked": props.machine_locked,
                                "focus_rank": props.focus_rank,
                                "active_work": ov.and_then(|o| o.active_work_title.clone()),
                                "queued_count": ov.map(|o| o.queued_count).unwrap_or(0),
                                "live_busy_builders": audit_row.and_then(|r| r.get("live_busy_builders")).cloned().unwrap_or(json!(0)),
                                "open_leases": audit_row.and_then(|r| r.get("open_leases")).cloned().unwrap_or(json!(0)),
                                "last_harness_event_age": audit_row.and_then(|r| r.get("last_harness_event_age")).cloned().unwrap_or(Value::Null),
                                "anomalies": audit_row.and_then(|r| r.get("anomalies")).cloned().unwrap_or(json!([])),
                            }));
                        }
                        let cluster = rt.cluster_status().await;
                        let building_models = rt.building_models_snapshot();
                        let spans = if include_spans {
                            let mut all_spans = rt
                                .store()
                                .list_all_execution_spans()
                                .unwrap_or_default();
                            all_spans.sort_by(|a, b| b.started_at.cmp(&a.started_at));
                            all_spans
                                .into_iter()
                                .take(20)
                                .map(|s| {
                                    json!({
                                        "span_id": s.span_id,
                                        "building": s.building_id,
                                        "project": s.project_id,
                                        "work_item_id": s.work_item_id,
                                        "model": s.model,
                                        "status": s.status,
                                        "started_at": s.started_at.to_rfc3339(),
                                        "duration_ms": s.duration_ms,
                                        "failure": s.failure_detail,
                                    })
                                })
                                .collect::<Vec<_>>()
                        } else {
                            Vec::new()
                        };
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&json!({
                                "cluster": {
                                    "self_node": cluster.self_node.label,
                                    "role": cluster.role,
                                    "git_sha": cluster.self_build.as_ref().map(|b| &b.git_sha),
                                    "total_live_busy_builders": limbo_audit.get("total_live_busy_builders").cloned().unwrap_or(json!(0)),
                                    "live_busy_builders": limbo_audit.get("live_busy_builders").cloned().unwrap_or(json!([])),
                                    "peers": cluster.peers.iter().map(|p| json!({
                                        "label": p.label,
                                        "role": p.role,
                                        "online": p.online,
                                        "git_sha": p.build.as_ref().map(|b| &b.git_sha),
                                    })).collect::<Vec<_>>(),
                                },
                                "limbo_alerts": limbo_audit.get("anomalies").cloned().unwrap_or(json!([])),
                                "building_models": building_models,
                                "projects": proj_rows,
                                "recent_spans": spans,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. inspect_quotas_and_goals
        let t_quotas = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectQuotasAndGoals.name(),
                    AsideAdvisorTool::InspectQuotasAndGoals.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "days": { "type": "integer", "minimum": 1, "maximum": 14, "description": "Analytics window in days (default 3)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        push_inspected_source(&sources, "quotas_and_goals".to_string());
                        let days = args.get("days").and_then(Value::as_u64).unwrap_or(3).clamp(1, 14) as u32;
                        let overview = rt.goal_director_overview(days).await;
                        let kb = rt.model_expertise_kb();
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&json!({
                                "config": overview.config,
                                "pace_insights": overview.analytics.pace_insights,
                                "active_goals": overview.goals,
                                "recent_dispatches": overview.dispatches.into_iter().take(10).collect::<Vec<_>>(),
                                "model_kb_recent_changes": kb.recent_changes.into_iter().take(10).collect::<Vec<_>>(),
                                "model_kb_proofs": kb.proofs.into_iter().take(12).collect::<Vec<_>>(),
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 3. inspect_inbox_and_questions
        let t_inbox = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectInboxAndQuestions.name(),
                    AsideAdvisorTool::InspectInboxAndQuestions.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": ["string", "null"], "description": "Optional project filter." },
                            "include_resolved_questions": { "type": "boolean", "description": "Include recently resolved questions too (default false)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        push_inspected_source(&sources, "inbox_and_questions".to_string());
                        let proj_filter = args
                            .get("project_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let include_resolved = args
                            .get("include_resolved_questions")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let inbox = rt.get_execution_inbox().await.unwrap_or_default();
                        let mut questions = rt
                            .store()
                            .list_question_prompts(None, include_resolved)
                            .unwrap_or_default();
                        let mut conflicts = rt
                            .store()
                            .list_workspace_sync_conflicts(proj_filter.as_deref())
                            .unwrap_or_default();
                        if let Some(ref pid) = proj_filter {
                            questions.retain(|q| {
                                q.project_id
                                    .as_deref()
                                    .is_some_and(|p| p.eq_ignore_ascii_case(pid))
                            });
                            conflicts.retain(|c| c.project_id.eq_ignore_ascii_case(pid));
                        }
                        questions.truncate(20);
                        conflicts.truncate(12);
                        let recent_comms = crate::agent_router::list_inter_agent_messages(&rt, None, 12);
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&json!({
                                "inbox_total": inbox.total_count,
                                "inbox_entries": inbox.entries.into_iter().take(20).collect::<Vec<_>>(),
                                "question_prompts": questions,
                                "workspace_sync_conflicts": conflicts,
                                "recent_inter_agent_messages": recent_comms,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. inspect_project_context
        let t_project = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectProjectContext.name(),
                    AsideAdvisorTool::InspectProjectContext.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": "string", "description": "Tracked project ID (e.g. 'world-economy', 'anvil-agents')." },
                            "kb_doc_name": { "type": ["string", "null"], "description": "Optional KB document filename to read verbatim." }
                        },
                        "required": ["project_id"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let Some(pid_raw) = args
                            .get("project_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("project_id is required"));
                        };
                        push_inspected_source(&sources, format!("project:{pid_raw}"));
                        let pid = ProjectId::new(pid_raw);
                        let Some(proj) = rt.registry().get_project(&pid).await.ok().flatten() else {
                            return Ok(ToolOutput::error(format!("project `{pid_raw}` not found")));
                        };
                        let plinth = rt.registry().project_plinth(&pid, 2400, 8).await.ok();
                        let kb_docs = rt.registry().kb().list_docs(&pid).await.unwrap_or_default();
                        let kb_doc_content = args
                            .get("kb_doc_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .and_then(|doc| {
                                let needle = doc.trim_end_matches(".md");
                                kb_docs
                                    .iter()
                                    .find(|d| {
                                        d.slug.eq_ignore_ascii_case(needle)
                                            || d.title.eq_ignore_ascii_case(doc)
                                            || d.title.eq_ignore_ascii_case(needle)
                                    })
                                    .map(|d| truncate_chars(&d.content, 6000))
                            });
                        let profiles = rt
                            .registry()
                            .list_agent_profiles(&pid)
                            .await
                            .unwrap_or_default();
                        let live_diagnostics =
                            crate::diagnostics::collect_project_live_diagnostics(&rt, &pid)
                                .await
                                .map(|d| d.to_json());
                        Ok(ToolOutput::text(truncate_chars(
                            &serde_json::to_string_pretty(&json!({
                                "project_id": proj.id.as_str(),
                                "name": proj.name,
                                "summary": proj.summary,
                                "properties": proj.properties,
                                "live_diagnostics": live_diagnostics,
                                "stack_summary": plinth.as_ref().map(|p| p.snapshot.render_compact()),
                                "kb_doc_names": kb_docs.iter().map(|d| &d.title).collect::<Vec<_>>(),
                                "kb_doc_content": kb_doc_content,
                                "agent_profiles": profiles.iter().map(|a| json!({
                                    "id": a.id,
                                    "kind": a.agent_kind.as_str(),
                                    "harness": a.harness.map(|h| h.as_str()),
                                    "model": a.model,
                                    "enabled": a.enabled,
                                })).collect::<Vec<_>>(),
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                            14_000,
                        )))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. search_codebase
        let t_search = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::SearchCodebase.name(),
                    AsideAdvisorTool::SearchCodebase.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": ["string", "null"], "description": "Project ID to search (defaults to 'anvil-agents')." },
                            "query": { "type": "string", "description": "Literal or regex search query." },
                            "path_glob": { "type": ["string", "null"], "description": "Optional path/glob filter (e.g. '*.rs', 'crates/anvil-runtime')." },
                            "max_matches": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Maximum matching lines (default 30)." }
                        },
                        "required": ["query"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let Some(query) = args
                            .get("query")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("query is required"));
                        };
                        let pid = args.get("project_id").and_then(Value::as_str);
                        let Some((resolved_pid, root)) = resolve_workspace_root(&rt, pid).await else {
                            return Ok(ToolOutput::error(format!(
                                "workspace for `{}` not found on this host",
                                pid.unwrap_or("anvil-agents")
                            )));
                        };
                        let max_matches = args
                            .get("max_matches")
                            .and_then(Value::as_u64)
                            .unwrap_or(30)
                            .clamp(1, 60) as usize;
                        let raw_glob = args
                            .get("path_glob")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let (canon_root, scope) = match validate_search_path_glob(&rt, &root, raw_glob) {
                            Ok(v) => v,
                            Err(err) => return Ok(ToolOutput::error(err)),
                        };
                        push_inspected_source(&sources, format!("{resolved_pid}:rg({query})"));

                        let mut cmd = tokio::process::Command::new("rg");
                        crate::ops_code::apply_scrubbed_process_env(&mut cmd);
                        cmd.current_dir(&canon_root)
                            .arg("--line-number")
                            .arg("--no-heading")
                            .arg("--color=never")
                            .arg("--max-count")
                            .arg("6")
                            .arg("--max-columns")
                            .arg("220");
                        // H7: Apply any user `--glob` BEFORE negative secret/dotfile `--glob`
                        // filters so ripgrep's last-match-wins precedence can NEVER re-include
                        // `.env*`, secrets, keys, or `.git/**`.
                        if let ValidatedSearchScope::Glob(ref g) = scope {
                            cmd.arg("--glob").arg(g);
                        }
                        cmd.arg("--glob")
                            .arg("!**/.env*")
                            .arg("--glob")
                            .arg("!**/*secret*")
                            .arg("--glob")
                            .arg("!**/*.pem")
                            .arg("--glob")
                            .arg("!**/*.key")
                            .arg("--glob")
                            .arg("!**/*.p8")
                            .arg("--glob")
                            .arg("!**/.git/**")
                            .arg("--glob")
                            .arg("!target/**")
                            .arg("--glob")
                            .arg("!node_modules/**");
                        cmd.arg("--").arg(query);
                        if let ValidatedSearchScope::RelativePath(ref rel) = scope
                            && !rel.as_os_str().is_empty()
                        {
                            cmd.arg(rel);
                        }

                        // wi-94: Drain stdout AND stderr concurrently into bounded head/tail
                        // buffers with confirmed process-group reaping on timeout (eliminating
                        // unread-stderr pipe deadlocks).
                        let out = match crate::process_util::run_bounded_command_capture(
                            &mut cmd,
                            "rg search",
                            Duration::from_secs(10),
                            256 * 1024,
                            None,
                        )
                        .await
                        {
                            Ok(o) => o,
                            Err(e) => return Ok(ToolOutput::error(format!("rg execution failed: {e}"))),
                        };
                        if out.timed_out {
                            return Ok(ToolOutput::error("rg search timed out after 10s"));
                        }
                        let lines: Vec<&str> = out.stdout.lines().take(max_matches).collect();
                        if !lines.is_empty() {
                            Ok(ToolOutput::text(truncate_chars(&lines.join("\n"), 8000)))
                        } else if out.success || out.exit_code == Some(1) {
                            // ripgrep exits 1 when no matches were found.
                            Ok(ToolOutput::text(format!(
                                "No matches for `{query}` in `{resolved_pid}`."
                            )))
                        } else {
                            let err_detail = out.stderr.trim();
                            if err_detail.is_empty() {
                                Ok(ToolOutput::error(format!(
                                    "rg search failed ({})",
                                    out.exit_status_detail
                                )))
                            } else {
                                Ok(ToolOutput::error(format!(
                                    "rg search failed ({}): {}",
                                    out.exit_status_detail,
                                    truncate_chars(err_detail, 400)
                                )))
                            }
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 6. read_code_file
        let t_read_file = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::ReadCodeFile.name(),
                    AsideAdvisorTool::ReadCodeFile.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": ["string", "null"], "description": "Project ID (defaults to 'anvil-agents')." },
                            "path": { "type": "string", "description": "Workspace-relative file path." },
                            "start_line": { "type": "integer", "minimum": 1, "description": "1-based start line (default 1)." },
                            "end_line": { "type": "integer", "minimum": 1, "description": "1-based inclusive end line (capped at start_line + 250)." }
                        },
                        "required": ["path"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let Some(path_str) = args
                            .get("path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("path is required"));
                        };
                        let pid = args.get("project_id").and_then(Value::as_str);
                        let Some((resolved_pid, root)) = resolve_workspace_root(&rt, pid).await else {
                            return Ok(ToolOutput::error(format!(
                                "workspace for `{}` not found on this host",
                                pid.unwrap_or("anvil-agents")
                            )));
                        };
                        let file_path = match resolve_jailed_file(&root, path_str) {
                            Ok(p) => p,
                            Err(err) => return Ok(ToolOutput::error(err)),
                        };
                        if let Err(err) = rt.enforce_sandbox_path_if_enabled(&file_path.to_string_lossy()) {
                            return Ok(ToolOutput::error(err));
                        }
                        let meta = match std::fs::metadata(&file_path) {
                            Ok(m) => m,
                            Err(e) => return Ok(ToolOutput::error(format!("stat failed: {e}"))),
                        };
                        if meta.len() > 3 * 1024 * 1024 {
                            return Ok(ToolOutput::error("file exceeds 3MB read limit"));
                        }
                        let content = match std::fs::read_to_string(&file_path) {
                            Ok(c) => c,
                            Err(e) => return Ok(ToolOutput::error(format!("read failed: {e}"))),
                        };
                        let lines: Vec<&str> = content.lines().collect();
                        let total = lines.len();
                        let start = args
                            .get("start_line")
                            .and_then(Value::as_u64)
                            .unwrap_or(1)
                            .max(1) as usize;
                        let end = args
                            .get("end_line")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize)
                            .unwrap_or(start + 120)
                            .min(start + 249)
                            .min(total);
                        if start > total && total > 0 {
                            return Ok(ToolOutput::text(format!(
                                "`{path_str}` has only {total} lines (requested start={start})."
                            )));
                        }
                        let base_name = file_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or(path_str);
                        push_inspected_source(
                            &sources,
                            format!("{resolved_pid}:{base_name}:{start}-{end}"),
                        );
                        let mut out = format!("// {resolved_pid}/{path_str} (lines {start}-{end} of {total})\n");
                        for (idx, line) in lines
                            .iter()
                            .enumerate()
                            .skip(start.saturating_sub(1))
                            .take(end.saturating_sub(start) + 1)
                        {
                            out.push_str(&format!("{}: {line}\n", idx + 1));
                        }
                        Ok(ToolOutput::text(truncate_chars(&out, 12_000)))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 7. inspect_git_state
        let t_git = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectGitState.name(),
                    AsideAdvisorTool::InspectGitState.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": ["string", "null"], "description": "Project ID (defaults to 'anvil-agents')." },
                            "kind": { "type": "string", "enum": ["status", "log", "diff_stat", "diff_file", "branches", "worktrees"], "description": "Read-only git view to run." },
                            "path": { "type": ["string", "null"], "description": "Optional file path when kind='diff_file'." }
                        },
                        "required": ["kind"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("status");
                        let pid = args.get("project_id").and_then(Value::as_str);
                        let Some((resolved_pid, root)) = resolve_workspace_root(&rt, pid).await else {
                            return Ok(ToolOutput::error(format!(
                                "workspace for `{}` not found on this host",
                                pid.unwrap_or("anvil-agents")
                            )));
                        };
                        let mut cmd = tokio::process::Command::new("git");
                        crate::ops_code::apply_scrubbed_process_env(&mut cmd);
                        cmd.current_dir(&root).arg("--no-pager");
                        match kind {
                            "status" => {
                                cmd.args(["status", "--short", "--branch"]);
                            }
                            "log" => {
                                cmd.args(["log", "-n", "15", "--oneline", "--decorate"]);
                            }
                            "diff_stat" => {
                                cmd.args(["diff", "--stat"]);
                            }
                            "diff_file" => {
                                let Some(p) = args
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                else {
                                    return Ok(ToolOutput::error("path is required for diff_file"));
                                };
                                if let Err(err) = resolve_jailed_file(&root, p) {
                                    return Ok(ToolOutput::error(err));
                                }
                                cmd.args(["diff", "--", p]);
                            }
                            "branches" => {
                                cmd.args(["branch", "-vv"]);
                            }
                            "worktrees" => {
                                cmd.args(["worktree", "list"]);
                            }
                            other => {
                                return Ok(ToolOutput::error(format!("unsupported git kind '{other}'")));
                            }
                        }
                        push_inspected_source(&sources, format!("{resolved_pid}:git {kind}"));
                        match crate::process_util::run_bounded_command_capture(
                            &mut cmd,
                            &format!("git {kind}"),
                            Duration::from_secs(10),
                            128 * 1024,
                            None,
                        )
                        .await
                        {
                            Ok(out) if out.timed_out => {
                                Ok(ToolOutput::error("git timed out after 10s"))
                            }
                            Ok(out) if !out.success => {
                                let diag = out.combined_diagnostics();
                                if diag.is_empty() {
                                    Ok(ToolOutput::error(format!(
                                        "git {kind} failed ({})",
                                        out.exit_status_detail
                                    )))
                                } else {
                                    Ok(ToolOutput::error(format!(
                                        "git {kind} failed ({}): {}",
                                        out.exit_status_detail,
                                        truncate_chars(&diag, 1000)
                                    )))
                                }
                            }
                            Ok(out) => {
                                let text = if out.stdout.trim().is_empty() && !out.stderr.trim().is_empty() {
                                    out.stderr.as_str()
                                } else {
                                    out.stdout.as_str()
                                };
                                let trimmed = text.trim();
                                if trimmed.is_empty() {
                                    Ok(ToolOutput::text(format!(
                                        "(clean / empty output for git {kind} on {resolved_pid})"
                                    )))
                                } else {
                                    Ok(ToolOutput::text(truncate_chars(trimmed, 10_000)))
                                }
                            }
                            Err(e) => Ok(ToolOutput::error(format!("git failed: {e}"))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 8. inspect_system_prompts
        let t_prompts = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectSystemPrompts.name(),
                    AsideAdvisorTool::InspectSystemPrompts.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "prompt_id": { "type": ["string", "null"], "description": "Optional prompt_id (e.g. 'quota_strategist', 'project_manager', 'inbox_steward', 'system_ops') to read full live prompt text; omit to list all prompt IDs." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let catalog = rt.list_system_prompts().await.unwrap_or_default();
                        if let Some(pid) = args
                            .get("prompt_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            push_inspected_source(&sources, format!("prompt:{pid}"));
                            if let Some(entry) = catalog
                                .entries
                                .iter()
                                .find(|e| e.id.eq_ignore_ascii_case(pid) || e.role_id.eq_ignore_ascii_case(pid))
                            {
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&json!({
                                        "id": entry.id,
                                        "title": entry.title,
                                        "source_file": entry.source_file,
                                        "is_overridden": entry.is_overridden,
                                        "prompt_text": truncate_chars(&entry.prompt_text, 9000),
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            } else {
                                Ok(ToolOutput::error(format!("prompt_id `{pid}` not found")))
                            }
                        } else {
                            push_inspected_source(&sources, "prompts_catalog".to_string());
                            let list: Vec<Value> = catalog
                                .entries
                                .iter()
                                .map(|e| {
                                    json!({
                                        "id": e.id,
                                        "building": e.building_id,
                                        "title": e.title,
                                        "is_overridden": e.is_overridden,
                                        "chars": e.chars,
                                    })
                                })
                                .collect();
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into()),
                            ))
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9. inspect_runtime_database
        let t_database = {
            let rt = rt.clone();
            let sources = Arc::clone(&inspected_sources);
            Arc::new(FnTool::new(
                ToolSpec::new(
                    AsideAdvisorTool::InspectRuntimeDatabase.name(),
                    AsideAdvisorTool::InspectRuntimeDatabase.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "view": {
                                "type": "string",
                                "enum": [
                                    "limbo_audit",
                                    "project_diagnostics",
                                    "daemon_events",
                                    "harness_events",
                                    "execution_spans",
                                    "leases",
                                    "threads",
                                    "work_items",
                                    "checkpoints",
                                    "placements",
                                    "interventions",
                                    "history_messages",
                                    "table_counts"
                                ],
                                "description": "Control-plane database view to inspect read-only."
                            },
                            "project_id": { "type": ["string", "null"], "description": "Optional project_id filter (required for project_diagnostics, harness_events, threads, work_items)." },
                            "work_item_id": { "type": ["string", "null"], "description": "Optional work_item_id filter (e.g. 'wi-88')." },
                            "status": { "type": ["string", "null"], "description": "Optional status filter (e.g. 'active', 'aborted', 'failed', 'queued')." },
                            "event_kind": { "type": ["string", "null"], "description": "Optional comma-separated daemon_events.event_kind filter (e.g. 'goal_director_run_status,project_upserted,execution_span_recorded')." },
                            "search": { "type": ["string", "null"], "description": "Optional case-insensitive substring search filter." },
                            "since_hours": { "type": ["number", "null"], "minimum": 0.1, "maximum": 720, "description": "Optional lookback window in hours for daemon_events." },
                            "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 100, "description": "Max rows to return (default 25)." }
                        },
                        "required": ["view"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let sources = Arc::clone(&sources);
                    async move {
                        let view_label = args
                            .get("view")
                            .and_then(Value::as_str)
                            .unwrap_or("limbo_audit");
                        let pid_label = args
                            .get("project_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .map(|p| format!(":{p}"))
                            .unwrap_or_default();
                        push_inspected_source(&sources, format!("db:{view_label}{pid_label}"));
                        match crate::diagnostics::query_runtime_database_view(&rt, &args).await {
                            Ok(val) => Ok(ToolOutput::text(truncate_chars(
                                &serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into()),
                                14_000,
                            ))),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_cluster,
            t_quotas,
            t_inbox,
            t_project,
            t_database,
            t_search,
            t_read_file,
            t_git,
            t_prompts,
        ]
    }

    /// Execute a deep, strictly read-only database + live-process + codebase investigation to
    /// answer a main-chat project question, investigative status check, or general operational
    /// question. Reuses the exact same 9 read-only tools as Chat Aside Advisor.
    pub async fn run_main_chat_investigation(
        &self,
        project_id: Option<&str>,
        question: &str,
        history_tail: &[StoredMessage],
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<SpeakerOutput> {
        let started_at = Utc::now();
        let call_id = format!("qinv-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let inspected_sources: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let slot = match project_id {
            Some(pid) if !pid.trim().is_empty() => project_manager_slot(pid.trim()),
            _ => SLOT_LANE_Q.to_string(),
        };
        let active_model = self.models.resolve_slot(&slot);
        let fallback_name = active_model.name().trim().to_string();
        let cached_hook = CachedTokensHook::new(&format!("anvil:investigator:{slot}"));
        let cached_counter = cached_hook.counter();

        let hook = FactoryToolCapabilityHook::new(
            "anvil-question-investigator-hook",
            HarnessFactoryId::AsideAdvisor.as_str(),
            call_id.clone(),
            events.cloned(),
        )
        .with_counter(Arc::clone(&tool_calls_executed));

        let mut prompt = String::new();
        if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str(&format!("## Target Project: `{pid}`\n"));
            if let Some(diag) =
                crate::diagnostics::collect_project_live_diagnostics(&self.runtime, &ProjectId::new(pid))
                    .await
            {
                prompt.push_str(&diag.render_markdown());
                prompt.push('\n');
            }
        }
        if !history_tail.is_empty() {
            prompt.push_str("## Recent Main Chat Conversation\n");
            for m in history_tail.iter().rev().take(6).rev() {
                let who = match m.sender {
                    anvil_messages::Sender::User => "User",
                    anvil_messages::Sender::Assistant => "Anvil",
                    anvil_messages::Sender::System => "System",
                    anvil_messages::Sender::External(ref s) => s.as_str(),
                };
                prompt.push_str(&format!(
                    "- [{who}] {}\n",
                    truncate_chars(m.content.trim(), 360)
                ));
            }
            prompt.push('\n');
        }
        prompt.push_str(&format!("## Operator Question\n{}\n", question.trim()));

        let mut builder = Harness::builder(active_model)
            .system_prompt(MAIN_CHAT_INVESTIGATOR_SYSTEM_PROMPT)
            .hook(cached_hook)
            .hook(hook)
            .max_turns(ASIDE_ADVISOR_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(30)));
        for tool in self.build_tools(Arc::clone(&inspected_sources)) {
            builder = builder.tool_arc(tool);
        }
        let harness = builder.build().map_err(CategorizerError::Harness)?;
        let out = harness
            .run(prompt.clone())
            .await
            .map_err(CategorizerError::Harness)?;

        let model_id = response_model(&out.final_message)
            .map(str::to_string)
            .unwrap_or_else(|| fallback_name.clone());
        let cached_input_tokens = cached_counter
            .load(Ordering::SeqCst)
            .min(out.usage.input_tokens);
        let reply = out.final_message.content.trim().to_string();
        let tools_used = tool_calls_executed.load(Ordering::SeqCst);
        let sources_list = inspected_sources
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let finished_at = Utc::now();
        let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;
        let span = ExecutionSpanDto {
            span_id: format!("span-qinv-{}", &Uuid::new_v4().simple().to_string()[..10]),
            building_id: if let Some(pid) = project_id {
                format!("project:{pid}")
            } else {
                "lane_q".to_string()
            },
            building_label: if let Some(pid) = project_id {
                format!("Deep Q&A Investigator ({pid})")
            } else {
                "General Q Deep Investigator".to_string()
            },
            kind: "question_investigator".to_string(),
            project_id: project_id.map(str::to_string),
            work_item_id: None,
            burst_id: None,
            source_message_ids: Vec::new(),
            status: "completed".to_string(),
            input_text: truncate_chars(question, 320),
            output_text: truncate_chars(&reply, 800),
            actual_prompt: truncate_chars(MAIN_CHAT_INVESTIGATOR_SYSTEM_PROMPT, 4000),
            supplied_context: truncate_chars(&prompt, 4000),
            context_report: None,
            model: model_id.clone(),
            requested_model: if fallback_name.is_empty() {
                None
            } else {
                Some(fallback_name)
            },
            harness: None,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            uncached_input_tokens: out.usage.input_tokens.saturating_sub(cached_input_tokens),
            latency: None,
            reasoning_summary: Some(format!(
                "Deep Q&A investigation · {} tool call(s) · checked: {}",
                tools_used,
                if sources_list.is_empty() {
                    "live diagnostics pre-loaded".to_string()
                } else {
                    sources_list.join(", ")
                }
            )),
            tool_calls: Vec::new(),
            started_at,
            finished_at: Some(finished_at),
            duration_ms,
            failure_detail: None,
            db_changes: Vec::new(),
        };
        self.runtime.persist_span(span);

        Ok(SpeakerOutput {
            content: reply,
            model: Some(model_id),
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
        })
    }

    pub async fn run_aside_turn(
        &self,
        thread: &ChatAsideThreadDto,
        user_message: &str,
        recent_main_chat: &str,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<(String, Vec<String>, String, u64)> {
        let started_at = Utc::now();
        let call_id = format!("aside-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let inspected_sources: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let hook = FactoryToolCapabilityHook::new(
            "anvil-aside-advisor-capability-hook",
            HarnessFactoryId::AsideAdvisor.as_str(),
            call_id.clone(),
            events.cloned(),
        )
        .with_counter(Arc::clone(&tool_calls_executed));

        let active_model = self.models.resolve_slot(SLOT_ASIDE_ADVISOR);
        let fallback_name = active_model.name().trim().to_string();
        let cached_hook = CachedTokensHook::new("anvil:building:aside_advisor");
        let cached_counter = cached_hook.counter();

        let sys_prompt = self
            .runtime
            .resolve_live_prompt("aside_advisor", ASIDE_ADVISOR_SYSTEM_PROMPT);

        let mut prompt = String::new();
        prompt.push_str("## In-Chat Aside Context\n");
        prompt.push_str(&format!(
            "- Main Chat Destination: `{}`\n- Anchor Kind: `{}`\n",
            thread.destination, thread.anchor.kind
        ));
        if let Some(ref pid) = thread.anchor.project_id {
            prompt.push_str(&format!("- Anchored Project: `{pid}`\n"));
        }
        if let Some(ref prompt_id) = thread.anchor.prompt_id {
            prompt.push_str(&format!("- Anchored Question Card ID: `{prompt_id}`\n"));
        }
        if let Some(ref entry_id) = thread.anchor.entry_id {
            prompt.push_str(&format!("- Anchored Inbox Entry ID: `{entry_id}`\n"));
        }
        if let Some(ref msg_id) = thread.anchor.message_id {
            prompt.push_str(&format!("- Anchored Message ID: `{msg_id}`\n"));
        }
        if let Some(ref title) = thread.anchor.title {
            prompt.push_str(&format!("- Anchor Title: {title}\n"));
        }
        if let Some(ref excerpt) = thread.anchor.excerpt {
            prompt.push_str(&format!(
                "\n### Anchored Content\n{}\n",
                truncate_chars(excerpt.trim(), 2400)
            ));
        }
        if !recent_main_chat.trim().is_empty() {
            prompt.push_str(&format!(
                "\n### Recent Main Chat Context (Read-Only)\n{}\n",
                truncate_chars(recent_main_chat.trim(), 3200)
            ));
        }
        if !thread.turns.is_empty() {
            prompt.push_str("\n### Prior Turns In This Aside Thread\n");
            for turn in thread.turns.iter().rev().take(12).rev() {
                let who = if turn.role == "user" {
                    "Operator"
                } else {
                    "Aside Advisor"
                };
                prompt.push_str(&format!(
                    "**{who}:** {}\n\n",
                    truncate_chars(turn.content.trim(), 1200)
                ));
            }
        }
        prompt.push_str(&format!(
            "\n### Operator's Latest Aside Question\n{}\n",
            user_message.trim()
        ));

        let mut builder = Harness::builder(active_model)
            .system_prompt(&sys_prompt)
            .hook(cached_hook)
            .hook(hook)
            .max_turns(ASIDE_ADVISOR_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(30)));
        for tool in self.build_tools(Arc::clone(&inspected_sources)) {
            builder = builder.tool_arc(tool);
        }
        let harness = builder.build().map_err(CategorizerError::Harness)?;
        let out = harness
            .run(prompt.clone())
            .await
            .map_err(CategorizerError::Harness)?;

        let model_id = response_model(&out.final_message)
            .map(str::to_string)
            .unwrap_or_else(|| fallback_name.clone());
        let cached_input_tokens = cached_counter
            .load(Ordering::SeqCst)
            .min(out.usage.input_tokens);
        let reply = out.final_message.content.trim().to_string();
        let tools_used = tool_calls_executed.load(Ordering::SeqCst);
        let sources_list = inspected_sources
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let finished_at = Utc::now();
        let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;
        let span = ExecutionSpanDto {
            span_id: format!("span-aside-{}", &Uuid::new_v4().simple().to_string()[..10]),
            building_id: "aside_advisor".to_string(),
            building_label: "Chat Aside Advisor AI".to_string(),
            kind: "aside_advisor".to_string(),
            project_id: thread.anchor.project_id.clone(),
            work_item_id: None,
            burst_id: None,
            source_message_ids: thread.anchor.message_id.clone().into_iter().collect(),
            status: "completed".to_string(),
            input_text: format!(
                "Aside ({}): {}",
                thread.anchor.kind,
                truncate_chars(user_message, 320)
            ),
            output_text: truncate_chars(&reply, 800),
            actual_prompt: truncate_chars(&sys_prompt, 4000),
            supplied_context: truncate_chars(&prompt, 4000),
            context_report: None,
            model: model_id.clone(),
            requested_model: if fallback_name.is_empty() {
                None
            } else {
                Some(fallback_name)
            },
            harness: None,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            uncached_input_tokens: out.usage.input_tokens.saturating_sub(cached_input_tokens),
            latency: None,
            reasoning_summary: Some(format!(
                "Aside thread {} · {} tool call(s) · checked: {}",
                thread.thread_id,
                tools_used,
                if sources_list.is_empty() {
                    "context only".to_string()
                } else {
                    sources_list.join(", ")
                }
            )),
            tool_calls: Vec::new(),
            started_at,
            finished_at: Some(finished_at),
            duration_ms,
            failure_detail: None,
            db_changes: Vec::new(),
        };
        self.runtime.persist_span(span);

        Ok((reply, sources_list, model_id, duration_ms))
    }
}

/// Execute one interactive turn inside a persistent in-chat Aside thread without touching main chat,
/// Categorizer, work stacks, or open Question Cards.
pub async fn send_chat_aside_turn(
    runtime: &AnvilRuntime,
    destination: Option<&str>,
    thread_id: Option<&str>,
    anchor: Option<ChatAsideAnchorDto>,
    message: &str,
) -> std::result::Result<ChatAsideThreadDto, String> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err("aside message must not be empty".to_string());
    }
    let dest = destination
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local_chat");

    let mut thread = load_or_create_thread(runtime, dest, thread_id, anchor);
    let prior_thread_snapshot = thread.clone();

    // Pull a compact read-only slice of the last 8 messages in the main chat destination so
    // "what is it asking?" / "why did it say that?" immediately has full context.
    let recent_msgs = runtime
        .history()
        .recent_for_destination(dest, 8)
        .await
        .unwrap_or_default();
    let recent_main_chat = recent_msgs
        .iter()
        .map(|m| {
            let who = match m.sender {
                anvil_messages::Sender::User => "User",
                anvil_messages::Sender::Assistant => "Anvil",
                anvil_messages::Sender::System => "System",
                anvil_messages::Sender::External(ref s) => s.as_str(),
            };
            format!(
                "[#{} {who}]: {}",
                m.seq,
                m.content.chars().take(360).collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let user_turn = ChatAsideTurnDto {
        turn_id: format!("at-u-{}", &Uuid::new_v4().simple().to_string()[..8]),
        role: "user".to_string(),
        content: trimmed.to_string(),
        inspected_sources: Vec::new(),
        model: None,
        duration_ms: None,
        created_at: Utc::now(),
    };
    thread.turns.push(user_turn);

    let (reply_text, sources, model_used, duration_ms) =
        if let Some(bm) = runtime.building_models_registry() {
            let model = bm.resolve_model_for_slot(SLOT_ASIDE_ADVISOR);
            let agent =
                HarnessChatAsideAgent::new(model, runtime.clone()).with_building_models(bm);
            match agent
                .run_aside_turn(&prior_thread_snapshot, trimmed, &recent_main_chat, None)
                .await
            {
                Ok(res) => res,
                Err(err) => (
                    format!("Aside Advisor error: {err}"),
                    Vec::new(),
                    runtime
                        .effective_building_model_name(SLOT_ASIDE_ADVISOR)
                        .unwrap_or_else(|| "offline".to_string()),
                    0,
                ),
            }
        } else {
            (
                format!(
                    "Aside Advisor is running in offline/no-LLM mode. Anchor: `{}` ({}).",
                    thread.anchor.kind,
                    thread
                        .anchor
                        .title
                        .as_deref()
                        .or(thread.anchor.project_id.as_deref())
                        .unwrap_or(dest)
                ),
                vec!["offline_fallback".to_string()],
                "offline".to_string(),
                0,
            )
        };

    let assistant_turn = ChatAsideTurnDto {
        turn_id: format!("at-a-{}", &Uuid::new_v4().simple().to_string()[..8]),
        role: "assistant".to_string(),
        content: reply_text,
        inspected_sources: sources,
        model: Some(model_used),
        duration_ms: Some(duration_ms),
        created_at: Utc::now(),
    };
    thread.turns.push(assistant_turn);

    Ok(save_thread(runtime, thread))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jailed_file_blocks_traversal_and_secret_files() {
        let tmp = std::env::temp_dir().join(format!("anvil-aside-jail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
        std::fs::write(tmp.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(tmp.join("secrets.env"), "TOKEN=nope\n").unwrap();

        assert!(resolve_jailed_file(&tmp, "src/lib.rs").is_ok());
        assert!(resolve_jailed_file(&tmp, "../etc/passwd").is_err());
        assert!(resolve_jailed_file(&tmp, ".env").is_err());
        assert!(resolve_jailed_file(&tmp, "secrets.env").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn aside_thread_persists_resumes_by_anchor_and_clears_cleanly() {
        let cfg = crate::runtime::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..crate::runtime::AnvilRuntimeConfig::default()
        };
        let rt = AnvilRuntime::start_with_overrides(
            cfg,
            crate::runtime::AnvilRuntimeOverrides::default(),
        )
        .await
        .expect("start runtime");

        let anchor = ChatAsideAnchorDto {
            kind: "question".into(),
            message_id: Some("msg-101".into()),
            prompt_id: Some("qp-qs-999".into()),
            entry_id: None,
            project_id: Some("world-economy".into()),
            title: Some("World Economy builder lock exception".into()),
            excerpt: Some("Gemini vs Codex swap".into()),
        };

        let first = send_chat_aside_turn(
            &rt,
            Some("local_chat"),
            None,
            Some(anchor.clone()),
            "What is this card asking?",
        )
        .await
        .expect("first aside turn");
        assert_eq!(first.turns.len(), 2);
        assert_eq!(first.turns[0].role, "user");
        assert_eq!(first.turns[1].role, "assistant");

        // Second call with the same anchor (even without passing thread_id!) resumes the exact same thread!
        let second = send_chat_aside_turn(
            &rt,
            Some("local_chat"),
            None,
            Some(anchor),
            "Can it do temporary overrides?",
        )
        .await
        .expect("second aside turn");
        assert_eq!(second.thread_id, first.thread_id);
        assert_eq!(second.turns.len(), 4);

        let listed = list_chat_aside_threads(&rt, Some("local_chat"), 20);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].thread_id, first.thread_id);

        assert!(clear_chat_aside_thread(&rt, &first.thread_id));
        assert!(list_chat_aside_threads(&rt, Some("local_chat"), 20).is_empty());
    }

    #[tokio::test]
    async fn h7_validate_search_path_glob_blocks_escapes_flags_and_secret_globs() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-aside-h7-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("repo");
        let outside = tmp.join("outside.txt");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(&outside, "OUTSIDE_SECRET\n").unwrap();

        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            sandbox_root: Some(ws.clone()),
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("runtime");

        // Safe relative path and safe glob succeed.
        assert!(matches!(
            validate_search_path_glob(&rt, &ws, Some("src/lib.rs")),
            Ok((_, ValidatedSearchScope::RelativePath(_)))
        ));
        assert!(matches!(
            validate_search_path_glob(&rt, &ws, Some("src/**/*.rs")),
            Ok((_, ValidatedSearchScope::Glob(_)))
        ));

        // Absolute paths, `..`, leading `-` / `!`, dotfiles, and secret globs MUST be rejected.
        for bad in [
            "/etc/passwd",
            "../outside.txt",
            "-g*.env",
            "!**/.env*",
            "**/.env*",
            ".env",
            ".env.local",
            "**/*secret*",
            ".git/config",
            "*.pem",
            "*.key",
        ] {
            assert!(
                validate_search_path_glob(&rt, &ws, Some(bad)).is_err(),
                "H7: must reject dangerous path_glob `{bad}`"
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join("src/link.rs")).unwrap();
            assert!(
                validate_search_path_glob(&rt, &ws, Some("src/link.rs")).is_err(),
                "H7: must reject symlink escaping workspace root"
            );
        }

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn m11_save_thread_merges_concurrent_turns_without_clobbering() {
        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            enable_live_llm: false,
            ..Default::default()
        })
        .await
        .expect("runtime");

        let t0 = Utc::now();
        let base = load_or_create_thread(&rt, "local_chat", None, None);
        let saved_base = save_thread(&rt, base);

        let mut copy_a = saved_base.clone();
        copy_a.anchor.title = Some("Anchor A".into());
        copy_a.turns.push(ChatAsideTurnDto {
            turn_id: "turn-a".into(),
            role: "user".into(),
            content: "Question A".into(),
            inspected_sources: vec![],
            model: None,
            duration_ms: None,
            created_at: t0,
        });

        let mut copy_b = saved_base.clone();
        copy_b.anchor.excerpt = Some("Excerpt B".into());
        copy_b.turns.push(ChatAsideTurnDto {
            turn_id: "turn-b".into(),
            role: "user".into(),
            content: "Question B".into(),
            inspected_sources: vec![],
            model: None,
            duration_ms: None,
            created_at: t0 + chrono::Duration::milliseconds(50),
        });

        let _ = save_thread(&rt, copy_a);
        let merged = save_thread(&rt, copy_b);

        let turn_ids: Vec<&str> = merged.turns.iter().map(|t| t.turn_id.as_str()).collect();
        assert_eq!(
            turn_ids,
            vec!["turn-a", "turn-b"],
            "M11: save_thread must merge concurrent turns rather than clobbering"
        );
        assert_eq!(merged.anchor.title.as_deref(), Some("Anchor A"));
        assert_eq!(merged.anchor.excerpt.as_deref(), Some("Excerpt B"));

        rt.shutdown().await;
    }
}
