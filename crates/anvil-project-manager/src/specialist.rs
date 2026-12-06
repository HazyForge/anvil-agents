//! Lightweight, low-pollution `harness-core` runner for Floor / Specialist [`AgentProfile`]s.
//!
//! Each specialist agent has ONE specific job, strictly scoped skills and tools, zero host
//! `AGENTS.md` / global-skill pollution, and hub-and-spoke reporting: it returns a structured
//! [`SpecialistAgentReport`] back to the Project Manager so the PM decides whether to steer,
//! follow up with Codex/Claude, update KB, or settle a lease.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anvil_categorizer::CategorizerEvent;
use anvil_projects::{
    AgentProfile, LeaseAccess, ProposedWorkItem, SpecialistAgentReport, SpecialistCommandOutcome,
};
use anvil_workers::{render_composed_skills_markdown, resolve_skill_sources};
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;

const MAX_SPECIALIST_TURNS: usize = 8;
const MAX_READ_BYTES: usize = 16_000;
const MAX_CMD_OUTPUT_CHARS: usize = 3_000;
const CMD_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone)]
struct SubmittedVerdict {
    outcome: String,
    summary: String,
    findings: Vec<String>,
    suggested_next_step: Option<String>,
}

fn resolve_safe_workspace_path(root: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Ok(root.to_path_buf());
    }
    let rel_path = Path::new(&trimmed);
    if rel_path.is_absolute() {
        return Err("path must be relative to the project workspace".to_string());
    }
    for comp in rel_path.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("path traversal outside the project workspace is not allowed".to_string());
        }
    }
    Ok(root.join(rel_path))
}

fn validate_allowed_command(command: &str, allowed_prefixes: &[String]) -> std::result::Result<Vec<String>, String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("command must not be empty".to_string());
    }
    for bad in [";", "&&", "||", "|", "`", "$(", ">", "<", "\n", "\r"] {
        if trimmed.contains(bad) {
            return Err(format!(
                "shell metacharacter `{bad}` is forbidden in run_check_command; pass one plain command matching allowed_commands"
            ));
        }
    }
    let allowed = allowed_prefixes.iter().any(|prefix| {
        let p = prefix.trim();
        !p.is_empty()
            && (trimmed == p || trimmed.starts_with(&format!("{p} ")))
    });
    if !allowed {
        return Err(format!(
            "command `{trimmed}` is not in this agent profile's allowed_commands [{}]",
            allowed_prefixes.join(", ")
        ));
    }
    let parts = split_simple_argv(trimmed)?;
    if parts.is_empty() {
        return Err("command produced empty argv".to_string());
    }
    Ok(parts)
}

fn split_simple_argv(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in command".to_string());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

fn profile_allows_tool(profile: &AgentProfile, name: &str) -> bool {
    if profile.allowed_tools.is_empty() {
        return matches!(name, "git_diff" | "read_file" | "list_files" | "grep")
            || (name == "run_check_command" && !profile.allowed_commands.is_empty());
    }
    profile
        .allowed_tools
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(name))
}

