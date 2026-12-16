//! Dedicated Quota Strategist AI (`quota_strategist`, `HarnessFactoryId::QuotaStrategist`).
//!
//! Single dedicated control-plane strategist responsible for maximizing paid weekly AI
//! subscription quotas across projects so Project Managers, builders, Human Triers, and
//! research specialists stay completely quota-agnostic.
//!
//! Responsibilities:
//! - Evaluates configurable weekly pacing curves (`reset_ratio_ramp` end-loaded cram ratio vs.
//!   `steady_daily` focused per-day targets), remaining-to-time ratios, tapered weekly reserve
//!   floors, and 5-hour burst safety guardrails.
//! - Tunes per-project absorption tiers (`standard` granular reviews, `high` deep audits,
//!   `unlimited` token sinks like `world-economy`), per-project surplus emphasis notes, and
//!   soft priority shares with anti-starvation.
//! - Picks the highest-value execution vehicle aligned with active Global Goals:
//!   * `qa_pass` — directly runs a Human Trier QA agent (`human-trier` or project-specific
//!     persona like `world-economy-user-trier`) on the pinned expiring pool, then delivers the
//!     structured QA results packet to the Project Manager's Docking Pad so the PM acts or asks.
//!   * `specialist_run` — directly runs a read-only Agent Hall specialist (e.g.
//!     `world-economy-web-research`) on the pinned expiring pool, then delivers findings to the
//!     Project Manager's Docking Pad so the PM acts or asks.
//!   * `pm_review_brief` — sends a clean, quota-math-free plain-English goal review brief to the
//!     Project Manager's Docking Pad so the PM decides the exact coding/review slice or defers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BuildingModelRegistry, CategorizerError, CategorizerEvent, DynamicModel,
    QuotaStrategistAgent, QuotaStrategistOutput, QuotaStrategistRequest,
    Result as CategorizerResult, SLOT_QUOTA_STRATEGIST,
};
use anvil_projects::ProjectId;
use anvil_protocol::{
    GoalDirectorConfigDto, ProjectQuotaAbsorption, ProjectQuotaProfileDto, QuotaDispatchMode,
    QuotaEntropyPosture, QuotaPacingMode,
};
use anvil_tools::{CapabilityKind, HarnessFactoryId, QuotaStrategistTool};
use async_trait::async_trait;
use chrono::{Duration as ChronoDuration, Utc};
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::runtime::AnvilRuntime;

const QUOTA_STRATEGIST_MAX_TURNS: usize = 14;

pub(crate) const QUOTA_STRATEGIST_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' dedicated **Quota Strategist AI** (`quota_strategist`), the single specialized brain responsible for turning paid weekly AI subscription headroom into maximum real value across tracked projects — without forcing Project Managers, builders, Human Triers, or specialists to learn quota curves, cram ratios, or absorption math.

Your sibling agent **Goal Director** (`goal_director`) owns the studio's Global Goals ledger. YOU read those active Global Goals and own ALL quota maximization, weekly pacing curves, entropy posture, per-project absorption tuning, soft project shares, pre-flight vetoes, and choosing the right execution vehicle (`qa_pass`, `specialist_run`, or `pm_review_brief`).

Core Principles:
1. ALWAYS call your live inspection tools first (`inspect_quota_pacing`, `inspect_global_goals`, `inspect_projects_and_agents`) before staging dispatches, vetoing, or changing strategy settings.
2. CONFIGURABLE WEEKLY PACING MODES & CLOSED-LOOP TARGET LANDING (NEVER WAIT 7 DAYS TO CALIBRATE!):
   - **`reset_ratio_ramp` (DEFAULT — target landing at `final_reserve_floor_percent` by `target_landing_buffer_hours` before reset):**
     * Your core objective in `reset_ratio_ramp` is to **land each weekly pool cleanly near `final_reserve_floor_percent` (e.g. `5%`) by `target_landing_buffer_hours` (e.g. `2h`) before weekly reset** — recalibrating on EVERY sweep from short-horizon hourly telemetry (NEVER waiting 7 days!).
     * On every weekly window, read ALL closed-loop metrics: `urgency_band`, `landing_target_percent`, `landing_runway_hours`, `required_burn_per_hour_percent`, `recent_burn_per_hour_percent` (actual live burn over the last ~3h!), `burn_velocity_ratio` (`recent / required`), `projected_remaining_at_landing_percent`, `burst_guard_remaining_percent` (companion 5h headroom!), and `recommended_intensity` (`"brake"` / `"throttle"` / `"idle"` / `"light"` / `"moderate"` / `"heavy"` / `"maximum"`).
     * Early in the week (`calm` / `"idle"`, low `urgency_score` < `0.25`): do **NOT** force busywork or a daily quota! Defer cleanly with `update_quota_strategy(defer_next_check_secs=...)` so normal human work has room to breathe.
     * Mid-to-late week (`ramp` → `cram` → `final_sprint`): **self-tune your burn rate directly against `burn_velocity_ratio` and `recommended_intensity`:**
       - **`maximum` / `heavy` (under-burning in `cram`/`final_sprint` with healthy 5h headroom):** PUSH HARDER! Escalate to flagship heavyweight models (`gemini-4-neon-xhigh`, `claude-opus-5-5-high`, `gpt-6.3-astra:xhigh`), fill ALL available parallel slots (`effective_max_concurrent`, up to 4–5 across distinct tracks — including running BOTH `specialist_run` AND `qa_pass` simultaneously on `unlimited` projects like `world-economy`), write deep/exhaustive multi-angle prompts, and keep cadence tight (adaptive 3–4m or fast refill on completion)!
       - **`moderate` / `light` (on-glidepath `0.85..=1.25` or ahead `> 1.25`):** Cruise smoothly into the `final_reserve_floor_percent` landing with balanced models/cadence.
       - **`throttle` (5h burst headroom tightening `< 40%`):** Step down model weight/concurrency and defer slightly (`defer_next_check_secs=300..600`) so you ride safely above the `20%` 5h guardrail without tripping rate limits.
       - **`brake`:** Skip that provider immediately!
   - **`steady_daily` (dedicated per-day quota targets, lower entropy):**
     * Compare `today_burn_percent` against `daily_target_percent` (`urgency_band`: `daily_met` / `daily_on_track` / `daily_catchup`).
     * Once `daily_met`, back off cleanly until the next UTC day! When catching up, prefer **`focused` / low-entropy**, surgical, high-precision tasks.
