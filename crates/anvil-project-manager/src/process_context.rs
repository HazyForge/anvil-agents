//! Runtime Process Context resolution, live project stack rendering, and the
//! non-blocking Read-Only Project Manager side-thread (`run_readonly_pm_consult`).
//!
//! Static Process Context metadata & `auto_tools` declarations live canonically in
//! `anvil_tools::process_context` so runtime and WASM visualizers stay zero-drift.

use std::sync::Arc;

use anvil_categorizer::{CategorizerEvent, render_archived_chats_index};
use anvil_messages::HistoryStore;
use anvil_projects::{HarnessKind, ProjectId, ProjectRegistry, ScheduleKind, ScheduledTask};
use anvil_tools::{
    ComposedContextBundle, CompositionRole, ProcessContextId, ProcessContextSpec,
    compose_contexts_for_target_with_profile, resolve_process_contexts,
};
use anvil_workers::WorkerRegistry;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::manager::{
    ALL_LOCAL_HARNESSES, find_matching_worktree, render_builder_context_snapshot,
    render_completed_work_history, render_project_plinth, truncate_str,
};

const READONLY_PM_MAX_TURNS: usize = 6;

pub const READONLY_PM_SYSTEM_PROMPT: &str = r#"You are a simultaneous, NON-BLOCKING **Read-Only Project Manager Side-Thread** for one tracked project in Anvil Agents.
A Specialist Agent (e.g. a reviewer, scout, or verifier) has conferred with you directly using your project's live context snapshot so it can get crisp clarification WITHOUT blocking the working Project Manager or interrupting active builders.

Rules:
1. You are STRICTLY READ-ONLY. Never claim to enqueue items, mutate leases, or edit code.
2. Answer strictly from the project's live context below (Outside Stack, active leases, completed work history, KB summary) plus your read-only inspection tools (`read_kb`, `inspect_working_thread`, `read_thread_entries`, `inspect_workspace_diff`).
3. Whenever the question touches design decisions, product rules, API contracts, or architecture rationale and a matching KB document exists in the KB index, ALWAYS call `read_kb` to read the exact document before answering!
4. Keep your answer direct, factual, and concise (2-6 crisp sentences or bullet points) so the requesting agent can make an immediate, well-grounded decision."#;

/// Resolved Process Context directives (stable, KV-cache friendly for `system_prompt`),
/// live per-run runtime snapshots (for `user_prompt`), and auto-registered tools
/// computed for one Specialist Agent invocation.
#[derive(Debug, Clone)]
pub struct RenderedProcessContexts {
    pub attached_specs: Vec<&'static ProcessContextSpec>,
    pub auto_tools: Vec<&'static str>,
    pub directives_markdown: String,
    pub live_context_markdown: String,
    pub composed_bundle: ComposedContextBundle,
    pub includes_full_stacks: bool,
    pub includes_schedule_self_tune: bool,
    pub includes_chat_archive: bool,
}

/// Resolve and render all applicable application-level [`anvil_tools::ComposableContext`]s
/// and Anvil-controlled skills for `(project_id, role, harness)`.
pub async fn compose_project_contexts(
    registry: &ProjectRegistry,
    project_id: Option<&ProjectId>,
    extra_attached: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
) -> ComposedContextBundle {
    compose_project_contexts_with_model(
        registry,
        project_id,
        extra_attached,
        extra_skills,
        role,
        harness,
        None,
    )
    .await
}

/// Resolve and render all applicable application-level [`anvil_tools::ComposableContext`]s
/// and Anvil-controlled skills for `(project_id, role, harness, model)` (including auto-matched
/// built-in editable model-driving playbooks for `CompositionRole::MasterDriver`).
pub async fn compose_project_contexts_with_model(
    registry: &ProjectRegistry,
    project_id: Option<&ProjectId>,
    extra_attached: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
    model: Option<&str>,
) -> ComposedContextBundle {
    compose_project_contexts_for_agent(
        registry,
        project_id,
        extra_attached,
        extra_skills,
        role,
        harness,
        model,
        None,
    )
    .await
}

