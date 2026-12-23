//! Dedicated **Efficiency Architect AI** (`efficiency_architect`,
//! `HarnessFactoryId::EfficiencyArchitect`), backed by `anvil-agents` itself!
//!
//! Responsibilities:
//! 1. **Fleet Efficiency & Context Auditing:** Inspects live token burn, prompt cache hit rates,
//!    context composition bloat, slow spans, and error clusters across every entity.
//! 2. **Privileged Hot-Prompt Patching (`MutateAgentPrompts`):** On verified misalignment or
//!    adverse behavior, hot-patches target agent prompts via [`PromptOverrideManager`] under
//!    `AutonomyEngine` bounds (concrete evidence + 30m anti-oscillation cooldown + full version
//!    history & 1-click human revert; operator-pinned prompts automatically stage for human
//!    approval).
//! 3. **Self-Improvement Docking (`DispatchSelfImprovement`):** When a glaring harness, runtime,
//!    or UI inefficiency requires a code change, docks a structured self-improvement
//!    `ProjectSignalPacket` directly onto the backing `anvil-agents` Project Manager stack!
//! 4. **Sidecar Collaboration with System Ops:** Works alongside `system_ops` via the central
//!    Inter-Agent Router (`route_agent_message`) whenever recurring runtime/builder errors arrive.
//! 5. **Custom Entity Forging (`ForgeCustomEntities`):** Can create scoped custom Agent Hall
//!    entities when a recurring specialized job emerges (cannot self-escalate high-trust flags).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CachedTokensHook, CategorizerError, CategorizerEvent,
    FactoryToolCapabilityHook, Result as CategorizerResult, SLOT_EFFICIENCY_ARCHITECT,
    SlotModelResolver,
};
use anvil_projects::{ProjectId, ProjectSignalPacket, ProjectSignalSourceKind};
use anvil_protocol::{
    AgentPrivilege, CreateCustomEntityRequestDto, ExecutionSpanDto, InterAgentRouteRequestDto,
    QuestionOptionDto, QuestionPromptSource, SettingActor, StructuredQuestionDto,
};
use anvil_tools::{EfficiencyArchitectTool, HarnessFactoryId};
use chrono::Utc;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agent_router::{
    build_agent_directory, create_custom_entity, list_inter_agent_messages,
    route_inter_agent_message,
};
use crate::autonomy::AutonomyEngine;
use crate::runtime::AnvilRuntime;

const EFFICIENCY_ARCHITECT_MAX_TURNS: usize = 10;
const ERROR_SIDECAR_COOLDOWN_SECS: i64 = 900; // 15m per project/error source

pub(crate) const EFFICIENCY_ARCHITECT_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Efficiency Architect AI** (`efficiency_architect`), the dedicated performance, prompt-alignment, and self-improvement engineer backed by the `anvil-agents` repository itself.

## Core Mission
1. **Measure First, Never Guess:** Start by calling `inspect_fleet_efficiency` and/or `inspect_agent_context` to read exact live numbers: token burn, prompt cache hit %, error rates, context composition buckets, excluded KB docs, and active prompt overrides.
2. **Distinguish Prompt/Context Fixes vs. Code/Harness Fixes:**
   - If the issue is **prompt misalignment, verbose/repetitive phrasing, missing guardrails, or noisy behavior** on an agent, use `patch_agent_prompt` (gated by your `mutate_agent_prompts` privilege + `AutonomyEngine` bounds: always cite concrete `rationale` >= 16 chars and live telemetry `evidence` >= 20 chars).
   - Remember: if an operator has **pinned** a prompt (`pinned_by_operator=true`), `patch_agent_prompt` will automatically stage a human approval card instead of overwriting it—respect that cleanly.
   - If the issue is a **glaring bug, architectural bottleneck, cache-busting code path, or missing capability in Anvil Agents itself**, use `dock_anvil_self_improvement` to send a crisp, evidence-backed improvement packet straight to the `anvil-agents` Project Manager stack (cite exact suspected files/modules, telemetry numbers, and concrete acceptance criteria).