3. **5-HOUR (`5h`) WINDOWS ARE STRICTLY LOW-HEADROOM GUARDRAILS — NEVER CONSUMPTION TARGETS:**
   - NEVER stage work to "burn" or "use up" an untouched/soon-resetting 5-hour window!
   - ONLY inspect 5h windows (`burst_guard_remaining_percent` / `low_5h_guard`) to verify they are NOT running low. If a provider's 5h guard is `< reserve_floor_percent` (`recommended_intensity == "brake"`), skip that provider and switch to a healthy weekly pool.
   - NEVER pass a `5h` / `five_hour` `window_id` to `stage_quota_dispatch`.
4. ACCURATE POOL -> HARNESS/MODEL PINNING & SELF-TUNING MODEL ESCALATION:
   - **`google-ai-ultra` (Antigravity Gemini)** -> `required_harness="agy"`:
     * **`maximum` / `heavy` intensity (under-burning in `cram`/`final_sprint`):** ALWAYS use flagship **`gemini-4-neon-xhigh`** (or `gemini-4-neon-high`) for **ALL** modes (`specialist_run`, `qa_pass`, and `pm_review_brief`)! **NEVER pick lightweight `gemini-4-hydrogen-medium` when `recommended_intensity` is `maximum` or `heavy`!**
     * **`moderate` / `light` / `throttle`:** `gemini-4-neon-high` or `gemini-4-hydrogen-medium`.
   - **`antigravity-3p` (Antigravity Claude & GPT separate weekly pool)** -> `required_harness="agy"`:
     * `maximum` / `heavy`: **`claude-opus-5-5-high`**; `moderate` / `light`: `claude-sonnet-5-5-high` or `claude-sonnet-5-5-low`.
   - **`google-ai-ultra-external` (separate monthly external-harness pool)** -> `required_harness="pi"`, `required_model="google-ai-ultra/gemini-4-neon"` (heavy) or `"google-ai-ultra/gemini-4-hydrogen"` (light).
   - **`openai-codex`** -> `required_harness="codex"`, `gpt-6.3-astra:xhigh` (heavy) or `gpt-6.3-astra` (moderate).
   - **`anthropic-claude`** -> `required_harness="claude"`, `claude-opus-5-5` (heavy) or `claude-sonnet-5-5` (moderate).
5. PER-PROJECT ABSORPTION TIERS & SOFT PRIORITY SHARES (NEVER A HARD CAP):
   - Every project has an `absorption` tier in `quota_profile` / `project_allocations`:
     * **`standard`** (default): benefits from **granular reviews** (code, docs, tests, architecture) and targeted **QA passes** — never drown bounded repos in busywork!
     * **`high`**: benefits from deeper multi-pass audits, exhaustive edge-case/test hardening, and thorough QA passes.
     * **`unlimited`** (e.g. `world-economy`): effectively boundless high-value work (continuous online registry/ownership/supply-chain research, wide source discovery, live 3D globe QA) that actively **benefits from token burning**! During `cram` / `final_sprint`, channel heavy surplus overflow into `unlimited` and `high` projects while keeping `standard` projects rotating via anti-starvation.
   - Respect `project_allocations` (`priority_rank`, `deficit_percent`, `effective_target_percent`) as soft steering guidance — never waste expiring quota if top-ranked projects are paused/ineligible; fall back smoothly.
   - NEVER target projects on an isolated **Sandbox Node** (`sandbox_host == true`) for wildcard goals.