/// Resolve and render all applicable application-level [`anvil_tools::ComposableContext`]s
/// and Anvil-controlled skills for one `(project_id, role, harness, model, profile_id)` run,
/// automatically merging strictly project-scoped `ProjectAgentTuning.attached_contexts` for
/// `(project_id, profile_id)` without ever leaking another project's contexts or tunings.
#[allow(clippy::too_many_arguments)]
pub async fn compose_project_contexts_for_agent(
    registry: &ProjectRegistry,
    project_id: Option<&ProjectId>,
    extra_attached: &[String],
    extra_skills: &[String],
    role: CompositionRole,
    harness: Option<&str>,
    model: Option<&str>,
    profile_id: Option<&str>,
) -> ComposedContextBundle {
    let all_contexts = registry
        .list_composable_contexts()
        .await
        .unwrap_or_default();
    let project = match project_id {
        Some(pid) => registry.get_project(pid).await.ok().flatten(),
        None => None,
    };
    let mut merged_extra_attached: Vec<String> = extra_attached.to_vec();
    if let Some(ref p) = project
        && let Some(pid_str) = profile_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(tuning) = p.properties.tuning_for_agent(pid_str)
    {
        for ctx_id in &tuning.attached_contexts {
            if !merged_extra_attached
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ctx_id))
            {
                merged_extra_attached.push(ctx_id.clone());
            }
        }
    }
    let (proj_attached, proj_disabled, proj_skills) = match project.as_ref() {
        Some(p) => (
            p.properties.attached_contexts.as_slice(),
            p.properties.disabled_contexts.as_slice(),
            p.properties.default_skills.as_slice(),
        ),
        None => (&[][..], &[][..], &[][..]),
    };
    let mut bundle = compose_contexts_for_target_with_profile(
        &all_contexts,
        project_id.map(ProjectId::as_str),
        proj_attached,
        proj_disabled,
        &merged_extra_attached,
        proj_skills,
        extra_skills,
        role,
        harness,
        model,
        profile_id,
    );
    // Auto-inject the project's canonical filesystem-first Product Spec (`docs/PRODUCT_SPEC.md`,
    // fallback `PRODUCT_SPEC.md` or KB `product-spec`) for all project-scoped agent roles so
    // PM, Builders, Human Trier, and Specialists build around ONE shared operator-owned anchor.
    if let Some(ref proj) = project
        && !matches!(
            role,
            CompositionRole::SystemOps | CompositionRole::InboxSteward
        )
    {
        let spec =
            anvil_projects::resolve_project_product_spec(proj, registry.kb().as_ref()).await;
        if let Some(spec_md) = anvil_projects::render_product_spec_prompt_section(&spec) {
            if bundle.prompt_markdown.trim().is_empty() {
                bundle.prompt_markdown = spec_md;
            } else {
                bundle.prompt_markdown.push_str("\n\n");
                bundle.prompt_markdown.push_str(&spec_md);
            }
        }
    }
    bundle
}

impl RenderedProcessContexts {
    pub fn has_auto_tool(&self, tool_name: &str) -> bool {
        self.auto_tools
            .iter()
            .any(|t| t.eq_ignore_ascii_case(tool_name))
    }
}