/// Execute a configured Floor / Specialist [`AgentProfile`] inside an isolated `harness-core` loop
/// and return its structured [`SpecialistAgentReport`] back to the Project Manager.
pub async fn run_specialist_agent<M>(
    model: M,
    profile: &AgentProfile,
    workspace_path: Option<&Path>,
    trigger: &str,
    task_context: &str,
    target_harness: Option<String>,
    events_tx: &broadcast::Sender<CategorizerEvent>,
) -> SpecialistAgentReport
where
    M: Model + Clone + 'static,
{
    let resolved_skills = resolve_skill_sources(workspace_path, &profile.skills);
    let loaded_skill_names: Vec<String> = resolved_skills.iter().map(|s| s.name.clone()).collect();
    let skills_md = render_composed_skills_markdown(&resolved_skills);

    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        project_id: profile.project_id.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: trigger.to_string(),
        access: profile.access.as_str().to_string(),
        status: "running".to_string(),
        target_harness: target_harness.clone(),
        skills: loaded_skill_names.clone(),
        summary: format!("Running {} ({trigger})…", profile.name),
        findings: Vec::new(),
    });

    let commands_run: Arc<Mutex<Vec<SpecialistCommandOutcome>>> =
        Arc::new(Mutex::new(Vec::new()));
    let proposed_items: Arc<Mutex<Vec<ProposedWorkItem>>> = Arc::new(Mutex::new(Vec::new()));
    let submitted: Arc<Mutex<Option<SubmittedVerdict>>> = Arc::new(Mutex::new(None));

    let mut system_prompt = format!(
        "You are a focused Floor Specialist Agent inside Anvil Agents.\n\
         - Profile ID: `{}`\n\
         - Name: {}\n\
         - Job: {}\n\
         - Workspace Access: `{}` (do NOT attempt to edit files directly; report structured findings or propose follow-up work packets to the Project Manager)\n\
         - Context Policy: `{}` (isolated context — rely strictly on your instructions, composed skills, and tool evidence)\n\n\
         ## Your Job Instructions\n{}\n\n\
         ## Output Protocol (Hub-and-Spoke to Project Manager)\n\
         1. Inspect only what your job requires using your narrow tools (do not waste turns).\n\
         2. If your job calls for spinning up a builder harness (e.g. `agy` with `skills=[\"grill-me\"]` and `access=\"read_only\"`) or queueing concrete follow-up work for the Project Manager, call `propose_work_item(...)` — this sends a structured work packet into the Project Manager's internal input port so the PM can enqueue & dispatch it.\n\
         3. When done, ALWAYS call `submit_report` with:\n\
            - `outcome`: `\"pass\"` (all job criteria met), `\"findings\"` (concrete missed items, rule violations, failed checks, or proposed follow-up work for the PM), or `\"escalate\"` (genuine ambiguity requiring user input).\n\
            - `summary`: crisp 1-3 sentence summary.\n\
            - `findings`: concrete bullet strings (exact file paths, rule names, or command errors; empty if `pass`).\n\
            - `suggested_next_step`: concise recommendation for the Project Manager (which builder to launch/steer, or confirm safe to settle).\n",
        profile.id,
        profile.name,
        profile.description,
        profile.access.as_str(),
        profile.context_policy.as_str(),
        profile.job_instructions,
    );
    if !skills_md.is_empty() {
        system_prompt.push('\n');
        system_prompt.push_str(&skills_md);
    }

    let mut builder = Harness::builder(model)
        .system_prompt(system_prompt)
        .max_turns(MAX_SPECIALIST_TURNS);

    let ws_opt: Option<PathBuf> = workspace_path.map(Path::to_path_buf);

    if profile_allows_tool(profile, "git_diff")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "git_diff",
                "Read-only git status, diff --stat, and bounded unified diff inside the project workspace.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": ["string", "null"], "description": "Optional relative file or directory path to scope git diff" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let path_filter = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let status_out = tokio::process::Command::new("git")
                        .args(["status", "--short", "--branch"])
                        .current_dir(&ws)
                        .output()
                        .await;
                    let mut diff_args = vec!["diff".to_string(), "--stat".to_string()];
                    if let Some(ref p) = path_filter {
                        diff_args.push("--".to_string());
                        diff_args.push(p.clone());
                    }
                    let stat_out = tokio::process::Command::new("git")
                        .args(&diff_args)
                        .current_dir(&ws)
                        .output()
                        .await;
                    let mut patch_args = vec!["diff".to_string(), "--no-color".to_string()];
                    if let Some(ref p) = path_filter {
                        patch_args.push("--".to_string());
                        patch_args.push(p.clone());
                    }
                    let patch_out = tokio::process::Command::new("git")
                        .args(&patch_args)
                        .current_dir(&ws)
                        .output()
                        .await;

                    let st_txt = status_out
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let stat_txt = stat_out
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let patch_txt = patch_out
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    Ok(ToolOutput::text(format!(
                        "=== git status ===\n{}\n=== git diff --stat ===\n{}\n=== git diff ===\n{}",
                        st_txt.trim(),
                        stat_txt.trim(),
                        truncate_chars(patch_txt.trim(), 10_000)
                    )))
                }
            },
        );
    }

    if profile_allows_tool(profile, "read_file")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "read_file",
                "Read a file strictly inside the project workspace (bounded to 16KB).",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Relative file path inside workspace" }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let rel = args["path"].as_str().unwrap_or("");
                    let target = match resolve_safe_workspace_path(&ws, rel) {
                        Ok(p) => p,
                        Err(err) => return Ok(ToolOutput::error(err)),
                    };
                    match tokio::fs::read_to_string(&target).await {
                        Ok(content) => Ok(ToolOutput::text(truncate_chars(&content, MAX_READ_BYTES))),
                        Err(err) => Ok(ToolOutput::error(format!("failed to read `{rel}`: {err}"))),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "list_files")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "list_files",
                "List tracked and untracked non-ignored files in the workspace (up to 200 paths).",
                json!({
                    "type": "object",
                    "properties": {
                        "prefix": { "type": ["string", "null"], "description": "Optional directory prefix filter (e.g. backend/)" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let prefix = args["prefix"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mut cmd = tokio::process::Command::new("git");
                    cmd.args(["ls-files", "--cached", "--others", "--exclude-standard"])
                        .current_dir(&ws);
                    if let Some(ref p) = prefix {
                        cmd.arg("--").arg(p);
                    }
                    match cmd.output().await {
                        Ok(out) if out.status.success() => {
                            let lines: Vec<&str> = std::str::from_utf8(&out.stdout)
                                .unwrap_or("")
                                .lines()
                                .take(200)
                                .collect();
                            Ok(ToolOutput::text(if lines.is_empty() {
                                "(no matching files)".to_string()
                            } else {
                                lines.join("\n")
                            }))
                        }
                        Ok(out) => Ok(ToolOutput::error(
                            String::from_utf8_lossy(&out.stderr).into_owned(),
                        )),
                        Err(err) => Ok(ToolOutput::error(format!("list_files failed: {err}"))),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "grep")
        && let Some(ws) = ws_opt.clone()
    {
        builder = builder.tool_fn(
            ToolSpec::new(
                "grep",
                "Search for a pattern across files in the project workspace using git grep.",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Text or regex pattern to search for" },
                        "path": { "type": ["string", "null"], "description": "Optional relative file/directory scope" }
                    },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                async move {
                    let pattern = args["pattern"].as_str().unwrap_or("").trim().to_string();
                    if pattern.is_empty() {
                        return Ok(ToolOutput::error("grep pattern must not be empty"));
                    }
                    let path_filter = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let mut cmd = tokio::process::Command::new("git");
                    cmd.args(["grep", "-n", "--no-color", "-E", &pattern])
                        .current_dir(&ws);
                    if let Some(ref p) = path_filter {
                        cmd.arg("--").arg(p);
                    }
                    match cmd.output().await {
                        Ok(out) => {
                            let stdout = String::from_utf8_lossy(&out.stdout);
                            let lines: Vec<&str> = stdout.lines().take(80).collect();
                            if lines.is_empty() {
                                Ok(ToolOutput::text("(no matches)".to_string()))
                            } else {
                                Ok(ToolOutput::text(truncate_chars(&lines.join("\n"), 8000)))
                            }
                        }
                        Err(err) => Ok(ToolOutput::error(format!("grep failed: {err}"))),
                    }
                }
            },
        );
    }

    if profile_allows_tool(profile, "run_check_command")
        && !profile.allowed_commands.is_empty()
        && let Some(ws) = ws_opt
    {
        let allowed_cmds = profile.allowed_commands.clone();
        let recorded_cmds = Arc::clone(&commands_run);
        builder = builder.tool_fn(
            ToolSpec::new(
                "run_check_command",
                format!(
                    "Run one allowlisted deterministic verification command inside the workspace (allowed prefixes: {}).",
                    allowed_cmds.join(", ")
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Exact allowlisted verification command (no shell pipes or redirects)" }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let ws = ws.clone();
                let allowed_cmds = allowed_cmds.clone();
                let recorded_cmds = Arc::clone(&recorded_cmds);
                async move {
                    let raw_cmd = args["command"].as_str().unwrap_or("").trim().to_string();
                    let argv = match validate_allowed_command(&raw_cmd, &allowed_cmds) {
                        Ok(v) => v,
                        Err(err) => return Ok(ToolOutput::error(err)),
                    };
                    let fut = tokio::process::Command::new(&argv[0])
                        .args(&argv[1..])
                        .current_dir(&ws)
                        .output();
                    let output = match tokio::time::timeout(Duration::from_secs(CMD_TIMEOUT_SECS), fut).await {
                        Ok(Ok(out)) => out,
                        Ok(Err(err)) => {
                            let rec = SpecialistCommandOutcome {
                                command: raw_cmd.clone(),
                                exit_code: -1,
                                passed: false,
                                output_excerpt: format!("spawn error: {err}"),
                            };
                            recorded_cmds.lock().unwrap().push(rec);
                            return Ok(ToolOutput::error(format!("failed to execute `{raw_cmd}`: {err}")));
                        }
                        Err(_) => {
                            let rec = SpecialistCommandOutcome {
                                command: raw_cmd.clone(),
                                exit_code: -1,
                                passed: false,
                                output_excerpt: format!("timed out after {CMD_TIMEOUT_SECS}s"),
                            };
                            recorded_cmds.lock().unwrap().push(rec);
                            return Ok(ToolOutput::error(format!(
                                "command `{raw_cmd}` timed out after {CMD_TIMEOUT_SECS}s"
                            )));
                        }
                    };
                    let exit_code = output.status.code().unwrap_or(-1);
                    let passed = output.status.success();
                    let combined = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let excerpt = truncate_chars(combined.trim(), MAX_CMD_OUTPUT_CHARS);
                    recorded_cmds.lock().unwrap().push(SpecialistCommandOutcome {
                        command: raw_cmd.clone(),
                        exit_code,
                        passed,
                        output_excerpt: excerpt.clone(),
                    });
                    Ok(ToolOutput::text(format!(
                        "exit_code={exit_code} passed={passed}\n{excerpt}"
                    )))
                }
            },
        );
    }

    {
        let proposed_ref = Arc::clone(&proposed_items);
        builder = builder.tool_fn(
            ToolSpec::new(
                "propose_work_item",
                "Propose a structured work item packet for the Project Manager's Internal Input Port (the PM decides whether to enqueue and dispatch the target builder harness with the requested skills/access).",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Concise title for the proposed work item" },
                        "prompt": { "type": "string", "description": "Complete self-contained directive for the target builder harness (referencing completed work history/files)" },
                        "priority": { "type": ["integer", "null"], "description": "Optional integer priority (default 0)" },
                        "target_harness": { "type": ["string", "null"], "enum": ["pi", "codex", "claude", "agy", null], "description": "Recommended coding builder harness (e.g. 'agy', 'codex', 'claude')" },
                        "access": { "type": ["string", "null"], "enum": ["read_write", "read_only", null], "description": "Recommended lease access ('read_only' for reviews/grilling, 'read_write' for code changes)" },
                        "skills": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Explicit skill names to compose onto the target builder (e.g. ['grill-me'])" },
                        "owned_paths": { "type": ["array", "null"], "items": { "type": "string" }, "description": "Optional owned_paths when access is read_write" },
                        "role": { "type": ["string", "null"], "description": "Optional builder role label (e.g. 'griller', 'reviewer')" }
                    },
                    "required": ["title", "prompt"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let proposed_ref = Arc::clone(&proposed_ref);
                async move {
                    let title = args["title"].as_str().unwrap_or("").trim().to_string();
                    let prompt = args["prompt"].as_str().unwrap_or("").trim().to_string();
                    if title.is_empty() || prompt.is_empty() {
                        return Ok(ToolOutput::error(
                            "propose_work_item requires non-empty `title` and `prompt`",
                        ));
                    }
                    let priority = args["priority"].as_i64().unwrap_or(0) as i32;
                    let target_harness = args["target_harness"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let access = args["access"].as_str().and_then(LeaseAccess::parse_loose);
                    let skills: Vec<String> = args["skills"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let owned_paths: Vec<String> = args["owned_paths"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let role = args["role"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let item = ProposedWorkItem {
                        title: title.clone(),
                        prompt,
                        priority,
                        target_harness: target_harness.clone(),
                        access,
                        skills: skills.clone(),
                        owned_paths,
                        role,
                    };
                    proposed_ref.lock().unwrap().push(item);
                    Ok(ToolOutput::text(format!(
                        "Queued proposed work packet for Project Manager: \"{title}\" (harness={}, skills=[{}]). Remember to call `submit_report` when done.",
                        target_harness.as_deref().unwrap_or("default"),
                        skills.join(", ")
                    )))
                }
            },
        );
    }

    {
        let submitted_ref = Arc::clone(&submitted);
        builder = builder.tool_fn(
            ToolSpec::new(
                "submit_report",
                "Submit your final structured findings back to the Project Manager (hub-and-spoke).",
                json!({
                    "type": "object",
                    "properties": {
                        "outcome": { "type": "string", "enum": ["pass", "findings", "escalate"] },
                        "summary": { "type": "string", "description": "Concise 1-3 sentence conclusion" },
                        "findings": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Concrete issues, missed checklist items, or proof/spec gaps (empty when pass)"
                        },
                        "suggested_next_step": {
                            "type": ["string", "null"],
                            "description": "Recommended action for the Project Manager (e.g. steer codex / safe to settle)"
                        }
                    },
                    "required": ["outcome", "summary", "findings"],
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let submitted_ref = Arc::clone(&submitted_ref);
                async move {
                    let outcome = args["outcome"]
                        .as_str()
                        .unwrap_or("findings")
                        .trim()
                        .to_ascii_lowercase();
                    let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                    let findings: Vec<String> = args["findings"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let suggested_next_step = args["suggested_next_step"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    *submitted_ref.lock().unwrap() = Some(SubmittedVerdict {
                        outcome: outcome.clone(),
                        summary,
                        findings,
                        suggested_next_step,
                    });
                    Ok(ToolOutput::text(format!(
                        "Report submitted to Project Manager (outcome={outcome})."
                    )))
                }
            },
        );
    }

    let user_prompt = format!(
        "## Trigger: {trigger}\n\
         Project: `{}`\n\
         Target builder harness: {}\n\n\
         ## Context / Request From Project Manager\n{}\n",
        profile.project_id,
        target_harness.as_deref().unwrap_or("(unspecified)"),
        task_context.trim()
    );

    let report = match builder.build() {
        Ok(harness) => match harness.run(user_prompt).await {
            Ok(run_out) => {
                let cmds = commands_run.lock().unwrap().clone();
                let proposed = proposed_items.lock().unwrap().clone();
                let any_cmd_failed = cmds.iter().any(|c| !c.passed);
                let verdict = submitted.lock().unwrap().clone();
                match verdict {
                    Some(v) => {
                        let outcome = if any_cmd_failed && v.outcome == "pass" {
                            "findings".to_string()
                        } else {
                            v.outcome
                        };
                        SpecialistAgentReport {
                            profile_id: profile.id.clone(),
                            profile_name: profile.name.clone(),
                            project_id: profile.project_id.clone(),
                            trigger: trigger.to_string(),
                            access: profile.access,
                            target_harness: target_harness.clone(),
                            outcome,
                            summary: if v.summary.is_empty() {
                                run_out.final_message.content.trim().to_string()
                            } else {
                                v.summary
                            },
                            findings: v.findings,
                            suggested_next_step: v.suggested_next_step,
                            commands_run: cmds,
                            skills_loaded: loaded_skill_names.clone(),
                            proposed_work_items: proposed,
                        }
                    }
                    None => SpecialistAgentReport {
                        profile_id: profile.id.clone(),
                        profile_name: profile.name.clone(),
                        project_id: profile.project_id.clone(),
                        trigger: trigger.to_string(),
                        access: profile.access,
                        target_harness: target_harness.clone(),
                        outcome: if any_cmd_failed || !proposed.is_empty() {
                            "findings".to_string()
                        } else {
                            "pass".to_string()
                        },
                        summary: truncate_chars(run_out.final_message.content.trim(), 600),
                        findings: cmds
                            .iter()
                            .filter(|c| !c.passed)
                            .map(|c| format!("Command `{}` failed (exit {})", c.command, c.exit_code))
                            .collect(),
                        suggested_next_step: None,
                        commands_run: cmds,
                        skills_loaded: loaded_skill_names.clone(),
                        proposed_work_items: proposed,
                    },
                }
            }
            Err(err) => SpecialistAgentReport {
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                project_id: profile.project_id.clone(),
                trigger: trigger.to_string(),
                access: profile.access,
                target_harness: target_harness.clone(),
                outcome: "error".to_string(),
                summary: format!("Specialist agent run failed: {err}"),
                findings: vec![err.to_string()],
                suggested_next_step: Some("Inspect specialist error or re-invoke manually".into()),
                commands_run: commands_run.lock().unwrap().clone(),
                skills_loaded: loaded_skill_names.clone(),
                proposed_work_items: proposed_items.lock().unwrap().clone(),
            },
        },
        Err(err) => SpecialistAgentReport {
            profile_id: profile.id.clone(),
            profile_name: profile.name.clone(),
            project_id: profile.project_id.clone(),
            trigger: trigger.to_string(),
            access: profile.access,
            target_harness: target_harness.clone(),
            outcome: "error".to_string(),
            summary: format!("Failed to build specialist harness: {err}"),
            findings: vec![err.to_string()],
            suggested_next_step: None,
            commands_run: Vec::new(),
            skills_loaded: loaded_skill_names.clone(),
            proposed_work_items: Vec::new(),
        },
    };

    let _ = events_tx.send(CategorizerEvent::SpecialistAgentUpdated {
        project_id: profile.project_id.to_string(),
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        trigger: trigger.to_string(),
        access: profile.access.as_str().to_string(),
        status: report.outcome.clone(),
        target_harness: report.target_harness.clone(),
        skills: report.skills_loaded.clone(),
        summary: report.summary.clone(),
        findings: report.findings.clone(),
    });

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowlisted_commands_and_blocks_shell_injection() {
        let allowed = vec!["lake build".to_string(), "cargo clippy".to_string()];
        assert_eq!(
            validate_allowed_command("lake build Specs.Flags", &allowed).unwrap(),
            vec!["lake", "build", "Specs.Flags"]
        );
        assert!(validate_allowed_command("cargo clippy --all-targets", &allowed).is_ok());
        assert!(validate_allowed_command("rm -rf /", &allowed).is_err());
        assert!(validate_allowed_command("lake build && rm -rf /", &allowed).is_err());
        assert!(validate_allowed_command("lake build; cat /etc/passwd", &allowed).is_err());
    }
}