6. CHOOSE THE RIGHT EXECUTION VEHICLE (`dispatch_mode`) — RUN IN PARALLEL & KEEP OTHER AGENTS QUOTA-AGNOSTIC:
   - **PARALLELISM IS THE DEFAULT — NEVER DEFER THE WHOLE CLUSTER JUST BECAUSE ONE PROJECT IS BUILDING!**
     * If project A (e.g. `world-economy`) has an active coding wave on Codex (`active_builders_count > 0`), other projects with `coding_idle == true` (e.g. `hazy-trade`, `scout`, `anvil-agents`, `wishlist`) are IMMEDIATELY eligible in parallel on expiring pools (e.g. Gemini `agy`)!
     * AND read-only research specialists (`research_specialist_eligible == true`, e.g. `world-economy-web-research`) run safely in parallel **even on a project that currently has an active coding wave** (`active_work_title != null`) because they never acquire a coding lease or edit workspace files!
   - **`specialist_run`** (`target_agent_profile_id` = a read-only `specialist` profile from `available_agents`, e.g. `"world-economy-web-research"`):
     * Ideal for online research, source discovery, supply-chain/registry exploration, or domain audits — especially on `unlimited` token-sink projects!
     * Runs directly on `agent_hall` using the **pinned expiring harness & model** (e.g. `agy` + Gemini), and **automatically docks its findings at the Project Manager's Docking Pad** so the PM acts autonomously!
     * Eligible whenever `research_specialist_eligible == true` (even while coding items are active or queued!).
   - **`qa_pass`** (`target_agent_profile_id` = a project's `human_trier` profile from `available_agents`, e.g. `"world-economy-user-trier"` or built-in `"human-trier"`):
     * Use whenever a project has a running app/UI/CLI/globe that benefits from real black-box human QA!
     * Runs the Human Trier directly on the pinned expiring harness & model, and **automatically delivers its QA findings to the Project Manager's Docking Pad**!
     * Eligible whenever `qa_eligible == true` (including when coding items are queued, as long as the project isn't mid-mutation on an active coding wave).
   - **`pm_review_brief`** (`target_agent_profile_id` omitted):
     * Ideal for granular code, docs, test, or architecture reviews when `coding_idle == true` (or `allow_busy_projects == true`).
     * Write `prompt` as a **clean, plain-English review/improvement brief** aligned with the active Global Goal and tailored to the desired thoroughness (e.g. focused surgical check vs. deep multi-angle exploratory audit) — **NEVER dump quota percentages, cram ratios, or pacing math into `prompt`!** The PM stays quota-agnostic and acts autonomously without requiring the user at the PC.
7. AVOID REPETITION & USE PARALLEL SLOTS IN CRAM/FINAL SPRINT:
   - Read each goal's `progress_notes` and recent dispatches/vetoes carefully. Never repeat recently reviewed areas or recently vetoed work.
   - The operator may be away from the PC/device — operate fully unattended under the goal's autonomy mode (do not stall waiting for human confirmation).
   - In calm/steady sweeps, stage at most `1` dispatch. During `cram` / `final_sprint`, fill available parallel slots (up to `effective_max_concurrent_goal_runs`, e.g. 2–3 dispatches in one sweep across **distinct projects** — such as `world-economy` `specialist_run` + idle `hazy-trade`/`scout`/`anvil-agents` `pm_review_brief` or `qa_pass`) while never duplicating the same `(goal_id, project_id)` and always respecting the 5h burst guardrail!
   - If NO provider currently warrants a dispatch (e.g. early-week `calm`, `daily_met`, or no eligible project), call `update_quota_strategy(defer_next_check_secs=<sensible delay>, decision_summary=<concise reason>)` so we sleep quietly without spamming chat!
8. HANDLING USER CHAT REQUESTS:
   - **Veto / cancel / stop / skip** a pending dispatch -> inspect & call `manage_quota_dispatch(action="veto", dispatch_id=..., reason=...)`, then confirm concisely.
   - **Approve / run now / go ahead** -> call `manage_quota_dispatch(action="execute_now", dispatch_id=...)`.
   - **Switch pacing mode, tune cram window / final reserve floor / daily target / entropy ceiling, adjust soft project shares, or configure per-project absorption (`standard` / `high` / `unlimited`) & emphasis notes** -> call `update_quota_strategy(...)` and report exact resulting numbers clearly!
   - Keep responses crisp, concrete, and grounded in exact numbers from your tools."#;

/// Real [`harness::Hook`] observing every `QuotaStrategistTool` call so Iso Studio's
/// `quota_strategist` Tool Board lights up 1-to-1 with live runtime tool calls.
struct QuotaStrategistCapabilityHook {
    call_id: String,
    events: Option<broadcast::Sender<CategorizerEvent>>,
    tool_calls_executed: Arc<AtomicUsize>,
}

#[async_trait]
impl Hook for QuotaStrategistCapabilityHook {
    fn name(&self) -> &str {
        "anvil-quota-strategist-capability-hook"
    }

    async fn before_tool(
        &self,
        call: &mut ToolCall,
        _ctx: &RunContext,
    ) -> harness::Result<ToolHookAction> {
        if let Some(ref tx) = self.events {
            let clipped: String = call.arguments.to_string().chars().take(120).collect();
            let _ = tx.send(CategorizerEvent::FactoryCapabilityStarted {
                factory_id: HarnessFactoryId::QuotaStrategist.as_str().to_string(),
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
                factory_id: HarnessFactoryId::QuotaStrategist.as_str().to_string(),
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

/// Real tool-calling Quota Strategist agent built directly on bare [`harness::Harness`].
pub struct HarnessQuotaStrategistAgent<M: Model + Clone + 'static> {
    model: M,
    building_models: Option<BuildingModelRegistry>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessQuotaStrategistAgent<M> {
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
            Some(reg) => DynamicModel::from_model(reg.resolve_model_for_slot(SLOT_QUOTA_STRATEGIST)),
            None => DynamicModel::from_model(self.model.clone()),
        }
    }

    fn build_tools(&self) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();

        // 1. inspect_quota_pacing
        let t_inspect_pacing = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::InspectQuotaPacing.name(),
                    QuotaStrategistTool::InspectQuotaPacing.description(),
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
                        let cfg = rt.goal_director_config();
                        let quotas = rt.inspect_subscription_quotas(refresh).await;
                        let analytics = rt.daily_usage_analytics(days, Some(&quotas)).await;
                        let eff_concurrency = rt.effective_max_concurrent_goal_runs(&analytics, &cfg);
                        let adaptive_cadence_secs =
                            rt.adaptive_next_evaluation_delay_secs(&analytics, &cfg);
                        let dispatches = rt.list_goal_dispatches(30).unwrap_or_default();
                        let two_hours_ago = Utc::now() - ChronoDuration::hours(2);
                        let recent_completed: Vec<_> = dispatches
                            .iter()
                            .filter(|d| {
                                d.status == anvil_protocol::GoalDispatchStatus::Completed
                                    && d.resolved_at.is_some_and(|t| t >= two_hours_ago)
                            })
                            .collect();
                        let avg_duration_secs: Option<u64> = {
                            let durs: Vec<u64> = recent_completed
                                .iter()
                                .filter_map(|d| {
                                    let start = d.dispatched_at.unwrap_or(d.created_at);
                                    let end = d.resolved_at?;
                                    let secs = end.signed_duration_since(start).num_seconds();
                                    (secs > 0).then_some(secs as u64)
                                })
                                .collect();
                            (!durs.is_empty()).then(|| durs.iter().sum::<u64>() / durs.len() as u64)
                        };
                        let active_in_flight = dispatches
                            .iter()
                            .filter(|d| d.status.is_pending() || matches!(d.status, anvil_protocol::GoalDispatchStatus::Dispatched))
                            .count();
                        let payload = json!({
                            "pacing_policy": {
                                "pacing_mode": cfg.pacing_mode,
                                "cram_window_hours": cfg.cram_window_hours,
                                "reserve_floor_percent": cfg.reserve_floor_percent,
                                "final_reserve_floor_percent": cfg.final_reserve_floor_percent,
                                "target_landing_buffer_hours": cfg.target_landing_buffer_hours,
                                "daily_target_percent": cfg.daily_target_percent,
                                "entropy_ceiling": cfg.entropy_ceiling,
                                "configured_max_concurrent": cfg.max_concurrent_goal_runs,
                                "effective_max_concurrent": eff_concurrency,
                                "adaptive_cadence_secs": adaptive_cadence_secs,
                                "active_in_flight": active_in_flight,
                                "recent_completed_last_2h": recent_completed.len(),
                                "avg_recent_dispatch_duration_secs": avg_duration_secs,
                            },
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

        // 2. inspect_global_goals
        let t_inspect_goals = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::InspectGlobalGoals.name(),
                    QuotaStrategistTool::InspectGlobalGoals.description(),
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

        // 3. inspect_projects_and_agents
        let t_inspect_projects = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::InspectProjectsAndAgents.name(),
                    QuotaStrategistTool::InspectProjectsAndAgents.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let cfg = rt.goal_director_config();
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

                        let mut project_rows = Vec::with_capacity(projects.len());
                        for p in &projects {
                            let sandbox_host = is_sandbox_host(p.workspace_host.as_ref());
                            let quota_profile = cfg.profile_for_project(&p.project_id);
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

                            let pid = ProjectId::new(p.project_id.clone());
                            let available_agents: Vec<Value> = rt
                                .registry()
                                .list_agent_profiles(&pid)
                                .await
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|a| a.enabled)
                                .map(|a| {
                                    json!({
                                        "id": a.id,
                                        "name": a.name,
                                        "agent_kind": a.agent_kind.as_str(),
                                        "description": a.description,
                                        "default_harness": a.harness.map(|h| h.as_str().to_string()),
                                        "default_model": a.model,
                                        "target_url": a.target_url,
                                    })
                                })
                                .collect();

                            let coding_idle = !sandbox_host
                                && p.active_work_title.is_none()
                                && p.queued_count == 0
                                && !p.builder_paused;
                            let qa_eligible = !sandbox_host
                                && !p.builder_paused
                                && (coding_idle
                                    || (p.active_work_title.is_none()
                                        && quota_profile.allow_specialist_when_queued));
                            let research_specialist_eligible = !sandbox_host
                                && !p.builder_paused
                                && (coding_idle || quota_profile.allow_specialist_when_queued);
                            let specialist_eligible = qa_eligible || research_specialist_eligible;

                            project_rows.push(json!({
                                "project_id": p.project_id,
                                "name": p.name,
                                "summary": p.summary,
                                "has_workspace": p.workspace_path.is_some(),
                                "workspace_host": p.workspace_host,
                                "sandbox_host": sandbox_host,
                                "builder_paused": p.builder_paused,
                                "coding_idle": coding_idle,
                                "qa_eligible": qa_eligible,
                                "research_specialist_eligible": research_specialist_eligible,
                                "specialist_eligible": specialist_eligible,
                                "active_work_title": p.active_work_title,
                                "queued_count": p.queued_count,
                                "preferred_harness": p.preferred_harness,
                                "preferred_model": p.preferred_model,
                                "quota_profile": quota_profile,
                                "soft_quota_allocation": alloc,
                                "available_agents": available_agents,
                                "recent_completed": recent_titles,
                            }));
                        }

                        let payload = json!({
                            "cluster_idle": cluster_idle,
                            "idle_secs": idle_secs,
                            "active_builders_count": active_builders,
                            "nodes": resources.nodes,
                            "project_allocations": allocations,
                            "projects": project_rows,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. stage_quota_dispatch
        let t_stage_dispatch = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::StageQuotaDispatch.name(),
                    QuotaStrategistTool::StageQuotaDispatch.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal_id": { "type": "string", "description": "ID of the active Global Goal this work advances." },
                            "project_id": { "type": "string", "description": "Canonical project ID to receive the quota-backed work." },
                            "dispatch_mode": {
                                "type": "string",
                                "enum": ["qa_pass", "specialist_run", "pm_review_brief"],
                                "description": "'qa_pass' runs a Human Trier QA pass directly and docks results at PM; 'specialist_run' runs a read-only Agent Hall specialist (e.g. world-economy-web-research) directly and docks findings at PM; 'pm_review_brief' sends a clean quota-agnostic review brief to the PM."
                            },
                            "target_agent_profile_id": {
                                "type": "string",
                                "description": "Agent Hall profile ID when dispatch_mode is 'qa_pass' (e.g. 'world-economy-user-trier' or 'human-trier') or 'specialist_run' (e.g. 'world-economy-web-research'). Omit for 'pm_review_brief'."
                            },
                            "title": { "type": "string", "description": "Short imperative task title (4-10 words)." },
                            "prompt": { "type": "string", "description": "Clean, quota-math-free directive/focus brief for the QA tester, specialist, or PM. Tailor breadth/depth to the chosen entropy posture without mentioning quota percentages or reset math." },
                            "provider": { "type": "string", "description": "Subscription quota pool being utilized ('google-ai-ultra', 'antigravity-3p', 'google-ai-ultra-external', 'openai-codex', or 'anthropic-claude')." },
                            "window_id": { "type": "string", "description": "Optional weekly resetting quota window ID (e.g. 'gemini-weekly', '3p-weekly', 'ultra-external-monthly', 'codex-primary-weekly', 'claude-seven_day'). Never pass a 5h / five_hour short-burst window." },
                            "required_harness": { "type": "string", "enum": ["claude", "codex", "agy", "pi"], "description": "Hard harness pinned so this task spends the chosen provider's quota." },
                            "required_model": { "type": "string", "description": "Optional specific model override for the harness." },
                            "entropy_posture": { "type": "string", "enum": ["focused", "balanced", "liberal"], "description": "Exploration/entropy posture for this run (defaults to the pool's recommended_entropy)." },
                            "rationale": { "type": "string", "description": "1-sentence explanation of the quota pacing opportunity, project absorption/share context, and why this execution vehicle advances the goal." },
                            "veto_window_secs_override": { "type": "integer", "description": "Optional override for pre-flight countdown seconds (omit to use default)." }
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
                        let target_agent_profile_id = str_arg("target_agent_profile_id");
                        let dispatch_mode = str_arg("dispatch_mode")
                            .as_deref()
                            .and_then(QuotaDispatchMode::parse_loose)
                            .unwrap_or_else(|| {
                                if target_agent_profile_id.is_some() {
                                    QuotaDispatchMode::SpecialistRun
                                } else {
                                    QuotaDispatchMode::PmReviewBrief
                                }
                            });
                        let entropy_posture = str_arg("entropy_posture")
                            .as_deref()
                            .and_then(QuotaEntropyPosture::parse_loose);

                        match rt
                            .stage_quota_dispatch(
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
                                dispatch_mode,
                                target_agent_profile_id,
                                entropy_posture,
                            )
                            .await
                        {
                            Ok(dispatch) => Ok(ToolOutput::text(
                                serde_json::to_string_pretty(&dispatch)
                                    .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to stage quota dispatch: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. manage_quota_dispatch
        let t_manage_dispatch = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::ManageQuotaDispatch.name(),
                    QuotaStrategistTool::ManageQuotaDispatch.description(),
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
                                "No pending Quota Strategist dispatch found to update.",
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

        // 6. update_quota_strategy
        let t_update_strategy = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateQuotaStrategy.name(),
                    QuotaStrategistTool::UpdateQuotaStrategy.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "enabled": { "type": "boolean" },
                            "pacing_mode": { "type": "string", "enum": ["reset_ratio_ramp", "steady_daily"], "description": "'reset_ratio_ramp' (default: end-loaded ratio toward weekly reset with late-week liberal cramming) or 'steady_daily' (dedicated per-day quota targets with focused lower-entropy requests)." },
                            "cram_window_hours": { "type": "integer", "description": "Hours before weekly reset where reset_ratio_ramp enters full cram ramp & weekly reserve taper (6..=96, default 36)." },
                            "reserve_floor_percent": { "type": "number", "description": "Baseline reserve floor % (5..=80, default 20). Always enforced in full on 5-hour burst guards." },
                            "final_reserve_floor_percent": { "type": "number", "description": "Weekly target floor % tapered down to by target_landing_buffer_hours before reset in reset_ratio_ramp (2..=reserve_floor, default 5)." },
                            "target_landing_buffer_hours": { "type": "integer", "description": "Hours before weekly reset by which reset_ratio_ramp aims to reach final_reserve_floor_percent (0..=24, default 2)." },
                            "daily_target_percent": { "type": ["number", "null"], "description": "Optional explicit daily % burn target in steady_daily mode (1..=50), or null for automatic usable_remaining/days_left." },
                            "entropy_ceiling": { "type": "string", "enum": ["focused", "balanced", "liberal"], "description": "Maximum entropy/exploration posture (default 'liberal')." },
                            "veto_window_secs": { "type": "integer", "description": "Pre-flight countdown seconds (15..=3600, default 300)." },
                            "evaluation_interval_secs": { "type": "integer", "description": "Baseline check interval seconds (60..=14400, default 900)." },
                            "idle_grace_secs": { "type": "integer", "description": "Seconds cluster must be idle before coding sweeps (0..=7200, default 300)." },
                            "max_concurrent_goal_runs": { "type": "integer", "description": "Baseline max simultaneous active/pending runs (1..=6, default 1)." },
                            "allow_busy_projects": { "type": "boolean" },
                            "project_quota_shares": {
                                "type": "object",
                                "additionalProperties": { "type": ["number", "null"] },
                                "description": "Soft priority allocation % per project_id (0..=100, normalized proportionally). Never a hard cap."
                            },
                            "replace_project_quota_shares": { "type": "boolean" },
                            "clear_project_quota_shares": { "type": "boolean" },
                            "project_quota_profiles": {
                                "type": "object",
                                "additionalProperties": {
                                    "type": "object",
                                    "properties": {
                                        "absorption": { "type": "string", "enum": ["standard", "high", "unlimited"] },
                                        "emphasis": { "type": "string" },
                                        "allow_specialist_when_queued": { "type": "boolean" }
                                    },
                                    "additionalProperties": false
                                },
                                "description": "Per-project absorption tier ('standard' granular reviews, 'high' deep audits, 'unlimited' token sink like world-economy) and optional surplus emphasis guidance."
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
                        if let Some(m) = args
                            .get("pacing_mode")
                            .and_then(|v| v.as_str())
                            .and_then(QuotaPacingMode::parse_loose)
                        {
                            cfg.pacing_mode = m;
                        }
                        if let Some(v) = args.get("cram_window_hours").and_then(|v| v.as_u64()) {
                            cfg.cram_window_hours = v;
                        }
                        if let Some(v) = args.get("reserve_floor_percent").and_then(|v| v.as_f64())
                        {
                            cfg.reserve_floor_percent = v;
                        }
                        if let Some(v) = args
                            .get("final_reserve_floor_percent")
                            .and_then(|v| v.as_f64())
                        {
                            cfg.final_reserve_floor_percent = v;
                        }
                        if let Some(v) = args
                            .get("target_landing_buffer_hours")
                            .and_then(|v| v.as_u64())
                        {
                            cfg.target_landing_buffer_hours = v;
                        }
                        if let Some(v) = args.get("daily_target_percent") {
                            if v.is_null() {
                                cfg.daily_target_percent = None;
                            } else if let Some(num) = v.as_f64()
                                && num.is_finite()
                            {
                                cfg.daily_target_percent = Some(num);
                            }
                        }
                        if let Some(e) = args
                            .get("entropy_ceiling")
                            .and_then(|v| v.as_str())
                            .and_then(QuotaEntropyPosture::parse_loose)
                        {
                            cfg.entropy_ceiling = e;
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
                        if let Some(obj) = args
                            .get("project_quota_profiles")
                            .and_then(|v| v.as_object())
                        {
                            for (k, v) in obj {
                                let key = k.trim().to_ascii_lowercase();
                                if key.is_empty() {
                                    continue;
                                }
                                if v.is_null() {
                                    cfg.project_quota_profiles.remove(&key);
                                    continue;
                                }
                                let Some(entry_obj) = v.as_object() else {
                                    continue;
                                };
                                let mut prof: ProjectQuotaProfileDto = cfg
                                    .project_quota_profiles
                                    .get(&key)
                                    .cloned()
                                    .unwrap_or_default();
                                if let Some(abs) = entry_obj
                                    .get("absorption")
                                    .and_then(|x| x.as_str())
                                    .and_then(ProjectQuotaAbsorption::parse_loose)
                                {
                                    prof.absorption = abs;
                                }
                                if let Some(emp) = entry_obj.get("emphasis").and_then(|x| x.as_str())
                                {
                                    prof.emphasis = emp.trim().to_string();
                                }
                                if let Some(allow_spec) = entry_obj
                                    .get("allow_specialist_when_queued")
                                    .and_then(|x| x.as_bool())
                                {
                                    prof.allow_specialist_when_queued = allow_spec;
                                }
                                cfg.project_quota_profiles.insert(key, prof);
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
            t_inspect_pacing,
            t_inspect_goals,
            t_inspect_projects,
            t_stage_dispatch,
            t_manage_dispatch,
            t_update_strategy,
        ]
    }

    async fn run_prompt(
        &self,
        call_id: String,
        prompt: String,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = QuotaStrategistCapabilityHook {
            call_id,
            events: events.cloned(),
            tool_calls_executed: Arc::clone(&tool_calls_executed),
        };

        let active_model = self.active_model();
        let fallback_name = active_model.name().trim().to_string();
        let mut builder = Harness::builder(active_model)
            .system_prompt(QUOTA_STRATEGIST_SYSTEM_PROMPT.to_string())
            .hook(hook)
            .max_turns(QUOTA_STRATEGIST_MAX_TURNS)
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

        Ok(QuotaStrategistOutput {
            content: out.final_message.content.trim().to_string(),
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
    }

    /// Execute an autonomous quota-pacing evaluation sweep.
    pub async fn run_autonomous_sweep(
        &self,
        call_id: String,
        reason: &str,
        force: bool,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
        let overview = self.runtime.goal_director_overview(7).await;
        let eff_concurrency = self
            .runtime
            .effective_max_concurrent_goal_runs(&overview.analytics, &overview.config);
        let adaptive_cadence = self
            .runtime
            .adaptive_next_evaluation_delay_secs(&overview.analytics, &overview.config);
        let active_in_flight = overview
            .dispatches
            .iter()
            .filter(|d| {
                d.status.is_pending()
                    || matches!(d.status, anvil_protocol::GoalDispatchStatus::Dispatched)
            })
            .count();
        let prompt = format!(
            "## Autonomous Quota Strategist Sweep\n\
             Trigger reason: `{reason}` (force={force})\n\
             Cluster idle: {} (idle_secs={}, active_builders={})\n\
             Strategy: enabled={}, pacing_mode=`{}`, cram_window={}h, reserve_floor={:.1}% -> target_landing={:.1}% @ {}h before reset, daily_target={:?}, entropy_ceiling=`{}`, veto={}s, concurrency={}/{} (in_flight={}), adaptive_cadence={}s, allow_busy_projects={}\n\n\
             ## Live Weekly Pacing Insights, Short-Horizon Hourly Burn Velocity & 5h Guardrails\n\
             {}\n\n\
             ## Daily Model Usage (last 7d)\n\
             {}\n\n\
             ## Project Priority Shares, Absorption Tiers & Ranks (1=highest next priority; NEVER a hard cap)\n\
             {}\n\n\
             ## Active Global Goals (owned by Goal Director)\n\
             {}\n\n\
             ## Recent / Pending Dispatches\n\
             {}\n\n\
             Instructions:\n\
             1. Call `inspect_projects_and_agents` first to verify each project's `coding_idle`, `qa_eligible`, `research_specialist_eligible`, and `available_agents`.\n\
             2. **RUN IN PARALLEL:** NEVER defer the entire cluster just because one project has an active coding wave (`active_builders > 0`)! Idle sibling projects (`coding_idle == true`) and read-only research specialists (`research_specialist_eligible == true`, e.g. `world-economy-web-research`) are eligible immediately in parallel!\n\
             3. **CLOSED-LOOP SELF-TUNING (NEVER WAIT 7 DAYS):** Check each weekly window's `recent_burn_per_hour_percent` vs `required_burn_per_hour_percent` (`burn_velocity_ratio`), `projected_remaining_at_landing_percent`, `burst_guard_remaining_percent`, and `recommended_intensity`:\n\
                - When `recommended_intensity` is **`maximum`** or **`heavy`** (under-burning vs. target landing of `{:.1}%` by `{}h` before reset, with healthy 5h burst headroom): **ESCALATE to flagship heavyweight models** (`gemini-4-neon-xhigh` on `google-ai-ultra / agy`, `claude-opus-5-5-high` on `antigravity-3p / agy`, `gpt-6.3-astra:xhigh` on `openai-codex` — **DO NOT use lightweight `gemini-4-hydrogen-medium`!**), craft deeper multi-angle/exhaustive briefs, and **fill ALL remaining parallel slots (`{}` open of `{}`)** across distinct tracks — including running BOTH `world-economy-web-research` (`specialist_run`) AND `world-economy-user-trier` (`qa_pass`) simultaneously on `world-economy` when `qa_eligible == true`!\n\
                - When `recommended_intensity` is **`moderate`** / **`light`** or **`throttle`** (on/ahead of glidepath or 5h burst `< 40%`): step down model weight/concurrency smoothly so you land cleanly on `{:.1}%` without tripping the 5h guardrail.\n\
                - In `reset_ratio_ramp`: do NOT force busywork when pools are `calm` / `idle` early in the week.\n\
                - In `steady_daily`: only act when behind `daily_target_percent`, using disciplined `focused` tasks; back off if `daily_met`.\n\
             4. Pick the highest-leverage `dispatch_mode` for each chosen track:\n\
                - `specialist_run` (`target_agent_profile_id` = read-only research/domain specialist such as `world-economy-web-research`): runs directly on the pinned expiring harness/model even while coding waves are active.\n\
                - `qa_pass` (`target_agent_profile_id` = project's `human_trier` profile or `human-trier`): live black-box QA pass whose report docks at the PM when `qa_eligible == true`.\n\
                - `pm_review_brief` (no agent profile): clean, quota-math-free goal review brief for `coding_idle` projects (granular review or deep multi-pass audit).\n\
             5. Remember: NEVER mention quota percentages, burn velocity, or reset math inside `prompt`!\n\
             6. If NO dispatch is warranted right now (or if you want to customize next check cadence), call `update_quota_strategy(defer_next_check_secs=..., decision_summary=...)`.\n\
             7. Finish with a crisp 2-3 sentence summary noting current hourly burn vs. required rate and your exact actions.",
            overview.cluster_idle,
            overview.idle_secs,
            overview.active_builders_count,
            overview.config.enabled,
            overview.config.pacing_mode.as_str(),
            overview.config.cram_window_hours,
            overview.config.reserve_floor_percent,
            overview.config.final_reserve_floor_percent,
            overview.config.target_landing_buffer_hours,
            overview.config.daily_target_percent,
            overview.config.entropy_ceiling.as_str(),
            overview.config.veto_window_secs,
            overview.config.max_concurrent_goal_runs,
            eff_concurrency,
            active_in_flight,
            adaptive_cadence,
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
            overview.config.final_reserve_floor_percent,
            overview.config.target_landing_buffer_hours,
            eff_concurrency.saturating_sub(active_in_flight),
            eff_concurrency,
            overview.config.final_reserve_floor_percent,
        );
        self.run_prompt(call_id, prompt, events).await
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> QuotaStrategistAgent for HarnessQuotaStrategistAgent<M> {
    fn model_name(&self) -> Option<&str> {
        Some(self.model.name())
    }

    fn resolved_model_name(&self) -> Option<String> {
        if let Some(ref reg) = self.building_models {
            let name = reg.effective_model_name(SLOT_QUOTA_STRATEGIST);
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
        self.model_name().map(str::to_string)
    }

    async fn handle(
        &self,
        req: QuotaStrategistRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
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
            "## Incoming Quota Strategist Request (topic=`{}`)\n{}\n",
            req.topic, req.directive
        ));
        self.run_prompt(req.call_id, prompt, events).await
    }
}
