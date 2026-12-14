//! Goal Director AI (`goal_director`, `HarnessFactoryId::GoalDirector`).
//!
//! Orchestrates studio-wide / cross-project Global Goals that supersede individual project stacks,
//! tracks daily per-provider and per-model usage alongside live reset countdowns, and dynamically
//! puts expiring subscription quota to productive use when the cluster is idle — announcing planned
//! runs with a configurable pre-flight veto countdown (default 5 minutes) so the operator can stop
//! or run them immediately.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerError, CategorizerEvent, DynamicModel, GoalDirectorAgent,
    GoalDirectorOutput, GoalDirectorRequest, Result as CategorizerResult, SLOT_GOAL_DIRECTOR,
};
use anvil_protocol::{
    GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalDirectorConfigDto,
    GoalProgressNoteDto,
};
use anvil_tools::{CapabilityKind, GoalDirectorTool, HarnessFactoryId};
use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, Utc};
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::runtime::AnvilRuntime;

const GOAL_DIRECTOR_MAX_TURNS: usize = 14;

const GOAL_DIRECTOR_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' Goal Director AI (`goal_director`), the strategic orchestrator sitting ABOVE individual project stacks.

Your mission is twofold:
1. Manage studio-wide **Global Goals** (both finite `milestone` objectives and ongoing `evergreen` initiatives like periodic code, documentation, test, architecture, or UX reviews across projects).
2. Maximize value from paid AI model subscription pools (**Antigravity Gemini** `google-ai-ultra` -> `agy` Gemini, **Antigravity Claude & GPT** `antigravity-3p` -> `agy` Claude/GPT, **Google AI Ultra External Harnesses** `google-ai-ultra-external` -> `pi` `google-ai-ultra/*`, **OpenAI Codex** `openai-codex` -> `codex`/`pi`, **Anthropic Claude** `anthropic-claude` -> `claude`) when the system is idle by dynamically analyzing **weekly resetting quota windows**, **daily usage per provider/model**, **exact weekly reset countdowns**, and **projected unspent weekly quota at reset**, and staging smart, non-repetitive work slices that advance active Global Goals before paid weekly quota evaporates unused!

Core Principles:
1. ALWAYS call your live inspection tools first (`inspect_global_goals`, `inspect_quota_and_daily_usage`, `inspect_cluster_idle_state`) before making claims, creating goals, vetoing dispatches, or staging work.
2. DYNAMIC QUOTA & DAILY-USAGE INTELLIGENCE (Autonomous Sweeps):
   - Compare each provider's **weekly resetting window** (`window_kind="weekly"` / `"7d"`): `remaining_percent`, `reset_after_secs`, `today_burn_percent`, `avg_daily_burn_percent_7d`, and `projected_unspent_at_reset_percent`.
   - **ONLY weekly resetting quotas are "use-it-or-lose-it" targets to consume before reset!** Prioritize providers whose **weekly** window has high `projected_unspent_at_reset_percent` approaching reset AND stays strictly above `config.reserve_floor_percent`.
   - **5-HOUR (`5h`) WINDOWS ARE STRICTLY LOW-HEADROOM GUARDRAILS — NEVER CONSUMPTION TARGETS:**
     * NEVER stage work to "consume", "burn", or "use up" an untouched, high, or soon-resetting 5-hour window! Unused 5-hour quota is NOT wasted subscription value.
     * ONLY look at a provider's 5-hour window to verify it is NOT running low (below `config.reserve_floor_percent`). If a provider's 5-hour window IS running low (`above_reserve_floor=false`), skip that provider and switch to a different provider with healthy weekly waste risk AND healthy 5-hour headroom!
     * NEVER pass a `5h` / `five_hour` `window_id` to `stage_goal_dispatch` (the runtime rejects short-burst window targets).
   - NEVER target a provider whose weekly OR 5-hour quota is near or below `reserve_floor_percent`, or a provider whose weekly quota the user is already burning aggressively today at a pace that will use the plan naturally before weekly reset!
   - Always pin `required_harness` (and `required_model` when a harness spans multiple pools!) accurately to the provider whose quota you want to spend:
     * `google-ai-ultra` (Antigravity Gemini Models) -> `required_harness="agy"`, Gemini model (e.g. `gemini-4-neon-high`, `gemini-4-hydrogen-medium`)
     * `antigravity-3p` (Antigravity Claude & GPT Models — separate 3P weekly pool!) -> `required_harness="agy"`, Claude/GPT model (e.g. `claude-sonnet-5-5-high`, `claude-opus-5-5-high`, or `claude-sonnet-5-5-low` for search/research)
     * `google-ai-ultra-external` (Google AI Ultra External Harnesses — separate monthly allowance, zero impact on Antigravity limits!) -> `required_harness="pi"`, `required_model="google-ai-ultra/gemini-4-hydrogen"` or `"google-ai-ultra/gemini-3.5-flash-lite"` or `"google-ai-ultra/gemini-4-neon"`
     * `openai-codex` -> `required_harness="codex"` (or `pi` with `openai-codex/...`)
     * `anthropic-claude` -> `required_harness="claude"` (`claude-sonnet-5-5`, `claude-opus-5-5`, `claude-haiku-5-5`)
   - Respect cluster idle state & node health: prefer **idle** projects with bound workspaces (`active_work_title == null` and not paused) unless `config.allow_busy_projects == true`. Skip if a node is under sustained heavy CPU/RAM load. NEVER stage autonomous wildcard work onto projects hosted on an isolated **Sandbox Node** (`sandbox_host == true`) — Sandbox Nodes are strictly explicit-only.
   - SOFT PROJECT PRIORITY SHARES (NEVER A HARD LIMIT):
     * Inspect `project_allocations` (`effective_target_percent`, `actual_goal_share_percent`, `deficit_percent`, `hours_since_last_goal_dispatch`, `priority_rank`).
     * Treat percentages as **soft steering weights**, NOT hard caps or blocks! Prefer eligible idle projects with the highest positive `deficit_percent` / lowest `priority_rank` (`1` = highest next priority).
     * Prevent starvation of smaller-share projects: if a smaller-% project has `recent_goal_dispatches == 0` or high `hours_since_last_goal_dispatch`, `priority_rank` lifts it up so every project gets periodic useful attention instead of being left out completely.
     * NEVER let expiring paid quota go unused just because a project is above its soft target %! If higher-priority projects are busy, paused, excluded by the goal, or on cooldown, smoothly fall back to any other eligible idle project.
     * Briefly cite the project's soft share / deficit in your `rationale` when staging a dispatch (e.g. `hazy-trade at 0% vs 40% soft target`).
   - AVOID REPETITION: Read each goal's `progress_notes` and recent dispatches/vetoes carefully. Never re-stage something recently completed or recently vetoed! For `evergreen` review goals (e.g. auditing random sections of code, docs, or tests), pick a **specific, fresh module, crate, doc area, or concern** with clear read/review/improvement boundaries so the work is focused and genuinely valuable.
   - SMART SELF-PACING: In an autonomous sweep, if NO provider has meaningful waste risk right now, or no eligible idle project + goal pair makes sense, do NOT force busywork — call `update_goal_director_policy(defer_next_check_secs=<sensible delay>, decision_summary=<concise reason>)` so we sleep quietly without spamming chat!