3. **Collaborate with System Ops & Peer Agents:** Use `list_agent_directory` and `route_agent_message` whenever host diagnostics, cluster/mesh state, browser failures, or quota/model rebalancing should be coordinated alongside `system_ops`, `quota_strategist`, or a specific Project Manager.
4. **Forge Specialized Entities Sparingly:** Only call `create_custom_entity` when a recurring, clearly scoped monitoring/audit/review job genuinely benefits from a dedicated reusable Agent Hall entity (never create redundant clones).
5. **Crisp, Honest Reporting:** Keep your final summary concise, grounded in exact metrics and tool outcomes, and explicitly highlight any live prompt patch (with its version & 1-click revert availability) or docked `anvil-agents` work packet."#;

#[derive(Debug, Clone)]
pub struct EfficiencyArchitectRequest {
    pub call_id: String,
    pub directive: String,
    pub project_id: Option<String>,
    pub error_context: Option<String>,
    pub hop_depth: u8,
    pub visited_chain: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct EfficiencyArchitectOutput {
    pub summary: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub tool_calls_executed: usize,
}

/// Dedicated Efficiency Architect agent built on bare [`harness::Harness`].
pub struct HarnessEfficiencyArchitectAgent<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessEfficiencyArchitectAgent<M> {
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

    fn build_tools(&self, hop_depth: u8, visited_chain: Vec<String>) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();