/// Output returned by [`run_readonly_pm_consult`].
#[derive(Debug, Clone)]
pub struct ReadOnlyPmConsultOutput {
    pub consult_id: String,
    pub answer: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Render the target project's complete live Outside Stack (active items with prompts &
/// steering notes, queued priorities & prompts, active builder leases, completed history,
/// and KB index) for agents attaching the `"project-stacks"` Process Context.
pub async fn render_full_project_stacks_markdown(
    registry: &ProjectRegistry,
    project_id: &ProjectId,
) -> String {
    let mut out = String::new();
    let proj = registry.get_project(project_id).await.ok().flatten();
    if let Some(ref p) = proj {
        out.push_str(&format!(
            "### Live Project Stack Snapshot (`{}` — {} | stack_rev=r{})\n",
            p.id, p.name, p.stack_revision
        ));
        if !p.summary.trim().is_empty() {
            out.push_str(&format!("- Project summary: {}\n", p.summary.trim()));
        }
    } else {
        out.push_str(&format!("### Live Project Stack Snapshot (`{project_id}`)\n"));
    }

    if let Ok(stack) = registry.project_stack(project_id).await {
        let active = stack.all_active();
        if active.is_empty() {
            out.push_str("\n#### Active Stack Items: (none)\n");
        } else {
            out.push_str(&format!("\n#### Active Stack Items ({}):\n", active.len()));
            for item in active {
                let req_h = item
                    .required_harness
                    .as_deref()
                    .map(|h| format!(" | req_harness={h}"))
                    .unwrap_or_default();
                let req_m = item
                    .required_model
                    .as_deref()
                    .map(|m| format!(" | req_model={m}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- `{}` [active | p={} | agent={} | origin={}{req_h}{req_m}] **{}**\n",
                    item.id, item.priority, item.agent_name, item.origin, item.title
                ));
                if !item.prompt.trim().is_empty() {
                    out.push_str(&format!(
                        "  - Prompt: {}\n",
                        truncate_str(item.prompt.trim(), 520)
                    ));
                }
                if let Some(ref prog) = item.progress_note
                    && !prog.trim().is_empty()
                {
                    out.push_str(&format!(
                        "  - Progress: {}\n",
                        truncate_str(prog.trim(), 220)
                    ));
                }
                for note in &item.steering_notes {
                    out.push_str(&format!(
                        "  - Steering note: {}\n",
                        truncate_str(note.directive.trim(), 260)
                    ));
                }
            }
        }

        if stack.queued.is_empty() {
            out.push_str("\n#### Queued Stack Items: (none)\n");
        } else {
            out.push_str(&format!(
                "\n#### Queued Stack Items ({}):\n",
                stack.queued.len()
            ));
            for item in &stack.queued {
                let req_h = item
                    .required_harness
                    .as_deref()
                    .map(|h| format!(" | req_harness={h}"))
                    .unwrap_or_default();
                let req_m = item
                    .required_model
                    .as_deref()
                    .map(|m| format!(" | req_model={m}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "- `{}` [queued | p={} | agent={} | origin={}{req_h}{req_m}] **{}**\n",
                    item.id, item.priority, item.agent_name, item.origin, item.title
                ));
                if !item.prompt.trim().is_empty() {
                    out.push_str(&format!(
                        "  - Prompt: {}\n",
                        truncate_str(item.prompt.trim(), 420)
                    ));
                }
                for note in &item.steering_notes {
                    out.push_str(&format!(
                        "  - Steering note: {}\n",
                        truncate_str(note.directive.trim(), 240)
                    ));
                }
            }
        }
    }

    if let Ok(leases) = registry.list_active_leases(project_id).await {
        if leases.is_empty() {
            out.push_str("\n#### Active Builder Leases: (none)\n");
        } else {
            out.push_str(&format!(
                "\n#### Active Builder Leases ({}):\n",
                leases.len()
            ));
            for lease in leases {
                let claimed = lease
                    .claimed_work_ids
                    .iter()
                    .map(|w| w.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let paths = if lease.owned_paths.is_empty() {
                    "WHOLE_WORKSPACE".to_string()
                } else {
                    lease.owned_paths.join(", ")
                };
                out.push_str(&format!(
                    "- `{}` [harness={} | state={} | access={} | claimed=[{}] | owned_paths=[{}]]{}\n",
                    lease.lease_id,
                    lease.harness_kind,
                    lease.state.as_str(),
                    lease.access.as_str(),
                    claimed,
                    paths,
                    lease
                        .note
                        .as_deref()
                        .map(|n| format!(" — {}", truncate_str(n.trim(), 160)))
                        .unwrap_or_default()
                ));
            }
        }
    }

    let completed_md = render_completed_work_history(registry, project_id, 10).await;
    if !completed_md.is_empty() {
        out.push('\n');
        out.push_str(&completed_md);
    }

    if let Ok(docs) = registry.kb().list_docs(project_id).await
        && !docs.is_empty()
    {
        out.push_str(&format!(
            "\n#### Project Knowledge Base Index ({} doc(s) — readable by Project Manager):\n",
            docs.len()
        ));
        for doc in docs.iter().take(12) {
            out.push_str(&format!("- `{}`: {}\n", doc.slug, doc.title));
        }
    }

    out
}

/// Render live calling-schedule cadence details for `"schedule-self-tune"`.
pub fn render_calling_schedule_markdown(task: &ScheduledTask) -> String {
    let cadence = match task.schedule {
        ScheduleKind::Interval { interval_secs, .. } => {
            format!("recurring interval every `{interval_secs}s`")
        }
        ScheduleKind::OneShot { .. } => "one-shot".to_string(),
    };
    let tuned_note = task
        .last_tuned_reason
        .as_deref()
        .map(|r| format!("- Last self-tune note: {r}\n"))
        .unwrap_or_default();
    format!(
        "### Calling Schedule Self-Awareness\n\
         - Calling schedule_id: `{}` ({cadence})\n\
         - Total fires so far: `{}` | Consecutive quiet no-ops so far: `{}`\n\
         {}\
         - Auto-registered tool `tune_schedule` is strictly scoped to `{}`.\n",
        task.id, task.fire_count, task.consecutive_noops, tuned_note, task.id
    )
}

/// Resolve an agent's attached Process Context IDs into prompt directives, live runtime
/// snapshots, and the exact deduplicated list of auto-registered tools.
pub async fn resolve_and_render_process_contexts(
    attached_ids: &[String],
    registry: Option<&ProjectRegistry>,
    project_id: &ProjectId,
    calling_schedule: Option<&ScheduledTask>,
) -> RenderedProcessContexts {
    resolve_and_render_process_contexts_with_history(
        attached_ids,
        registry,
        project_id,
        calling_schedule,
        None,
        None,
        None,
    )
    .await
}

/// Resolve an agent's attached Process Context IDs into prompt directives, live runtime
/// snapshots (including optional archived past chats index), and auto-registered tools.
/// When `profile_id` is supplied, also filters profile-targeted Composable Contexts and
/// injects strictly project-scoped `ProjectAgentTuning` instructions for `(project_id, profile_id)`.
pub async fn resolve_and_render_process_contexts_with_history(
    attached_ids: &[String],
    registry: Option<&ProjectRegistry>,
    project_id: &ProjectId,
    calling_schedule: Option<&ScheduledTask>,
    history: Option<&Arc<dyn HistoryStore>>,
    active_destination: Option<&str>,
    profile_id: Option<&str>,
) -> RenderedProcessContexts {
    let mut specs = resolve_process_contexts(attached_ids);
    // Preserve backward compatibility for scheduled agents that have not explicitly listed
    // `"schedule-self-tune"` yet: when woken by a calling schedule, attach it automatically.
    if calling_schedule.is_some()
        && !specs
            .iter()
            .any(|s| s.id == ProcessContextId::ScheduleSelfTune.as_str())
    {
        specs.push(ProcessContextId::ScheduleSelfTune.spec());
    }

    let mut auto_tools: Vec<&'static str> = Vec::new();
    let mut includes_full_stacks = false;
    let mut includes_schedule_self_tune = false;
    let mut includes_chat_archive = false;
    let mut directives_md = String::new();
    let mut live_md = String::new();

    if !specs.is_empty() {
        directives_md.push_str("\n## Attached Reusable Process Contexts\n");
        for spec in &specs {
            let tools_badge = if spec.auto_tools.is_empty() {
                "none (context-only)".to_string()
            } else {
                spec.auto_tools.join(", ")
            };
            directives_md.push_str(&format!(
                "\n### Process Context: `{}` ({})\n\
                 - Auto-registered tools: `{tools_badge}`\n\
                 - Directive: {}\n",
                spec.id, spec.name, spec.directive
            ));

            for &tool in spec.auto_tools {
                if tool == "tune_schedule" && calling_schedule.is_none() {
                    continue;
                }
                if tool == "ask_project_manager" && registry.is_none() {
                    continue;
                }
                if tool == "search_past_chats" && history.is_none() {
                    continue;
                }
                if !auto_tools.contains(&tool) {
                    auto_tools.push(tool);
                }
            }

            if spec.id == ProcessContextId::ProjectStacks.as_str() {
                includes_full_stacks = true;
                if let Some(reg) = registry {
                    live_md.push('\n');
                    live_md.push_str(&render_full_project_stacks_markdown(reg, project_id).await);
                }
            } else if spec.id == ProcessContextId::ScheduleSelfTune.as_str() {
                includes_schedule_self_tune = true;
                if let Some(task) = calling_schedule {
                    live_md.push('\n');
                    live_md.push_str(&render_calling_schedule_markdown(task));
                }
            } else if spec.id == ProcessContextId::ChatArchive.as_str() {
                includes_chat_archive = true;
                if let Some(hist) = history {
                    let archived_md =
                        render_archived_chats_index(hist.as_ref(), active_destination, 10).await;
                    if !archived_md.is_empty() {
                        live_md.push('\n');
                        live_md.push_str(&archived_md);
                    }
                }
            }
        }
    }

    let composed_bundle = if let Some(reg) = registry {
        compose_project_contexts_for_agent(
            reg,
            Some(project_id),
            attached_ids,
            &[],
            CompositionRole::Specialist,
            None,
            None,
            profile_id,
        )
        .await
    } else {
        ComposedContextBundle::default()
    };
    if !composed_bundle.prompt_markdown.is_empty() {
        directives_md.push('\n');
        directives_md.push_str(&composed_bundle.prompt_markdown);
    }
    if let Some(reg) = registry
        && let Some(pid_str) = profile_id.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(Some(proj)) = reg.get_project(project_id).await
        && let Some(tuning) = proj.properties.tuning_for_agent(pid_str)
        && let Some(instr) = tuning
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        directives_md.push_str(&format!(
            "\n## Project-Specific Agent Tuning (`{project_id}` × `{pid_str}` — Strictly Scoped)\n\
             These standing instructions apply ONLY to `{project_id}` and never carry over to other projects:\n\
             {instr}\n"
        ));
    }

    RenderedProcessContexts {
        attached_specs: specs,
        auto_tools,
        directives_markdown: directives_md,
        live_context_markdown: live_md,
        composed_bundle,
        includes_full_stacks,
        includes_schedule_self_tune,
        includes_chat_archive,
    }
}

/// Spin up a simultaneous, NON-BLOCKING Read-Only Project Manager side-thread carrying the
/// Project Manager's live context snapshot (plinth, Outside Stack, active leases, KB summary,
/// builder state, global context) and strictly read-only inspection tools (`read_kb`,
/// `inspect_working_thread`, `read_thread_entries`, `inspect_workspace_diff`).
///
/// **Crucial Concurrency Guarantee:** This function NEVER acquires `HarnessProjectOrganizer`'s
/// per-project `pm_inboxes` (`turn_lock`), so agents can confer with the Project Manager's live
/// context simultaneously even while the working Project Manager is mid-turn!
#[allow(clippy::too_many_arguments)]
pub async fn run_readonly_pm_consult<M>(
    model: M,
    project_id: &ProjectId,
    requester_profile_id: &str,
    question: &str,
    registry: &ProjectRegistry,
    workers: Option<&WorkerRegistry>,
    events: &broadcast::Sender<CategorizerEvent>,
) -> std::result::Result<ReadOnlyPmConsultOutput, String>
where
    M: Model + Clone + 'static,
{
    let consult_id = format!("ropm-{}", &Uuid::new_v4().simple().to_string()[..8]);
    let trimmed_q = question.trim();
    if trimmed_q.is_empty() {
        return Err("ask_project_manager requires a non-empty `question`".to_string());
    }
    let q_preview = truncate_str(trimmed_q, 180);

    let _ = events.send(CategorizerEvent::ReadOnlyPmConsultUpdated {
        consult_id: consult_id.clone(),
        project_id: project_id.to_string(),
        requester_profile_id: requester_profile_id.to_string(),
        status: "running".to_string(),
        question_preview: q_preview.clone(),
        answer_preview: None,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
    });

    // Assemble the exact same live Project Manager context snapshot — 100% read-only!
    let plinth_md = render_project_plinth(registry, project_id).await;
    let builder_ctx_md = render_builder_context_snapshot(workers, project_id, registry, true).await;
    let stacks_md = render_full_project_stacks_markdown(registry, project_id).await;
    let global_ctx_md = registry
        .global_context()
        .await
        .map(|g| g.render_for_prompt())
        .unwrap_or_default();

    let ro_pm_contexts = compose_project_contexts(
        registry,
        Some(project_id),
        &[],
        &[],
        CompositionRole::ReadOnlyPm,
        None,
    )
    .await;
    let ro_system_prompt = if ro_pm_contexts.prompt_markdown.is_empty() {
        READONLY_PM_SYSTEM_PROMPT.to_string()
    } else {
        format!(
            "{READONLY_PM_SYSTEM_PROMPT}\n\n{}",
            ro_pm_contexts.prompt_markdown
        )
    };

    let mut builder = Harness::builder(model)
        .system_prompt(ro_system_prompt)
        .max_turns(READONLY_PM_MAX_TURNS);

    // 1. Strictly read-only KB reader (`read_kb`)
    {
        let reg = registry.clone();
        let pid = project_id.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                "read_kb",
                "Read a project Knowledge Base markdown document by slug, or omit `slug` to list all KB documents.",
                json!({
                    "type": "object",
                    "properties": {
                        "slug": { "type": ["string", "null"], "description": "Optional KB document slug (omit or pass null to list available KB docs)" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let reg = reg.clone();
                let pid = pid.clone();
                async move {
                    let slug = args["slug"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match slug {
                        Some(s) => match reg.kb().read_doc(&pid, s).await {
                            Ok(Some(doc)) => Ok(ToolOutput::text(format!(
                                "# {} (`{}`)\n\n{}",
                                doc.title,
                                doc.slug,
                                truncate_str(&doc.content, 6000)
                            ))),
                            Ok(None) => Ok(ToolOutput::error(format!(
                                "KB document `{s}` not found on project `{pid}`"
                            ))),
                            Err(e) => Ok(ToolOutput::error(format!("read_kb failed: {e}"))),
                        },
                        None => match reg.kb().list_docs(&pid).await {
                            Ok(docs) if docs.is_empty() => {
                                Ok(ToolOutput::text("No KB documents exist for this project."))
                            }
                            Ok(docs) => {
                                let lines: Vec<String> = docs
                                    .iter()
                                    .map(|d| format!("- `{}`: {}", d.slug, d.title))
                                    .collect();
                                Ok(ToolOutput::text(format!(
                                    "Project `{pid}` KB documents:\n{}",
                                    lines.join("\n")
                                )))
                            }
                            Err(e) => Ok(ToolOutput::error(format!("list_kb failed: {e}"))),
                        },
                    }
                }
            },
        );
    }

    // 2. Strictly read-only working thread & active lease inspection (`inspect_working_thread`)
    {
        let reg = registry.clone();
        let pid = project_id.clone();
        let w_opt = workers.cloned();
        builder = builder.tool_fn(
            ToolSpec::new(
                "inspect_working_thread",
                "Read-only inspection of active StackLeases, live managed builder threads, and recent stored harness events.",
                json!({
                    "type": "object",
                    "properties": {
                        "tail_count": { "type": ["integer", "null"], "description": "How many recent stored harness events to show (default 15, max 40)" },
                        "harness": { "type": ["string", "null"], "description": "Optional harness filter ('codex', 'claude', 'agy', 'pi')" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let reg = reg.clone();
                let pid = pid.clone();
                let w_opt = w_opt.clone();
                async move {
                    let tail = args["tail_count"].as_u64().unwrap_or(15).clamp(1, 40) as usize;
                    let filter_harness = args["harness"].as_str().and_then(HarnessKind::parse_loose);
                    let proj = reg.get_project(&pid).await.ok().flatten();
                    let active_leases = reg.list_active_leases(&pid).await.unwrap_or_default();
                    let (recent_events, stored_total) = reg
                        .list_recent_harness_events(&pid, 200)
                        .await
                        .unwrap_or_default();
                    let filtered_events: Vec<_> = recent_events
                        .iter()
                        .filter(|ev| filter_harness.is_none_or(|h| ev.harness_kind == h))
                        .collect();
                    let total = filtered_events.len();
                    let start = total.saturating_sub(tail);
                    let mut out = String::new();
                    if let Some(p) = &proj {
                        out.push_str(&format!(
                            "project={} stack_rev=r{} paused={} default_harness={}\n",
                            p.id, p.stack_revision, p.properties.builder_paused, p.properties.preferred_harness
                        ));
                    }
                    let shown_leases: Vec<_> = active_leases
                        .iter()
                        .filter(|l| filter_harness.is_none_or(|h| l.harness_kind == h))
                        .collect();
                    if shown_leases.is_empty() {
                        out.push_str("active_leases: NONE\n");
                    } else {
                        out.push_str(&format!("active_leases ({}):\n", shown_leases.len()));
                        for l in shown_leases {
                            out.push_str(&format!(
                                "  * {} [{}] access={} state={} rev=r{} claimed=[{}] note={}\n",
                                l.lease_id,
                                l.harness_kind,
                                l.access.as_str(),
                                l.state.as_str(),
                                l.stack_revision,
                                l.claimed_work_ids
                                    .iter()
                                    .map(|w| w.as_str())
                                    .collect::<Vec<_>>()
                                    .join(","),
                                l.note.as_deref().unwrap_or("")
                            ));
                        }
                    }
                    if let (Some(w), Some(p)) = (w_opt, proj.as_ref())
                        && let Some(binding) = p.properties.git_repo.as_acquired()
                    {
                        let harnesses: Vec<HarnessKind> = match filter_harness {
                            Some(h) => vec![h],
                            None => ALL_LOCAL_HARNESSES.to_vec(),
                        };
                        for h in harnesses {
                            if let Ok(Some(snap)) = w.thread_snapshot(&pid, &binding.worker_id, h).await {
                                out.push_str(&format!(
                                    "live_thread[{}]: {} busy={} active_tool={}\n",
                                    h,
                                    snap.thread_id,
                                    snap.is_busy,
                                    snap.active_tool.as_deref().unwrap_or("none")
                                ));
                            }
                        }
                    }
                    out.push_str(&format!(
                        "stored_harness_events (showing last {} of {} total):\n",
                        total - start,
                        if filter_harness.is_none() {
                            stored_total as usize
                        } else {
                            total
                        }
                    ));
                    for ev in &filtered_events[start..] {
                        out.push_str(&format!(
                            "  #{} [{}|{}] lease={} r{}: {}\n",
                            ev.seq,
                            ev.harness_kind,
                            ev.event_type,
                            ev.lease_id.as_deref().unwrap_or("-"),
                            ev.stack_revision,
                            truncate_str(&ev.summary, 180)
                        ));
                    }
                    Ok(ToolOutput::text(out))
                }
            },
        );
    }

    // 3. Strictly read-only verbatim thread entry reader (`read_thread_entries`)
    {
        let reg = registry.clone();
        let pid = project_id.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                "read_thread_entries",
                "Read verbatim stored builder harness events by sequence range (read-only).",
                json!({
                    "type": "object",
                    "properties": {
                        "from_seq": { "type": ["integer", "null"], "description": "Exclusive starting sequence number (0 reads from beginning)" },
                        "limit": { "type": ["integer", "null"], "description": "Max entries to return (default 8, max 20)" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let reg = reg.clone();
                let pid = pid.clone();
                async move {
                    let from_seq = args["from_seq"].as_u64().unwrap_or(0);
                    let limit = args["limit"].as_u64().unwrap_or(8).clamp(1, 20) as usize;
                    match reg.list_harness_events(&pid, from_seq, limit).await {
                        Ok(entries) if entries.is_empty() => {
                            Ok(ToolOutput::text("No verbatim harness entries found."))
                        }
                        Ok(entries) => {
                            let mut out = String::new();
                            for ev in entries {
                                out.push_str(&format!(
                                    "--- #{} [{}] lease={} r{} ({}) ---\n{}\n",
                                    ev.seq,
                                    ev.event_type,
                                    ev.lease_id.as_deref().unwrap_or("-"),
                                    ev.stack_revision,
                                    ev.summary,
                                    truncate_str(&ev.raw_json, 2500)
                                ));
                            }
                            Ok(ToolOutput::text(out))
                        }
                        Err(e) => Ok(ToolOutput::error(format!("read_thread_entries failed: {e}"))),
                    }
                }
            },
        );
    }

    // 4. Strictly read-only workspace git diff inspection (`inspect_workspace_diff`)
    if let Some(w) = workers.cloned() {
        let reg = registry.clone();
        let pid = project_id.clone();
        builder = builder.tool_fn(
            ToolSpec::new(
                "inspect_workspace_diff",
                "Read-only git status and diff --stat for the project workspace.",
                json!({
                    "type": "object",
                    "properties": {
                        "worktree_path": { "type": ["string", "null"], "description": "Optional specific worktree path or branch" }
                    },
                    "additionalProperties": false
                }),
            ),
            move |args: Value, _ctx: RunContext| {
                let reg = reg.clone();
                let pid = pid.clone();
                let w = w.clone();
                async move {
                    let Some(proj) = reg.get_project(&pid).await.ok().flatten() else {
                        return Ok(ToolOutput::error("project not found"));
                    };
                    let Some(binding) = proj.properties.git_repo.as_acquired() else {
                        return Ok(ToolOutput::error("git_repo is not acquired yet"));
                    };
                    let inspect_path = match args["worktree_path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(q) => {
                            let wts = w
                                .inspect_worktrees(&binding.worker_id, &binding.path, None)
                                .await
                                .unwrap_or_default();
                            find_matching_worktree(&wts, q)
                                .map(|wt| wt.path)
                                .unwrap_or_else(|| q.to_string())
                        }
                        None => binding.path.clone(),
                    };
                    match w
                        .inspect_workspace_diff(
                            &binding.worker_id,
                            proj.properties.preferred_harness,
                            &inspect_path,
                        )
                        .await
                    {
                        Ok(ev) => {
                            let mut out = format!(
                                "workspace={} branch={} head={}\nchanged_files ({}): {}\n",
                                ev.workspace_path,
                                ev.branch.as_deref().unwrap_or("none"),
                                ev.head_commit.as_deref().unwrap_or("unborn"),
                                ev.changed_files.len(),
                                if ev.changed_files.is_empty() {
                                    "(none)".to_string()
                                } else {
                                    ev.changed_files.join(", ")
                                }
                            );
                            if !ev.status_short.is_empty() {
                                out.push_str("git_status:\n");
                                out.push_str(&ev.status_short);
                                out.push('\n');
                            }
                            if !ev.diff_stat.is_empty() {
                                out.push_str("git_diff_stat:\n");
                                out.push_str(&ev.diff_stat);
                                out.push('\n');
                            }
                            Ok(ToolOutput::text(out))
                        }
                        Err(e) => Ok(ToolOutput::error(format!("inspect_workspace_diff failed: {e}"))),
                    }
                }
            },
        );
    }

    let user_prompt = format!(
        "## Requesting Specialist Agent\n\
         - Profile ID: `{requester_profile_id}`\n\
         - Target Project: `{project_id}`\n\n\
         ## Question From Specialist Agent\n\
         {trimmed_q}\n\n\
         ## Live Project Manager Context (Read-Only Snapshot)\n\
         {plinth_md}\n\n\
         {builder_ctx_md}\n\
         {stacks_md}\n\
         ## Global Cross-Project Context\n\
         {global_ctx_md}\n"
    );

    let harness = match builder.build() {
        Ok(h) => h,
        Err(e) => {
            let err_msg = format!("failed to build read-only PM side-thread harness: {e}");
            let _ = events.send(CategorizerEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id: project_id.to_string(),
                requester_profile_id: requester_profile_id.to_string(),
                status: "failed".to_string(),
                question_preview: q_preview,
                answer_preview: Some(truncate_str(&err_msg, 220)),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
            });
            return Err(err_msg);
        }
    };

    match harness.run(user_prompt).await {
        Ok(run_out) => {
            let answer = run_out.final_message.content.trim().to_string();
            let model_name = response_model(&run_out.final_message).map(str::to_string);
            let input_tokens = run_out.usage.input_tokens;
            let output_tokens = run_out.usage.output_tokens;
            let _ = events.send(CategorizerEvent::ReadOnlyPmConsultUpdated {
                consult_id: consult_id.clone(),
                project_id: project_id.to_string(),
                requester_profile_id: requester_profile_id.to_string(),
                status: "completed".to_string(),
                question_preview: q_preview,
                answer_preview: Some(truncate_str(&answer, 260)),
                model: model_name.clone(),
                input_tokens,
                output_tokens,
            });
            Ok(ReadOnlyPmConsultOutput {
                consult_id,
                answer,
                model: model_name,
                input_tokens,
                output_tokens,
            })
        }
        Err(e) => {
            let err_msg = format!("read-only PM side-thread failed: {e}");
            let _ = events.send(CategorizerEvent::ReadOnlyPmConsultUpdated {
                consult_id,
                project_id: project_id.to_string(),
                requester_profile_id: requester_profile_id.to_string(),
                status: "failed".to_string(),
                question_preview: q_preview,
                answer_preview: Some(truncate_str(&err_msg, 220)),
                model: None,
                input_tokens: 0,
                output_tokens: 0,
            });
            Err(err_msg)
        }
    }
}