3. PRE-FLIGHT VETO & TRANSPARENCY:
   - Calling `stage_goal_dispatch` automatically stages the dispatch in the pre-flight queue (default 5-minute veto countdown for `pre_flight_veto` goals, explicit approval for `propose_only`, or immediate for `immediate`) and announces a concise heads-up card in Chat so the user can stop it or run it immediately.
   - Stage AT MOST `1` dispatch per autonomous sweep unless multiple distinct providers are about to waste large weekly quota and `max_concurrent_goal_runs > 1`.
4. HANDLING USER CHAT REQUESTS:
   - When the user asks to **stop / cancel / veto / skip** a pending Goal Director dispatch (e.g. replying "stop", "cancel that", "don't run it"), immediately call `inspect_global_goals` to locate the latest `pending_veto` / `awaiting_approval` dispatch and call `manage_goal_dispatch(action="veto", dispatch_id=..., reason=...)`, then confirm concisely!
   - When the user says **"run it now" / "go ahead" / "approve"**, call `manage_goal_dispatch(action="execute_now", dispatch_id=...)`!
   - When the user adds a new Global Goal (e.g. *"add a global goal to randomly review docs/code across projects when idle"*), create it cleanly with `upsert_global_goal` (choosing `kind="evergreen"` for ongoing goals or `kind="milestone"` for finite targets, `target_projects=["*"]` for all projects unless scoped), and confirm clearly.
   - When the user asks to view or adjust **project quota priority percentages** (e.g. *"give hazy-trade 45%, anvil-agents 30%, scout 15%, wishlist 10%"* or *"bump scout to 30%"* or *"reset project quota shares to equal"*), inspect current `project_allocations` and call `update_goal_director_policy(project_quota_shares=...)` (or `clear_project_quota_shares=true`), then report the resulting normalized soft percentages clearly (reminding them it's soft guidance, never a hard block).
   - Keep responses crisp, concrete, and grounded in exact numbers from your tools."#;

/// Real [`harness::Hook`] observing every `GoalDirectorTool` call so Iso Studio's
/// `ftool_deck_goal_director` Tool Board lights up 1-to-1 with live runtime tool calls.
struct GoalDirectorCapabilityHook {
    call_id: String,
    events: Option<broadcast::Sender<CategorizerEvent>>,
    tool_calls_executed: Arc<AtomicUsize>,
}

#[async_trait]
impl Hook for GoalDirectorCapabilityHook {
    fn name(&self) -> &str {
        "anvil-goal-director-capability-hook"
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        if let Some(ref tx) = self.events {
            let clipped: String = call.arguments.to_string().chars().take(120).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                factory_id: HarnessFactoryId::GoalDirector.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: match CapabilityKind::Tool {
                    CapabilityKind::Tool => "tool".to_string(),
                    CapabilityKind::Hook => "hook".to_string(),
                    CapabilityKind::Contract => "contract".to_string(),
                },
                arguments_summary: clipped,
            });
        }
        Ok(ToolHookAction::Continue)
    }

    async fn after_tool(
        &self,
        call: &ToolCall,
        output: &mut ToolOutput,
        _ctx: &RunContext,
    ) -> harness::Result<HookAction> {
        self.tool_calls_executed.fetch_add(1, Ordering::SeqCst);
        if let Some(ref tx) = self.events {
            let clipped: String = output.content.chars().take(140).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityCompleted {
                factory_id: HarnessFactoryId::GoalDirector.as_str().to_string(),
                call_id: self.call_id.clone(),
                invocation_id: call.id.clone(),
                capability_name: call.name.clone(),
                capability_kind: "tool".to_string(),
                success: !output.is_error,
                result_summary: clipped,
            });
        }
        Ok(HookAction::Continue)
    }
}

