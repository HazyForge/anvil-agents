//! Goal Director AI (`goal_director`, `HarnessFactoryId::GoalDirector`).
//!
//! Owns the studio-wide / cross-project Global Goals ledger (`milestone` objectives and ongoing
//! `evergreen` initiatives). Weekly quota pacing curves, cram/entropy tuning, per-project
//! absorption profiles, and pre-flight QA/research/review dispatches are owned by the dedicated
//! [`crate::quota_strategist::HarnessQuotaStrategistAgent`] (`quota_strategist`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerError, CategorizerEvent, DynamicModel, GoalDirectorAgent,
    GoalDirectorOutput, GoalDirectorRequest, Result as CategorizerResult, SLOT_GOAL_DIRECTOR,
};
use anvil_protocol::{
    GlobalGoalDto, GlobalGoalKind, GlobalGoalStatus, GoalAutonomyMode, GoalProgressNoteDto,
};
use anvil_tools::{CapabilityKind, GoalDirectorTool, HarnessFactoryId};
use async_trait::async_trait;
use chrono::Utc;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::runtime::AnvilRuntime;

const GOAL_DIRECTOR_MAX_TURNS: usize = 10;

pub(crate) const GOAL_DIRECTOR_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' **Goal Director AI** (`goal_director`), the strategic steward of studio-wide **Global Goals** sitting above individual project stacks.

Your sibling agent **Quota Strategist** (`quota_strategist`) owns all weekly quota pacing curves, cram/daily targets, entropy tuning, project absorption profiles, soft quota shares, and pre-flight dispatches across QA passes, research specialists, and PM review briefs.

Your focused mission:
1. Maintain crisp, high-signal **Global Goals** (`milestone` for finite cross-project deliverables; `evergreen` for ongoing initiatives such as granular code/docs/architecture reviews, live QA passes via Human Trier, or continuous domain research).
2. Always call `inspect_global_goals` before summarizing, updating, or deleting goals so your answer is grounded in live durable state.
3. When creating or editing a goal with `upsert_global_goal`:
   - Choose `kind="evergreen"` for ongoing/recurring goals and `kind="milestone"` for finite objectives.
   - Scope cleanly via `target_projects` (`["*"]` for all projects, or specific canonical IDs like `["world-economy"]`), plus `excluded_projects`, `priority`, `autonomy`, and `cooldown_secs`.
   - Write clear, outcome-focused `description` criteria so Quota Strategist and Project Managers understand what valuable progress looks like without needing quota math inside the goal itself.
4. Use `update_global_goal_status` to pause, resume, mark achieved, archive, or append reflection notes, and `delete_global_goal` to remove obsolete goals.
5. Keep responses concise, concrete, and grounded in exact tool results."#;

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
                            "goals": overview.goals,
                            "recent_dispatches": overview.dispatches.into_iter().take(15).collect::<Vec<_>>(),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. upsert_global_goal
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
                            "kind": { "type": "string", "enum": ["milestone", "evergreen"], "description": "'milestone' for a finite deliverable, 'evergreen' for ongoing/recurring reviews, QA, or research." },
                            "status": { "type": "string", "enum": ["active", "paused", "achieved", "archived"] },
                            "priority": { "type": "integer", "description": "Higher values are chosen first (default 10)." },
                            "target_projects": { "type": "array", "items": { "type": "string" }, "description": "List of project IDs, or ['*'] / empty for all projects." },
                            "excluded_projects": { "type": "array", "items": { "type": "string" } },
                            "preferred_providers": { "type": "array", "items": { "type": "string" }, "description": "Optional preferred quota pools." },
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
                            autonomy: GoalAutonomyMode::Immediate,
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
                        if let Some(a) = args.get("autonomy").and_then(|v| v.as_str())
                            && let Some(parsed) = GoalAutonomyMode::parse_loose(a)
                        {
                            goal.autonomy = parsed;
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

        // 3. update_global_goal_status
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
                            return Ok(ToolOutput::error(format!(
                                "Global Goal `{goal_id}` not found"
                            )));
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

        // 4. delete_global_goal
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

        vec![t_inspect_goals, t_upsert_goal, t_goal_status, t_delete_goal]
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
        let cached_hook = anvil_categorizer::CachedTokensHook::new("anvil:building:goal_director");
        let cached_counter = cached_hook.counter();
        let mut builder = Harness::builder(active_model)
            .system_prompt(GOAL_DIRECTOR_SYSTEM_PROMPT.to_string())
            .hook(cached_hook)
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

        let cached_input_tokens = cached_counter
            .load(Ordering::SeqCst)
            .min(out.usage.input_tokens);
        Ok(GoalDirectorOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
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