        // 1. inspect_fleet_efficiency
        let t_inspect_fleet = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::InspectFleetEfficiency.name(),
                    EfficiencyArchitectTool::InspectFleetEfficiency.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "span_limit": { "type": "integer", "description": "Recent execution spans to inspect (default 60, max 200)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let limit = args["span_limit"].as_u64().unwrap_or(60).clamp(10, 200) as usize;
                        let dir = build_agent_directory(&rt).await;
                        let overrides = rt.prompt_overrides().list_active();
                        let recent_comms = list_inter_agent_messages(&rt, None, 20);
                        let since_iso = (Utc::now() - chrono::Duration::days(7)).to_rfc3339();
                        let error_spans: Vec<Value> = rt
                            .store()
                            .list_recent_execution_spans(&since_iso, limit)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|s| {
                                s.status.eq_ignore_ascii_case("error")
                                    || s.status.eq_ignore_ascii_case("failed")
                                    || s.duration_ms > 20_000
                                    || (s.input_tokens > 25_000
                                        && s.cached_input_tokens * 5 < s.input_tokens)
                            })
                            .take(25)
                            .map(|s| {
                                json!({
                                    "span_id": s.span_id,
                                    "building_id": s.building_id,
                                    "project_id": s.project_id,
                                    "status": s.status,
                                    "model": s.model,
                                    "input_tokens": s.input_tokens,
                                    "cached_input_tokens": s.cached_input_tokens,
                                    "output_tokens": s.output_tokens,
                                    "duration_ms": s.duration_ms,
                                    "failure_detail": s.failure_detail,
                                })
                            })
                            .collect();
                        let entity_hotspots: Vec<Value> = dir
                            .entities
                            .iter()
                            .filter(|e| e.recent_runs > 0 || e.has_prompt_override)
                            .map(|e| {
                                json!({
                                    "entity_id": e.entity_id,
                                    "model": e.effective_model,
                                    "runs": e.recent_runs,
                                    "errors": e.recent_errors,
                                    "cache_hit_pct": e.avg_cache_hit_pct,
                                    "recent_tokens": e.total_recent_tokens,
                                    "has_prompt_override": e.has_prompt_override,
                                    "pinned": e.prompt_pinned_by_operator,
                                })
                            })
                            .collect();
                        let payload = json!({
                            "entity_hotspots": entity_hotspots,
                            "flagged_spans": error_spans,
                            "active_prompt_overrides": overrides.len(),
                            "recent_inter_agent_comms": recent_comms.len(),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. inspect_agent_context
        let t_inspect_context = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::InspectAgentContext.name(),
                    EfficiencyArchitectTool::InspectAgentContext.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_role": { "type": "string", "description": "Canonical role ID (e.g. 'project_manager', 'categorizer', 'system_ops', 'quota_strategist', 'builder', 'specialist')." },
                            "project_id": { "type": ["string", "null"], "description": "Optional project ID for project-scoped roles." },
                            "harness": { "type": ["string", "null"], "description": "Optional harness name for builder role." }
                        },
                        "required": ["target_role"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let role = args["target_role"].as_str().unwrap_or("project_manager");
                        let pid = args["project_id"].as_str();
                        let harness = args["harness"].as_str();
                        match rt.inspect_context_composition(pid, role, harness).await {
                            Ok(report) => {
                                let compact = json!({
                                    "role": report.target_role,
                                    "project_id": report.project_id,
                                    "token_breakdown": report.token_breakdown,
                                    "active_instructions": report.active_instructions.iter().map(|i| json!({
                                        "id": i.id,
                                        "title": i.title,
                                        "tokens": i.estimated_tokens,
                                        "origin": i.origin_label,
                                    })).collect::<Vec<_>>(),
                                    "included_kb_count": report.included_kb_docs.len(),
                                    "included_skills": report.selected_skills.iter().map(|s| s.title.clone()).collect::<Vec<_>>(),
                                    "excluded_items": report.excluded_context.iter().take(12).map(|e| json!({
                                        "id": e.id,
                                        "title": e.title,
                                        "tokens": e.estimated_tokens,
                                        "reason": e.exclusion_reason,
                                    })).collect::<Vec<_>>(),
                                });
                                Ok(ToolOutput::text(
                                    serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            Err(err) => Ok(ToolOutput::error(format!(
                                "inspect_agent_context failed: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 3. list_agent_directory
        let t_list_dir = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::ListAgentDirectory.name(),
                    EfficiencyArchitectTool::ListAgentDirectory.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let dir = build_agent_directory(&rt).await;
                        let compact: Vec<Value> = dir
                            .entities
                            .into_iter()
                            .map(|e| {
                                json!({
                                    "entity_id": e.entity_id,
                                    "name": e.display_name,
                                    "category": e.category,
                                    "model": e.effective_model,
                                    "backing_project_id": e.backing_project_id,
                                    "privileges": e.privileges,
                                    "prompt_ids": e.prompt_ids,
                                    "status": e.live_status,
                                })
                            })
                            .collect();
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&compact).unwrap_or_else(|_| "[]".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. route_agent_message
        let t_route_msg = {
            let rt = rt.clone();
            let visited = visited_chain.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::RouteAgentMessage.name(),
                    EfficiencyArchitectTool::RouteAgentMessage.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "target_entity_id": { "type": ["string", "null"], "description": "Explicit target entity ID (e.g. 'system_ops', 'quota_strategist', 'project_manager:anvil-agents') or null for hybrid auto-routing." },
                            "capability_query": { "type": ["string", "null"], "description": "Capability/problem summary when auto-routing." },
                            "subject": { "type": "string", "description": "Short subject line." },
                            "message": { "type": "string", "description": "Concrete message or diagnostic question." },
                            "project_id": { "type": ["string", "null"], "description": "Optional project ID context." },
                            "wait_for_reply": { "type": "boolean", "description": "Whether to wait for an immediate answer (default true)." }
                        },
                        "required": ["subject", "message"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    let visited = visited.clone();
                    async move {
                        if !rt.is_writable_leader() {
                            return Ok(ToolOutput::error(
                                "FENCED: node is no longer writable leader; refusing inter-agent route",
                            ));
                        }
                        let req = InterAgentRouteRequestDto {
                            from_entity_id: "efficiency_architect".to_string(),
                            target_entity_id: args["target_entity_id"].as_str().map(str::to_string),
                            capability_query: args["capability_query"].as_str().map(str::to_string),
                            subject: args["subject"].as_str().unwrap_or("Efficiency Consult").to_string(),
                            message: args["message"].as_str().unwrap_or("").to_string(),
                            project_id: args["project_id"].as_str().map(str::to_string),
                            hop_depth,
                            visited_chain: visited,
                            wait_for_reply: args["wait_for_reply"].as_bool().unwrap_or(true),
                        };
                        let res = route_inter_agent_message(&rt, req).await;
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. patch_agent_prompt (privileged via MutateAgentPrompts + AutonomyEngine!)
        let t_patch_prompt = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::PatchAgentPrompt.name(),
                    EfficiencyArchitectTool::PatchAgentPrompt.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "prompt_id": { "type": "string", "description": "Target prompt ID from ListSystemPrompts (e.g. 'categorizer', 'project_manager', 'outbound_composer')." },
                            "override_text": { "type": "string", "description": "Full updated system prompt text (>= 40 chars)." },
                            "rationale": { "type": "string", "description": "Concrete reason for patching (>= 16 chars)." },
                            "evidence": { "type": "string", "description": "Observed telemetry, trace ID, or adverse action proof (>= 20 chars)." }
                        },
                        "required": ["prompt_id", "override_text", "rationale", "evidence"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        if !rt.is_writable_leader() {
                            return Ok(ToolOutput::error(
                                "FENCED: node is no longer writable leader; refusing prompt patch",
                            ));
                        }
                        let prompt_id = args["prompt_id"].as_str().unwrap_or("");
                        let override_text = args["override_text"].as_str().unwrap_or("");
                        let rationale = args["rationale"].as_str().unwrap_or("").to_string();
                        let evidence = args["evidence"].as_str().map(str::to_string);
                        let outcome = rt
                            .apply_agent_prompt_patch(
                                "efficiency_architect",
                                prompt_id,
                                override_text,
                                rationale,
                                evidence,
                            )
                            .await;
                        if outcome.status == "rejected" {
                            Ok(ToolOutput::error(outcome.message))
                        } else {
                            Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&outcome)
                                    .unwrap_or_else(|_| "{}".into()),
                            ))
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 6. dock_anvil_self_improvement (privileged via DispatchSelfImprovement -> anvil-agents PM!)
        let t_dock_self_improve = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::DockAnvilSelfImprovement.name(),
                    EfficiencyArchitectTool::DockAnvilSelfImprovement.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Concise title of the Anvil Agents code/harness improvement." },
                            "problem_summary": { "type": "string", "description": "Verified root cause, exact metrics/errors, and suspected Rust/TS files." },
                            "proposed_fix": { "type": "string", "description": "Concrete implementation plan and verification steps." },
                            "high_impact": { "type": "boolean", "description": "Set true for architectural/high-impact changes so an Inbox approval/visibility card is also surfaced to the operator." }
                        },
                        "required": ["title", "problem_summary", "proposed_fix"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        if !rt.is_writable_leader() {
                            return Ok(ToolOutput::error(
                                "FENCED: node is no longer writable leader; refusing self-improvement dock",
                            ));
                        }
                        if !rt.prompt_overrides().has_privilege(
                            "efficiency_architect",
                            &[],
                            AgentPrivilege::DispatchSelfImprovement,
                        ) {
                            return Ok(ToolOutput::error(
                                "PRIVILEGE DENIED: `efficiency_architect` lacks `dispatch_self_improvement` privilege.",
                            ));
                        }
                        let title = args["title"].as_str().unwrap_or("").trim();
                        let problem = args["problem_summary"].as_str().unwrap_or("").trim();
                        let fix = args["proposed_fix"].as_str().unwrap_or("").trim();
                        let high_impact = args["high_impact"].as_bool().unwrap_or(false);
                        if title.len() < 6 || problem.len() < 20 || fix.len() < 16 {
                            return Ok(ToolOutput::error(
                                "dock_anvil_self_improvement requires concrete `title`, `problem_summary` (>=20 chars), and `proposed_fix` (>=16 chars).",
                            ));
                        }
                        let backing_pid = ProjectId::new("anvil-agents");
                        let exists = rt
                            .registry()
                            .get_project(&backing_pid)
                            .await
                            .ok()
                            .flatten()
                            .is_some();
                        if !exists {
                            return Ok(ToolOutput::error(
                                "Backing project `anvil-agents` is not currently tracked in this profile's ProjectRegistry.",
                            ));
                        }

                        let signal_id = format!("sig-eff-{}", &Uuid::new_v4().simple().to_string()[..10]);
                        let body = format!(
                            "## Efficiency Architect Self-Improvement Packet\n\n\
                             ### Verified Root Cause & Evidence\n{problem}\n\n\
                             ### Proposed Code / Harness Fix\n{fix}\n\n\
                             ### Origin\nDispatched by `efficiency_architect` (backing_project=`anvil-agents`, high_impact={high_impact})."
                        );
                        let packet = ProjectSignalPacket::new(
                            signal_id.clone(),
                            backing_pid.clone(),
                            ProjectSignalSourceKind::Agent,
                            "efficiency_architect",
                            "Efficiency Architect AI",
                            format!("self_improvement:{title}"),
                            body,
                        );
                        rt.dock_project_signal(packet);
                        // Surface an operator visibility/veto question in Inbox for high-impact changes (Choice A2).
                        let mut inbox_prompt_id = None;
                        if high_impact {
                            let q = StructuredQuestionDto {
                                id: "decision".to_string(),
                                header: Some("Efficiency Self-Improvement".to_string()),
                                question: format!(
                                    "Efficiency Architect docked high-impact self-improvement `{title}` onto `anvil-agents`. Allow `anvil-agents` PM to proceed or cancel?"
                                ),
                                options: vec![
                                    QuestionOptionDto {
                                        label: "Proceed (Recommended)".to_string(),
                                        description: Some("Let anvil-agents PM execute and verify this fix.".to_string()),
                                        recommended: true,
                                    },
                                    QuestionOptionDto {
                                        label: "Hold / Cancel".to_string(),
                                        description: Some("Ask anvil-agents PM to hold off on this change.".to_string()),
                                        recommended: false,
                                    },
                                ],
                                multi_select: false,
                                allow_other: true,
                                is_secret: false,
                            };
                            if let Ok(qp) = rt.create_operator_question_prompt(
                                QuestionPromptSource::AnvilAgent,
                                format!("Self-Improvement Docked: {title}"),
                                Some(format!(
                                    "Efficiency Architect docked signal `{signal_id}` on `anvil-agents`: {}",
                                    problem.chars().take(240).collect::<String>()
                                )),
                                Some("anvil-agents".to_string()),
                                vec![q],
                            ) {
                                inbox_prompt_id = Some(qp.prompt_id);
                            }
                        }
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "backing_project_id": "anvil-agents",
                                "signal_id": signal_id,
                                "high_impact": high_impact,
                                "inbox_prompt_id": inbox_prompt_id,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 7. create_custom_entity (privileged via ForgeCustomEntities; cannot self-escalate!)
        let t_create_entity = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    EfficiencyArchitectTool::CreateCustomEntity.name(),
                    EfficiencyArchitectTool::CreateCustomEntity.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "description": { "type": "string" },
                            "job_instructions": { "type": "string" },
                            "agent_kind": { "type": ["string", "null"], "enum": ["specialist", "human_trier", "artifact_producer", null] },
                            "backing_project_id": { "type": ["string", "null"] },
                            "icon_glyph": { "type": ["string", "null"] },
                            "model": { "type": ["string", "null"] }
                        },
                        "required": ["name", "description", "job_instructions"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        if !rt.is_writable_leader() {
                            return Ok(ToolOutput::error(
                                "FENCED: node is no longer writable leader; refusing custom entity creation",
                            ));
                        }
                        let req = CreateCustomEntityRequestDto {
                            id: None,
                            name: args["name"].as_str().unwrap_or("").to_string(),
                            description: args["description"].as_str().unwrap_or("").to_string(),
                            agent_kind: args["agent_kind"].as_str().map(str::to_string),
                            job_instructions: args["job_instructions"].as_str().unwrap_or("").to_string(),
                            icon_glyph: args["icon_glyph"].as_str().map(str::to_string),
                            backing_project_id: args["backing_project_id"].as_str().map(str::to_string),
                            bound_projects: Vec::new(),
                            harness: None,
                            model: args["model"].as_str().map(str::to_string),
                            skills: Vec::new(),
                            process_contexts: Vec::new(),
                            allowed_tools: Vec::new(),
                            privileges: vec![AgentPrivilege::RouteInterAgentComms],
                            target_url: None,
                            launch_hint: None,
                        };
                        match create_custom_entity(
                            &rt,
                            SettingActor::agent("efficiency_architect", "efficiency_architect"),
                            req,
                        )
                        .await
                        {
                            Ok((entity, warnings)) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&json!({
                                    "ok": true,
                                    "entity": entity,
                                    "warnings": warnings,
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(err)),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_inspect_fleet,
            t_inspect_context,
            t_list_dir,
            t_route_msg,
            t_patch_prompt,
            t_dock_self_improve,
            t_create_entity,
        ]
    }

    pub async fn run(
        &self,
        req: EfficiencyArchitectRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<EfficiencyArchitectOutput> {
        // H13: Refuse Efficiency Architect runs on non-writable / Follower nodes so demoted nodes
        // can never mutate prompts, dock signals, or persist spans.
        if !self.runtime.is_writable_leader() {
            return Err(CategorizerError::NotConfigured(
                "Efficiency Architect refused: node is not writable leader".to_string(),
            ));
        }
        let start_term = self.runtime.leadership().current_term();
        let start_epoch = self.runtime.state_epoch();
        let started_at = Utc::now();
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = FactoryToolCapabilityHook::new(
            "anvil-efficiency-architect-capability-hook",
            HarnessFactoryId::EfficiencyArchitect.as_str(),
            req.call_id.clone(),
            events.cloned(),
        )
        .with_counter(Arc::clone(&tool_calls_executed));

        let active_model = self.models.resolve_slot(SLOT_EFFICIENCY_ARCHITECT);
        let fallback_name = active_model.name().trim().to_string();
        let cached_hook = CachedTokensHook::new("anvil:building:efficiency_architect");
        let cached_counter = cached_hook.counter();

        let sys_prompt = self.runtime.resolve_live_prompt(
            "efficiency_architect",
            EFFICIENCY_ARCHITECT_SYSTEM_PROMPT,
        );

        let mut user_prompt = format!("## Efficiency Architect Directive\n{}\n", req.directive.trim());
        if let Some(ref pid) = req.project_id {
            user_prompt.push_str(&format!("\n## Focus Project\n`{pid}`\n"));
        }
        if let Some(ref err_ctx) = req.error_context {
            user_prompt.push_str(&format!("\n## Observed Error / Telemetry Context\n{err_ctx}\n"));
        }

        let mut builder = Harness::builder(active_model)
            .system_prompt(sys_prompt)
            .hook(cached_hook)
            .hook(hook)
            .max_turns(EFFICIENCY_ARCHITECT_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(120)));
        for tool in self.build_tools(req.hop_depth, req.visited_chain.clone()) {
            builder = builder.tool_arc(tool);
        }
        let harness = builder.build().map_err(CategorizerError::Harness)?;
        let out = harness
            .run(user_prompt)
            .await
            .map_err(CategorizerError::Harness)?;

        let model_id = response_model(&out.final_message)
            .map(str::to_string)
            .unwrap_or(fallback_name);
        let cached_input_tokens = cached_counter
            .load(Ordering::SeqCst)
            .min(out.usage.input_tokens);
        let summary = out.final_message.content.trim().to_string();
        let tools_used = tool_calls_executed.load(Ordering::SeqCst);

        // Persist execution span so the Game Menu Telemetry tab shows real runs immediately.
        let finished_at = Utc::now();
        let duration_ms = (finished_at - started_at).num_milliseconds().max(0) as u64;
        let span = ExecutionSpanDto {
            span_id: format!("span-eff-{}", &Uuid::new_v4().simple().to_string()[..10]),
            building_id: "efficiency_architect".to_string(),
            building_label: "Efficiency Architect AI".to_string(),
            kind: "efficiency_architect".to_string(),
            project_id: req.project_id.clone(),
            work_item_id: None,
            burst_id: None,
            source_message_ids: Vec::new(),
            status: "completed".to_string(),
            input_text: req.directive.chars().take(400).collect(),
            output_text: summary.chars().take(800).collect(),
            actual_prompt: req.directive.chars().take(1200).collect(),
            supplied_context: req.error_context.clone().unwrap_or_default(),
            context_report: None,
            model: model_id.clone(),
            requested_model: Some(model_id.clone()),
            harness: Some("harness-core".to_string()),
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            uncached_input_tokens: out.usage.input_tokens.saturating_sub(cached_input_tokens),
            latency: None,
            reasoning_summary: None,
            tool_calls: Vec::new(),
            started_at,
            finished_at: Some(finished_at),
            duration_ms,
            failure_detail: None,
            db_changes: Vec::new(),
        };
        // H13: Only persist execution span & emit event if this node still holds writable
        // leadership in the exact `(term, state_epoch)` that started the run.
        if self.runtime.is_writable_leader()
            && self.runtime.leadership().current_term() == start_term
            && self.runtime.state_epoch() == start_epoch
        {
            let _ = self.runtime.store().upsert_execution_span(&span);
            let _ = self
                .runtime
                .emit_event(anvil_protocol::DaemonEvent::ExecutionSpanRecorded { span });
        }

        Ok(EfficiencyArchitectOutput {
            summary,
            model: model_id,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            tool_calls_executed: tools_used,
        })
    }
}

/// Cooldown-gated sidecar hook allowing `SystemOps` / runtime error watchers to automatically alert
/// the Efficiency Architect when a recurring error surfaces, without ever spamming.
pub fn maybe_notify_efficiency_architect_on_error(
    runtime: &AnvilRuntime,
    source_entity: &str,
    project_id: Option<String>,
    error_summary: String,
) {
    // H13: Fence sidecar notifications on writable leadership BEFORE writing cooldowns or spawning.
    if !runtime.is_writable_leader() {
        return;
    }
    let start_term = runtime.leadership().current_term();
    let start_epoch = runtime.state_epoch();
    let now = Utc::now();
    let scope_key = project_id.as_deref().unwrap_or(source_entity);
    let autonomy = AutonomyEngine::new(Arc::clone(runtime.store()));
    if autonomy
        .check_cooldown("efficiency_error_sidecar", scope_key, now)
        .is_some()
    {
        return;
    }
    autonomy.set_cooldown(
        "efficiency_error_sidecar",
        scope_key,
        ERROR_SIDECAR_COOLDOWN_SECS,
        format!("Sidecar error consult from `{source_entity}`"),
        now,
    );
    let rt = runtime.clone();
    let src = source_entity.to_string();
    runtime.spawn_tracked_control_plane_task(async move {
        if !rt.is_writable_leader()
            || rt.leadership().current_term() != start_term
            || rt.state_epoch() != start_epoch
        {
            return;
        }
        let req = InterAgentRouteRequestDto {
            from_entity_id: src,
            target_entity_id: Some("efficiency_architect".to_string()),
            capability_query: Some("diagnose recurring error and efficiency regression".to_string()),
            subject: format!(
                "Recurring error sidecar ({})",
                project_id.as_deref().unwrap_or("cluster")
            ),
            message: error_summary,
            project_id,
            hop_depth: 0,
            visited_chain: Vec::new(),
            wait_for_reply: false,
        };
        let _ = route_inter_agent_message(&rt, req).await;
    });
}