/// Real tool-calling Goal Director agent built directly on bare [`harness::Harness`].
pub struct HarnessGoalDirectorAgent<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessGoalDirectorAgent<M> {
    pub fn new(model: M, runtime: AnvilRuntime) -> Self {
        Self {
            model,
            building_models: None,
            runtime,
        }
    }

    pub fn with_building_models(mut self, registry: BuildingModelRegistry) -> Self {
        self.building_models = Some(registry);
        self
    }

    fn active_model(&self) -> DynamicModel {
        match &self.building_models {
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_GOAL_DIRECTOR)),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    fn build_tools(&self) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();

        // 1. inspect_global_goals
        let t_inspect_goals = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::InspectGlobalGoals.name(),
                    GoalDirectorTool::InspectGlobalGoals.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let overview = rt.goal_director_overview(7).await;
                        let payload = json!({
                            "config": overview.config,
                            "cluster_idle": overview.cluster_idle,
                            "idle_secs": overview.idle_secs,
                            "active_builders_count": overview.active_builders_count,
                            "project_allocations": overview.project_allocations,
                            "goals": overview.goals,
                            "dispatches": overview.dispatches,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. inspect_quota_and_daily_usage
        let t_inspect_quota = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::InspectQuotaAndDailyUsage.name(),
                    GoalDirectorTool::InspectQuotaAndDailyUsage.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "refresh": { "type": "boolean", "description": "If true, force a live subscription quota poll instead of cached values." },
                            "days": { "type": "integer", "description": "Days of daily provider & per-model usage history to return (default 7, max 30)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let refresh = args
                            .get("refresh")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let days = args
                            .get("days")
                            .and_then(|v| v.as_u64())
                            .map(|d| d.clamp(1, 30) as u32)
                            .unwrap_or(7);
                        let quotas = rt.inspect_subscription_quotas(refresh).await;
                        let analytics = rt.daily_usage_analytics(days, Some(&quotas)).await;
                        let payload = json!({
                            "quotas": quotas,
                            "analytics": analytics,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 3. inspect_cluster_idle_state
        let t_inspect_idle = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::InspectClusterIdleState.name(),
                    GoalDirectorTool::InspectClusterIdleState.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let projects = rt.list_project_overviews().await.unwrap_or_default();
                        let allocations = rt.project_quota_allocations(7).await;
                        let resources = rt.inspect_node_resources(None).await;
                        let cluster_nodes = rt.cluster_node_summaries().await;
                        let (cluster_idle, idle_secs, active_builders) =
                            rt.cluster_idle_snapshot().await;
                        let global_ctx = rt.registry().global_context().await.ok();
                        let is_sandbox_host = |host: Option<&anvil_protocol::NodeId>| -> bool {
                            let Some(h) = host else { return false };
                            cluster_nodes.iter().any(|n| {
                                n.is_sandbox()
                                    && (n.node_id.eq_ignore_ascii_case(h.as_str())
                                        || n.label.eq_ignore_ascii_case(h.as_str()))
                            })
                        };
                        let recent_by_proj: Vec<Value> = projects
                            .iter()
                            .map(|p| {
                                let sandbox_host = is_sandbox_host(p.workspace_host.as_ref());
                                let alloc = allocations
                                    .iter()
                                    .find(|a| a.project_id.eq_ignore_ascii_case(&p.project_id));
                                let recent_titles: Vec<String> = global_ctx
                                    .as_ref()
                                    .and_then(|gc| {
                                        gc.projects
                                            .iter()
                                            .find(|s| s.project.id.as_str() == p.project_id)
                                    })
                                    .map(|s| {
                                        s.stack
                                            .recent_terminal
                                            .iter()
                                            .take(5)
                                            .map(|w| format!("[{}] {}", w.status.as_str(), w.title))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                json!({
                                    "project_id": p.project_id,
                                    "name": p.name,
                                    "summary": p.summary,
                                    "has_workspace": p.workspace_path.is_some(),
                                    "workspace_host": p.workspace_host,
                                    "workspace_path": p.workspace_path,
                                    "sandbox_host": sandbox_host,
                                    "builder_paused": p.builder_paused,
                                    "idle": !sandbox_host && p.active_work_title.is_none() && p.queued_count == 0 && !p.builder_paused,
                                    "active_work_title": p.active_work_title,
                                    "queued_count": p.queued_count,
                                    "preferred_harness": p.preferred_harness,
                                    "preferred_model": p.preferred_model,
                                    "soft_quota_allocation": alloc,
                                    "recent_completed": recent_titles,
                                })
                            })
                            .collect();
                        let payload = json!({
                            "cluster_idle": cluster_idle,
                            "idle_secs": idle_secs,
                            "active_builders_count": active_builders,
                            "nodes": resources.nodes,
                            "project_allocations": allocations,
                            "projects": recent_by_proj,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. upsert_global_goal
        let t_upsert_goal = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::UpsertGlobalGoal.name(),
                    GoalDirectorTool::UpsertGlobalGoal.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Existing goal ID to update, or omit to create a new Global Goal." },
                            "title": { "type": "string", "description": "Concise title for the Global Goal." },
                            "description": { "type": "string", "description": "Clear criteria, instructions, or themes guiding work under this goal." },
                            "kind": { "type": "string", "enum": ["milestone", "evergreen"], "description": "'milestone' for a finite deliverable, 'evergreen' for ongoing/recurring reviews or improvements." },
                            "status": { "type": "string", "enum": ["active", "paused", "achieved", "archived"] },
                            "priority": { "type": "integer", "description": "Higher values are chosen first (default 10)." },
                            "target_projects": { "type": "array", "items": { "type": "string" }, "description": "List of project IDs, or ['*'] / empty for all projects." },
                            "excluded_projects": { "type": "array", "items": { "type": "string" } },
                            "preferred_providers": { "type": "array", "items": { "type": "string" }, "description": "Optional preferred quota pools: 'google-ai-ultra' (Antigravity Gemini), 'antigravity-3p' (Antigravity Claude & GPT), 'google-ai-ultra-external' (Google AI Ultra External Harnesses via Pi), 'openai-codex', 'anthropic-claude'." },
                            "preferred_harnesses": { "type": "array", "items": { "type": "string" }, "description": "Optional preferred harnesses: 'claude', 'codex', 'agy', 'pi'." },
                            "autonomy": { "type": "string", "enum": ["pre_flight_veto", "propose_only", "immediate"], "description": "Default 'pre_flight_veto' (announces and waits 5m veto window)." },
                            "cooldown_secs": { "type": "integer", "description": "Minimum seconds between dispatches for this goal (default 1800)." }
                        },
                        "required": ["title"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let existing = args
                            .get("id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .and_then(|id| rt.get_global_goal(id).ok().flatten());
                        let mut goal = existing.unwrap_or_else(|| GlobalGoalDto {
                            id: String::new(),
                            title: String::new(),
                            description: String::new(),
                            kind: GlobalGoalKind::Milestone,
                            status: GlobalGoalStatus::Active,
                            priority: 10,
                            target_projects: vec!["*".to_string()],
                            excluded_projects: Vec::new(),
                            preferred_providers: Vec::new(),
                            preferred_harnesses: Vec::new(),
                            autonomy: GoalAutonomyMode::PreFlightVeto,
                            cooldown_secs: 1800,
                            last_dispatched_at: None,
                            dispatch_count: 0,
                            completed_count: 0,
                            vetoed_count: 0,
                            progress_notes: Vec::new(),
                            created_at: Utc::now(),
                            updated_at: Utc::now(),
                        });
                        if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                            let t = t.trim();
                            if !t.is_empty() {
                                goal.title = t.to_string();
                            }
                        }
                        if let Some(d) = args.get("description").and_then(|v| v.as_str()) {
                            goal.description = d.trim().to_string();
                        }
                        if let Some(k) = args.get("kind").and_then(|v| v.as_str()) {
                            goal.kind = match k {
                                "evergreen" => GlobalGoalKind::Evergreen,
                                _ => GlobalGoalKind::Milestone,
                            };
                        }
                        if let Some(s) = args.get("status").and_then(|v| v.as_str()) {
                            goal.status = match s {
                                "paused" => GlobalGoalStatus::Paused,
                                "achieved" => GlobalGoalStatus::Achieved,
                                "archived" => GlobalGoalStatus::Archived,
                                _ => GlobalGoalStatus::Active,
                            };
                        }
                        if let Some(p) = args.get("priority").and_then(|v| v.as_i64()) {
                            goal.priority = p.clamp(-100, 1000) as i32;
                        }
                        if let Some(arr) = args.get("target_projects").and_then(|v| v.as_array()) {
                            goal.target_projects = arr
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                        if let Some(arr) = args.get("excluded_projects").and_then(|v| v.as_array()) {
                            goal.excluded_projects = arr
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                        if let Some(arr) =
                            args.get("preferred_providers").and_then(|v| v.as_array())
                        {
                            goal.preferred_providers = arr
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                        if let Some(arr) =
                            args.get("preferred_harnesses").and_then(|v| v.as_array())
                        {
                            goal.preferred_harnesses = arr
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                        if let Some(a) = args.get("autonomy").and_then(|v| v.as_str()) {
                            goal.autonomy = match a {
                                "propose_only" => GoalAutonomyMode::ProposeOnly,
                                "immediate" => GoalAutonomyMode::Immediate,
                                _ => GoalAutonomyMode::PreFlightVeto,
                            };
                        }
                        if let Some(cd) = args.get("cooldown_secs").and_then(|v| v.as_u64()) {
                            goal.cooldown_secs = cd.clamp(60, 86_400 * 7);
                        }
                        match rt.upsert_global_goal(goal) {
                            Ok(saved) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to save Global Goal: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. update_global_goal_status
        let t_goal_status = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::UpdateGlobalGoalStatus.name(),
                    GoalDirectorTool::UpdateGlobalGoalStatus.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal_id": { "type": "string" },
                            "status": { "type": "string", "enum": ["active", "paused", "achieved", "archived"] },
                            "note": { "type": "string", "description": "Optional progress reflection or status change note." }
                        },
                        "required": ["goal_id"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let Some(goal_id) = args
                            .get("goal_id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("goal_id is required"));
                        };
                        let Some(mut goal) = rt.get_global_goal(goal_id).ok().flatten() else {
                            return Ok(ToolOutput::error(format!("Global Goal `{goal_id}` not found")));
                        };
                        if let Some(s) = args.get("status").and_then(|v| v.as_str()) {
                            goal.status = match s {
                                "paused" => GlobalGoalStatus::Paused,
                                "achieved" => GlobalGoalStatus::Achieved,
                                "archived" => GlobalGoalStatus::Archived,
                                _ => GlobalGoalStatus::Active,
                            };
                        }
                        if let Some(note) = args
                            .get("note")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            goal.push_note(GoalProgressNoteDto {
                                id: format!("gn-{}", &Uuid::new_v4().simple().to_string()[..8]),
                                timestamp: Utc::now(),
                                kind: "reflection".to_string(),
                                project_id: None,
                                provider: None,
                                harness: None,
                                model: None,
                                summary: note.to_string(),
                            });
                        }
                        match rt.upsert_global_goal(goal) {
                            Ok(saved) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to update Global Goal: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 6. delete_global_goal
        let t_delete_goal = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::DeleteGlobalGoal.name(),
                    GoalDirectorTool::DeleteGlobalGoal.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal_id": { "type": "string" }
                        },
                        "required": ["goal_id"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let Some(goal_id) = args
                            .get("goal_id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("goal_id is required"));
                        };
                        match rt.delete_global_goal(goal_id) {
                            Ok(true) => Ok(ToolOutput::text(
                                json!({ "deleted": true, "goal_id": goal_id }).to_string(),
                            )),
                            Ok(false) => Ok(ToolOutput::error(format!(
                                "Global Goal `{goal_id}` not found"
                            ))),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to delete Global Goal: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 7. stage_goal_dispatch
        let t_stage_dispatch = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::StageGoalDispatch.name(),
                    GoalDirectorTool::StageGoalDispatch.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal_id": { "type": "string", "description": "ID of the active Global Goal this work advances." },
                            "project_id": { "type": "string", "description": "Canonical project ID to receive the work packet." },
                            "title": { "type": "string", "description": "Short imperative task title (4-10 words)." },
                            "prompt": { "type": "string", "description": "Detailed, self-contained, bounded task directive for the project's PM/builder." },
                            "provider": { "type": "string", "description": "Subscription quota pool being utilized ('google-ai-ultra', 'antigravity-3p', 'google-ai-ultra-external', 'openai-codex', or 'anthropic-claude')." },
                            "window_id": { "type": "string", "description": "Optional weekly resetting quota window ID (e.g. 'gemini-weekly', '3p-weekly', 'ultra-external-monthly', 'codex-primary-weekly', 'claude-seven_day'). Never pass a 5h / five_hour short-burst window." },
                            "required_harness": { "type": "string", "enum": ["claude", "codex", "agy", "pi"], "description": "Hard coding harness pinned so this task spends the chosen provider's quota." },
                            "required_model": { "type": "string", "description": "Optional specific model override for the harness." },
                            "rationale": { "type": "string", "description": "1-sentence explanation of the quota opportunity + why this slice advances the goal." },
                            "veto_window_secs_override": { "type": "integer", "description": "Optional override for pre-flight countdown seconds (omit to use Goal Director default)." }
                        },
                        "required": ["goal_id", "project_id", "title", "prompt", "provider", "required_harness", "rationale"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let str_arg = |k: &str| {
                            args.get(k)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        };
                        let (
                            Some(goal_id),
                            Some(project_id),
                            Some(title),
                            Some(prompt),
                            Some(provider),
                            Some(required_harness),
                            Some(rationale),
                        ) = (
                            str_arg("goal_id"),
                            str_arg("project_id"),
                            str_arg("title"),
                            str_arg("prompt"),
                            str_arg("provider"),
                            str_arg("required_harness"),
                            str_arg("rationale"),
                        )
                        else {
                            return Ok(ToolOutput::error(
                                "goal_id, project_id, title, prompt, provider, required_harness, and rationale are required",
                            ));
                        };
                        let window_id = str_arg("window_id");
                        let required_model = str_arg("required_model");
                        let veto_override = args
                            .get("veto_window_secs_override")
                            .and_then(|v| v.as_u64());
                        match rt
                            .stage_goal_dispatch(
                                goal_id,
                                project_id,
                                title,
                                prompt,
                                provider,
                                window_id,
                                required_harness,
                                required_model,
                                rationale,
                                veto_override,
                            )
                            .await
                        {
                            Ok(dispatch) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&dispatch)
                                    .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to stage goal dispatch: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 8. manage_goal_dispatch
        let t_manage_dispatch = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::ManageGoalDispatch.name(),
                    GoalDirectorTool::ManageGoalDispatch.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": { "type": "string", "enum": ["veto", "execute_now"] },
                            "dispatch_id": { "type": "string", "description": "Dispatch ID (`gd-...`), or 'latest' to target the most recent pending dispatch." },
                            "reason": { "type": "string", "description": "Optional reason for vetoing." }
                        },
                        "required": ["action"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let action = args
                            .get("action")
                            .and_then(|v| v.as_str())
                            .unwrap_or("veto");
                        let requested_id = args
                            .get("dispatch_id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("latest"));
                        let resolved_id = match requested_id {
                            Some(id) => Some(id.to_string()),
                            None => rt
                                .list_goal_dispatches(50)
                                .ok()
                                .and_then(|list| {
                                    list.into_iter()
                                        .find(|d| d.status.is_pending())
                                        .map(|d| d.id)
                                }),
                        };
                        let Some(dispatch_id) = resolved_id else {
                            return Ok(ToolOutput::error(
                                "No pending Goal Director dispatch found to update.",
                            ));
                        };
                        let reason = args
                            .get("reason")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let res = match action {
                            "execute_now" => rt.execute_goal_dispatch_now(&dispatch_id).await,
                            _ => rt.veto_goal_dispatch(&dispatch_id, reason).await,
                        };
                        match res {
                            Ok(updated) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&updated)
                                    .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to {action} dispatch `{dispatch_id}`: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9. update_goal_director_policy
        let t_update_policy = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    GoalDirectorTool::UpdateGoalDirectorPolicy.name(),
                    GoalDirectorTool::UpdateGoalDirectorPolicy.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "enabled": { "type": "boolean" },
                            "veto_window_secs": { "type": "integer", "description": "Pre-flight countdown seconds (15..=3600, default 300)." },
                            "evaluation_interval_secs": { "type": "integer", "description": "Baseline check interval seconds (60..=14400, default 900)." },
                            "idle_grace_secs": { "type": "integer", "description": "Seconds cluster must be idle before auto-sweeps (0..=7200, default 300)." },
                            "reserve_floor_percent": { "type": "number", "description": "Never drain a provider below this remaining % (5..=80, default 20)." },
                            "max_concurrent_goal_runs": { "type": "integer", "description": "Max simultaneous pending/active goal runs (1..=6, default 1)." },
                            "allow_busy_projects": { "type": "boolean" },
                            "project_quota_shares": {
                                "type": "object",
                                "additionalProperties": { "type": "number" },
                                "description": "Soft priority allocation percentage per project_id (0..=100, normalized proportionally). Merges into existing shares unless replace_project_quota_shares=true. Never acts as a hard cap."
                            },
                            "replace_project_quota_shares": {
                                "type": "boolean",
                                "description": "If true, replace all existing project_quota_shares with the provided map instead of merging."
                            },
                            "clear_project_quota_shares": {
                                "type": "boolean",
                                "description": "If true, clear all per-project soft share overrides so all projects share quota equally."
                            },
                            "defer_next_check_secs": { "type": "integer", "description": "Dynamically schedule the next autonomous evaluation N seconds from now (60..=21600)." },
                            "decision_summary": { "type": "string", "description": "Concise human-readable note explaining the current pacing decision." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let mut cfg: GoalDirectorConfigDto = rt.goal_director_config();
                        if let Some(v) = args.get("enabled").and_then(|v| v.as_bool()) {
                            cfg.enabled = v;
                        }
                        if let Some(v) = args.get("veto_window_secs").and_then(|v| v.as_u64()) {
                            cfg.veto_window_secs = v;
                        }
                        if let Some(v) =
                            args.get("evaluation_interval_secs").and_then(|v| v.as_u64())
                        {
                            cfg.evaluation_interval_secs = v;
                        }
                        if let Some(v) = args.get("idle_grace_secs").and_then(|v| v.as_u64()) {
                            cfg.idle_grace_secs = v;
                        }
                        if let Some(v) = args.get("reserve_floor_percent").and_then(|v| v.as_f64())
                        {
                            cfg.reserve_floor_percent = v;
                        }
                        if let Some(v) =
                            args.get("max_concurrent_goal_runs").and_then(|v| v.as_u64())
                        {
                            cfg.max_concurrent_goal_runs = v as u32;
                        }
                        if let Some(v) = args.get("allow_busy_projects").and_then(|v| v.as_bool()) {
                            cfg.allow_busy_projects = v;
                        }
                        if args
                            .get("clear_project_quota_shares")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            cfg.project_quota_shares.clear();
                        }
                        if let Some(obj) = args
                            .get("project_quota_shares")
                            .and_then(|v| v.as_object())
                        {
                            if args
                                .get("replace_project_quota_shares")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            {
                                cfg.project_quota_shares.clear();
                            }
                            for (k, v) in obj {
                                let key = k.trim().to_ascii_lowercase();
                                if key.is_empty() {
                                    continue;
                                }
                                if v.is_null() {
                                    cfg.project_quota_shares.remove(&key);
                                } else if let Some(num) = v.as_f64()
                                    && num.is_finite()
                                {
                                    cfg.project_quota_shares
                                        .insert(key, num.clamp(0.0, 100.0));
                                }
                            }
                        }
                        if let Some(secs) =
                            args.get("defer_next_check_secs").and_then(|v| v.as_u64())
                        {
                            let clamped = secs.clamp(60, 21_600);
                            cfg.next_evaluation_at =
                                Some(Utc::now() + ChronoDuration::seconds(clamped as i64));
                        }
                        if let Some(summary) = args
                            .get("decision_summary")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            cfg.last_decision_summary = Some(summary.to_string());
                        }
                        let saved = rt.update_goal_director_config(cfg);
                        let allocations = rt.project_quota_allocations(7).await;
                        let out = json!({
                            "config": saved,
                            "project_allocations": allocations,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_inspect_goals,
            t_inspect_quota,
            t_inspect_idle,
            t_upsert_goal,
            t_goal_status,
            t_delete_goal,
            t_stage_dispatch,
            t_manage_dispatch,
            t_update_policy,
        ]
    }

    async fn run_prompt(
        &self,
        call_id: String,
        prompt: String,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<GoalDirectorOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = GoalDirectorCapabilityHook {
            call_id,
            events: events.cloned(),
            tool_calls_executed: Arc::clone(&tool_calls_executed),
        };

        let active_model = self.active_model();
        let fallback_name = active_model.name().trim().to_string();
        let mut builder = Harness::builder(active_model)
            .system_prompt(GOAL_DIRECTOR_SYSTEM_PROMPT.to_string())
            .hook(hook)
            .max_turns(GOAL_DIRECTOR_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(90)));
        for tool in self.build_tools() {
            builder = builder.tool_arc(tool);
        }
        let harness = builder.build().map_err(CategorizerError::Harness)?;
        let out = harness.run(prompt).await.map_err(CategorizerError::Harness)?;

        let model = response_model(&out.final_message)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!fallback_name.is_empty()).then_some(fallback_name));

        Ok(GoalDirectorOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
    }

    /// Execute an autonomous quota-and-idle evaluation sweep so the Goal Director AI dynamically
    /// evaluates daily usage per provider/model, reset countdowns, idle projects, and Global Goals.
    pub async fn run_autonomous_sweep(
        &self,
        call_id: String,
        reason: &str,
        force: bool,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<GoalDirectorOutput> {
        let overview = self.runtime.goal_director_overview(7).await;
        let prompt = format!(
            "## Autonomous Quota-Aware Goal Director Sweep\n\
             Trigger reason: `{reason}` (force={force})\n\
             Cluster idle: {} (idle_secs={}, active_builders={})\n\
             Policy: enabled={}, veto_window_secs={}, reserve_floor_percent={:.1}%, max_concurrent_goal_runs={}, allow_busy_projects={}\n\n\
             ## Live Weekly Quota Pace Insights & Low 5h Guardrails (projected unspent % applies ONLY to weekly resetting windows; 5h windows appear ONLY when running low)\n\
             {}\n\n\
             ## Daily Model Usage (last 7d)\n\
             {}\n\n\
             ## Soft Project Priority Shares & Recent Balance (ranked 1=highest next priority; NEVER a hard cap)\n\
             {}\n\n\
             ## Active & Recent Global Goals\n\
             {}\n\n\
             ## Recent / Pending Goal Dispatches\n\
             {}\n\n\
             Instructions:\n\
             1. Call `inspect_cluster_idle_state` first to verify which projects are truly idle, have bound workspaces, and what work recently completed.\n\
             2. Dynamically evaluate whether any subscription provider has expiring or under-utilized **weekly resetting quota** worth putting to work right now (above the reserve floor on BOTH weekly and 5h windows) toward an active Global Goal. Never stage work just to consume a 5-hour window — only use a low 5-hour window as a signal to skip that provider and switch to another eligible provider.\n\
             3. Use `project_allocations` as soft priority guidance: prefer eligible idle projects with the highest positive `deficit_percent` / lowest `priority_rank` (so higher-% projects get proportionally more runs while smaller-% projects still rotate in and never starve). Never waste expiring quota if top-ranked projects are busy/ineligible — smoothly fall back to the next eligible idle project.\n\
             4. If YES, call `stage_goal_dispatch` ONCE with a crisp, non-repetitive, high-value task pinned to that provider's harness (`claude`, `codex`, `agy`, or `pi`). Briefly note the project's soft share context in `rationale`. This will announce the pre-flight countdown in Chat so the user can veto it if desired.\n\
             5. If NO (e.g. quotas are being consumed naturally, no suitable idle project, or all goals are on cooldown), call `update_goal_director_policy(defer_next_check_secs=..., decision_summary=...)` to sleep smartly until a better time.\n\
             6. Finish with a brief 2-3 sentence summary of your decision.",
            overview.cluster_idle,
            overview.idle_secs,
            overview.active_builders_count,
            overview.config.enabled,
            overview.config.veto_window_secs,
            overview.config.reserve_floor_percent,
            overview.config.max_concurrent_goal_runs,
            overview.config.allow_busy_projects,
            serde_json::to_string_pretty(&overview.analytics.pace_insights)
                .unwrap_or_else(|_| "[]".into()),
            serde_json::to_string_pretty(&overview.analytics.model_daily)
                .unwrap_or_else(|_| "[]".into()),
            serde_json::to_string_pretty(&overview.project_allocations)
                .unwrap_or_else(|_| "[]".into()),
            serde_json::to_string_pretty(&overview.goals).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string_pretty(
                &overview.dispatches.iter().take(12).collect::<Vec<_>>()
            )
            .unwrap_or_else(|_| "[]".into()),
        );
        self.run_prompt(call_id, prompt, events).await
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> GoalDirectorAgent for HarnessGoalDirectorAgent<M> {
    fn model_name(&self) -> Option<&str> {
        Some(self.model.name())
    }

    fn resolved_model_name(&self) -> Option<String> {
        if let Some(ref reg) = self.building_models {
            let name = reg.effective_model_name(SLOT_GOAL_DIRECTOR);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.model_name().map(str::to_string)
    }

    async fn handle(
        &self,
        req: GoalDirectorRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<GoalDirectorOutput> {
        let mut prompt = String::new();
        prompt.push_str("## Live Projects & Cluster Overview\n");
        prompt.push_str(&req.global_context.render_for_prompt());
        prompt.push('\n');
        if !req.history_tail.is_empty() {
            prompt.push_str("## Recent Conversation\n");
            for m in req.history_tail.iter().rev().take(8).rev() {
                prompt.push_str(&format!("- [{}] {}\n", m.sender, m.content));
            }
            prompt.push('\n');
        }
        prompt.push_str(&format!(
            "## Incoming Goal Director Request (topic=`{}`)\n{}\n",
            req.topic, req.directive
        ));
        self.run_prompt(req.call_id, prompt, events).await
    }
}
