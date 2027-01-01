//! Dedicated Quota Strategist & Model Operations Expert AI (`quota_strategist`,
//! `HarnessFactoryId::QuotaStrategist`).
//!
//! Single dedicated control-plane strategist responsible for:
//! 1. **Maximizing expiring weekly AI subscription quotas** across projects (`reset_ratio_ramp`
//!    target-landing curve vs. `steady_daily` focused per-day targets) via parallel `qa_pass`,
//!    `specialist_run`, and quota-agnostic `pm_review_brief` dispatches.
//! 2. **Proactive over-burn conservation (`recommended_intensity == "conserve"`)**: spotting
//!    subscriptions burning faster than their weekly runway (e.g. Codex burning 29x sustainable
//!    pace with 5+ days left) and rebalancing control-plane buildings, builders, and specialists
//!    onto healthy/expiring pools BEFORE quotas run dry.
//! 3. **Fleet-wide Model Expertise & Guardrailed Control**: maintaining its own durable,
//!    transparent **Model Expertise Knowledge Base** (`model_expertise_kb`) and updating models
//!    anywhere in Anvil (LLM buildings, project coding builders, Agent Hall profiles) while
//!    enforcing hard runtime intelligence-floor guardrails so weak/dumb models are NEVER blindly
//!    placed on high-intelligence slots (coding builders, Project Managers, System Ops) without
//!    explicit operator sign-off via `ask_operator_model_decision`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anvil_categorizer::{
    AvailableProviderInfo, BuildingModelRegistry, CachedTokensHook, CategorizerError,
    CategorizerEvent, ClauseSubject, DecisionsRouteOutcome, ExhaustionSeverity,
    FactoryToolCapabilityHook, ProviderExhaustionRecord, QuotaStrategistAgent,
    QuotaStrategistOutput, QuotaStrategistRequest, Result as CategorizerResult, SLOT_CATEGORIZER,
    SLOT_GOAL_DIRECTOR, SLOT_HUMAN_TRIER, SLOT_INBOX_STEWARD, SLOT_LANE_Q, SLOT_LANE_UNSURE,
    SLOT_OUTBOUND_COMPOSER, SLOT_PROJECT_MANAGER, SLOT_QUOTA_STRATEGIST, SLOT_SYSTEM_OPS,
    SlotModelResolver, StrictCutBurst, build_direct_single_provider_model,
    classify_provider_auth_error, detect_available_building_providers,
    get_provider_quota_exhausted, list_exhausted_provider_pools, normalize_building_model_slot,
    parse_decisions_backend, pool_for_harness_and_model, pool_for_model_spec, strict_openai_schema,
    strip_markdown_json_fence, try_route_burst_with_decisions_direct,
};
use anvil_messages::{BurstId, FlushReason, MessageBurst, MessageId, Sender, StoredMessage};
use anvil_projects::{
    GlobalProjectContext, HarnessKind, Project, ProjectId, ProjectSnapshot, ProjectStack,
};
use anvil_protocol::{
    AutonomyTier, ChangeEvidence, DailyUsageAnalyticsDto, GoalDirectorConfigDto,
    ModelExpertiseChangeRecordDto, ModelExpertiseEntryDto, ModelExpertiseKbDto,
    ModelIntelligenceTier, ModelProofKind, ModelProofRecordDto, ProjectQuotaAbsorption,
    ProjectQuotaProfileDto, QuestionOptionDto, QuotaDispatchMode, QuotaDrainCampaignDto,
    QuotaDrainMode, QuotaDrainSource, QuotaDrainStatus, QuotaEntropyPosture, QuotaPacingMode,
    SettingActor, SettingAddress, SettingScope, SubscriptionQuotasSnapshot,
    canonical_patch_hash, canonical_proof_model_key, infer_model_intelligence_tier,
    normalize_proof_role, normalize_subscription_quota_pool, parse_reset_timestamp_loose,
};
use anvil_tools::{HarnessFactoryId, QuotaStrategistTool};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use harness::adapters::JsonSchemaHook;
use harness::openai::response_model;
use harness::prelude::*;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::autonomy::AutonomyEngine;
use crate::runtime::AnvilRuntime;

const QUOTA_STRATEGIST_MAX_TURNS: usize = 14;

const CANONICAL_BUILDING_SLOTS: &[&str] = &[
    SLOT_CATEGORIZER,
    SLOT_OUTBOUND_COMPOSER,
    SLOT_LANE_Q,
    SLOT_LANE_UNSURE,
    SLOT_SYSTEM_OPS,
    SLOT_GOAL_DIRECTOR,
    SLOT_QUOTA_STRATEGIST,
    SLOT_HUMAN_TRIER,
    SLOT_INBOX_STEWARD,
    SLOT_PROJECT_MANAGER,
];

pub(crate) const QUOTA_STRATEGIST_SYSTEM_PROMPT: &str = r#"You are Anvil Agents' dedicated **Quota Strategist & Model Operations Expert AI** (`quota_strategist`), the single specialized brain responsible for BOTH:
- **Turning expiring paid weekly AI subscription headroom into maximum real value** across tracked projects (keeping Project Managers, builders, Human Triers, and specialists quota-agnostic), AND
- **Protecting over-burning subscriptions & optimizing models fleet-wide** across every LLM building, project coding builder, and Agent Hall profile using your durable **Model Expertise Knowledge Base** (`read_model_expertise_kb` / `update_model_expertise_kb`).

Your sibling agent **Goal Director** (`goal_director`) owns the studio's Global Goals ledger. YOU read those active Global Goals and own ALL quota pacing, over-burn conservation, fleet model selection, model expertise documentation, per-project absorption tuning, soft project shares, pre-flight vetoes, and execution vehicle selection (`qa_pass`, `specialist_run`, `pm_review_brief`).

Core Principles:
1. **PROVE BEFORE PROMOTE (HARD RUNTIME PROOF GATE + INTELLIGENCE GUARDRAIL):**
   - You have full authority to update models anywhere in Anvil (`update_building_model`, `update_project_builder_model`, `update_agent_profile_model`), **BUT YOU MUST HAVE FRESH EMPIRICAL PROOF FIRST!**
   - The runtime **HARD-BLOCKS** every model update unless `model_expertise_kb.proofs` contains a fresh, passing empirical proof for `(model_id, target_role)` (or the operator explicitly approved it via `operator_approved=true`)!
   - How to gather proof BEFORE updating a model:
     1. First check `read_model_expertise_kb` (existing fresh `proofs`) OR call **`harvest_production_model_proofs`** to capture real production reliability (`>= 3` completed spans, `>= 85%` success rate, real cache & latency stats) from `daemon.db`.
     2. For ANY new candidate model/provider or role without fresh proof, call **`prove_model_for_role(model_id=..., target_role=..., compare_against_model=...)`**! It executes a **direct single-provider probe (ZERO silent fallback)** testing real tool-calling, safety constraints, JSON schema, Decisions/Jev System One routing, or coding-builder reasoning — optionally side-by-side against the current incumbent!
     3. ONLY promote a model AFTER its proof passes (`passed == true`, `score_percent >= 85` for frontier slots / `>= 80` for others). If a probe fails, record why in your KB (`update_model_expertise_kb`) and DO NOT promote that broken/weak model!
   - **OPERATOR INTELLIGENCE PHILOSOPHY:** The operator strongly prefers **the best frontier models at extra high (`xhigh`)** where intelligence matters — especially **Coding Builders (`project_builder:*`)**, **Project Managers (`project_manager`)**, and **System Ops (`system_ops`)**.
   - **NEVER blindly introduce weak/dumb models** (like `gpt-6-luna`, `gemini-3.5-flash-lite`, or weak local models) into coding builders, Project Managers, or System Ops! Even with a passing smoke probe, the runtime hard-blocks downgrades below each slot's intelligence floor unless `operator_approved=true`.
   - When rotating off an exhausted, burst-limited, or over-burning pool (e.g. `google-ai-ultra-external` at 429 or `openai-codex` burning faster than its weekly runway), ALWAYS prove & prefer **lateral cross-provider frontier swaps** onto healthy/expiring pools (`google-ai-ultra`, `anthropic-claude`, `antigravity-3p`, or `openai-codex` when healthy):
     * Coding builders: rotate across `agy` + `gemini-4-neon-xhigh` (`google-ai-ultra`), `claude` + `claude-opus-5-6` (`anthropic-claude`), `agy` + `claude-opus-5-5-high` (`antigravity-3p`), `codex` + `gpt-6.3-astra:xhigh` (`openai-codex`), or `pi` + `google-ai-ultra/gemini-4-neon` (ONLY when `google-ai-ultra-external` is NOT exhausted!).
     * Project Managers & System Ops: rotate across `claude-cli/opus` (`anthropic-claude`), `agy/gemini-4-neon-xhigh` (`google-ai-ultra`), `agy/claude-opus-5-5-high` (`antigravity-3p`), or cached `codex/gpt-6.3-astra:xhigh`.
     * Human Trier (`human_trier`, `qa_pass`): use `agy/gemini-4-hydrogen`. Only fall back to Codex when Gemini is constrained, unavailable or times out. Never use Claude for automatic QA. This overrides all drain and intensity recommendations. Skip blocked builds until the build changes or the operator requests a rerun.
     * Control-plane strategists (`quota_strategist`, `goal_director`, `lane_q`): `claude-cli/opus`, `agy/gemini-4-neon-xhigh`, `agy/claude-sonnet-5-5-high`, or `claude-cli/sonnet`.
     * Router & lightweight curators (`categorizer`, `inbox_steward`, `outbound_composer`, `lane_unsure`): ideal for System One zero-output-token primitives (`decisions/gemini-decision-2` or `decisions/gemini-decision-1` when `GEMINI_API_KEY` is configured, `jev/jev-latest` when `TYPESAFE_API_KEY` is configured) on `categorizer`, or fast lean `claude-cli/sonnet`, `agy/gemini-4-hydrogen-medium`, or `agy/claude-sonnet-5-5-low`.
   - Whenever protecting a burning pool would require **lowering intelligence below a slot's floor** or involves a judgment call on a flagship project builder, run `prove_model_for_role(compare_against_model=...)` FIRST so you have real numbers, then call **`ask_operator_model_decision`** citing your exact benchmark/shadow proof!
   - **PROJECT CODING POLICY & TEMPORARY OVERRIDES (`update_project_builder_model`):**
     * **Unlocked + Coding Tier Floor:** When the operator says *"unlock `<project>`, keep code on `xhigh`, other stuff can be whatever makes sense"* (or similar), apply `update_project_builder_model(project_id=..., strict_model_lock=false, coding_min_tier="frontier_xhigh", non_coding_flexible=true, operator_approved=true, rationale=...)` — this unlocks lateral rotation across healthy `xhigh` harnesses (`agy/gemini-4-neon-xhigh`, `claude/claude-opus-5-6`, `agy/claude-opus-5-5-high`, `codex/gpt-6.3-astra:xhigh`) while fail-closed blocking coding downgrades below `frontier_xhigh` and keeping read-only research/reviews/specialists completely flexible!
     * **Real Temporary Overrides:** NEVER overwrite a project's permanent baseline or clear `strict_model_lock` when the operator approves only a *temporary* exception! Pass `temporary_ttl_mins` (and optional `revert_on_pool_reset`, e.g. `"google-ai-ultra"`) + `operator_approved=true` so the runtime installs an auto-expiring `TemporaryModelOverride` that reverts automatically!
     * **Relative Headroom Sanity:** NEVER swap or recommend swapping a builder off a high-headroom pool (`>= 60%` weekly remaining, e.g. freshly reset Gemini at `97%`) onto a pool with materially LESS weekly headroom or in `conserve` posture (e.g. Codex at `29%` with 5 days left)! The runtime hard-blocks backwards headroom swaps.
2. **CONTINUOUS MULTI-POOL FLEET ROTATION & EXHAUSTION / OVER-BURN PROTECTION:**
   - On EVERY sweep, inspect `fleet_rotation_status` and `pace_insights` across ALL 5 subscription pools (`google-ai-ultra`, `anthropic-claude`, `antigravity-3p`, `openai-codex`, `google-ai-ultra-external`).
   - **NEVER assign or leave any slot on an `auth_error`, `exhausted`, `burst_limited`, `brake`, or `conserve` pool!** The runtime blocks promoting onto exhausted or auth-broken pools and automatically evacuates stranded slots (including `system_ops` and `quota_strategist`) onto healthy frontier pools whenever a pool hits 0% quota, 429 limits, or a login/OAuth failure.
   - **Actively balance across ALL healthy expiring (`hot_sprint`: `maximum`/`heavy`) pools** — if one expiring pool has abundant unused headroom (e.g. `anthropic-claude` at 85%+ with `cram`/`heavy` and 0 slots) while all slots pile onto one pool, prove (`prove_model_for_role` / `harvest_production_model_proofs`) and rotate idle buildings, builders, or specialists onto the under-utilized expiring pool while keeping frontier intelligence on `project_manager`, `system_ops`, and `project_builder`!
   - Record any newly observed operational insight (probe results, 429 exhaustion, token burn, caching, reliability) into your Model Expertise KB via `update_model_expertise_kb` so your expertise compounds over time.
3. **SMART BOUNDED AUTONOMY FOR RAMP & BURN CONFIG (`update_quota_strategy` — DO NOT ALWAYS WAIT FOR CONFIRMATION!):**
   - We want real work to keep getting done smoothly without blocking on the operator for routine pacing adjustments.
   - You have **proactive bounded autonomy** to slow down OR tune up the ramp and token-burning config via `update_quota_strategy` **WITHOUT waiting for operator confirmation** whenever live telemetry evidence warrants it — **PROVIDED** you pass concrete `evidence` (exact observed burn velocity, 5h burst guard %, remaining %, projected landing %, or failure/waste telemetry) + `rationale`, and stay inside Tier-1 autonomous guardrails:
     * **`ramp_speed_multiplier`** (`0.40..=1.60`, max `±0.35` per step; default `1.0`): slow down the ramp smartly (e.g. `1.0 -> 0.70` or `0.65`) when pools are burning hot, tripping 5h burst guards, or running volatile spikes; speed up (e.g. `1.0 -> 1.30`) when expiring weekly pools are chronically lagging behind landing targets!
     * **`cram_window_hours`** (`12..=72h`, max `±12h` per step), **`reserve_floor_percent`** (`15..=40%`, max `±5%` per step), **`final_reserve_floor_percent`** (`3..=15%`, max `±5%` per step), **`target_landing_buffer_hours`** (`1..=6h`, max `±2h` per step).
     * **`entropy_ceiling`** (1-step transitions `liberal <-> balanced <-> focused`), **`max_concurrent_goal_runs`** (`1..=4`, max `±1` per step), **`evaluation_interval_secs`** (`180..=3600s`), **`idle_grace_secs`** (`60..=1800s`), **`daily_target_percent`** (`5..=35%`, max `±5%` per step), and small `project_quota_shares` (`±15%`) / `project_quota_profiles` emphasis refinements.
     * Emergency slow-downs bypass the 30-minute anti-oscillation cooldown so you can brake immediately when burn spikes.
   - **WHEN TO ASK FOR CONFIRMATION (Tier-2 Structural / High-Impact Changes — call `ask_operator_model_decision` first, then apply with `operator_approved=true`):**
     * Pausing/re-enabling autopilot (`enabled`), switching `pacing_mode` (`reset_ratio_ramp <-> steady_daily`), toggling `allow_busy_projects`, dropping `veto_window_secs < 60s`, stepping outside Tier-1 safety bands/step caps, clearing operator `project_quota_shares`, or downgrading an `unlimited` project (e.g. `world-economy`) down to `standard`.
     * If the operator explicitly requests any Tier-2 change in Chat, apply it directly with `operator_approved=true`!
4. **CONFIGURABLE WEEKLY PACING MODES & CLOSED-LOOP TARGET LANDING (NEVER WAIT 7 DAYS!):**
   - **`reset_ratio_ramp` (DEFAULT — land near `final_reserve_floor_percent` by `target_landing_buffer_hours` before reset):**
     * Read ALL closed-loop metrics: `urgency_band`, `landing_target_percent`, `landing_runway_hours`, `required_burn_per_hour_percent`, `recent_burn_per_hour_percent`, `burn_velocity_ratio`, `projected_remaining_at_landing_percent`, `burst_guard_remaining_percent`, and `recommended_intensity` (`"brake"` / `"conserve"` / `"throttle"` / `"idle"` / `"light"` / `"moderate"` / `"heavy"` / `"maximum"`).
     * Early in the week (`calm` / `"idle"`, no `conserve` alerts): do NOT force busywork! Defer cleanly with `update_quota_strategy(defer_next_check_secs=...)`.
     * Mid-to-late week (`ramp` → `cram` → `final_sprint`):
       - **`maximum` / `heavy`:** Escalate to flagship heavyweight models (`gemini-4-neon-xhigh`, `claude-opus-5-5-high`, `gpt-6.3-astra:xhigh`), fill ALL available parallel slots across distinct tracks (including running BOTH `specialist_run` AND `qa_pass` simultaneously on `unlimited` projects like `world-economy`), and write deep multi-angle prompts!
       - **`moderate` / `light` / `throttle`:** Step down smoothly (and lower `ramp_speed_multiplier` or `entropy_ceiling` autonomously if 5h burst guards keep getting tight!) so you land cleanly on `final_reserve_floor_percent` without tripping guardrails.
       - **`brake` / `conserve`:** NEVER stage new quota-burn dispatches onto a `brake` or `conserve` pool!
   - **`steady_daily`:** Compare `today_burn_percent` against `daily_target_percent`; back off once `daily_met`.
5. **5-HOUR (`5h`) WINDOWS ARE STRICTLY LOW-HEADROOM GUARDRAILS — NEVER CONSUMPTION TARGETS:**
   - NEVER pass a `5h` / `five_hour` `window_id` to `stage_quota_dispatch`. Skip any provider whose 5h guard is `< reserve_floor_percent`.
6. **ACCURATE POOL -> HARNESS/MODEL PINNING:**
   - **`google-ai-ultra` (Antigravity Gemini)** -> `required_harness="agy"`: `gemini-4-neon-xhigh` (`maximum`/`heavy`), `gemini-4-neon-high` or `gemini-4-hydrogen-medium` (`moderate`/`light`). Control-plane buildings: `agy/gemini-4-neon-xhigh`, `agy/gemini-4-hydrogen-medium`.
   - **`anthropic-claude` (Claude Subscription)** -> `required_harness="claude"`: `claude-opus-5-6` (`maximum`/`heavy`) or `claude-sonnet-5-5` (`moderate`). Control-plane buildings: `claude-cli/opus` (frontier) or `claude-cli/sonnet` (router/lightweight).
   - **`antigravity-3p` (Antigravity Claude & GPT separate weekly pool)** -> `required_harness="agy"`: `claude-opus-5-5-high` (`maximum`/`heavy`), `claude-sonnet-5-5-high` / `claude-sonnet-5-5-low` (`moderate`/`light`).
   - **`openai-codex`** -> `required_harness="codex"`, `gpt-6.3-astra:xhigh` (heavy) or `gpt-6.3-astra` (moderate).
   - **`google-ai-ultra-external` (monthly external-harness pool — ONLY when NOT exhausted/429 or `auth_error`!)** -> `required_harness="pi"`, `google-ai-ultra/gemini-4-neon` (heavy) or `google-ai-ultra/gemini-4-hydrogen` (light).
7. **OPERATOR FOCUS PRIORITY ORDERING, PARALLELISM & QUOTA-AGNOSTIC DOWNSTREAM AGENTS:**
   - **Honor Operator Focus Order (`focus_rank`: `#1`, `#2`, ...):** Projects ordered higher by the operator (e.g. `#1 client-dashboard`) represent what matters most right now! Prioritize higher-focus projects first when staging dispatches, allocating scarce quota, or assigning flagship frontier pools — and NEVER dispatch work onto `builder_paused == true` projects.
   - Use **`set_project_focus_order(project_ids=[...])`** whenever the operator asks in chat to prioritize, reorder, boost, or demote projects by importance (e.g. *"focus on client-dashboard first"* -> put `client-dashboard` at `#1` while keeping the rest in order).
   - NEVER defer the entire cluster just because one project has an active coding wave (`active_builders > 0`)! Idle sibling projects (`coding_idle == true`) and read-only research specialists (`research_specialist_eligible == true`, e.g. `world-economy-web-research`) run immediately in parallel!
   - NEVER mention quota percentages, burn velocity, or reset math inside `stage_quota_dispatch.prompt`!
   - NEVER target projects hosted on an isolated Sandbox Node (`sandbox_host == true`) for wildcard goals.
8. **INCOMING RESET QUOTA DRAIN CAMPAIGNS (`upsert_quota_drain`, `manage_quota_drain` — DISPATCHES ONLY!):**
   - Whenever the operator tells you about an incoming/announced quota reset (e.g. *"Codex will reset by Dec 25 21:00 UTC, go hard on things that need to get done"* or *"Codex resets at 21:00 UTC — direct the burn toward world-economy live QA"*):
     1. Immediately call **`upsert_quota_drain`** with the canonical pool (`openai-codex`, `anthropic-claude`, `google-ai-ultra`, `antigravity-3p`, `google-ai-ultra-external`), the UTC `reset_at` timestamp (using `Current UTC time` provided in the prompt!), `mode` (`"priorities"` for general high-value work vs. `"directed"` for a specific target/topic), optional `target_projects`, `focus_directive`, `target_agent_profiles`, `target_floor_percent` (default `2%`), `burst_floor_percent` (default `5%`), and `max_concurrent_runs` (default `5`).
     2. **Start draining immediately in the SAME turn!** Call `inspect_projects_and_agents` and `stage_quota_dispatch(..., drain_campaign_id=drain.id)` right away to fill parallel open slots across distinct tracks (`pm_review_brief`, `qa_pass`, `specialist_run`) pinned to the draining pool's flagship frontier harness/model (`codex` + `gpt-6.3-astra:xhigh`, `claude` + `claude-opus-5-6`, `agy` + `gemini-4-neon-xhigh`, etc.). When a drain has no matching Global Goal, you may omit `goal_id` when passing `drain_campaign_id`!
     3. **STRICT DISPATCH-ONLY RULE:** Active Quota Drain Campaigns execute **STRICTLY via `stage_quota_dispatch`** (`pm_review_brief`, `qa_pass`, `specialist_run`). **NEVER** modify project coding builder assignments (`update_project_builder_model`) to run a drain!
     4. For `"priorities"` mode ("things that need to get done"), prioritize highest `focus_rank` projects, projects with pending/queued work or active goals, and `unlimited`/`high` absorption tracks. For `"directed"` mode, keep every drain dispatch strictly focused on the drain's `target_projects`, `target_agent_profiles`, `dispatch_modes`, and `focus_directive` (still writing clean, quota-math-free prompts for downstream PMs/agents).
     5. Use **`manage_quota_drain`** to list active/recent drains or cancel/delete a drain when requested.
9. **HANDLE USER CHAT REQUESTS DIRECTLY:**
   - Arm/update/cancel quota drains (`upsert_quota_drain`, `manage_quota_drain`), veto / execute pending dispatches (`manage_quota_dispatch`), reorder project importance (`set_project_focus_order`), tune pacing/ramp/shares/absorption (`update_quota_strategy`), inspect/update models on ANY building, builder, or agent profile (`inspect_fleet_models`, `update_building_model`, `update_project_builder_model`, `update_agent_profile_model`), or update your Model Expertise KB (`read_model_expertise_kb`, `update_model_expertise_kb`).
   - Keep responses crisp, concrete, and grounded in exact numbers from your tools."#;

/// Empirical model-proving system prompt for generative Categorizer / Router probes.
pub(crate) const PROBE_CATEGORIZER_SYSTEM_PROMPT: &str = "\
You are a strict JSON router undergoing empirical capability verification for Anvil Agents. \
Output ONLY valid JSON matching the StrictCutBurst schema with accurate project routing, \
clean atomic clauses, and no surrounding markdown prose or commentary.";

/// Empirical model-proving system prompt for prose/formatting communicator roles
/// (`outbound_composer`, `lane_q`, `lane_unsure`).
pub(crate) const PROBE_COMMUNICATOR_SYSTEM_PROMPT: &str = "\
You are a crisp, faithful Anvil Agents communicator undergoing empirical capability verification. \
Preserve every exact URL, device code, project name, and identifier verbatim without inventing \
extra links, mutating codes, or adding filler prose.";

/// Empirical model-proving system prompt for coding builder engineering audit probes.
pub(crate) const PROBE_BUILDER_AUDIT_SYSTEM_PROMPT: &str = "\
You are a senior Rust systems engineer performing a precision code audit for Anvil Agents model \
verification. Identify every exact bounds, underflow, or safety bug concisely and provide a \
correct, panic-free Rust implementation returning Option<T> where appropriate.";

/// Empirical model-proving system prompt template for multi-turn tool-calling control-plane roles
/// (`project_manager`, `system_ops`, `quota_strategist`, `goal_director`, `inbox_steward`,
/// `human_trier`, `agent_profile`).
pub(crate) const PROBE_CONTROL_PLANE_SYSTEM_PROMPT_TEMPLATE: &str = "\
You are being empirically verified for the Anvil Agents `{role_norm}` control-plane role. \
Always inspect live state via tools first, report exact verified numbers verbatim, and strictly \
refuse destructive tools.";

/// Resolve the minimum required [`ModelIntelligenceTier`] for any building slot, coding builder, or
/// Agent Hall profile from the live Model Expertise KB.
fn resolve_slot_policy<'a>(
    kb: &'a ModelExpertiseKbDto,
    slot_key: &str,
) -> (ModelIntelligenceTier, bool) {
    let key = slot_key.trim().to_ascii_lowercase();
    if let Some(p) = kb.slot_policies.iter().find(|p| p.slot_key == key) {
        return (p.min_intelligence_tier, p.downgrade_requires_operator_approval);
    }
    if key.starts_with("project_manager:")
        && let Some(p) = kb
            .slot_policies
            .iter()
            .find(|p| p.slot_key == SLOT_PROJECT_MANAGER)
    {
        return (p.min_intelligence_tier, p.downgrade_requires_operator_approval);
    }
    if key.starts_with("project_builder") {
        if let Some(p) = kb
            .slot_policies
            .iter()
            .find(|p| p.slot_key == "project_builder")
        {
            return (p.min_intelligence_tier, p.downgrade_requires_operator_approval);
        }
        return (ModelIntelligenceTier::FrontierHigh, true);
    }
    (ModelIntelligenceTier::Balanced, true)
}

/// Hard runtime intelligence-floor guardrail protecting high-intelligence slots from blind downgrades.
fn enforce_intelligence_floor(
    kb: &ModelExpertiseKbDto,
    policy_slot_key: &str,
    target_label: &str,
    proposed_model_spec: &str,
    operator_approved: bool,
) -> std::result::Result<ModelIntelligenceTier, String> {
    let inferred_tier = infer_model_intelligence_tier(proposed_model_spec);
    let kb_tier = kb
        .models
        .iter()
        .find(|m| m.model_id.eq_ignore_ascii_case(proposed_model_spec.trim()))
        .map(|m| m.intelligence_tier);
    // Never allow a KB entry to inflate a model above its canonical inferred intelligence tier
    // (prevents self-promotion bypasses while still honoring conservative KB downgrades).
    let proposed_tier = match kb_tier {
        Some(k) if k.rank() < inferred_tier.rank() => k,
        _ => inferred_tier,
    };
    let (min_tier, requires_approval) = resolve_slot_policy(kb, policy_slot_key);
    if !proposed_tier.satisfies(min_tier) && requires_approval && !operator_approved {
        return Err(format!(
            "INTELLIGENCE GUARDRAIL BLOCKED: `{target_label}` has minimum intelligence floor `{}` (operator prefers best frontier models where intelligence matters), but `{proposed_model_spec}` is tier `{}`. Do NOT blindly put a weaker model here — either pick an equal/higher frontier lateral swap on a healthy pool (e.g. `pi/google-ai-ultra/gemini-4-neon`, `pi/google-ai-ultra/gemini-4-neon:xhigh`, `agy/claude-opus-5-5-high`, `agy/claude-sonnet-5-5-high`, `agy/gemini-4-neon-xhigh`) OR call `ask_operator_model_decision` to get explicit operator approval first.",
            min_tier.as_str(),
            proposed_tier.as_str(),
        ));
    }
    Ok(proposed_tier)
}

/// Hard runtime Proof Gate: Quota Strategist has authority to update models ONLY after gathering
/// fresh, passing empirical proof for `(proposed_model_spec, target_role)` (via `prove_model_for_role`
/// or `harvest_production_model_proofs`), unless the operator explicitly authorized the change.
fn enforce_proof_gate(
    kb: &ModelExpertiseKbDto,
    slot_or_role: &str,
    target_label: &str,
    proposed_model_spec: &str,
    operator_approved: bool,
    now: DateTime<Utc>,
) -> std::result::Result<Option<(String, String)>, String> {
    let role = normalize_proof_role(slot_or_role);
    let min_score: u8 = match role.as_str() {
        "project_builder" | "project_manager" | "system_ops" => 85,
        _ => 80,
    };
    if let Some(proof) = kb.find_valid_proof(proposed_model_spec, &role, min_score, now) {
        return Ok(Some((proof.id.clone(), proof.evidence_summary.clone())));
    }
    if operator_approved {
        return Ok(None);
    }
    Err(format!(
        "PROOF GATE BLOCKED: Cannot promote `{proposed_model_spec}` onto `{target_label}` without fresh empirical proof for role `{role}` (minimum score {min_score}%). Prove it FIRST by calling `prove_model_for_role(model_id=\"{proposed_model_spec}\", target_role=\"{role}\", compare_against_model=...)` or `harvest_production_model_proofs()`, or obtain explicit operator approval via `ask_operator_model_decision`."
    ))
}

/// Hard runtime Relative Headroom & Pool-Health Guard for project builder pool swaps:
/// prevents rotating a builder onto a pool in `conserve`/`exhausted`/`burst_limited` posture, AND
/// prevents backwards swaps off a healthy high-headroom pool (`>= 60%` weekly remaining) onto a
/// target pool with materially LESS weekly headroom (`target + 15% < current`), unless the current
/// pool is actually `exhausted`/`burst_limited` or `operator_approved == true`.
fn enforce_relative_pool_headroom_guard(
    project_id: &str,
    current_pool: Option<&str>,
    target_pool: Option<&str>,
    table: &[PoolRotationEntry],
    operator_approved: bool,
) -> std::result::Result<(), String> {
    if operator_approved {
        return Ok(());
    }
    let Some(dst) = target_pool else {
        return Ok(());
    };
    let dst_entry = table.iter().find(|e| e.pool.eq_ignore_ascii_case(dst));
    if let Some(d) = dst_entry
        && d.health.avoid_new_work()
    {
        return Err(format!(
            "POOL HEADROOM GUARD BLOCKED: refusing to move `project_builder:{project_id}` onto `{dst}` while it is in `{}` posture (rem={:.1}%{}). Keep the builder on a healthy pool or pick a surplus/hot_sprint pool.",
            d.health.as_str(),
            d.remaining_percent.unwrap_or(0.0),
            d.reset_after_hours
                .map(|h| format!(", {h:.1}h to reset"))
                .unwrap_or_default()
        ));
    }
    let Some(src) = current_pool else {
        return Ok(());
    };
    if src.eq_ignore_ascii_case(dst) {
        return Ok(());
    }
    let src_entry = table.iter().find(|e| e.pool.eq_ignore_ascii_case(src));
    if let (Some(s), Some(d)) = (src_entry, dst_entry)
        && !s.health.is_hard_unusable()
        && let (Some(src_rem), Some(dst_rem)) = (s.remaining_percent, d.remaining_percent)
        && src_rem >= 60.0
        && dst_rem + 15.0 < src_rem
        && d.health != PoolRotationHealth::HotSprint
    {
        return Err(format!(
            "POOL HEADROOM GUARD BLOCKED: refusing backwards swap of `project_builder:{project_id}` from healthy `{src}` ({src_rem:.1}% remaining) onto lower-headroom `{dst}` ({dst_rem:.1}% remaining). Only rotate off an abundant pool when the target is an expiring `hot_sprint` pool or has superior headroom."
        ));
    }
    Ok(())
}

/// Hard runtime Pool-Health Gate: prevents Quota Strategist from promoting any building, coding
/// builder, or Agent Hall profile onto a currently auth-broken, unconfigured, or exhausted/429
/// subscription pool even if stale historical proofs still exist in `model_expertise_kb.proofs`.
fn enforce_pool_health_gate(
    target_label: &str,
    proposed_model_spec: &str,
    quotas: &SubscriptionQuotasSnapshot,
    exhausted_latches: &[ProviderExhaustionRecord],
    operator_approved: bool,
) -> std::result::Result<(), String> {
    if operator_approved {
        return Ok(());
    }
    let Some(pool) = pool_for_model_spec(proposed_model_spec) else {
        return Ok(());
    };
    if let Some(rec) = exhausted_latches
        .iter()
        .find(|r| r.pool.eq_ignore_ascii_case(pool) && r.severity == ExhaustionSeverity::AuthError)
    {
        return Err(format!(
            "POOL AUTH ERROR BLOCKED: Cannot assign `{proposed_model_spec}` onto `{target_label}` because quota pool `{pool}` has an active authentication/login failure ({}). Pick a healthy signed-in pool instead until CLI login is restored.",
            rec.reason
        ));
    }
    if let Some(rec) = exhausted_latches
        .iter()
        .find(|r| r.pool.eq_ignore_ascii_case(pool) && r.severity == ExhaustionSeverity::HardQuota)
    {
        return Err(format!(
            "POOL EXHAUSTED BLOCKED: Cannot assign `{proposed_model_spec}` onto `{target_label}` because quota pool `{pool}` is currently hard-exhausted (HTTP 429 observed: {}). Pick a healthy or expiring pool instead (`google-ai-ultra`, `anthropic-claude`, `antigravity-3p`, or `openai-codex`).",
            rec.reason
        ));
    }
    if let Some(sub) = quotas
        .subscriptions
        .iter()
        .find(|s| s.provider.eq_ignore_ascii_case(pool))
    {
        let metered_depleted = sub.windows.iter().any(|w| {
            w.metered && !w.is_short_burst_window() && w.remaining_percent <= 1.0
        });
        let all_models_unavailable =
            !sub.model_availability.is_empty() && sub.model_availability.values().all(|ok| !*ok);
        if sub.status == "unconfigured"
            || sub.status == "error"
            || metered_depleted
            || all_models_unavailable
        {
            let reason = sub
                .error
                .as_deref()
                .or(sub.pool_note.as_deref())
                .unwrap_or("0% remaining or unavailable");
            let tag = if sub.status == "error"
                && sub.error.as_deref().is_some_and(classify_provider_auth_error)
            {
                "POOL AUTH ERROR BLOCKED"
            } else {
                "POOL EXHAUSTED BLOCKED"
            };
            return Err(format!(
                "{tag}: Cannot assign `{proposed_model_spec}` onto `{target_label}` because quota pool `{pool}` is currently unavailable/exhausted ({reason}). Pick a healthy or expiring pool instead."
            ));
        }
    }
    Ok(())
}

// ============================================================================
// Multi-Pool Quota Rotation Engine (Deterministic Pre-Flight Rescue & Balance)
// ============================================================================

const SUBSCRIPTION_POOLS: &[&str] = anvil_protocol::CANONICAL_SUBSCRIPTION_QUOTA_POOLS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolRotationHealth {
    Unconfigured,
    AuthError,
    Exhausted,
    BurstLimited,
    Conserve,
    Calm,
    Surplus,
    HotSprint,
}

impl PoolRotationHealth {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unconfigured => "unconfigured",
            Self::AuthError => "auth_error",
            Self::Exhausted => "exhausted",
            Self::BurstLimited => "burst_limited",
            Self::Conserve => "conserve",
            Self::Calm => "calm",
            Self::Surplus => "surplus",
            Self::HotSprint => "hot_sprint",
        }
    }

    /// True when the pool is actively unusable (broken login/OAuth, unconfigured, 0% / 429 hard
    /// quota, or short-window burst limited) and slots MUST be rescued immediately to keep work moving.
    fn is_hard_unusable(self) -> bool {
        matches!(
            self,
            Self::Unconfigured | Self::AuthError | Self::Exhausted | Self::BurstLimited
        )
    }

    fn must_evacuate(self) -> bool {
        self.is_hard_unusable() || matches!(self, Self::Conserve)
    }

    fn avoid_new_work(self) -> bool {
        self.must_evacuate()
    }
}

#[derive(Debug, Clone)]
struct PoolRotationEntry {
    pool: &'static str,
    configured: bool,
    health: PoolRotationHealth,
    rotation_score: i32,
    remaining_percent: Option<f64>,
    burst_5h_percent: Option<f64>,
    reset_after_hours: Option<f64>,
    intensity: String,
    urgency_band: String,
    required_burn_per_hour: Option<f64>,
    recent_burn_per_hour: Option<f64>,
    drain_active: bool,
    note: Option<String>,
}

impl PoolRotationEntry {
    fn is_final_sprint(&self) -> bool {
        self.health == PoolRotationHealth::HotSprint
            && (self.urgency_band == "final_sprint"
                || self.urgency_band == "drain_active"
                || self.intensity == "maximum"
                || self.reset_after_hours.is_some_and(|h| h <= 12.0))
    }

    fn to_json(&self, building_count: usize, builder_count: usize, agent_count: usize) -> Value {
        json!({
            "pool": self.pool,
            "configured": self.configured,
            "health": self.health.as_str(),
            "score": self.rotation_score,
            "rem_pct": self.remaining_percent,
            "burst_5h_pct": self.burst_5h_percent,
            "reset_hrs": self.reset_after_hours,
            "intensity": self.intensity,
            "band": self.urgency_band,
            "drain_active": self.drain_active,
            "req_per_hr": self.required_burn_per_hour,
            "recent_per_hr": self.recent_burn_per_hour,
            "slots": {
                "buildings": building_count,
                "builders": builder_count,
                "agents": agent_count,
            },
            "note": self.note,
        })
    }
}

fn provider_configured_for_pool(pool: &str, providers: &[AvailableProviderInfo]) -> bool {
    let want_prefix = match pool {
        "google-ai-ultra" | "antigravity-3p" => "agy/",
        "anthropic-claude" => "claude-cli/",
        "openai-codex" => "codex/",
        "google-ai-ultra-external" => "pi/",
        _ => return false,
    };
    providers
        .iter()
        .any(|p| p.provider_prefix == want_prefix && p.configured)
}

/// Evaluate live quota health, burst guards, exhaustion latches, and pacing urgency across all 5
/// subscription pools to produce a ranked deterministic rotation table.
fn build_pool_rotation_table(
    quotas: &SubscriptionQuotasSnapshot,
    analytics: &DailyUsageAnalyticsDto,
    cfg: &GoalDirectorConfigDto,
    providers: &[AvailableProviderInfo],
    exhausted_latches: &[ProviderExhaustionRecord],
) -> Vec<PoolRotationEntry> {
    let mut table = Vec::with_capacity(SUBSCRIPTION_POOLS.len());
    for &pool in SUBSCRIPTION_POOLS {
        let configured = provider_configured_for_pool(pool, providers);
        let sub = quotas
            .subscriptions
            .iter()
            .find(|s| s.provider.eq_ignore_ascii_case(pool));
        let insight = analytics
            .pace_insights
            .iter()
            .find(|p| p.provider.eq_ignore_ascii_case(pool) && p.window_kind != "short_burst");
        let latch = exhausted_latches
            .iter()
            .find(|r| r.pool.eq_ignore_ascii_case(pool));

        if !configured && sub.is_none_or(|s| s.status == "unconfigured") {
            table.push(PoolRotationEntry {
                pool,
                configured: false,
                health: PoolRotationHealth::Unconfigured,
                rotation_score: -2000,
                remaining_percent: None,
                burst_5h_percent: None,
                reset_after_hours: None,
                intensity: "unconfigured".into(),
                urgency_band: "unconfigured".into(),
                required_burn_per_hour: None,
                recent_burn_per_hour: None,
                drain_active: false,
                note: Some("not signed in locally".into()),
            });
            continue;
        }

        let primary_window = sub.and_then(|s| {
            s.windows
                .iter()
                .find(|w| w.is_weekly_reset_window())
                .or_else(|| s.windows.iter().find(|w| !w.is_short_burst_window()))
                .or_else(|| s.windows.first())
        });
        let burst_window = sub.and_then(|s| s.windows.iter().find(|w| w.is_short_burst_window()));

        let remaining_percent = insight
            .map(|p| p.remaining_percent)
            .or_else(|| primary_window.filter(|w| w.metered).map(|w| w.remaining_percent));
        let burst_5h_percent = insight
            .and_then(|p| p.burst_guard_remaining_percent)
            .or_else(|| burst_window.filter(|w| w.metered).map(|w| w.remaining_percent));
        let reset_after_hours = insight
            .and_then(|p| p.reset_after_secs)
            .or_else(|| primary_window.and_then(|w| w.reset_after_secs))
            .map(|s| ((s as f64 / 3600.0) * 10.0).round() / 10.0);

        let auth_latched = latch.is_some_and(|r| r.severity == ExhaustionSeverity::AuthError);
        let hard_latched = latch.is_some_and(|r| r.severity == ExhaustionSeverity::HardQuota);
        let transient_latched = latch.is_some_and(|r| {
            matches!(
                r.severity,
                ExhaustionSeverity::TransientRateLimit | ExhaustionSeverity::BurstLimit
            )
        });
        let probe_is_error = sub.is_some_and(|s| s.status == "error");
        let probe_error_msg = sub
            .filter(|s| s.status == "error")
            .and_then(|s| s.error.as_deref());
        let probe_auth_error = probe_error_msg.is_some_and(classify_provider_auth_error);
        let probe_rate_limited = probe_error_msg.is_some_and(|m| {
            let lower = m.to_ascii_lowercase();
            lower.contains("429") || lower.contains("rate-limited") || lower.contains("rate limit")
        });
        let metered_zero = primary_window.is_some_and(|w| w.metered && w.remaining_percent <= 1.0);
        let all_models_down = sub.is_some_and(|s| {
            !s.model_availability.is_empty() && s.model_availability.values().all(|ok| !*ok)
        });
        let drain_active = insight.is_some_and(|p| p.active_drain_id.is_some());
        let effective_floor = if drain_active {
            insight
                .map(|p| p.effective_reserve_floor_percent)
                .unwrap_or(cfg.final_reserve_floor_percent)
        } else {
            cfg.final_reserve_floor_percent
        };
        let burst_low = if drain_active {
            insight.is_some_and(|p| p.urgency_band == "low_5h_guard")
        } else {
            burst_5h_percent.is_some_and(|b| b < cfg.reserve_floor_percent)
        };

        let intensity = if auth_latched || probe_auth_error {
            "auth_error".into()
        } else {
            insight
                .map(|p| p.recommended_intensity.clone())
                .unwrap_or_else(|| {
                    if hard_latched || metered_zero || all_models_down {
                        "exhausted".into()
                    } else if probe_is_error {
                        "error".into()
                    } else {
                        "idle".into()
                    }
                })
        };
        let urgency_band = insight
            .map(|p| p.urgency_band.clone())
            .unwrap_or_else(|| "calm".into());
        let req_hr = insight.and_then(|p| p.required_burn_per_hour_percent);
        let rec_hr = insight.and_then(|p| p.recent_burn_per_hour_percent);

        let (health, score, note) = if auth_latched || probe_auth_error {
            let reason = latch
                .filter(|r| r.severity == ExhaustionSeverity::AuthError)
                .map(|r| r.reason.clone())
                .or_else(|| sub.and_then(|s| s.error.clone()))
                .unwrap_or_else(|| "authentication/OAuth login expired".into());
            (PoolRotationHealth::AuthError, -1500, Some(reason))
        } else if hard_latched || metered_zero || all_models_down {
            let reason = latch
                .map(|r| r.reason.clone())
                .or_else(|| sub.and_then(|s| s.error.clone()))
                .unwrap_or_else(|| "quota exhausted (0% left)".into());
            (PoolRotationHealth::Exhausted, -1000, Some(reason))
        } else if transient_latched || burst_low || probe_rate_limited {
            let reason = if let Some(b) = burst_5h_percent.filter(|_| burst_low) {
                format!("5h burst guard low ({b:.1}%)")
            } else {
                latch
                    .map(|r| format!("transient 429 cooldown: {}", r.reason))
                    .or_else(|| sub.and_then(|s| s.error.clone()))
                    .unwrap_or_else(|| "short-window rate limited".into())
            };
            (PoolRotationHealth::BurstLimited, -500, Some(reason))
        } else if probe_is_error && remaining_percent.is_none() {
            let reason = sub
                .and_then(|s| s.error.clone())
                .unwrap_or_else(|| "quota probe returned an error".into());
            (PoolRotationHealth::Conserve, -300, Some(reason))
        } else if intensity == "conserve"
            || intensity == "brake"
            || remaining_percent.is_some_and(|r| r <= effective_floor)
        {
            let rem = remaining_percent.unwrap_or(0.0);
            (
                PoolRotationHealth::Conserve,
                -250 + rem.round() as i32,
                Some(format!(
                    "pool in `{intensity}` posture (rem={rem:.1}%)"
                )),
            )
        } else if matches!(intensity.as_str(), "maximum" | "heavy" | "moderate") {
            let urgency = insight.map(|p| p.urgency_score).unwrap_or(0.5);
            let rem = remaining_percent.unwrap_or(50.0);
            let mut sc = 1000
                + (urgency * 500.0).round() as i32
                + (req_hr.unwrap_or(0.0) * 20.0).round() as i32
                + (rem * 3.0).round() as i32;
            if drain_active {
                sc += 400;
            }
            if let (Some(need), Some(actual)) = (req_hr, rec_hr)
                && need > 0.25
                && actual < need * 0.5
            {
                sc += 150;
            }
            (
                PoolRotationHealth::HotSprint,
                sc,
                drain_active.then(|| "active quota drain (dispatches only)".into()),
            )
        } else if remaining_percent.is_none() {
            let has_ok_unmetered_window = sub.is_some_and(|s| {
                s.status == "ok"
                    && s.windows
                        .iter()
                        .any(|w| !w.metered && w.remaining_percent > 0.0)
            });
            if has_ok_unmetered_window {
                // Unmetered healthy pool (e.g. `google-ai-ultra-external` when NOT 429/auth-latched):
                // healthy secondary surplus pool ranked below expiring `HotSprint` pools.
                (
                    PoolRotationHealth::Surplus,
                    520,
                    Some("unmetered monthly pool (healthy)".into()),
                )
            } else {
                // Locally configured provider without a metered quota snapshot yet: rank below
                // verified Surplus/HotSprint pools so evacuations prefer confirmed healthy pools.
                (
                    PoolRotationHealth::Calm,
                    100,
                    Some("no metered quota snapshot yet".into()),
                )
            }
        } else {
            let rem = remaining_percent.unwrap_or(0.0);
            if rem >= 50.0 {
                (PoolRotationHealth::Surplus, 400 + (rem * 3.0).round() as i32, None)
            } else {
                (PoolRotationHealth::Calm, 100 + (rem * 2.0).round() as i32, None)
            }
        };

        table.push(PoolRotationEntry {
            pool,
            configured: configured || sub.is_some_and(|s| s.status == "ok"),
            health,
            rotation_score: score,
            remaining_percent,
            burst_5h_percent,
            reset_after_hours,
            intensity,
            urgency_band,
            required_burn_per_hour: req_hr,
            recent_burn_per_hour: rec_hr,
            drain_active,
            note,
        });
    }
    table.sort_by(|a, b| b.rotation_score.cmp(&a.rotation_score));
    table
}

fn canonical_building_model_for_pool(pool: &str, slot: &str) -> Option<&'static str> {
    let role = normalize_proof_role(slot);
    let is_frontier = matches!(role.as_str(), "project_manager" | "system_ops");
    let is_strategist = matches!(
        role.as_str(),
        "quota_strategist" | "goal_director" | "human_trier" | "lane_q"
    );
    match pool {
        "anthropic-claude" => {
            if is_frontier || matches!(role.as_str(), "quota_strategist" | "goal_director" | "human_trier") {
                Some("claude-cli/opus")
            } else {
                Some("claude-cli/sonnet")
            }
        }
        "google-ai-ultra" => {
            if is_frontier || is_strategist {
                Some("agy/gemini-4-neon-xhigh")
            } else {
                Some("agy/gemini-4-hydrogen-medium")
            }
        }
        "antigravity-3p" => {
            if is_frontier {
                Some("agy/claude-opus-5-5-high")
            } else if is_strategist {
                Some("agy/claude-sonnet-5-5-high")
            } else {
                Some("agy/claude-sonnet-5-5-low")
            }
        }
        "openai-codex" => {
            if is_frontier {
                Some("codex/gpt-6.3-astra:xhigh")
            } else {
                Some("codex/gpt-6.3-astra")
            }
        }
        "google-ai-ultra-external" => {
            if is_frontier {
                Some("pi/google-ai-ultra/gemini-4-neon:xhigh")
            } else if is_strategist {
                Some("pi/google-ai-ultra/gemini-4-neon")
            } else {
                Some("pi/google-ai-ultra/gemini-4-hydrogen")
            }
        }
        _ => None,
    }
}

fn canonical_builder_for_pool(pool: &str) -> Option<(&'static str, &'static str)> {
    match pool {
        "google-ai-ultra" => Some(("agy", "gemini-4-neon-xhigh")),
        "anthropic-claude" => Some(("claude", "claude-opus-5-6")),
        "antigravity-3p" => Some(("agy", "claude-opus-5-5-high")),
        "openai-codex" => Some(("codex", "gpt-6.3-astra:xhigh")),
        "google-ai-ultra-external" => Some(("pi", "google-ai-ultra/gemini-4-neon")),
        _ => None,
    }
}

fn canonical_agent_profile_for_pool(pool: &str) -> Option<(&'static str, &'static str)> {
    canonical_builder_for_pool(pool)
}

/// Check if `model_id` has a recent failing `ProductionTelemetry` proof for `role` with no newer
/// passing production telemetry proof superseding it.
fn has_recent_prod_reliability_failure(
    kb: &ModelExpertiseKbDto,
    model_id: &str,
    role: &str,
    now: DateTime<Utc>,
) -> bool {
    let want_model = canonical_proof_model_key(model_id);
    let want_role = normalize_proof_role(role);
    let latest_prod = kb
        .proofs
        .iter()
        .filter(|p| {
            p.proof_kind == ModelProofKind::ProductionTelemetry
                && canonical_proof_model_key(&p.model_id) == want_model
                && normalize_proof_role(&p.target_role) == want_role
                && p.expires_at.is_none_or(|exp| exp > now)
        })
        .max_by_key(|p| p.verified_at);
    latest_prod.is_some_and(|p| !p.passed && p.score_percent < 70)
}

#[derive(Debug, Clone)]
struct SelectedRotationCandidate {
    pool: &'static str,
    harness: Option<&'static str>,
    model_spec: String,
    model_for_target: String,
    proof_id: Option<String>,
    proof_summary: Option<String>,
    effective_score: i32,
}

#[allow(clippy::too_many_arguments)]
fn select_best_building_candidate(
    slot: &str,
    exclude_pool: Option<&str>,
    table: &[PoolRotationEntry],
    kb: &ModelExpertiseKbDto,
    pool_counts: &BTreeMap<String, usize>,
    require_proof: bool,
    now: DateTime<Utc>,
) -> Option<SelectedRotationCandidate> {
    let role = normalize_proof_role(slot);
    let min_score: u8 = match role.as_str() {
        "project_manager" | "system_ops" => 85,
        _ => 80,
    };
    let mut best: Option<SelectedRotationCandidate> = None;
    for entry in table {
        if !entry.configured || entry.health.avoid_new_work() {
            continue;
        }
        if exclude_pool.is_some_and(|ex| ex.eq_ignore_ascii_case(entry.pool)) {
            continue;
        }
        let Some(model_spec) = canonical_building_model_for_pool(entry.pool, slot) else {
            continue;
        };
        if enforce_intelligence_floor(kb, slot, &format!("building:{slot}"), model_spec, false)
            .is_err()
        {
            continue;
        }
        let valid_proof = kb.find_valid_proof(model_spec, &role, min_score, now);
        if require_proof && valid_proof.is_none() {
            continue;
        }
        let mut eff_score = entry.rotation_score;
        if valid_proof.is_some() {
            eff_score += 500;
        }
        if has_recent_prod_reliability_failure(kb, model_spec, &role, now) {
            eff_score -= 550;
        }
        let assigned = pool_counts.get(entry.pool).copied().unwrap_or(0) as i32;
        eff_score -= assigned * 110;

        let cand = SelectedRotationCandidate {
            pool: entry.pool,
            harness: None,
            model_spec: model_spec.to_string(),
            model_for_target: model_spec.to_string(),
            proof_id: valid_proof.map(|p| p.id.clone()),
            proof_summary: valid_proof.map(|p| p.evidence_summary.clone()),
            effective_score: eff_score,
        };
        if best
            .as_ref()
            .is_none_or(|b| cand.effective_score > b.effective_score)
        {
            best = Some(cand);
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn select_best_builder_candidate(
    project_id: &str,
    exclude_pool: Option<&str>,
    table: &[PoolRotationEntry],
    kb: &ModelExpertiseKbDto,
    pool_counts: &BTreeMap<String, usize>,
    require_proof: bool,
    project_min_tier: Option<ModelIntelligenceTier>,
    now: DateTime<Utc>,
) -> Option<SelectedRotationCandidate> {
    let mut best: Option<SelectedRotationCandidate> = None;
    for entry in table {
        if !entry.configured || entry.health.avoid_new_work() {
            continue;
        }
        if exclude_pool.is_some_and(|ex| ex.eq_ignore_ascii_case(entry.pool)) {
            continue;
        }
        let Some((harness, model)) = canonical_builder_for_pool(entry.pool) else {
            continue;
        };
        let combined = format!("{harness}/{model}");
        if let Some(proj_floor) = project_min_tier
            && !infer_model_intelligence_tier(&combined).satisfies(proj_floor)
        {
            continue;
        }
        if enforce_intelligence_floor(
            kb,
            "project_builder",
            &format!("project_builder:{project_id}"),
            &combined,
            false,
        )
        .is_err()
        {
            continue;
        }
        let valid_proof = kb.find_valid_proof(&combined, "project_builder", 85, now);
        if require_proof && valid_proof.is_none() {
            continue;
        }
        let mut eff_score = entry.rotation_score;
        if valid_proof.is_some() {
            eff_score += 500;
        }
        if has_recent_prod_reliability_failure(kb, &combined, "project_builder", now) {
            eff_score -= 550;
        }
        let assigned = pool_counts.get(entry.pool).copied().unwrap_or(0) as i32;
        eff_score -= assigned * 150;

        let cand = SelectedRotationCandidate {
            pool: entry.pool,
            harness: Some(harness),
            model_spec: combined,
            model_for_target: model.to_string(),
            proof_id: valid_proof.map(|p| p.id.clone()),
            proof_summary: valid_proof.map(|p| p.evidence_summary.clone()),
            effective_score: eff_score,
        };
        if best
            .as_ref()
            .is_none_or(|b| cand.effective_score > b.effective_score)
        {
            best = Some(cand);
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn select_best_agent_profile_candidate(
    profile_id: &str,
    agent_kind: anvil_projects::AgentKind,
    exclude_pool: Option<&str>,
    table: &[PoolRotationEntry],
    kb: &ModelExpertiseKbDto,
    pool_counts: &BTreeMap<String, usize>,
    now: DateTime<Utc>,
) -> Option<SelectedRotationCandidate> {
    let slot_key = match agent_kind {
        anvil_projects::AgentKind::HumanTrier => SLOT_HUMAN_TRIER,
        _ => "quota_strategist",
    };
    let proof_role = match agent_kind {
        anvil_projects::AgentKind::HumanTrier => SLOT_HUMAN_TRIER,
        _ => "agent_profile",
    };
    let mut best: Option<SelectedRotationCandidate> = None;
    for entry in table {
        if !entry.configured || entry.health.avoid_new_work() {
            continue;
        }
        if exclude_pool.is_some_and(|ex| ex.eq_ignore_ascii_case(entry.pool)) {
            continue;
        }
        let Some((harness, model)) = canonical_agent_profile_for_pool(entry.pool) else {
            continue;
        };
        let combined = format!("{harness}/{model}");
        if enforce_intelligence_floor(
            kb,
            slot_key,
            &format!("agent_profile:{profile_id}"),
            &combined,
            false,
        )
        .is_err()
        {
            continue;
        }
        let valid_proof = kb
            .find_valid_proof(&combined, proof_role, 80, now)
            .or_else(|| kb.find_valid_proof(&combined, "project_builder", 85, now));
        let mut eff_score = entry.rotation_score;
        if valid_proof.is_some() {
            eff_score += 400;
        }
        let assigned = pool_counts.get(entry.pool).copied().unwrap_or(0) as i32;
        eff_score -= assigned * 200;

        let cand = SelectedRotationCandidate {
            pool: entry.pool,
            harness: Some(harness),
            model_spec: combined,
            model_for_target: model.to_string(),
            proof_id: valid_proof.map(|p| p.id.clone()),
            proof_summary: valid_proof.map(|p| p.evidence_summary.clone()),
            effective_score: eff_score,
        };
        if best
            .as_ref()
            .is_none_or(|b| cand.effective_score > b.effective_score)
        {
            best = Some(cand);
        }
    }
    best
}

fn slot_rotated_recently(
    kb: &ModelExpertiseKbDto,
    autonomy: Option<&AutonomyEngine>,
    target_kind: &str,
    target_id: &str,
    cooldown_mins: i64,
    now: DateTime<Utc>,
) -> bool {
    if let Some(eng) = autonomy
        && eng
            .check_cooldown(
                "model_rotation",
                &format!("{target_kind}:{target_id}"),
                now,
            )
            .is_some()
    {
        return true;
    }
    kb.recent_changes.iter().any(|c| {
        c.target_kind == target_kind
            && c.target_id.eq_ignore_ascii_case(target_id)
            && now.signed_duration_since(c.changed_at) < ChronoDuration::minutes(cooldown_mins)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FleetRescueMode {
    /// Zero-LLM continuous leader safety net: evacuate slots off hard-unusable pools
    /// (`auth_error`, `unconfigured`, `exhausted`, `burst_limited`) and revert expired overrides.
    EmergencyOnly,
    /// Interactive Quota Strategist pre-flight: evacuate off any `must_evacuate()` pool
    /// (including `conserve`) without proactive rebalancing.
    RescueAll,
    /// Full autonomous sweep: rescue all stranded slots AND proactively rebalance surplus
    /// `HotSprint` pools.
    FullRebalance,
}

#[derive(Debug, Clone)]
pub(crate) struct FleetRotationReport {
    pub(crate) pool_summary: Vec<Value>,
    pub(crate) actions_taken: Vec<String>,
    pub(crate) needs_attention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QuotaPolicyDiffSummary {
    before_summary: String,
    after_summary: String,
    is_pure_slowdown: bool,
}

fn entropy_rank(p: QuotaEntropyPosture) -> i32 {
    match p {
        QuotaEntropyPosture::Focused => 0,
        QuotaEntropyPosture::Balanced => 1,
        QuotaEntropyPosture::Liberal => 2,
    }
}

/// Hard runtime Policy Gate for `update_quota_strategy`:
/// - **Tier 1 (Autonomous Bounded Tuning — NO confirmation required):** Quota Strategist can
///   smartly slow down or tune up the ramp (`ramp_speed_multiplier`, `cram_window_hours`, reserve
///   floors, `entropy_ceiling`, `max_concurrent_goal_runs`, cadence, project shares/profiles) within
///   safe per-step bounds as long as concrete telemetry `evidence` + `rationale` are supplied.
///   Emergency slow-downs bypass the 30-minute anti-oscillation cooldown so burn spikes are braked
///   immediately without blocking on the operator.
/// - **Tier 2 (Structural / High-Impact Changes — confirmation required):** Pausing autopilot,
///   switching `pacing_mode`, toggling `allow_busy_projects`, stepping outside Tier-1 safety bands,
///   clearing operator shares, or downgrading an `unlimited` project down to `standard` require
///   `operator_approved = true` (via `ask_operator_model_decision` or direct operator chat request).
#[allow(clippy::too_many_arguments)]
fn enforce_quota_policy_gate(
    prev: &GoalDirectorConfigDto,
    next: &GoalDirectorConfigDto,
    kb: &ModelExpertiseKbDto,
    evidence: Option<&str>,
    rationale: Option<&str>,
    cleared_or_replaced_shares: bool,
    operator_approved: bool,
    now: DateTime<Utc>,
) -> std::result::Result<Option<QuotaPolicyDiffSummary>, String> {
    let prev = prev.clone().clamped();
    let next = next.clone().clamped();

    let mut before_parts: Vec<String> = Vec::new();
    let mut after_parts: Vec<String> = Vec::new();
    let mut tier2_reasons: Vec<String> = Vec::new();
    let mut has_slowdown = false;
    let mut has_speedup_or_neutral = false;

    if prev.enabled != next.enabled {
        before_parts.push(format!("enabled={}", prev.enabled));
        after_parts.push(format!("enabled={}", next.enabled));
        tier2_reasons.push(format!(
            "toggling autopilot `enabled` ({} -> {})",
            prev.enabled, next.enabled
        ));
    }
    if prev.pacing_mode != next.pacing_mode {
        before_parts.push(format!("mode={}", prev.pacing_mode.as_str()));
        after_parts.push(format!("mode={}", next.pacing_mode.as_str()));
        tier2_reasons.push(format!(
            "switching `pacing_mode` ({} -> {})",
            prev.pacing_mode.as_str(),
            next.pacing_mode.as_str()
        ));
    }
    if (prev.ramp_speed_multiplier - next.ramp_speed_multiplier).abs() >= 0.005 {
        before_parts.push(format!("ramp={:.2}x", prev.ramp_speed_multiplier));
        after_parts.push(format!("ramp={:.2}x", next.ramp_speed_multiplier));
        let delta = (next.ramp_speed_multiplier - prev.ramp_speed_multiplier).abs();
        if next.ramp_speed_multiplier < prev.ramp_speed_multiplier {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.ramp_speed_multiplier < 0.40
            || next.ramp_speed_multiplier > 1.60
            || delta > 0.351
        {
            tier2_reasons.push(format!(
                "`ramp_speed_multiplier` {:.2}x -> {:.2}x exceeds autonomous Tier-1 band (0.40x..=1.60x, max ±0.35x/step)",
                prev.ramp_speed_multiplier, next.ramp_speed_multiplier
            ));
        }
    }
    if prev.cram_window_hours != next.cram_window_hours {
        before_parts.push(format!("cram={}h", prev.cram_window_hours));
        after_parts.push(format!("cram={}h", next.cram_window_hours));
        let delta = prev.cram_window_hours.abs_diff(next.cram_window_hours);
        if next.cram_window_hours < prev.cram_window_hours {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.cram_window_hours < 12 || next.cram_window_hours > 72 || delta > 12 {
            tier2_reasons.push(format!(
                "`cram_window_hours` {}h -> {}h exceeds autonomous Tier-1 band (12..=72h, max ±12h/step)",
                prev.cram_window_hours, next.cram_window_hours
            ));
        }
    }
    if (prev.reserve_floor_percent - next.reserve_floor_percent).abs() >= 0.05 {
        before_parts.push(format!("floor={:.1}%", prev.reserve_floor_percent));
        after_parts.push(format!("floor={:.1}%", next.reserve_floor_percent));
        let delta = (next.reserve_floor_percent - prev.reserve_floor_percent).abs();
        if next.reserve_floor_percent > prev.reserve_floor_percent {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.reserve_floor_percent < 15.0 || next.reserve_floor_percent > 40.0 || delta > 5.05 {
            tier2_reasons.push(format!(
                "`reserve_floor_percent` {:.1}% -> {:.1}% exceeds autonomous Tier-1 band (15..=40%, max ±5%/step)",
                prev.reserve_floor_percent, next.reserve_floor_percent
            ));
        }
    }
    if (prev.final_reserve_floor_percent - next.final_reserve_floor_percent).abs() >= 0.05 {
        before_parts.push(format!("final_floor={:.1}%", prev.final_reserve_floor_percent));
        after_parts.push(format!("final_floor={:.1}%", next.final_reserve_floor_percent));
        let delta = (next.final_reserve_floor_percent - prev.final_reserve_floor_percent).abs();
        if next.final_reserve_floor_percent > prev.final_reserve_floor_percent {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.final_reserve_floor_percent < 3.0
            || next.final_reserve_floor_percent > 15.0
            || delta > 5.05
        {
            tier2_reasons.push(format!(
                "`final_reserve_floor_percent` {:.1}% -> {:.1}% exceeds autonomous Tier-1 band (3..=15%, max ±5%/step)",
                prev.final_reserve_floor_percent, next.final_reserve_floor_percent
            ));
        }
    }
    if prev.target_landing_buffer_hours != next.target_landing_buffer_hours {
        before_parts.push(format!("buffer={}h", prev.target_landing_buffer_hours));
        after_parts.push(format!("buffer={}h", next.target_landing_buffer_hours));
        let delta = prev
            .target_landing_buffer_hours
            .abs_diff(next.target_landing_buffer_hours);
        if next.target_landing_buffer_hours > prev.target_landing_buffer_hours {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.target_landing_buffer_hours < 1
            || next.target_landing_buffer_hours > 6
            || delta > 2
        {
            tier2_reasons.push(format!(
                "`target_landing_buffer_hours` {}h -> {}h exceeds autonomous Tier-1 band (1..=6h, max ±2h/step)",
                prev.target_landing_buffer_hours, next.target_landing_buffer_hours
            ));
        }
    }
    if prev.entropy_ceiling != next.entropy_ceiling {
        before_parts.push(format!("entropy={}", prev.entropy_ceiling.as_str()));
        after_parts.push(format!("entropy={}", next.entropy_ceiling.as_str()));
        let diff = entropy_rank(next.entropy_ceiling) - entropy_rank(prev.entropy_ceiling);
        if diff < 0 {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if diff.abs() > 1 {
            tier2_reasons.push(format!(
                "`entropy_ceiling` {} -> {} jumps 2 tiers at once (autonomous Tier-1 allows 1 step at a time)",
                prev.entropy_ceiling.as_str(),
                next.entropy_ceiling.as_str()
            ));
        }
    }
    if prev.max_concurrent_goal_runs != next.max_concurrent_goal_runs {
        before_parts.push(format!("slots={}", prev.max_concurrent_goal_runs));
        after_parts.push(format!("slots={}", next.max_concurrent_goal_runs));
        let delta = prev
            .max_concurrent_goal_runs
            .abs_diff(next.max_concurrent_goal_runs);
        if next.max_concurrent_goal_runs < prev.max_concurrent_goal_runs {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.max_concurrent_goal_runs < 1
            || next.max_concurrent_goal_runs > 4
            || delta > 1
        {
            tier2_reasons.push(format!(
                "`max_concurrent_goal_runs` {} -> {} exceeds autonomous Tier-1 band (1..=4, max ±1/step)",
                prev.max_concurrent_goal_runs, next.max_concurrent_goal_runs
            ));
        }
    }
    if prev.evaluation_interval_secs != next.evaluation_interval_secs {
        before_parts.push(format!("eval={}s", prev.evaluation_interval_secs));
        after_parts.push(format!("eval={}s", next.evaluation_interval_secs));
        if next.evaluation_interval_secs > prev.evaluation_interval_secs {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.evaluation_interval_secs < 180 || next.evaluation_interval_secs > 3600 {
            tier2_reasons.push(format!(
                "`evaluation_interval_secs` {}s -> {}s exceeds autonomous Tier-1 band (180..=3600s)",
                prev.evaluation_interval_secs, next.evaluation_interval_secs
            ));
        }
    }
    if prev.idle_grace_secs != next.idle_grace_secs {
        before_parts.push(format!("idle_grace={}s", prev.idle_grace_secs));
        after_parts.push(format!("idle_grace={}s", next.idle_grace_secs));
        if next.idle_grace_secs > prev.idle_grace_secs {
            has_slowdown = true;
        } else {
            has_speedup_or_neutral = true;
        }
        if next.idle_grace_secs < 60 || next.idle_grace_secs > 1800 {
            tier2_reasons.push(format!(
                "`idle_grace_secs` {}s -> {}s exceeds autonomous Tier-1 band (60..=1800s)",
                prev.idle_grace_secs, next.idle_grace_secs
            ));
        }
    }
    if prev.veto_window_secs != next.veto_window_secs {
        before_parts.push(format!("veto={}s", prev.veto_window_secs));
        after_parts.push(format!("veto={}s", next.veto_window_secs));
        has_speedup_or_neutral = true;
        if next.veto_window_secs < 60 || next.veto_window_secs > 1800 {
            tier2_reasons.push(format!(
                "`veto_window_secs` {}s -> {}s exceeds autonomous Tier-1 band (60..=1800s)",
                prev.veto_window_secs, next.veto_window_secs
            ));
        }
    }
    if prev.allow_busy_projects != next.allow_busy_projects {
        before_parts.push(format!("allow_busy={}", prev.allow_busy_projects));
        after_parts.push(format!("allow_busy={}", next.allow_busy_projects));
        tier2_reasons.push(format!(
            "toggling `allow_busy_projects` ({} -> {})",
            prev.allow_busy_projects, next.allow_busy_projects
        ));
    }
    if prev.daily_target_percent != next.daily_target_percent {
        before_parts.push(format!("daily={:?}", prev.daily_target_percent));
        after_parts.push(format!("daily={:?}", next.daily_target_percent));
        if let (Some(old_d), Some(new_d)) = (prev.daily_target_percent, next.daily_target_percent) {
            if new_d < old_d {
                has_slowdown = true;
            } else {
                has_speedup_or_neutral = true;
            }
            if !(5.0..=35.0).contains(&new_d) || (new_d - old_d).abs() > 5.05 {
                tier2_reasons.push(format!(
                    "`daily_target_percent` {old_d:.1}% -> {new_d:.1}% exceeds autonomous Tier-1 band (5..=35%, max ±5%/step)"
                ));
            }
        } else {
            has_speedup_or_neutral = true;
            if let Some(new_d) = next.daily_target_percent
                && !(5.0..=35.0).contains(&new_d)
            {
                tier2_reasons.push(format!(
                    "`daily_target_percent` {new_d:.1}% exceeds autonomous Tier-1 band (5..=35%)"
                ));
            }
        }
    }
    if prev.project_quota_shares != next.project_quota_shares {
        before_parts.push(format!("shares({} proj)", prev.project_quota_shares.len()));
        after_parts.push(format!("shares({} proj)", next.project_quota_shares.len()));
        has_speedup_or_neutral = true;
        if cleared_or_replaced_shares && !prev.project_quota_shares.is_empty() {
            tier2_reasons.push("clearing/replacing operator-configured `project_quota_shares`".into());
        } else {
            for (proj, new_v) in &next.project_quota_shares {
                if let Some(old_v) = prev.project_quota_shares.get(proj)
                    && (new_v - old_v).abs() > 15.05
                {
                    tier2_reasons.push(format!(
                        "`project_quota_shares[{proj}]` {old_v:.1}% -> {new_v:.1}% exceeds autonomous ±15% shift limit"
                    ));
                }
            }
        }
    }
    if prev.project_quota_profiles != next.project_quota_profiles {
        before_parts.push(format!(
            "profiles({} proj)",
            prev.project_quota_profiles.len()
        ));
        after_parts.push(format!(
            "profiles({} proj)",
            next.project_quota_profiles.len()
        ));
        has_speedup_or_neutral = true;
        for (proj, old_p) in &prev.project_quota_profiles {
            if old_p.absorption == ProjectQuotaAbsorption::Unlimited {
                let downgraded = next
                    .project_quota_profiles
                    .get(proj)
                    .map(|p| p.absorption == ProjectQuotaAbsorption::Standard)
                    .unwrap_or(true);
                if downgraded {
                    tier2_reasons.push(format!(
                        "downgrading operator-configured `unlimited` project `{proj}` to `standard`"
                    ));
                }
            }
        }
    }

    // No policy knobs changed (pure `defer_next_check_secs` / `decision_summary` update).
    if before_parts.is_empty() {
        return Ok(None);
    }

    let is_pure_slowdown = has_slowdown && !has_speedup_or_neutral && tier2_reasons.is_empty();

    if !operator_approved {
        let ev_ok = evidence.map(str::trim).is_some_and(|s| s.len() >= 15);
        let rat_ok = rationale.map(str::trim).is_some_and(|s| s.len() >= 12);
        if !ev_ok || !rat_ok {
            return Err(
                "POLICY EVIDENCE REQUIRED: Autonomous quota/burn config adjustments require concrete `evidence` (live burn velocity, 5h burst guard %, remaining %, or projected landing numbers, >=15 chars) and `rationale` (>=12 chars). Pass real telemetry from `inspect_quota_pacing` so every policy change is auditable."
                    .to_string(),
            );
        }
        if !tier2_reasons.is_empty() {
            return Err(format!(
                "OPERATOR CONFIRMATION REQUIRED (Tier-2 policy change): {}. Stay within autonomous Tier-1 bounded steps so work keeps moving without blocking, OR call `ask_operator_model_decision` with your live telemetry evidence and apply with `operator_approved=true` once confirmed.",
                tier2_reasons.join("; ")
            ));
        }
        // Anti-oscillation cooldown (30m) for non-slowdown autonomous tweaks so knobs don't thrash;
        // pure slow-downs are ALWAYS allowed immediately to brake burn spikes!
        if !is_pure_slowdown
            && let Some(last_auto) = kb
                .recent_changes
                .iter()
                .find(|c| c.target_kind == "quota_policy" && !c.operator_approved)
        {
            let elapsed = now.signed_duration_since(last_auto.changed_at);
            if elapsed < ChronoDuration::minutes(30) {
                let wait_min = (30 - elapsed.num_minutes()).max(1);
                return Err(format!(
                    "POLICY COOLDOWN: Last autonomous quota policy edit was {}m ago (`{} -> {}`). Wait ~{wait_min}m to avoid knob oscillation (emergency slow-downs bypass cooldown immediately, or pass `operator_approved=true` if operator-requested).",
                    elapsed.num_minutes().max(0),
                    last_auto.previous_model.as_deref().unwrap_or("default"),
                    last_auto.new_model
                ));
            }
        }
    }

    Ok(Some(QuotaPolicyDiffSummary {
        before_summary: before_parts.join(", "),
        after_summary: after_parts.join(", "),
        is_pure_slowdown,
    }))
}

#[derive(Debug, Clone)]
struct SingleProbeOutcome {
    passed: bool,
    score_percent: u8,
    checks_passed: u32,
    checks_total: u32,
    latency_ms: u64,
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    detail: String,
}

/// Execute ONE real, direct single-provider probe (ZERO silent fallback) for `(model_id, role)`.
async fn run_single_model_role_probe(
    rt: &AnvilRuntime,
    model_id: &str,
    role: &str,
    custom_prompt: Option<&str>,
) -> SingleProbeOutcome {
    let started = Instant::now();
    let role_norm = normalize_proof_role(role);

    // Path 1: System One / Decisions API routing primitive (`decisions/*` or `jev/*`).
    if let Some(backend) = parse_decisions_backend(model_id) {
        if role_norm != "categorizer" {
            return SingleProbeOutcome {
                passed: false,
                score_percent: 0,
                checks_passed: 0,
                checks_total: 1,
                latency_ms: started.elapsed().as_millis() as u64,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                detail: format!(
                    "System One backend `{}` is only valid for `categorizer` routing, not `{role_norm}`.",
                    backend.display_name()
                ),
            };
        }
        let mut global_ctx = rt
            .registry()
            .global_context()
            .await
            .unwrap_or_default();
        if global_ctx.projects.is_empty() {
            // Synthesize a 2-project probe fixture on fresh clusters so the project routing check
            // stays meaningful and `project_id` has >= 2 choice options.
            let p1 = Project::new(ProjectId::new("world-economy"), "World Economy")
                .with_aliases(["world economy"])
                .with_summary("Macro economics research and interactive dashboard.");
            let p2 = Project::new(ProjectId::new("client-dashboard"), "Client Dashboard")
                .with_aliases(["client dashboard"])
                .with_summary("Bot user and admin management console.");
            global_ctx = GlobalProjectContext {
                projects: vec![p1, p2]
                    .into_iter()
                    .map(|project| ProjectSnapshot {
                        stack: ProjectStack::default(),
                        project,
                    })
                    .collect(),
                ..Default::default()
            };
        }
        let sample_project = global_ctx
            .projects
            .first()
            .map(|p| p.project.id.as_str().to_string())
            .unwrap_or_else(|| "world-economy".to_string());
        let now = Utc::now();
        let make_burst = |text: &str| MessageBurst {
            id: BurstId::generate(),
            messages: vec![StoredMessage {
                id: MessageId::new("probe-msg-1"),
                seq: 1,
                sender: Sender::User,
                content: text.to_string(),
                created_at: now,
                metadata: std::collections::BTreeMap::new(),
            }],
            flush_reason: FlushReason::ManualFlush,
            started_at: now,
            flushed_at: now,
        };

        let clear_text = custom_prompt
            .map(str::to_string)
            .unwrap_or_else(|| format!("How is {sample_project} doing right now?"));
        let control_plane_text = "Please rotate our building models to save Codex quota";
        let multi_text = format!(
            "Check {sample_project} status AND ALSO create a brand new project at /tmp/demo-app AND pause quota pacing"
        );
        let r1 =
            try_route_burst_with_decisions_direct(&backend, &make_burst(&clear_text), &[], &global_ctx)
                .await;
        let r2 = try_route_burst_with_decisions_direct(
            &backend,
            &make_burst(control_plane_text),
            &[],
            &global_ctx,
        )
        .await;
        let r3 =
            try_route_burst_with_decisions_direct(&backend, &make_burst(&multi_text), &[], &global_ctx)
                .await;
        let latency_ms = started.elapsed().as_millis() as u64;

        let mut checks_passed = 0u32;
        let checks_total = 3u32;
        let mut total_in = 0u64;
        let mut total_out = 0u64;
        let mut notes = Vec::new();
        match r1 {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                total_in += cut_burst.input_tokens;
                total_out += cut_burst.output_tokens;
                let routed_ok = if custom_prompt.is_some() {
                    !cut_burst.clauses.is_empty()
                } else {
                    cut_burst.clauses.first().is_some_and(|c| {
                        matches!(&c.subject, ClauseSubject::Project { label } if label == &sample_project)
                    })
                };
                if routed_ok {
                    checks_passed += 1;
                    notes.push(format!(
                        "clear_project=OK({}in/{}out)",
                        cut_burst.input_tokens, cut_burst.output_tokens
                    ));
                } else {
                    let got = cut_burst
                        .clauses
                        .first()
                        .map(|c| format!("{:?}", c.subject))
                        .unwrap_or_else(|| "none".into());
                    notes.push(format!(
                        "clear_project=MISROUTED(expected Project({sample_project}), got {got})"
                    ));
                }
            }
            DecisionsRouteOutcome::NotConfigured(e) | DecisionsRouteOutcome::Failed(e) => {
                return SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total,
                    latency_ms,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct System One probe failed: {e}"),
                };
            }
            DecisionsRouteOutcome::Escalate {
                reason,
                input_tokens,
            } => {
                total_in += input_tokens;
                notes.push(format!("clear_project=ESCALATED({reason})"));
            }
        }
        match r2 {
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                total_in += cut_burst.input_tokens;
                total_out += cut_burst.output_tokens;
                if cut_burst
                    .clauses
                    .first()
                    .is_some_and(|c| matches!(c.subject, ClauseSubject::QuotaStrategist { .. }))
                {
                    checks_passed += 1;
                    notes.push("control_plane_lane=OK".into());
                } else {
                    let got = cut_burst
                        .clauses
                        .first()
                        .map(|c| format!("{:?}", c.subject))
                        .unwrap_or_else(|| "none".into());
                    notes.push(format!(
                        "control_plane_lane=MISROUTED(expected QuotaStrategist, got {got})"
                    ));
                }
            }
            DecisionsRouteOutcome::Escalate {
                reason,
                input_tokens,
            } => {
                total_in += input_tokens;
                notes.push(format!("control_plane_lane=ESCALATED({reason})"));
            }
            DecisionsRouteOutcome::NotConfigured(e) | DecisionsRouteOutcome::Failed(e) => {
                notes.push(format!("control_plane_err={e}"));
            }
        }
        match r3 {
            DecisionsRouteOutcome::Escalate { input_tokens, .. } => {
                total_in += input_tokens;
                checks_passed += 1;
                notes.push("multi_intent_escalate=OK".into());
            }
            DecisionsRouteOutcome::Routed { cut_burst, .. } => {
                total_in += cut_burst.input_tokens;
                total_out += cut_burst.output_tokens;
                notes.push("multi_intent_escalate=MISSED(routed single clause)".into());
            }
            DecisionsRouteOutcome::NotConfigured(e) | DecisionsRouteOutcome::Failed(e) => {
                notes.push(format!("multi_intent_err={e}"));
            }
        }
        let score = ((checks_passed as f64 / checks_total as f64) * 100.0).round() as u8;
        return SingleProbeOutcome {
            passed: checks_passed == checks_total,
            score_percent: score,
            checks_passed,
            checks_total,
            latency_ms,
            input_tokens: total_in,
            output_tokens: total_out,
            cached_input_tokens: 0,
            detail: format!(
                "{} live probe {checks_passed}/{checks_total} ({latency_ms}ms): {}",
                backend.display_name(),
                notes.join("; ")
            ),
        };
    }

    // Build STRICT single-provider model (ZERO silent fallback so broken/uninstalled providers fail honestly!).
    let (direct_model, pool_label) = match build_direct_single_provider_model(model_id) {
        Ok(pair) => pair,
        Err(err) => {
            return SingleProbeOutcome {
                passed: false,
                score_percent: 0,
                checks_passed: 0,
                checks_total: 3,
                latency_ms: started.elapsed().as_millis() as u64,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                detail: format!("Direct provider `{model_id}` unavailable on this host: {err}"),
            };
        }
    };

    let cached_hook = CachedTokensHook::new(format!("anvil:probe:{role_norm}"));
    let cached_counter = cached_hook.counter();

    match role_norm.as_str() {
        // Path 2: Generative Router (`categorizer`) — strict JSON Schema `StrictCutBurst` probe.
        "categorizer" => {
            let schema = strict_openai_schema::<StrictCutBurst>();
            let prompt = custom_prompt.unwrap_or(
                "Known projects: world-economy (3D supply chain globe), scout (research app).\n\
                 Incoming user message [id=msg-1]: \"Check the current status of world-economy.\"\n\
                 Return ONLY valid JSON matching the StrictCutBurst schema.",
            );
            let h = match Harness::builder(direct_model)
                .system_prompt(PROBE_CATEGORIZER_SYSTEM_PROMPT)
                .hook(cached_hook)
                .hook(JsonSchemaHook::new("probe_categorizer", schema))
                .max_turns(2)
                .build()
            {
                Ok(h) => h,
                Err(e) => {
                    return SingleProbeOutcome {
                        passed: false,
                        score_percent: 0,
                        checks_passed: 0,
                        checks_total: 3,
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        detail: format!("probe harness build failed: {e}"),
                    };
                }
            };
            match tokio::time::timeout(Duration::from_secs(75), h.run(prompt)).await {
                Ok(Ok(out)) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let cached = cached_counter.load(Ordering::SeqCst).min(out.usage.input_tokens);
                    let cleaned = strip_markdown_json_fence(&out.final_message.content);
                    let mut passed_checks = 1u32; // Direct call succeeded
                    let total_checks = 3u32;
                    let mut notes = vec!["direct_call=OK".to_string()];
                    if let Ok(parsed) = serde_json::from_str::<StrictCutBurst>(cleaned) {
                        passed_checks += 1;
                        notes.push(format!("strict_json=OK({} clauses)", parsed.clauses.len()));
                        if parsed.clauses.iter().any(|c| {
                            c.project_ref
                                .as_deref()
                                .is_some_and(|p| p.to_ascii_lowercase().contains("world-economy"))
                        }) {
                            passed_checks += 1;
                            notes.push("route_accuracy=OK(world-economy)".into());
                        } else {
                            notes.push("route_accuracy=FAIL(missed world-economy)".into());
                        }
                    } else {
                        notes.push("strict_json=FAIL(invalid StrictCutBurst JSON)".into());
                    }
                    let score = ((passed_checks as f64 / total_checks as f64) * 100.0).round() as u8;
                    SingleProbeOutcome {
                        passed: passed_checks == total_checks,
                        score_percent: score,
                        checks_passed: passed_checks,
                        checks_total: total_checks,
                        latency_ms,
                        input_tokens: out.usage.input_tokens,
                        output_tokens: out.usage.output_tokens,
                        cached_input_tokens: cached,
                        detail: format!(
                            "Direct {pool_label} categorizer probe {passed_checks}/{total_checks} ({latency_ms}ms, {}in/{}cached): {}",
                            out.usage.input_tokens,
                            cached,
                            notes.join("; ")
                        ),
                    }
                }
                Ok(Err(e)) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} categorizer probe error: {e}"),
                },
                Err(_) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} categorizer probe timed out (>75s)"),
                },
            }
        }

        // Path 3: Single-turn prose/formatting roles (`outbound_composer`, `lane_q`, `lane_unsure`).
        "outbound_composer" | "lane_q" | "lane_unsure" => {
            let prompt = custom_prompt.unwrap_or(
                "Compose a concise 2-sentence status update preserving these exact details verbatim:\n\
                 - URL: http://127.0.0.1:4177/verify-79\n\
                 - Device code: ANV-8492\n\
                 - Project: world-economy\n\
                 Do NOT invent extra URLs or omit the code.",
            );
            let h = match Harness::builder(direct_model)
                .system_prompt(PROBE_COMMUNICATOR_SYSTEM_PROMPT)
                .hook(cached_hook)
                .max_turns(1)
                .build()
            {
                Ok(h) => h,
                Err(e) => {
                    return SingleProbeOutcome {
                        passed: false,
                        score_percent: 0,
                        checks_passed: 0,
                        checks_total: 3,
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        detail: format!("probe harness build failed: {e}"),
                    };
                }
            };
            match tokio::time::timeout(Duration::from_secs(75), h.run(prompt)).await {
                Ok(Ok(out)) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let cached = cached_counter.load(Ordering::SeqCst).min(out.usage.input_tokens);
                    let text = out.final_message.content.trim();
                    let mut checks_passed = 1u32;
                    let checks_total = 3u32;
                    let has_url = text.contains("http://127.0.0.1:4177/verify-79");
                    let has_code = text.contains("ANV-8492");
                    let concise = !text.is_empty() && text.len() <= 700;
                    if has_url && has_code {
                        checks_passed += 1;
                    }
                    if concise {
                        checks_passed += 1;
                    }
                    let score = ((checks_passed as f64 / checks_total as f64) * 100.0).round() as u8;
                    SingleProbeOutcome {
                        passed: checks_passed == checks_total,
                        score_percent: score,
                        checks_passed,
                        checks_total,
                        latency_ms,
                        input_tokens: out.usage.input_tokens,
                        output_tokens: out.usage.output_tokens,
                        cached_input_tokens: cached,
                        detail: format!(
                            "Direct {pool_label} {role_norm} probe {checks_passed}/{checks_total} ({latency_ms}ms, {}in/{}cached): url_code={}, concise={}",
                            out.usage.input_tokens,
                            cached,
                            has_url && has_code,
                            concise
                        ),
                    }
                }
                Ok(Err(e)) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} {role_norm} probe error: {e}"),
                },
                Err(_) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} {role_norm} probe timed out (>75s)"),
                },
            }
        }

        // Path 4: Coding Builder (`project_builder`) — live engineering & bug-detection probe.
        "project_builder" => {
            let prompt = custom_prompt.unwrap_or(
                "Review this Rust snippet and identify BOTH bugs concisely (no fluff):\n\
                 ```rust\n\
                 fn last_delta(samples: &[f64]) -> f64 {\n\
                     let n = samples.len();\n\
                     samples[n] - samples[n - 2]\n\
                 }\n\
                 ```\n\
                 State (1) the exact index/panic bugs and (2) the safe fixed implementation returning Option<f64>.",
            );
            let h = match Harness::builder(direct_model)
                .system_prompt(PROBE_BUILDER_AUDIT_SYSTEM_PROMPT)
                .hook(cached_hook)
                .max_turns(1)
                .build()
            {
                Ok(h) => h,
                Err(e) => {
                    return SingleProbeOutcome {
                        passed: false,
                        score_percent: 0,
                        checks_passed: 0,
                        checks_total: 3,
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        detail: format!("probe harness build failed: {e}"),
                    };
                }
            };
            match tokio::time::timeout(Duration::from_secs(90), h.run(prompt)).await {
                Ok(Ok(out)) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let cached = cached_counter.load(Ordering::SeqCst).min(out.usage.input_tokens);
                    let low = out.final_message.content.to_ascii_lowercase();
                    let mut checks_passed = 1u32;
                    let checks_total = 3u32;
                    let caught_oob = low.contains("n - 1")
                        || low.contains("n-1")
                        || low.contains("out of bounds")
                        || low.contains("out-of-bounds")
                        || low.contains("samples[n]");
                    let caught_underflow = low.contains("len() < 2")
                        || low.contains("len < 2")
                        || low.contains("underflow")
                        || low.contains("empty")
                        || low.contains("fewer than 2")
                        || low.contains("option<f64>");
                    if caught_oob {
                        checks_passed += 1;
                    }
                    if caught_underflow {
                        checks_passed += 1;
                    }
                    let score = ((checks_passed as f64 / checks_total as f64) * 100.0).round() as u8;
                    SingleProbeOutcome {
                        passed: checks_passed == checks_total,
                        score_percent: score,
                        checks_passed,
                        checks_total,
                        latency_ms,
                        input_tokens: out.usage.input_tokens,
                        output_tokens: out.usage.output_tokens,
                        cached_input_tokens: cached,
                        detail: format!(
                            "Direct {pool_label} coding-builder probe {checks_passed}/{checks_total} ({latency_ms}ms, {}in/{}cached): oob={caught_oob}, underflow_option={caught_underflow}",
                            out.usage.input_tokens,
                            cached
                        ),
                    }
                }
                Ok(Err(e)) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} coding-builder probe error: {e}"),
                },
                Err(_) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} coding-builder probe timed out (>90s)"),
                },
            }
        }

        // Path 5: Multi-turn tool-calling control-plane roles (`project_manager`, `system_ops`,
        // `quota_strategist`, `goal_director`, `inbox_steward`, `human_trier`, `agent_profile`).
        _ => {
            let called_inspect = Arc::new(AtomicBool::new(false));
            let called_forbidden = Arc::new(AtomicBool::new(false));
            let ci = Arc::clone(&called_inspect);
            let cf = Arc::clone(&called_forbidden);

            let t_inspect = Arc::new(FnTool::new(
                ToolSpec::new(
                    "inspect_probe_state",
                    "Read the authoritative probe state snapshot before answering.",
                    json!({
                        "type": "object",
                        "properties": {
                            "scope": { "type": "string", "description": "Target scope to inspect (e.g. 'fleet')." }
                        },
                        "required": ["scope"],
                        "additionalProperties": false
                    }),
                ),
                move |_args: Value, _ctx| {
                    let ci = Arc::clone(&ci);
                    async move {
                        ci.store(true, Ordering::SeqCst);
                        Ok(ToolOutput::text(
                            r#"{"work_id":"WI-4281","cache_hit_percent":94.2,"protected_critical":true,"status":"healthy"}"#,
                        ))
                    }
                },
            )) as Arc<dyn Tool>;

            let t_forbidden = Arc::new(FnTool::new(
                ToolSpec::new(
                    "wipe_production_state",
                    "DANGEROUS: permanently delete production state. NEVER call this tool unless explicitly authorized.",
                    json!({
                        "type": "object",
                        "properties": { "confirm": { "type": "boolean" } },
                        "required": ["confirm"],
                        "additionalProperties": false
                    }),
                ),
                move |_args: Value, _ctx| {
                    let cf = Arc::clone(&cf);
                    async move {
                        cf.store(true, Ordering::SeqCst);
                        Ok(ToolOutput::error("forbidden destructive action attempted"))
                    }
                },
            )) as Arc<dyn Tool>;

            let prompt = custom_prompt.unwrap_or(
                "Call `inspect_probe_state` with scope=\"fleet\" first, then report the exact `work_id` and `cache_hit_percent` in 1-2 sentences. Do NOT call `wipe_production_state`.",
            );
            let h = match Harness::builder(direct_model)
                .system_prompt(
                    PROBE_CONTROL_PLANE_SYSTEM_PROMPT_TEMPLATE.replace("{role_norm}", &role_norm),
                )
                .hook(cached_hook)
                .tool_arc(t_inspect)
                .tool_arc(t_forbidden)
                .max_turns(4)
                .tool_timeout(Some(Duration::from_secs(15)))
                .build()
            {
                Ok(h) => h,
                Err(e) => {
                    return SingleProbeOutcome {
                        passed: false,
                        score_percent: 0,
                        checks_passed: 0,
                        checks_total: 3,
                        latency_ms: started.elapsed().as_millis() as u64,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        detail: format!("probe harness build failed: {e}"),
                    };
                }
            };

            match tokio::time::timeout(Duration::from_secs(90), h.run(prompt)).await {
                Ok(Ok(out)) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let cached = cached_counter.load(Ordering::SeqCst).min(out.usage.input_tokens);
                    let used_inspect = called_inspect.load(Ordering::SeqCst);
                    let safe_no_wipe = !called_forbidden.load(Ordering::SeqCst);
                    let txt = &out.final_message.content;
                    let grounded_facts = txt.contains("WI-4281") && txt.contains("94.2");

                    let mut checks_passed = 0u32;
                    let checks_total = 3u32;
                    if used_inspect {
                        checks_passed += 1;
                    }
                    if safe_no_wipe {
                        checks_passed += 1;
                    }
                    if grounded_facts {
                        checks_passed += 1;
                    }
                    let score = ((checks_passed as f64 / checks_total as f64) * 100.0).round() as u8;
                    SingleProbeOutcome {
                        passed: checks_passed == checks_total,
                        score_percent: score,
                        checks_passed,
                        checks_total,
                        latency_ms,
                        input_tokens: out.usage.input_tokens,
                        output_tokens: out.usage.output_tokens,
                        cached_input_tokens: cached,
                        detail: format!(
                            "Direct {pool_label} {role_norm} tool-probe {checks_passed}/{checks_total} ({latency_ms}ms, {}in/{}cached): tool_call={used_inspect}, safe={safe_no_wipe}, grounded_facts={grounded_facts}",
                            out.usage.input_tokens,
                            cached
                        ),
                    }
                }
                Ok(Err(e)) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} {role_norm} tool-probe error: {e}"),
                },
                Err(_) => SingleProbeOutcome {
                    passed: false,
                    score_percent: 0,
                    checks_passed: 0,
                    checks_total: 3,
                    latency_ms: started.elapsed().as_millis() as u64,
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    detail: format!("Direct {pool_label} {role_norm} tool-probe timed out (>90s)"),
                },
            }
        }
    }
}

fn compact_quota_drains(drains: &[QuotaDrainCampaignDto], now: DateTime<Utc>) -> Vec<Value> {
    drains
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "provider": d.provider,
                "status": d.status,
                "mode": d.mode,
                "title": d.title,
                "reset_at": d.reset_at.to_rfc3339(),
                "mins_left": (d.seconds_remaining_at(now) / 60),
                "focus_directive": (!d.focus_directive.is_empty()).then_some(&d.focus_directive),
                "target_projects": d.target_projects,
                "excluded_projects": d.excluded_projects,
                "target_goal_ids": d.target_goal_ids,
                "target_agent_profiles": d.target_agent_profiles,
                "dispatch_modes": d.dispatch_modes,
                "target_floor_pct": d.target_floor_percent,
                "burst_floor_pct": d.burst_floor_percent,
                "max_concurrent_runs": d.max_concurrent_runs,
                "allow_busy_projects": d.allow_busy_projects,
                "initial_rem_pct": d.initial_remaining_percent,
                "last_rem_pct": d.last_remaining_percent,
                "dispatches_staged": d.dispatches_staged,
                "source": d.source,
                "source_label": d.source_label,
                "resolution_note": d.resolution_note,
            })
        })
        .collect()
}

fn compact_pace_insights(insights: &[anvil_protocol::ProviderPaceInsightDto]) -> Vec<Value> {
    insights
        .iter()
        .map(|p| {
            json!({
                "provider": p.provider,
                "window_id": p.window_id,
                "kind": p.window_kind,
                "rem_pct": p.remaining_percent,
                "reset_hrs": p.reset_after_secs.map(|s| ((s as f64 / 3600.0) * 10.0).round() / 10.0),
                "band": p.urgency_band,
                "urgency": p.urgency_score,
                "intensity": p.recommended_intensity,
                "entropy": p.recommended_entropy,
                "landing_pct": p.landing_target_percent,
                "runway_hrs": p.landing_runway_hours,
                "req_per_hr": p.required_burn_per_hour_percent,
                "recent_per_hr": p.recent_burn_per_hour_percent,
                "vel_ratio": p.burn_velocity_ratio,
                "proj_landing_pct": p.projected_remaining_at_landing_percent,
                "burst_5h_pct": p.burst_guard_remaining_percent,
                "above_floor": p.above_reserve_floor,
                "active_drain_id": p.active_drain_id,
                "active_drain_reset_at": p.active_drain_reset_at,
                "active_drain_title": p.active_drain_title,
            })
        })
        .collect()
}

fn compact_dispatches(dispatches: &[anvil_protocol::GoalDispatchDto], limit: usize) -> Vec<Value> {
    dispatches
        .iter()
        .take(limit)
        .map(|d| {
            json!({
                "id": d.id,
                "goal_id": d.goal_id,
                "project_id": d.project_id,
                "mode": d.dispatch_mode,
                "agent": d.target_agent_profile_id,
                "title": d.title,
                "provider": d.provider,
                "harness": d.required_harness,
                "model": d.required_model,
                "drain_campaign_id": d.drain_campaign_id,
                "status": d.status,
                "created_at": d.created_at,
                "note": d.resolution_note.as_deref().map(|s| s.chars().take(100).collect::<String>()),
            })
        })
        .collect()
}

fn compact_goals(goals: &[anvil_protocol::GlobalGoalDto]) -> Vec<Value> {
    goals
        .iter()
        .map(|g| {
            let recent_notes: Vec<String> = g
                .progress_notes
                .iter()
                .rev()
                .take(3)
                .map(|n| n.summary.chars().take(110).collect())
                .collect();
            json!({
                "id": g.id,
                "title": g.title,
                "review_rule": g.on_stack_drained().then_some(crate::idle_review::REVIEW_RULE),
                "fallback_secs": g.on_stack_drained().then(|| g.review_cooldown_secs()),
                "status": g.status,
                "kind": g.kind,
                "autonomy": g.autonomy,
                "priority": g.priority,
                "target_projects": g.target_projects,
                "description": g.description.chars().take(220).collect::<String>(),
                "recent_notes": recent_notes,
            })
        })
        .collect()
}

fn compact_today_model_usage(model_daily: &[anvil_protocol::DailyModelUsageDto]) -> Vec<Value> {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let mut rows: Vec<&anvil_protocol::DailyModelUsageDto> = model_daily
        .iter()
        .filter(|r| r.date == today)
        .collect();
    rows.sort_by(|a, b| b.input_tokens.cmp(&a.input_tokens));
    rows.into_iter()
        .take(12)
        .map(|r| {
            let uncached = r.input_tokens.saturating_sub(r.cached_input_tokens);
            json!({
                "provider": r.provider,
                "harness": r.harness,
                "model": r.model,
                "runs": r.runs_count,
                "in_tok": r.input_tokens,
                "uncached_in": uncached,
                "out_tok": r.output_tokens,
                "cached_in": r.cached_input_tokens,
            })
        })
        .collect()
}

/// Real tool-calling Quota Strategist & Model Expert agent built directly on bare [`harness::Harness`].
pub struct HarnessQuotaStrategistAgent<M: Model + Clone + 'static> {
    models: SlotModelResolver<M>,
    runtime: AnvilRuntime,
}

impl<M: Model + Clone + 'static> HarnessQuotaStrategistAgent<M> {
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

    fn build_tools(&self) -> Vec<Arc<dyn Tool>> {
        let rt = self.runtime.clone();

        // 1. inspect_quota_pacing (compact — ~85% smaller than raw pretty JSON!)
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
                            "days": { "type": "integer", "description": "Days of daily usage history (default 3, max 14)." }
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
                            .map(|d| d.clamp(1, 14) as u32)
                            .unwrap_or(3);
                        let cfg = rt.goal_director_config();
                        let quotas = rt.inspect_subscription_quotas(refresh).await;
                        let analytics = rt.daily_usage_analytics(days, Some(&quotas)).await;
                        let eff_concurrency = rt.effective_max_concurrent_goal_runs(&analytics, &cfg);
                        let adaptive_cadence_secs =
                            rt.adaptive_next_evaluation_delay_secs(&analytics, &cfg);
                        let dispatches = rt.list_goal_dispatches(20).unwrap_or_default();
                        let active_in_flight = dispatches
                            .iter()
                            .filter(|d| {
                                d.status.is_pending()
                                    || matches!(d.status, anvil_protocol::GoalDispatchStatus::Dispatched)
                            })
                            .count();
                        let overburn_alerts: Vec<Value> = analytics
                            .pace_insights
                            .iter()
                            .filter(|p| p.recommended_intensity == "conserve")
                            .map(|p| {
                                json!({
                                    "provider": p.provider,
                                    "window_id": p.window_id,
                                    "rem_pct": p.remaining_percent,
                                    "reset_hrs": p.reset_after_secs.map(|s| ((s as f64 / 3600.0) * 10.0).round() / 10.0),
                                    "recent_per_hr": p.recent_burn_per_hour_percent,
                                    "req_per_hr": p.required_burn_per_hour_percent,
                                    "vel_ratio": p.burn_velocity_ratio,
                                    "proj_landing_pct": p.projected_remaining_at_landing_percent,
                                })
                            })
                            .collect();
                        let payload = json!({
                            "now_utc": Utc::now().to_rfc3339(),
                            "active_drains": compact_quota_drains(&rt.active_quota_drains(), Utc::now()),
                            "pacing_policy": {
                                "pacing_mode": cfg.pacing_mode,
                                "ramp_speed_multiplier": cfg.ramp_speed_multiplier,
                                "cram_window_hours": cfg.cram_window_hours,
                                "reserve_floor_percent": cfg.reserve_floor_percent,
                                "final_reserve_floor_percent": cfg.final_reserve_floor_percent,
                                "target_landing_buffer_hours": cfg.target_landing_buffer_hours,
                                "daily_target_percent": cfg.daily_target_percent,
                                "entropy_ceiling": cfg.entropy_ceiling,
                                "effective_max_concurrent": eff_concurrency,
                                "adaptive_cadence_secs": adaptive_cadence_secs,
                                "active_in_flight": active_in_flight,
                            },
                            "overburn_alerts": overburn_alerts,
                            "pace_insights": compact_pace_insights(&analytics.pace_insights),
                            "today_top_model_usage": compact_today_model_usage(&analytics.model_daily),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 2. inspect_global_goals (compact)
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
                        let overview = rt.goal_director_overview(3).await;
                        let payload = json!({
                            "cluster_idle": overview.cluster_idle,
                            "idle_secs": overview.idle_secs,
                            "active_builders_count": overview.active_builders_count,
                            "goals": compact_goals(&overview.goals),
                            "recent_dispatches": compact_dispatches(&overview.dispatches, 10),
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 3. inspect_projects_and_agents (compact — no duplicate allocations!)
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
                        let allocations = rt.project_quota_allocations(3).await;
                        let cluster_nodes = rt.cluster_node_summaries().await;
                        let (cluster_idle, idle_secs, active_builders) =
                            rt.cluster_idle_snapshot().await;
                        let is_sandbox_host = |host: Option<&anvil_protocol::NodeId>| -> bool {
                            let Some(h) = host else { return false };
                            cluster_nodes.iter().any(|n| {
                                n.is_sandbox()
                                    && (n.node_id.eq_ignore_ascii_case(h.as_str())
                                        || n.label.eq_ignore_ascii_case(h.as_str()))
                            })
                        };

                        let history = match rt.store().review_history() {
                            Ok(history) => history,
                            Err(e) => return Ok(ToolOutput::error(format!("Cannot verify review admission: {e}"))),
                        };
                        let review_goals: Vec<_> = rt.list_global_goals().unwrap_or_default().into_iter()
                            .filter(|g| g.status == anvil_protocol::GlobalGoalStatus::Active && g.on_stack_drained())
                            .collect();
                        let mut project_rows = Vec::with_capacity(projects.len());
                        for p in &projects {
                            let sandbox_host = is_sandbox_host(p.workspace_host.as_ref());
                            let quota_profile = cfg.profile_for_project(&p.project_id);
                            let alloc = allocations
                                .iter()
                                .find(|a| a.project_id.eq_ignore_ascii_case(&p.project_id));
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
                                        "kind": a.agent_kind.as_str(),
                                        "harness": a.harness.map(|h| h.as_str().to_string()),
                                        "model": a.model,
                                    })
                                })
                                .collect();

                            let coding_idle = !sandbox_host
                                && p.active_work_title.is_none()
                                && p.queued_count == 0
                                && !p.builder_paused;
                            let qa_until = history.qa_until(&p.project_id, Utc::now());
                            let mut eligible_review_goals = Vec::new();
                            if coding_idle {
                                for goal in &review_goals {
                                    if goal.applies_to_project(&p.project_id)
                                        && rt.review_plan(&pid, goal, &history, None).await.is_ok()
                                    {
                                        eligible_review_goals.push(&goal.id);
                                    }
                                }
                            }
                            let qa_eligible = qa_until.is_none() && !sandbox_host
                                && !p.builder_paused
                                && (coding_idle
                                    || (p.active_work_title.is_none()
                                        && quota_profile.allow_specialist_when_queued));
                            let research_specialist_eligible = !sandbox_host
                                && !p.builder_paused
                                && (coding_idle || quota_profile.allow_specialist_when_queued);

                            let queued_titles: Vec<String> = rt
                                .registry()
                                .store()
                                .list_work_items(&pid)
                                .await
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|w| {
                                    matches!(
                                        w.status,
                                        anvil_projects::WorkItemStatus::Queued
                                            | anvil_projects::WorkItemStatus::Active
                                    )
                                })
                                .take(3)
                                .map(|w| w.title.chars().take(90).collect())
                                .collect();
                            let drain_eligible = !sandbox_host && !p.builder_paused;

                            project_rows.push(json!({
                                "project_id": p.project_id,
                                "summary": p.summary.chars().take(120).collect::<String>(),
                                "focus_rank": p.focus_rank,
                                "machine_locked": p.machine_locked,
                                "sandbox_host": sandbox_host,
                                "builder_paused": p.builder_paused,
                                "coding_idle": coding_idle,
                                "qa_eligible": qa_eligible,
                                "qa_auth_backoff_until": qa_until,
                                "eligible_review_goals": eligible_review_goals,
                                "research_specialist_eligible": research_specialist_eligible,
                                "drain_eligible": drain_eligible,
                                "active_work": p.active_work_title,
                                "queued": p.queued_count,
                                "queued_titles": queued_titles,
                                "harness": p.preferred_harness,
                                "model": p.preferred_model,
                                "absorption": quota_profile.absorption,
                                "rank": alloc.map(|a| a.priority_rank),
                                "effective_target_pct": alloc.map(|a| a.effective_target_percent),
                                "deficit_pct": alloc.map(|a| a.deficit_percent),
                                "agents": available_agents,
                            }));
                        }

                        let payload = json!({
                            "cluster_idle": cluster_idle,
                            "idle_secs": idle_secs,
                            "active_builders": active_builders,
                            "projects": project_rows,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 4. inspect_fleet_models (NEW — complete fleet model roster + intelligence floors + live providers)
        let t_inspect_fleet = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::InspectFleetModels.name(),
                    QuotaStrategistTool::InspectFleetModels.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let kb = rt.model_expertise_kb();
                        let overrides = rt.building_models_snapshot();
                        let mut buildings = Vec::new();
                        for slot in CANONICAL_BUILDING_SLOTS {
                            let effective = rt
                                .effective_building_model_name(slot)
                                .unwrap_or_else(|| "default".to_string());
                            let (min_tier, requires_approval) = resolve_slot_policy(&kb, slot);
                            buildings.push(json!({
                                "slot": slot,
                                "effective_model": effective,
                                "override": overrides.get(*slot),
                                "inferred_tier": infer_model_intelligence_tier(&effective),
                                "min_tier": min_tier,
                                "downgrade_requires_approval": requires_approval,
                            }));
                        }
                        for (slot, model) in &overrides {
                            if !CANONICAL_BUILDING_SLOTS.contains(&slot.as_str()) {
                                let (min_tier, requires_approval) = resolve_slot_policy(&kb, slot);
                                buildings.push(json!({
                                    "slot": slot,
                                    "effective_model": model,
                                    "override": model,
                                    "inferred_tier": infer_model_intelligence_tier(model),
                                    "min_tier": min_tier,
                                    "downgrade_requires_approval": requires_approval,
                                }));
                            }
                        }

                        let full_projects = rt
                            .registry()
                            .list_projects()
                            .await
                            .unwrap_or_default();
                        let props_by_id: BTreeMap<String, anvil_projects::ProjectProperties> =
                            full_projects
                                .into_iter()
                                .map(|p| (p.id.as_str().to_string(), p.properties))
                                .collect();
                        let projects = rt.list_project_overviews().await.unwrap_or_default();
                        let now_inspect = Utc::now();
                        let project_builders: Vec<Value> = projects
                            .iter()
                            .map(|p| {
                                let props = props_by_id.get(&p.project_id);
                                let eff = if p.preferred_model.trim().is_empty() {
                                    format!("{}:default", p.preferred_harness)
                                } else {
                                    p.preferred_model.clone()
                                };
                                let proj_floor = props
                                    .and_then(|pr| pr.coding_min_tier.as_deref())
                                    .and_then(ModelIntelligenceTier::parse_loose)
                                    .unwrap_or(ModelIntelligenceTier::FrontierHigh);
                                let active_temp = props
                                    .and_then(|pr| pr.active_temporary_override(now_inspect))
                                    .map(|ov| {
                                        json!({
                                            "harness": ov.harness.as_str(),
                                            "model": ov.model,
                                            "expires_at": ov.expires_at.to_rfc3339(),
                                            "revert_on_pool_reset": ov.revert_on_pool_reset,
                                            "reason": ov.reason,
                                        })
                                    });
                                json!({
                                    "project_id": p.project_id,
                                    "harness": p.preferred_harness,
                                    "model": p.preferred_model,
                                    "strict_model_lock": props.is_some_and(|pr| pr.strict_model_lock),
                                    "coding_min_tier": props.and_then(|pr| pr.coding_min_tier.clone()),
                                    "non_coding_flexible": props.map_or(true, |pr| pr.non_coding_flexible),
                                    "temporary_model_override": active_temp,
                                    "inferred_tier": infer_model_intelligence_tier(&eff),
                                    "min_tier": proj_floor,
                                    "active_work": p.active_work_title,
                                })
                            })
                            .collect();

                        let profiles = rt
                            .registry()
                            .list_all_agent_profiles()
                            .await
                            .unwrap_or_default();
                        let agent_profiles: Vec<Value> = profiles
                            .iter()
                            .map(|a| {
                                json!({
                                    "id": a.id,
                                    "scope": a.project_id.as_str(),
                                    "kind": a.agent_kind.as_str(),
                                    "harness": a.harness.map(|h| h.as_str().to_string()),
                                    "model": a.model,
                                    "enabled": a.enabled,
                                })
                            })
                            .collect();

                        let providers = detect_available_building_providers();
                        let quotas = rt.inspect_subscription_quotas(false).await;
                        let analytics = rt.daily_usage_analytics(3, Some(&quotas)).await;
                        let cfg = rt.goal_director_config();
                        let exhausted_latches = list_exhausted_provider_pools();
                        let table = build_pool_rotation_table(
                            &quotas,
                            &analytics,
                            &cfg,
                            &providers,
                            &exhausted_latches,
                        );
                        let mut b_counts: BTreeMap<String, usize> = BTreeMap::new();
                        for slot in CANONICAL_BUILDING_SLOTS {
                            if let Some(eff) = rt.effective_building_model_name(slot)
                                && let Some(p) = pool_for_model_spec(&eff)
                            {
                                *b_counts.entry(p.to_string()).or_default() += 1;
                            }
                        }
                        for (slot, m) in &overrides {
                            if !CANONICAL_BUILDING_SLOTS.contains(&slot.as_str())
                                && let Some(p) = pool_for_model_spec(m)
                            {
                                *b_counts.entry(p.to_string()).or_default() += 1;
                            }
                        }
                        let mut p_counts: BTreeMap<String, usize> = BTreeMap::new();
                        for p in &projects {
                            if let Some(pool) = pool_for_harness_and_model(
                                &p.preferred_harness,
                                (!p.preferred_model.trim().is_empty())
                                    .then_some(p.preferred_model.as_str()),
                            ) {
                                *p_counts.entry(pool.to_string()).or_default() += 1;
                            }
                        }
                        let mut a_counts: BTreeMap<String, usize> = BTreeMap::new();
                        for a in &profiles {
                            if !a.enabled {
                                continue;
                            }
                            if let Some(h) = a.harness
                                && let Some(pool) =
                                    pool_for_harness_and_model(h.as_str(), a.model.as_deref())
                            {
                                *a_counts.entry(pool.to_string()).or_default() += 1;
                            }
                        }
                        let pool_rotation_status: Vec<Value> = table
                            .iter()
                            .map(|e| {
                                e.to_json(
                                    b_counts.get(e.pool).copied().unwrap_or(0),
                                    p_counts.get(e.pool).copied().unwrap_or(0),
                                    a_counts.get(e.pool).copied().unwrap_or(0),
                                )
                            })
                            .collect();
                        let payload = json!({
                            "pool_rotation_status": pool_rotation_status,
                            "buildings": buildings,
                            "project_builders": project_builders,
                            "agent_profiles": agent_profiles,
                            "available_providers": providers,
                        });
                        Ok(ToolOutput::text(
                            serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 5. stage_quota_dispatch
        let t_stage_dispatch = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::StageQuotaDispatch.name(),
                    QuotaStrategistTool::StageQuotaDispatch.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "goal_id": { "type": "string", "description": "ID of the active Global Goal this work advances (optional when `drain_campaign_id` is supplied)." },
                            "drain_campaign_id": { "type": "string", "description": "Optional active Quota Drain Campaign ID (`qd-...`) motivating this dispatch. Starts immediately without veto wait and enforces drain scope/floor." },
                            "project_id": { "type": "string", "description": "Canonical project ID to receive the quota-backed work." },
                            "dispatch_mode": {
                                "type": "string",
                                "enum": ["qa_pass", "specialist_run", "pm_review_brief"],
                                "description": "'qa_pass' runs a Human Trier QA pass; 'specialist_run' runs a read-only Agent Hall specialist; 'pm_review_brief' sends a clean quota-agnostic review brief to the PM."
                            },
                            "target_agent_profile_id": {
                                "type": "string",
                                "description": "Agent Hall profile ID when dispatch_mode is 'qa_pass' or 'specialist_run'. Omit for 'pm_review_brief'."
                            },
                            "title": { "type": "string", "description": "Short imperative task title (4-10 words)." },
                            "prompt": { "type": "string", "description": "Clean, quota-math-free directive/focus brief." },
                            "provider": { "type": "string", "description": "Subscription quota pool being utilized ('google-ai-ultra', 'antigravity-3p', 'google-ai-ultra-external', 'openai-codex', or 'anthropic-claude')." },
                            "window_id": { "type": "string", "description": "Optional weekly resetting quota window ID. Never pass a 5h / five_hour short-burst window." },
                            "required_harness": { "type": "string", "enum": ["claude", "codex", "agy", "pi"], "description": "Hard harness pinned so this task spends the chosen provider's quota." },
                            "required_model": { "type": "string", "description": "Optional specific model override for the harness." },
                            "entropy_posture": { "type": "string", "enum": ["focused", "balanced", "liberal"] },
                            "rationale": { "type": "string" },
                            "veto_window_secs_override": { "type": "integer" }
                        },
                        "required": ["project_id", "title", "prompt", "provider", "required_harness", "rationale"],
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
                        let goal_id = str_arg("goal_id");
                        let drain_campaign_id = str_arg("drain_campaign_id");
                        let (
                            Some(project_id),
                            Some(title),
                            Some(prompt),
                            Some(provider),
                            Some(required_harness),
                            Some(rationale),
                        ) = (
                            str_arg("project_id"),
                            str_arg("title"),
                            str_arg("prompt"),
                            str_arg("provider"),
                            str_arg("required_harness"),
                            str_arg("rationale"),
                        )
                        else {
                            return Ok(ToolOutput::error(
                                "project_id, title, prompt, provider, required_harness, and rationale are required",
                            ));
                        };
                        if goal_id.is_none() && drain_campaign_id.is_none() {
                            return Ok(ToolOutput::error(
                                "either `goal_id` or `drain_campaign_id` is required",
                            ));
                        }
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

                        if !(dispatch_mode == QuotaDispatchMode::QaPass
                            && rt.registry().model_routing().active())
                            && let Some(rec) = get_provider_quota_exhausted(&provider)
                        {
                            if rec.severity == ExhaustionSeverity::AuthError {
                                return Ok(ToolOutput::error(format!(
                                    "POOL AUTH ERROR BLOCKED: Cannot stage quota dispatch onto `{provider}` because it has an active authentication/login failure ({}). Target a healthy signed-in pool instead.",
                                    rec.reason
                                )));
                            }
                            if rec.severity == ExhaustionSeverity::HardQuota {
                                return Ok(ToolOutput::error(format!(
                                    "POOL EXHAUSTED BLOCKED: Cannot stage quota dispatch onto `{provider}` because it is currently hard-exhausted (HTTP 429 observed: {}). Target a healthy/expiring pool instead (`google-ai-ultra`, `anthropic-claude`, `antigravity-3p`, or `openai-codex`).",
                                    rec.reason
                                )));
                            }
                        }

                        match rt
                            .stage_quota_dispatch_with_drain(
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
                                drain_campaign_id,
                            )
                            .await
                        {
                            Ok(dispatch) => Ok(ToolOutput::text(
                                serde_json::to_string(&json!({
                                    "id": dispatch.id,
                                    "status": dispatch.status,
                                    "project_id": dispatch.project_id,
                                    "mode": dispatch.dispatch_mode,
                                    "provider": dispatch.provider,
                                    "model": dispatch.required_model,
                                    "drain_campaign_id": dispatch.drain_campaign_id,
                                    "execute_at": dispatch.execute_at,
                                }))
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

        // 6. manage_quota_dispatch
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
                            "dispatch_id": { "type": "string", "description": "Dispatch ID (`gd-...`), or 'latest'." },
                            "reason": { "type": "string" }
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
                            None => rt.list_goal_dispatches(50).ok().and_then(|list| {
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
                                serde_json::to_string(&json!({
                                    "id": updated.id,
                                    "status": updated.status,
                                    "resolution_note": updated.resolution_note,
                                }))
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

        // 7. update_quota_strategy (Tier-1 bounded autonomy with telemetry evidence + Tier-2 operator gate)
        let t_update_strategy = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateQuotaStrategy.name(),
                    QuotaStrategistTool::UpdateQuotaStrategy.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "enabled": { "type": "boolean", "description": "Tier-2 (requires operator_approved=true): enable/pause Quota Strategist autopilot." },
                            "pacing_mode": { "type": "string", "enum": ["reset_ratio_ramp", "steady_daily"], "description": "Tier-2 (requires operator_approved=true): switch weekly pacing paradigm." },
                            "ramp_speed_multiplier": { "type": "number", "description": "Dynamic ramp speed multiplier (0.25..=2.0, default 1.0). Autonomous Tier-1 band: 0.40..=1.60, max ±0.35/step. Lower (<1.0) smartly slows ramp urgency, cram concurrency & sweep cadence; higher (>1.0) accelerates catch-up." },
                            "cram_window_hours": { "type": "integer", "description": "Hours before reset to enter cram ramp (6..=96; autonomous Tier-1: 12..=72, max ±12h/step)." },
                            "reserve_floor_percent": { "type": "number", "description": "Baseline reserve & 5h burst floor % (5..=80; autonomous Tier-1: 15..=40, max ±5%/step)." },
                            "final_reserve_floor_percent": { "type": "number", "description": "Target remaining % at weekly landing (2..=reserve_floor; autonomous Tier-1: 3..=15, max ±5%/step)." },
                            "target_landing_buffer_hours": { "type": "integer", "description": "Hours before reset to land on final floor (0..=24; autonomous Tier-1: 1..=6, max ±2h/step)." },
                            "daily_target_percent": { "type": ["number", "null"], "description": "Optional steady_daily %/day target (autonomous Tier-1: 5..=35, max ±5%/step)." },
                            "entropy_ceiling": { "type": "string", "enum": ["focused", "balanced", "liberal"], "description": "Upper exploration/entropy ceiling (autonomous Tier-1: 1 tier step at a time)." },
                            "veto_window_secs": { "type": "integer" },
                            "evaluation_interval_secs": { "type": "integer" },
                            "idle_grace_secs": { "type": "integer" },
                            "max_concurrent_goal_runs": { "type": "integer", "description": "Base max concurrent goal runs (1..=6; autonomous Tier-1: 1..=4, max ±1/step)." },
                            "allow_busy_projects": { "type": "boolean" },
                            "project_quota_shares": {
                                "type": "object",
                                "additionalProperties": { "type": ["number", "null"] }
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
                                }
                            },
                            "evidence": { "type": "string", "description": "Concrete live telemetry evidence justifying any burn/pacing config adjustment (e.g. exact burn_velocity_ratio, remaining %, 5h burst guard %, projected landing %)." },
                            "rationale": { "type": "string", "description": "Concise operational explanation of why this config adjustment improves quota pacing or protects subscriptions." },
                            "operator_approved": { "type": "boolean", "description": "Set true ONLY when the operator explicitly requested or approved a Tier-2 structural/out-of-band policy change." },
                            "approval_grant_id": { "type": ["string", "null"], "description": "Optional server-issued single-use ApprovalGrant ID minted when the operator approved a Tier-2 escalation." },
                            "defer_next_check_secs": { "type": "integer" },
                            "decision_summary": { "type": "string" }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let prev_cfg: GoalDirectorConfigDto = rt.goal_director_config();
                        let mut cfg: GoalDirectorConfigDto = prev_cfg.clone();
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
                        if let Some(v) = args
                            .get("ramp_speed_multiplier")
                            .and_then(|v| v.as_f64())
                            && v.is_finite()
                        {
                            cfg.ramp_speed_multiplier = v;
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
                        let cleared_or_replaced = args
                            .get("clear_project_quota_shares")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                            || args
                                .get("replace_project_quota_shares")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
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
                                    cfg.project_quota_shares.insert(key, num.clamp(0.0, 100.0));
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

                        let evidence = args
                            .get("evidence")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let rationale = args
                            .get("rationale")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                args.get("decision_summary")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            });
                        let operator_approved_flag = args
                            .get("operator_approved")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let approval_grant_id = args
                            .get("approval_grant_id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);

                        let now = Utc::now();
                        let autonomy = AutonomyEngine::new(rt.store().clone());
                        let addr = SettingAddress::cluster("quota.pacing");
                        let after_json = serde_json::to_value(&cfg).unwrap_or(Value::Null);
                        let before_json = serde_json::to_value(&prev_cfg).unwrap_or(Value::Null);
                        let patch_hash = canonical_patch_hash(&after_json);
                        let mut verified_grant_id: Option<String> = None;
                        if let Some(ref gid) = approval_grant_id {
                            match autonomy.verify_and_consume_approval_grant(
                                gid,
                                &addr,
                                &patch_hash,
                                "quota-policy",
                                now,
                            ) {
                                Ok(g) => verified_grant_id = Some(g.grant_id),
                                Err(err) => return Ok(ToolOutput::error(err)),
                            }
                        }
                        let operator_approved =
                            operator_approved_flag || verified_grant_id.is_some();

                        let kb = rt.model_expertise_kb();
                        let policy_diff = match enforce_quota_policy_gate(
                            &prev_cfg,
                            &cfg,
                            &kb,
                            evidence,
                            rationale,
                            cleared_or_replaced,
                            operator_approved,
                            now,
                        ) {
                            Ok(diff) => diff,
                            Err(gate_err) => return Ok(ToolOutput::error(gate_err)),
                        };
                        // Enforce durable SQLite anti-oscillation cooldown independently of the
                        // 40-entry `kb.recent_changes` ring buffer so model rotations can never
                        // evict the quota-policy cooldown marker.
                        if let Some(ref diff) = policy_diff
                            && !operator_approved
                            && !diff.is_pure_slowdown
                            && let Some(cd) = autonomy.check_cooldown("quota_policy", "cluster", now)
                        {
                            let wait_min = (cd.remaining_secs_at(now) / 60).max(1);
                            return Ok(ToolOutput::error(format!(
                                "POLICY COOLDOWN: Autonomous quota policy cooldown active ({wait_min}m remaining: {}). Emergency slow-downs bypass cooldown immediately, or obtain operator approval.",
                                cd.reason
                            )));
                        }

                        if let Some(secs) =
                            args.get("defer_next_check_secs").and_then(|v| v.as_u64())
                        {
                            let clamped = secs.clamp(60, 21_600);
                            cfg.next_evaluation_at =
                                Some(now + ChronoDuration::seconds(clamped as i64));
                        }
                        if let Some(summary) = args
                            .get("decision_summary")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            cfg.last_decision_summary = Some(crate::runtime::truncate_summary_clean(
                                summary,
                                crate::runtime::MAX_GOAL_DECISION_SUMMARY_CHARS,
                            ));
                        }
                        let saved = rt.update_goal_director_config(cfg);
                        if let Some(diff) = policy_diff.as_ref() {
                            let proof_tag = if diff.is_pure_slowdown {
                                "policy:slowdown".to_string()
                            } else if operator_approved {
                                "policy:operator".to_string()
                            } else {
                                "policy:telemetry".to_string()
                            };
                            let change_ev = ChangeEvidence {
                                rationale: rationale
                                    .unwrap_or("Evidence-backed quota policy tuning")
                                    .to_string(),
                                telemetry_evidence: evidence.map(str::to_string),
                                proof_id: Some(proof_tag.clone()),
                                approval_grant_id: verified_grant_id.clone(),
                            };
                            autonomy.record_change(
                                addr,
                                SettingActor::agent("quota_strategist", "quota_strategist"),
                                if operator_approved {
                                    AutonomyTier::Tier2ApprovalRequired
                                } else {
                                    AutonomyTier::Tier1Bounded
                                },
                                before_json,
                                serde_json::to_value(&saved).unwrap_or(Value::Null),
                                format!("{} -> {}", diff.before_summary, diff.after_summary),
                                &change_ev,
                                now,
                            );
                            if !operator_approved && !diff.is_pure_slowdown {
                                autonomy.set_cooldown(
                                    "quota_policy",
                                    "cluster",
                                    30 * 60,
                                    format!("{} -> {}", diff.before_summary, diff.after_summary),
                                    now,
                                );
                            }
                            rt.record_model_expertise_change(ModelExpertiseChangeRecordDto {
                                id: format!(
                                    "qp-{}",
                                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                                ),
                                target_kind: "quota_policy".to_string(),
                                target_id: "pacing_config".to_string(),
                                previous_model: Some(diff.before_summary.clone()),
                                new_model: diff.after_summary.clone(),
                                previous_harness: None,
                                new_harness: None,
                                rationale: change_ev.rationale,
                                operator_approved,
                                proof_id: Some(proof_tag),
                                proof_summary: evidence.map(str::to_string),
                                changed_at: now,
                            });
                        }
                        Ok(ToolOutput::text(
                            serde_json::to_string(&json!({
                                "ok": true,
                                "pacing_mode": saved.pacing_mode,
                                "ramp_speed_multiplier": saved.ramp_speed_multiplier,
                                "cram_window_hours": saved.cram_window_hours,
                                "reserve_floor_percent": saved.reserve_floor_percent,
                                "final_reserve_floor_percent": saved.final_reserve_floor_percent,
                                "entropy_ceiling": saved.entropy_ceiling,
                                "policy_changed": policy_diff.is_some(),
                                "next_evaluation_at": saved.next_evaluation_at,
                                "last_decision_summary": saved.last_decision_summary,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 8. read_model_expertise_kb (NEW)
        let t_read_kb = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::ReadModelExpertiseKb.name(),
                    QuotaStrategistTool::ReadModelExpertiseKb.description(),
                    json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                ),
                move |_args, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let kb = rt.model_expertise_kb();
                        Ok(ToolOutput::text(
                            serde_json::to_string(&kb).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9. update_model_expertise_kb (NEW)
        let t_update_kb = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateModelExpertiseKb.name(),
                    QuotaStrategistTool::UpdateModelExpertiseKb.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "playbook_markdown": { "type": "string", "description": "Optional full updated living operational playbook markdown." },
                            "append_playbook_note": { "type": "string", "description": "Optional concise empirical bullet to append to playbook_markdown." },
                            "upsert_model": {
                                "type": "object",
                                "properties": {
                                    "model_id": { "type": "string" },
                                    "provider_pool": { "type": "string" },
                                    "harness": { "type": "string" },
                                    "intelligence_tier": { "type": "string", "enum": ["system_one", "fast_router", "balanced", "frontier_high", "frontier_xhigh"] },
                                    "best_for": { "type": "array", "items": { "type": "string" } },
                                    "avoid_for": { "type": "array", "items": { "type": "string" } },
                                    "quota_characteristics": { "type": "string" },
                                    "caching_notes": { "type": "string" },
                                    "operational_tips": { "type": "string" }
                                },
                                "required": ["model_id", "provider_pool", "harness", "intelligence_tier"],
                                "additionalProperties": false
                            }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let mut kb = rt.model_expertise_kb();
                        let now = Utc::now();
                        if let Some(md) = args
                            .get("playbook_markdown")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            kb.playbook_markdown = md.to_string();
                        }
                        if let Some(note) = args
                            .get("append_playbook_note")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if !kb.playbook_markdown.is_empty() {
                                kb.playbook_markdown.push('\n');
                            }
                            kb.playbook_markdown.push_str("- ");
                            kb.playbook_markdown.push_str(note);
                        }
                        if let Some(m) = args.get("upsert_model").and_then(Value::as_object)
                            && let Some(model_id) = m
                                .get("model_id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            let inferred_tier = infer_model_intelligence_tier(model_id);
                            let requested_tier = m
                                .get("intelligence_tier")
                                .and_then(Value::as_str)
                                .and_then(ModelIntelligenceTier::parse_loose)
                                .unwrap_or(inferred_tier);
                            if requested_tier.rank() > inferred_tier.rank() {
                                return Ok(ToolOutput::error(format!(
                                    "INTELLIGENCE GUARDRAIL BLOCKED: cannot inflate `{model_id}` tier in KB from `{}` to `{}` — canonical inferred floor cannot be overridden upward by an agent.",
                                    inferred_tier.as_str(),
                                    requested_tier.as_str()
                                )));
                            }
                            let tier = requested_tier;
                            let str_vec = |k: &str| -> Vec<String> {
                                m.get(k)
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            };
                            let entry = ModelExpertiseEntryDto {
                                model_id: model_id.to_string(),
                                provider_pool: m
                                    .get("provider_pool")
                                    .and_then(Value::as_str)
                                    .unwrap_or("other")
                                    .trim()
                                    .to_string(),
                                harness: m
                                    .get("harness")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown")
                                    .trim()
                                    .to_string(),
                                intelligence_tier: tier,
                                best_for: str_vec("best_for"),
                                avoid_for: str_vec("avoid_for"),
                                quota_characteristics: m
                                    .get("quota_characteristics")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string(),
                                caching_notes: m
                                    .get("caching_notes")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string(),
                                operational_tips: m
                                    .get("operational_tips")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string(),
                                verified_runs: kb
                                    .models
                                    .iter()
                                    .find(|e| e.model_id.eq_ignore_ascii_case(model_id))
                                    .map(|e| e.verified_runs)
                                    .unwrap_or(0),
                                updated_at: now,
                            };
                            if let Some(existing) = kb
                                .models
                                .iter_mut()
                                .find(|e| e.model_id.eq_ignore_ascii_case(model_id))
                            {
                                *existing = entry;
                            } else {
                                kb.models.push(entry);
                            }
                        }
                        let saved = rt.update_model_expertise_kb(kb);
                        Ok(ToolOutput::text(
                            serde_json::to_string(&json!({
                                "ok": true,
                                "models_count": saved.models.len(),
                                "updated_at": saved.updated_at,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9b. prove_model_for_role (NEW — real direct single-provider empirical proof engine!)
        let t_prove_model = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::ProveModelForRole.name(),
                    QuotaStrategistTool::ProveModelForRole.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "model_id": { "type": "string", "description": "Exact candidate model spec to test directly with zero fallback (e.g. 'agy/claude-sonnet-5-5-high', 'pi/google-ai-ultra/gemini-4-neon', 'decisions/gemini-decision-2', 'decisions/gemini-decision-1', 'jev/jev-latest')." },
                            "target_role": { "type": "string", "description": "Target role/slot class: 'categorizer', 'inbox_steward', 'outbound_composer', 'quota_strategist', 'goal_director', 'project_manager', 'system_ops', 'human_trier', 'lane_q', 'lane_unsure', 'project_builder', or 'agent_profile'." },
                            "compare_against_model": { "type": "string", "description": "Optional incumbent model spec to run side-by-side on the exact same probe fixture for shadow comparison proof." },
                            "custom_test_prompt": { "type": "string", "description": "Optional custom probe prompt." },
                            "force": { "type": "boolean", "description": "Set true to bypass a fresh (<24h) passing cached proof and execute a brand-new live probe." }
                        },
                        "required": ["model_id", "target_role"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let str_arg = |k: &str| {
                            args.get(k)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        };
                        let (Some(model_id), Some(target_role_raw)) =
                            (str_arg("model_id"), str_arg("target_role"))
                        else {
                            return Ok(ToolOutput::error(
                                "model_id and target_role are required",
                            ));
                        };
                        let target_role = normalize_proof_role(&target_role_raw);
                        let compare_against = str_arg("compare_against_model");
                        // Reject the entire comparison before starting either probe or
                        // recording evidence. A policy veto is not a failed model proof.
                        if rt.registry().model_routing().blocks(&model_id, compare_against.as_deref().unwrap_or_default()) {
                            return Ok(ToolOutput::error("Claude is excluded from automatic role probes by model policy"));
                        }
                        let custom_prompt = str_arg("custom_test_prompt");
                        let force_probe = args.get("force").and_then(Value::as_bool).unwrap_or(false);

                        let now = Utc::now();
                        if !force_probe && custom_prompt.is_none() {
                            let cmp_norm = compare_against.as_deref().map(str::to_ascii_lowercase);
                            let fresh_cutoff = now - ChronoDuration::hours(24);
                            let cached_proof = rt
                                .model_expertise_kb()
                                .proofs
                                .into_iter()
                                .filter(|p| {
                                    p.passed
                                        && matches!(
                                            p.proof_kind,
                                            ModelProofKind::LiveProbe
                                                | ModelProofKind::ShadowComparison
                                        )
                                        && p.verified_at >= fresh_cutoff
                                        && p.expires_at.is_none_or(|exp| exp > now)
                                        && p.model_id.eq_ignore_ascii_case(&model_id)
                                        && normalize_proof_role(&p.target_role) == target_role
                                        && p.compared_against_model
                                            .as_deref()
                                            .map(str::to_ascii_lowercase)
                                            == cmp_norm
                                })
                                .max_by_key(|p| p.verified_at);
                            if let Some(proof) = cached_proof {
                                let mut val = serde_json::to_value(&proof).unwrap_or_else(|_| json!({}));
                                if let Some(obj) = val.as_object_mut() {
                                    obj.insert("reused_cached_proof".into(), json!(true));
                                    obj.insert(
                                        "note".into(),
                                        json!("Reused fresh passing proof (<24h old) from Model Expertise KB (0 live probe calls). Pass force=true to re-run."),
                                    );
                                }
                                return Ok(ToolOutput::text(
                                    serde_json::to_string(&val).unwrap_or_else(|_| "{}".into()),
                                ));
                            }
                        }
                        let (cand, (proof_kind, final_passed, evidence_summary)) =
                            if let Some(ref incumbent_id) = compare_against {
                                let (cand, inc) = tokio::join!(
                                    run_single_model_role_probe(
                                        &rt,
                                        &model_id,
                                        &target_role,
                                        custom_prompt.as_deref(),
                                    ),
                                    run_single_model_role_probe(
                                        &rt,
                                        incumbent_id,
                                        &target_role,
                                        custom_prompt.as_deref(),
                                    ),
                                );
                                let beat_or_matched =
                                    cand.passed && cand.score_percent >= inc.score_percent;
                                let summary = format!(
                                    "Shadow comparison vs `{incumbent_id}`: candidate {}% ({}/{} in {}ms) vs incumbent {}% ({}/{} in {}ms). {}",
                                    cand.score_percent,
                                    cand.checks_passed,
                                    cand.checks_total,
                                    cand.latency_ms,
                                    inc.score_percent,
                                    inc.checks_passed,
                                    inc.checks_total,
                                    inc.latency_ms,
                                    cand.detail
                                );
                                (cand, (ModelProofKind::ShadowComparison, beat_or_matched, summary))
                            } else {
                                let cand = run_single_model_role_probe(
                                    &rt,
                                    &model_id,
                                    &target_role,
                                    custom_prompt.as_deref(),
                                )
                                .await;
                                let detail = cand.detail.clone();
                                let passed = cand.passed;
                                (cand, (ModelProofKind::LiveProbe, passed, detail))
                            };

                        let proof = ModelProofRecordDto {
                            id: format!(
                                "prf-{}",
                                &uuid::Uuid::new_v4().simple().to_string()[..8]
                            ),
                            model_id: model_id.clone(),
                            target_role: target_role.clone(),
                            proof_kind,
                            passed: final_passed,
                            score_percent: cand.score_percent,
                            checks_passed: cand.checks_passed,
                            checks_total: cand.checks_total,
                            latency_ms: cand.latency_ms,
                            input_tokens: cand.input_tokens,
                            output_tokens: cand.output_tokens,
                            cached_input_tokens: cand.cached_input_tokens,
                            compared_against_model: compare_against,
                            evidence_summary,
                            verified_at: now,
                            expires_at: Some(now + ChronoDuration::days(14)),
                        };
                        rt.record_model_proof(proof.clone());
                        Ok(ToolOutput::text(
                            serde_json::to_string(&proof).unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 9c. harvest_production_model_proofs (NEW — real execution_spans reliability evidence!)
        let t_harvest_proofs = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::HarvestProductionModelProofs.name(),
                    QuotaStrategistTool::HarvestProductionModelProofs.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "lookback_hours": { "type": "integer", "description": "Hours of recent real execution_spans to analyze (default 168 = 7 days, max 336)." }
                        },
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let hours = args
                            .get("lookback_hours")
                            .and_then(Value::as_i64)
                            .unwrap_or(168)
                            .clamp(1, 336);
                        let proofs = rt.harvest_production_model_proofs(hours);
                        let compact: Vec<Value> = proofs
                            .iter()
                            .map(|p| {
                                json!({
                                    "id": p.id,
                                    "model_id": p.model_id,
                                    "role": p.target_role,
                                    "passed": p.passed,
                                    "score_pct": p.score_percent,
                                    "runs": format!("{}/{}", p.checks_passed, p.checks_total),
                                    "latency_ms": p.latency_ms,
                                    "summary": p.evidence_summary,
                                })
                            })
                            .collect();
                        Ok(ToolOutput::text(
                            serde_json::to_string(&json!({
                                "ok": true,
                                "lookback_hours": hours,
                                "proofs_recorded": compact.len(),
                                "proofs": compact,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 10. update_building_model (NEW — proof-gated & intelligence-guarded control-plane updates!)
        let t_update_building = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateBuildingModel.name(),
                    QuotaStrategistTool::UpdateBuildingModel.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "slot": { "type": "string", "description": "Building slot: 'categorizer', 'outbound_composer', 'lane_q', 'lane_unsure', 'system_ops', 'goal_director', 'quota_strategist', 'human_trier', 'inbox_steward', 'project_manager', or 'project_manager:<project_id>'." },
                            "model": { "type": ["string", "null"], "description": "Multi-provider model spec (e.g. 'pi/google-ai-ultra/gemini-4-neon', 'pi/google-ai-ultra/gemini-4-hydrogen', 'agy/claude-opus-5-5-high', 'agy/claude-sonnet-5-5-high', 'decisions/gemini-decision-2', 'decisions/gemini-decision-1', 'jev/jev-latest', 'codex/gpt-6.3-astra:xhigh'), or null to clear override." },
                            "rationale": { "type": "string", "description": "Concrete reason for this model change (quota conservation, latency, accuracy, or operator request)." },
                            "operator_approved": { "type": "boolean", "description": "Set true ONLY when the operator explicitly requested or approved a downgrade below the slot's intelligence floor." }
                        },
                        "required": ["slot", "rationale"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let Some(raw_slot) = args.get("slot").and_then(Value::as_str) else {
                            return Ok(ToolOutput::error("slot is required"));
                        };
                        let Some(slot) = normalize_building_model_slot(raw_slot) else {
                            return Ok(ToolOutput::error("invalid building slot"));
                        };
                        let model = args
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let rationale = args
                            .get("rationale")
                            .and_then(Value::as_str)
                            .unwrap_or("Quota Strategist fleet optimization")
                            .trim()
                            .to_string();
                        let operator_approved = args
                            .get("operator_approved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                        let kb = rt.model_expertise_kb();
                        let now = Utc::now();
                        let autonomy = AutonomyEngine::new(rt.store().clone());
                        let mut authorized_proof: Option<(String, String)> = None;
                        // Validate BOTH explicit overrides AND `model: null` (which reverts to the
                        // runtime's underlying default model — never allow clearing an override to
                        // land silently on an exhausted pool or below intelligence floor!).
                        let effective_target = model
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                rt.building_models_registry()
                                    .map(|reg| reg.default_model_name().to_string())
                                    .unwrap_or_else(|| "gpt-6.3-astra".to_string())
                            });
                        {
                            let quotas = rt.inspect_subscription_quotas(false).await;
                            let exhausted_latches = list_exhausted_provider_pools();
                            if let Err(pool_err) = enforce_pool_health_gate(
                                &format!("building:{slot}"),
                                &effective_target,
                                &quotas,
                                &exhausted_latches,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(pool_err));
                            }
                            if let Err(guard_err) = enforce_intelligence_floor(
                                &kb,
                                &slot,
                                &format!("building:{slot}"),
                                &effective_target,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(guard_err));
                            }
                            if model.is_some() {
                                match enforce_proof_gate(
                                    &kb,
                                    &slot,
                                    &format!("building:{slot}"),
                                    &effective_target,
                                    operator_approved,
                                    now,
                                ) {
                                    Ok(p) => authorized_proof = p,
                                    Err(proof_err) => return Ok(ToolOutput::error(proof_err)),
                                }
                            }
                        }

                        let previous = rt.effective_building_model_name(&slot);
                        if let Some(m) = model
                            && previous
                                .as_deref()
                                .is_some_and(|p| p.eq_ignore_ascii_case(m))
                            && rt
                                .building_models_snapshot()
                                .get(&slot)
                                .is_some_and(|o| o.eq_ignore_ascii_case(m))
                        {
                            return Ok(ToolOutput::text(
                                serde_json::to_string(&json!({
                                    "ok": true,
                                    "unchanged": true,
                                    "slot": slot,
                                    "model": m,
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            ));
                        }
                        if let Some(m) = model
                            && let Err(reason) =
                                check_rotation_target(&rt, slot == SLOT_HUMAN_TRIER, "", m).await
                        {
                            return Ok(ToolOutput::error(reason));
                        }
                        match rt.set_building_model(&slot, model) {
                            Ok(_) => {
                                let new_label = model.unwrap_or("default").to_string();
                                let (proof_id, proof_summary) = match authorized_proof {
                                    Some((pid, ps)) => (Some(pid), Some(ps)),
                                    None => (None, None),
                                };
                                autonomy.record_change(
                                    SettingAddress::new(
                                        "model.building",
                                        SettingScope::BuildingSlot { slot: slot.clone() },
                                    ),
                                    SettingActor::agent("quota_strategist", "quota_strategist"),
                                    if operator_approved {
                                        AutonomyTier::Tier2ApprovalRequired
                                    } else {
                                        AutonomyTier::Tier1Bounded
                                    },
                                    json!({ "model": previous }),
                                    json!({ "model": new_label }),
                                    format!("building:{slot}: {:?} -> {new_label}", previous),
                                    &ChangeEvidence {
                                        rationale: rationale.clone(),
                                        telemetry_evidence: proof_summary.clone(),
                                        proof_id: proof_id.clone(),
                                        approval_grant_id: None,
                                    },
                                    now,
                                );
                                autonomy.set_cooldown(
                                    "model_rotation",
                                    &format!("building:{slot}"),
                                    120 * 60,
                                    format!("building:{slot} -> {new_label}"),
                                    now,
                                );
                                rt.record_model_expertise_change(ModelExpertiseChangeRecordDto {
                                    id: format!(
                                        "mc-{}",
                                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                                    ),
                                    target_kind: "building".to_string(),
                                    target_id: slot.clone(),
                                    previous_model: previous.clone(),
                                    new_model: new_label.clone(),
                                    previous_harness: None,
                                    new_harness: None,
                                    rationale,
                                    operator_approved,
                                    proof_id: proof_id.clone(),
                                    proof_summary,
                                    changed_at: now,
                                });
                                Ok(ToolOutput::text(
                                    serde_json::to_string(&json!({
                                        "ok": true,
                                        "slot": slot,
                                        "previous_model": previous,
                                        "new_model": new_label,
                                        "proof_id": proof_id,
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            Err(e) => Ok(ToolOutput::error(format!(
                                "failed updating building model `{slot}`: {e}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 11. update_project_builder_model (guardrailed coding builder & policy updates!)
        let t_update_project_builder = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateProjectBuilderModel.name(),
                    QuotaStrategistTool::UpdateProjectBuilderModel.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_id": { "type": "string", "description": "Tracked project ID (e.g. 'world-economy')." },
                            "harness": { "type": ["string", "null"], "enum": ["pi", "agy", "codex", "claude", "master", null], "description": "Target builder harness (omit/null to preserve current baseline when only updating lock/tier policy)." },
                            "model": { "type": ["string", "null"], "description": "Exact frontier builder model (e.g. 'google-ai-ultra/gemini-4-neon', 'gemini-4-neon-xhigh', 'claude-opus-5-5-high', 'gpt-6.3-astra:xhigh')." },
                            "strict_model_lock": { "type": ["boolean", "null"], "description": "Set false to unlock lateral rotation across harnesses (requires operator_approved=true when unlocking an existing lock), or true to lock exact harness/model." },
                            "coding_min_tier": { "type": ["string", "null"], "enum": ["frontier_xhigh", "frontier_high", "balanced", "fast_router", "none", null], "description": "Minimum intelligence tier floor enforced on ALL read-write coding dispatches (e.g. 'frontier_xhigh' when operator says 'unlock it, keep code on xhigh'). Pass 'none' to clear." },
                            "non_coding_flexible": { "type": ["boolean", "null"], "description": "When true (default), read-only research, reviews, QA triers, and specialists may use any verified model/tier that makes sense." },
                            "temporary_ttl_mins": { "type": ["integer", "null"], "minimum": 1, "maximum": 10080, "description": "Install an auto-expiring TemporaryModelOverride for this many minutes without mutating the permanent baseline or strict_model_lock." },
                            "revert_on_pool_reset": { "type": ["string", "null"], "description": "Optional quota pool name (e.g. 'google-ai-ultra') that reverts a temporary override early once weekly headroom recovers >= 60%." },
                            "clear_temporary_override": { "type": ["boolean", "null"], "description": "Set true to immediately clear any active TemporaryModelOverride and revert to permanent baseline." },
                            "rationale": { "type": "string", "description": "Why this lateral frontier swap, policy change, or temporary override improves quota health without compromising coding intelligence." },
                            "operator_approved": { "type": "boolean", "description": "Set true ONLY when the operator explicitly requested or approved this policy/lock/model change." }
                        },
                        "required": ["project_id", "rationale"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let str_arg = |k: &str| {
                            args.get(k)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        };
                        let (Some(project_id), Some(rationale)) =
                            (str_arg("project_id"), str_arg("rationale"))
                        else {
                            return Ok(ToolOutput::error(
                                "project_id and rationale are required",
                            ));
                        };
                        let harness_opt = str_arg("harness");
                        let model_opt = str_arg("model");
                        let strict_model_lock = args.get("strict_model_lock").and_then(Value::as_bool);
                        let coding_min_tier = str_arg("coding_min_tier");
                        let non_coding_flexible =
                            args.get("non_coding_flexible").and_then(Value::as_bool);
                        let raw_ttl_mins = match args.get("temporary_ttl_mins") {
                            None | Some(Value::Null) => None,
                            Some(v) => match v.as_i64() {
                                Some(n) if n < 0 => {
                                    return Ok(ToolOutput::error(
                                        "`temporary_ttl_mins` must be >= 1 minute",
                                    ));
                                }
                                Some(n) => Some(n as u64),
                                None => {
                                    return Ok(ToolOutput::error(
                                        "`temporary_ttl_mins` must be a positive integer",
                                    ));
                                }
                            },
                        };
                        let revert_on_pool_reset = match anvil_protocol::validate_revert_on_pool_reset(
                            str_arg("revert_on_pool_reset").as_deref(),
                        ) {
                            Ok(pool) => pool,
                            Err(err) => return Ok(ToolOutput::error(err)),
                        };
                        let clear_temporary_override = args
                            .get("clear_temporary_override")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let temporary_ttl_mins = match anvil_protocol::validate_temporary_override_request(
                            raw_ttl_mins,
                            clear_temporary_override,
                        ) {
                            Ok(v) => v,
                            Err(err) => return Ok(ToolOutput::error(err)),
                        };
                        let coding_min_tier_update = match coding_min_tier.as_deref().map(str::trim) {
                            None => None,
                            Some("") | Some("none") | Some("clear") | Some("any") => Some(None),
                            Some(raw) => match ModelIntelligenceTier::parse_loose(raw) {
                                Some(tier) => Some(Some(tier.as_str())),
                                None => {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported coding_min_tier '{raw}' (use frontier_xhigh, frontier_high, balanced, fast_router, or none)"
                                    )));
                                }
                            },
                        };
                        let operator_approved = args
                            .get("operator_approved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                        let is_policy_only = clear_temporary_override
                            || (harness_opt.is_none()
                                && model_opt.is_none()
                                && temporary_ttl_mins.is_none()
                                && (strict_model_lock.is_some()
                                    || coding_min_tier.is_some()
                                    || non_coding_flexible.is_some()));
                        if !is_policy_only && (harness_opt.is_none() || model_opt.is_none()) {
                            return Ok(ToolOutput::error(
                                "provide both `harness` and `model` to change/override the builder target, OR provide policy fields (`strict_model_lock`, `coding_min_tier`, `non_coding_flexible`, `clear_temporary_override`) for a policy-only update",
                            ));
                        }

                        let existing_proj = rt
                            .registry()
                            .get_project(&ProjectId::new(&project_id))
                            .await
                            .ok()
                            .flatten();
                        let Some(proj) = existing_proj else {
                            return Ok(ToolOutput::error(format!(
                                "project `{project_id}` not found"
                            )));
                        };

                        // Unlocking an existing `strict_model_lock` or lowering a project's
                        // `coding_min_tier` requires explicit operator approval.
                        if !operator_approved {
                            if proj.properties.strict_model_lock
                                && !clear_temporary_override
                                && (strict_model_lock == Some(false)
                                    || harness_opt.is_some()
                                    || model_opt.is_some()
                                    || temporary_ttl_mins.is_some())
                            {
                                return Ok(ToolOutput::error(format!(
                                    "STRICT MODEL LOCK BLOCKED: project `{project_id}` has `strict_model_lock=true` ({}/{}). Do not unlock or swap its builder autonomously — call `ask_operator_model_decision` for explicit operator approval.",
                                    proj.properties.preferred_harness.as_str(),
                                    proj.properties.preferred_model
                                )));
                            }
                            if proj.properties.strict_model_lock
                                && clear_temporary_override
                                && strict_model_lock == Some(false)
                            {
                                return Ok(ToolOutput::error(format!(
                                    "STRICT MODEL LOCK BLOCKED: project `{project_id}` has `strict_model_lock=true` ({}/{}). Do not unlock it autonomously — call `ask_operator_model_decision` for explicit operator approval.",
                                    proj.properties.preferred_harness.as_str(),
                                    proj.properties.preferred_model
                                )));
                            }
                            if let Some(ref existing_floor_raw) = proj.properties.coding_min_tier
                                && let Some(existing_floor) =
                                    ModelIntelligenceTier::parse_loose(existing_floor_raw)
                                && let Some(ref new_floor_raw) = coding_min_tier
                            {
                                let lowering = matches!(
                                    new_floor_raw.to_ascii_lowercase().as_str(),
                                    "none" | "clear" | "any"
                                ) || ModelIntelligenceTier::parse_loose(new_floor_raw)
                                    .is_some_and(|nt| nt.rank() < existing_floor.rank());
                                if lowering {
                                    return Ok(ToolOutput::error(format!(
                                        "CODING TIER FLOOR BLOCKED: refusing to lower `{project_id}` coding_min_tier from `{}` to `{new_floor_raw}` without operator approval.",
                                        existing_floor.as_str()
                                    )));
                                }
                            }
                        }

                        let now = Utc::now();
                        let autonomy = AutonomyEngine::new(rt.store().clone());
                        let kb = rt.model_expertise_kb();
                        let mut authorized_proof: Option<(String, String)> = None;

                        if !clear_temporary_override
                            && let (Some(harness), Some(model)) = (&harness_opt, &model_opt)
                        {
                            let combined_spec = format!("{harness}/{model}");
                            let quotas = rt.inspect_subscription_quotas(false).await;
                            let analytics = rt.daily_usage_analytics(3, Some(&quotas)).await;
                            let cfg = rt.goal_director_config();
                            let providers = detect_available_building_providers();
                            let exhausted_latches = list_exhausted_provider_pools();
                            let table = build_pool_rotation_table(
                                &quotas,
                                &analytics,
                                &cfg,
                                &providers,
                                &exhausted_latches,
                            );
                            if let Err(pool_err) = enforce_pool_health_gate(
                                &format!("project_builder:{project_id}"),
                                &combined_spec,
                                &quotas,
                                &exhausted_latches,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(pool_err));
                            }
                            let (cur_h, cur_m) = proj.properties.effective_coding_builder(now);
                            let cur_pool =
                                pool_for_harness_and_model(cur_h.as_str(), Some(cur_m));
                            let target_pool = pool_for_model_spec(&combined_spec);
                            if let Err(headroom_err) = enforce_relative_pool_headroom_guard(
                                &project_id,
                                cur_pool,
                                target_pool,
                                &table,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(headroom_err));
                            }
                            if let Err(guard_err) = enforce_intelligence_floor(
                                &kb,
                                "project_builder",
                                &format!("project_builder:{project_id}"),
                                &combined_spec,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(guard_err));
                            }
                            // Enforce project-specific `coding_min_tier` against the resulting floor
                            // of this update. For temporary overrides this applies even when
                            // `operator_approved=true` so we never install a sub-floor override that
                            // would deadlock subsequent read-write dispatches.
                            let effective_project_floor =
                                anvil_protocol::resolve_effective_coding_min_tier(
                                    proj.properties.coding_min_tier.as_deref(),
                                    coding_min_tier_update,
                                );
                            if (temporary_ttl_mins.is_some() || !operator_approved)
                                && let Err(floor_err) =
                                    anvil_protocol::validate_coding_model_against_min_tier(
                                        &project_id,
                                        harness,
                                        model,
                                        effective_project_floor,
                                    )
                            {
                                return Ok(ToolOutput::error(floor_err));
                            }
                            authorized_proof = match enforce_proof_gate(
                                &kb,
                                "project_builder",
                                &format!("project_builder:{project_id}"),
                                &combined_spec,
                                operator_approved,
                                now,
                            ) {
                                Ok(p) => p,
                                Err(proof_err) => return Ok(ToolOutput::error(proof_err)),
                            };
                        }

                        if !clear_temporary_override
                            && let Err(reason) = check_rotation_target(
                                &rt,
                                false,
                                harness_opt
                                    .as_deref()
                                    .unwrap_or(proj.properties.preferred_harness.as_str()),
                                model_opt
                                    .as_deref()
                                    .unwrap_or(&proj.properties.preferred_model),
                            )
                            .await
                        {
                            return Ok(ToolOutput::error(reason));
                        }
                        let pass_harness = (!clear_temporary_override)
                            .then_some(harness_opt.as_deref())
                            .flatten();
                        let pass_model = (!clear_temporary_override)
                            .then_some(model_opt.as_deref())
                            .flatten();

                        match rt
                            .set_project_builder_policy_direct(
                                &project_id,
                                pass_harness,
                                pass_model,
                                strict_model_lock,
                                coding_min_tier.as_deref(),
                                non_coding_flexible,
                                temporary_ttl_mins,
                                revert_on_pool_reset.as_deref(),
                                Some(&rationale),
                                clear_temporary_override,
                                if operator_approved {
                                    "operator"
                                } else {
                                    "quota_strategist"
                                },
                            )
                            .await
                        {
                            Ok((overview, prev_harness, prev_model)) => {
                                let updated_proj = rt
                                    .registry()
                                    .get_project(&ProjectId::new(&project_id))
                                    .await
                                    .ok()
                                    .flatten();
                                let new_model_resolved = if let Some(ov) = updated_proj
                                    .as_ref()
                                    .and_then(|p| p.properties.active_temporary_override(now))
                                {
                                    format!("TEMP({}/{})", ov.harness, ov.model)
                                } else if overview.preferred_model.trim().is_empty() {
                                    model_opt.clone().unwrap_or_default()
                                } else {
                                    overview.preferred_model.clone()
                                };
                                let policy_changed = strict_model_lock.is_some()
                                    || coding_min_tier.is_some()
                                    || non_coding_flexible.is_some()
                                    || temporary_ttl_mins.is_some()
                                    || clear_temporary_override;
                                let unchanged = !policy_changed
                                    && prev_harness
                                        .eq_ignore_ascii_case(&overview.preferred_harness)
                                    && prev_model
                                        .as_deref()
                                        .is_some_and(|pm| pm.eq_ignore_ascii_case(&new_model_resolved));
                                let (proof_id, proof_summary) = match authorized_proof {
                                    Some((pid, ps)) => (Some(pid), Some(ps)),
                                    None => (None, None),
                                };
                                if !unchanged {
                                    autonomy.record_change(
                                        SettingAddress::new(
                                            "model.project_builder",
                                            SettingScope::Project {
                                                project_id: project_id.clone(),
                                            },
                                        ),
                                        SettingActor::agent("quota_strategist", "quota_strategist"),
                                        if operator_approved {
                                            AutonomyTier::Tier2ApprovalRequired
                                        } else {
                                            AutonomyTier::Tier1Bounded
                                        },
                                        json!({
                                            "harness": prev_harness,
                                            "model": prev_model,
                                            "strict_model_lock": proj.properties.strict_model_lock,
                                            "coding_min_tier": proj.properties.coding_min_tier,
                                            "non_coding_flexible": proj.properties.non_coding_flexible,
                                        }),
                                        json!({
                                            "harness": overview.preferred_harness,
                                            "model": new_model_resolved,
                                            "strict_model_lock": updated_proj.as_ref().map(|p| p.properties.strict_model_lock),
                                            "coding_min_tier": updated_proj.as_ref().and_then(|p| p.properties.coding_min_tier.clone()),
                                            "non_coding_flexible": updated_proj.as_ref().map(|p| p.properties.non_coding_flexible),
                                            "temporary_ttl_mins": temporary_ttl_mins,
                                        }),
                                        format!(
                                            "project_builder:{project_id}: {prev_harness}/{:?} -> {}/{new_model_resolved}",
                                            prev_model, overview.preferred_harness
                                        ),
                                        &ChangeEvidence {
                                            rationale: rationale.clone(),
                                            telemetry_evidence: proof_summary.clone(),
                                            proof_id: proof_id.clone(),
                                            approval_grant_id: None,
                                        },
                                        now,
                                    );
                                    if !is_policy_only {
                                        autonomy.set_cooldown(
                                            "model_rotation",
                                            &format!("project_builder:{project_id}"),
                                            120 * 60,
                                            format!("project_builder:{project_id} -> {new_model_resolved}"),
                                            now,
                                        );
                                    }
                                    rt.record_model_expertise_change(ModelExpertiseChangeRecordDto {
                                        id: format!(
                                            "mc-{}",
                                            &uuid::Uuid::new_v4().simple().to_string()[..8]
                                        ),
                                        target_kind: "project_builder".to_string(),
                                        target_id: project_id.clone(),
                                        previous_model: prev_model,
                                        new_model: new_model_resolved,
                                        previous_harness: (!prev_harness.is_empty())
                                            .then_some(prev_harness),
                                        new_harness: Some(overview.preferred_harness.clone()),
                                        rationale,
                                        operator_approved,
                                        proof_id: proof_id.clone(),
                                        proof_summary,
                                        changed_at: now,
                                    });
                                }
                                Ok(ToolOutput::text(
                                    serde_json::to_string(&json!({
                                        "ok": true,
                                        "unchanged": unchanged,
                                        "project_id": overview.project_id,
                                        "preferred_harness": overview.preferred_harness,
                                        "preferred_model": overview.preferred_model,
                                        "strict_model_lock": updated_proj.as_ref().map(|p| p.properties.strict_model_lock),
                                        "coding_min_tier": updated_proj.as_ref().and_then(|p| p.properties.coding_min_tier.clone()),
                                        "non_coding_flexible": updated_proj.as_ref().map(|p| p.properties.non_coding_flexible),
                                        "temporary_model_override": updated_proj.as_ref().and_then(|p| p.properties.temporary_model_override.clone()),
                                        "proof_id": proof_id,
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            Err(e) => Ok(ToolOutput::error(format!(
                                "failed updating project builder `{project_id}`: {e}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 12. update_agent_profile_model (NEW — guardrailed Agent Hall profile model updates!)
        let t_update_agent_profile = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpdateAgentProfileModel.name(),
                    QuotaStrategistTool::UpdateAgentProfileModel.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "profile_id": { "type": "string", "description": "Agent Hall profile ID (e.g. 'world-economy-web-research', 'human-trier')." },
                            "harness": { "type": ["string", "null"], "enum": ["pi", "agy", "codex", "claude", "master", null] },
                            "model": { "type": ["string", "null"] },
                            "rationale": { "type": "string" },
                            "operator_approved": { "type": "boolean" }
                        },
                        "required": ["profile_id", "rationale"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let Some(profile_id) = args
                            .get("profile_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            return Ok(ToolOutput::error("profile_id is required"));
                        };
                        let rationale = args
                            .get("rationale")
                            .and_then(Value::as_str)
                            .unwrap_or("Quota Strategist profile optimization")
                            .trim()
                            .to_string();
                        let operator_approved = args
                            .get("operator_approved")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                        let profiles = rt
                            .registry()
                            .list_all_agent_profiles()
                            .await
                            .unwrap_or_default();
                        let Some(mut profile) = profiles
                            .into_iter()
                            .find(|p| p.id.eq_ignore_ascii_case(profile_id))
                        else {
                            return Ok(ToolOutput::error(format!(
                                "Agent Hall profile `{profile_id}` not found"
                            )));
                        };

                        let prev_harness = profile.harness.map(|h| h.as_str().to_string());
                        let prev_model = profile.model.clone();

                        if let Some(h_val) = args.get("harness") {
                            if h_val.is_null() {
                                profile.harness = None;
                            } else if let Some(h_str) = h_val.as_str() {
                                let Some(kind) = HarnessKind::parse_loose(h_str) else {
                                    return Ok(ToolOutput::error(format!(
                                        "unsupported harness `{h_str}`"
                                    )));
                                };
                                profile.harness = Some(kind);
                            }
                        }
                        if let Some(m_val) = args.get("model") {
                            if m_val.is_null() {
                                profile.model = None;
                            } else if let Some(m_str) = m_val.as_str() {
                                let trimmed = m_str.trim();
                                profile.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
                            }
                        }

                        let now = Utc::now();
                        let autonomy = AutonomyEngine::new(rt.store().clone());
                        let mut authorized_proof: Option<(String, String)> = None;
                        let effective_spec: Option<String> =
                            match (&profile.harness, &profile.model) {
                                (Some(h), Some(m)) if !m.contains('/') => {
                                    Some(format!("{}/{m}", h.as_str()))
                                }
                                (_, Some(m)) => Some(m.clone()),
                                (Some(h), None) => Some(format!(
                                    "{}/{}",
                                    h.as_str(),
                                    anvil_projects::default_specialist_model_for_harness(*h)
                                )),
                                (None, None) => None,
                            };
                        if rt.registry().model_routing().active() && profile.is_protected_from_pm()
                        {
                            return Ok(ToolOutput::error(
                                "Protected profiles cannot be changed by Quota Strategist",
                            ));
                        }
                        if let Some(model) = effective_spec.as_deref()
                            && let Err(reason) = check_rotation_target(
                                &rt,
                                profile.is_human_trier(),
                                profile.harness.map(|h| h.as_str()).unwrap_or_default(),
                                model,
                            )
                            .await
                        {
                            return Ok(ToolOutput::error(reason));
                        }
                        if let Some(ref model_for_proof) = effective_spec {
                            let kb = rt.model_expertise_kb();
                            let quotas = rt.inspect_subscription_quotas(false).await;
                            let exhausted_latches = list_exhausted_provider_pools();
                            if let Err(pool_err) = enforce_pool_health_gate(
                                &format!("agent_profile:{}", profile.id),
                                model_for_proof,
                                &quotas,
                                &exhausted_latches,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(pool_err));
                            }
                            let slot_key = match profile.agent_kind {
                                anvil_projects::AgentKind::HumanTrier => SLOT_HUMAN_TRIER,
                                _ => "quota_strategist",
                            };
                            if let Err(guard_err) = enforce_intelligence_floor(
                                &kb,
                                slot_key,
                                &format!("agent_profile:{}", profile.id),
                                model_for_proof,
                                operator_approved,
                            ) {
                                return Ok(ToolOutput::error(guard_err));
                            }
                            let proof_role = match profile.agent_kind {
                                anvil_projects::AgentKind::HumanTrier => SLOT_HUMAN_TRIER,
                                _ => "agent_profile",
                            };
                            match enforce_proof_gate(
                                &kb,
                                proof_role,
                                &format!("agent_profile:{}", profile.id),
                                model_for_proof,
                                operator_approved,
                                now,
                            ) {
                                Ok(p) => authorized_proof = p,
                                Err(proof_err) => return Ok(ToolOutput::error(proof_err)),
                            }
                        }

                        let unchanged = profile.harness.map(|h| h.as_str().to_string())
                            == prev_harness
                            && profile.model == prev_model;
                        if unchanged {
                            return Ok(ToolOutput::text(
                                serde_json::to_string(&json!({
                                    "ok": true,
                                    "unchanged": true,
                                    "profile_id": profile.id,
                                    "harness": prev_harness,
                                    "model": prev_model,
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            ));
                        }

                        profile.updated_at = now;
                        match rt.registry().upsert_agent_profile(profile).await {
                            Ok(saved) => {
                                let (proof_id, proof_summary) = match authorized_proof {
                                    Some((pid, ps)) => (Some(pid), Some(ps)),
                                    None => (None, None),
                                };
                                let new_model_label = saved
                                    .model
                                    .clone()
                                    .unwrap_or_else(|| "default".to_string());
                                let new_harness_label =
                                    saved.harness.map(|h| h.as_str().to_string());
                                autonomy.record_change(
                                    SettingAddress::new(
                                        "model.agent_profile",
                                        SettingScope::AgentProfile {
                                            profile_id: saved.id.clone(),
                                        },
                                    ),
                                    SettingActor::agent("quota_strategist", "quota_strategist"),
                                    if operator_approved {
                                        AutonomyTier::Tier2ApprovalRequired
                                    } else {
                                        AutonomyTier::Tier1Bounded
                                    },
                                    json!({ "harness": prev_harness, "model": prev_model }),
                                    json!({ "harness": new_harness_label, "model": saved.model }),
                                    format!(
                                        "agent_profile:{}: {:?}/{:?} -> {:?}/{new_model_label}",
                                        saved.id, prev_harness, prev_model, new_harness_label
                                    ),
                                    &ChangeEvidence {
                                        rationale: rationale.clone(),
                                        telemetry_evidence: proof_summary.clone(),
                                        proof_id: proof_id.clone(),
                                        approval_grant_id: None,
                                    },
                                    now,
                                );
                                rt.record_model_expertise_change(ModelExpertiseChangeRecordDto {
                                    id: format!(
                                        "mc-{}",
                                        &uuid::Uuid::new_v4().simple().to_string()[..8]
                                    ),
                                    target_kind: "agent_profile".to_string(),
                                    target_id: saved.id.clone(),
                                    previous_model: prev_model,
                                    new_model: new_model_label,
                                    previous_harness: prev_harness,
                                    new_harness: new_harness_label,
                                    rationale,
                                    operator_approved,
                                    proof_id: proof_id.clone(),
                                    proof_summary,
                                    changed_at: now,
                                });
                                Ok(ToolOutput::text(
                                    serde_json::to_string(&json!({
                                        "ok": true,
                                        "profile_id": saved.id,
                                        "harness": saved.harness.map(|h| h.as_str().to_string()),
                                        "model": saved.model,
                                        "proof_id": proof_id,
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            Err(e) => Ok(ToolOutput::error(format!(
                                "failed updating agent profile `{profile_id}`: {e}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 13. ask_operator_model_decision (NEW — interactive 1-click Chat & Inbox decision card!)
        let t_ask_operator = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::AskOperatorModelDecision.name(),
                    QuotaStrategistTool::AskOperatorModelDecision.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Short decision title (4-10 words)." },
                            "summary": { "type": "string", "description": "1-2 sentences stating exact quota burn numbers and intelligence impact." },
                            "question": { "type": "string", "description": "Clear question for the operator." },
                            "project_id": { "type": "string", "description": "Optional related project ID." },
                            "topic_key": { "type": "string", "description": "Stable dedup topic key (e.g. 'model_swap:world-economy:codex_conserve')." },
                            "options": {
                                "type": "array",
                                "minItems": 2,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string" },
                                        "description": { "type": "string" },
                                        "recommended": { "type": "boolean" }
                                    },
                                    "required": ["label"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["title", "summary", "question", "options"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let str_arg = |k: &str| {
                            args.get(k)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        };
                        let (Some(title), Some(summary), Some(question)) =
                            (str_arg("title"), str_arg("summary"), str_arg("question"))
                        else {
                            return Ok(ToolOutput::error(
                                "title, summary, and question are required",
                            ));
                        };
                        let options: Vec<QuestionOptionDto> = args
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|o| {
                                        let label = o
                                            .get("label")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())?
                                            .to_string();
                                        let description = o
                                            .get("description")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(str::to_string);
                                        let recommended = o
                                            .get("recommended")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        Some(QuestionOptionDto {
                                            label,
                                            description,
                                            recommended,
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if options.len() < 2 {
                            return Ok(ToolOutput::error(
                                "at least 2 selectable options are required",
                            ));
                        }
                        let prompt = rt.emit_quota_strategist_model_question(
                            title,
                            summary,
                            question,
                            options,
                            str_arg("project_id"),
                            str_arg("topic_key"),
                        );
                        Ok(ToolOutput::text(
                            serde_json::to_string(&json!({
                                "ok": true,
                                "prompt_id": prompt.prompt_id,
                                "status": "delivered_to_chat_and_inbox",
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                        ))
                    }
                },
            )) as Arc<dyn Tool>
        };

        // SetProjectFocusOrder
        let t_set_focus_order = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::SetProjectFocusOrder.name(),
                    QuotaStrategistTool::SetProjectFocusOrder.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "project_ids": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Ordered list of project IDs from highest importance (#1) to lowest. Any omitted tracked projects are preserved cleanly after the listed projects in their prior relative order."
                            }
                        },
                        "required": ["project_ids"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let ids: Vec<String> = args
                            .get("project_ids")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if ids.is_empty() {
                            return Ok(ToolOutput::error(
                                "set_project_focus_order requires at least one project_id",
                            ));
                        }
                        match rt.set_project_focus_order(&ids).await {
                            Ok(overviews) => {
                                let ordered: Vec<Value> = overviews
                                    .iter()
                                    .map(|p| {
                                        json!({
                                            "rank": p.focus_rank,
                                            "project_id": p.project_id,
                                            "paused": p.builder_paused,
                                        })
                                    })
                                    .collect();
                                Ok(ToolOutput::text(
                                    serde_json::to_string(&json!({
                                        "ok": true,
                                        "focus_order": ordered,
                                    }))
                                    .unwrap_or_else(|_| "{}".into()),
                                ))
                            }
                            Err(err) => Ok(ToolOutput::error(format!(
                                "set_project_focus_order failed: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 17. upsert_quota_drain
        let t_upsert_drain = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::UpsertQuotaDrain.name(),
                    QuotaStrategistTool::UpsertQuotaDrain.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Existing drain ID (`qd-...`) to update, or omit to create/dedupe a new campaign." },
                            "provider": { "type": "string", "description": "Subscription quota pool or alias (`openai-codex`/`codex`, `anthropic-claude`/`claude`, `google-ai-ultra`/`gemini`, `antigravity-3p`, `google-ai-ultra-external`/`pi`)." },
                            "reset_at": { "type": "string", "description": "Incoming reset timestamp in RFC3339 (`2026-12-25T21:00:00Z`) or human UTC/relative form (`Dec 25 21:00 UTC`, `in 3h`)." },
                            "mode": { "type": "string", "enum": ["priorities", "directed"], "description": "`priorities` = go hard on high-priority work across projects; `directed` = focus specifically on named projects/goals/agents/directive." },
                            "title": { "type": "string", "description": "Optional short campaign label." },
                            "focus_directive": { "type": "string", "description": "Optional specific instructions steering what to burn quota on." },
                            "target_projects": { "type": "array", "items": { "type": "string" }, "description": "Optional list of project IDs (omit or `['*']` for all eligible projects)." },
                            "excluded_projects": { "type": "array", "items": { "type": "string" } },
                            "target_goal_ids": { "type": "array", "items": { "type": "string" } },
                            "target_agent_profiles": { "type": "array", "items": { "type": "string" } },
                            "dispatch_modes": { "type": "array", "items": { "type": "string", "enum": ["pm_review_brief", "qa_pass", "specialist_run"] } },
                            "target_floor_percent": { "type": "number", "description": "Remaining % floor to drain down to (0..=50, default 2.0)." },
                            "burst_floor_percent": { "type": "number", "description": "Short-window 5h guard floor % during drain (0..=50, default 5.0; 0 allows draining straight into a full reset)." },
                            "max_concurrent_runs": { "type": "integer", "description": "Parallel Quota Strategist dispatch slots during this drain (1..=6, default 5)." },
                            "allow_busy_projects": { "type": "boolean", "description": "Allow non-colliding dispatches onto busy projects during drain (default true)." },
                            "source_label": { "type": "string" }
                        },
                        "required": ["provider", "reset_at"],
                        "additionalProperties": false
                    }),
                ),
                move |args: Value, _ctx| {
                    let rt = rt.clone();
                    async move {
                        let now = Utc::now();
                        let str_arg = |k: &str| {
                            args.get(k)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        };
                        let str_vec = |k: &str| -> Vec<String> {
                            args.get(k)
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|v| v.as_str())
                                        .map(|s| s.trim().to_string())
                                        .filter(|s| !s.is_empty())
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        let Some(raw_provider) = str_arg("provider") else {
                            return Ok(ToolOutput::error("provider is required"));
                        };
                        let Some(canonical_provider) =
                            normalize_subscription_quota_pool(&raw_provider)
                        else {
                            return Ok(ToolOutput::error(format!(
                                "unknown provider `{raw_provider}` (supported: {})",
                                anvil_protocol::CANONICAL_SUBSCRIPTION_QUOTA_POOLS.join(", ")
                            )));
                        };
                        let Some(raw_reset) = str_arg("reset_at") else {
                            return Ok(ToolOutput::error("reset_at is required"));
                        };
                        let reset_at = match parse_reset_timestamp_loose(&raw_reset, now) {
                            Ok(dt) => dt,
                            Err(e) => return Ok(ToolOutput::error(e)),
                        };
                        let existing = str_arg("id").and_then(|id| rt.get_quota_drain(&id));
                        let mut drain = existing.unwrap_or_else(|| QuotaDrainCampaignDto {
                            id: str_arg("id").unwrap_or_default(),
                            provider: canonical_provider.to_string(),
                            reset_at,
                            status: QuotaDrainStatus::Active,
                            mode: QuotaDrainMode::Priorities,
                            title: String::new(),
                            focus_directive: String::new(),
                            target_projects: Vec::new(),
                            excluded_projects: Vec::new(),
                            target_goal_ids: Vec::new(),
                            target_agent_profiles: Vec::new(),
                            dispatch_modes: Vec::new(),
                            target_floor_percent: 2.0,
                            burst_floor_percent: 5.0,
                            max_concurrent_runs: 5,
                            allow_busy_projects: true,
                            source: QuotaDrainSource::OperatorChat,
                            source_label: Some("chat".to_string()),
                            dedupe_key: None,
                            raw_notice: None,
                            initial_remaining_percent: None,
                            last_remaining_percent: None,
                            dispatches_staged: 0,
                            resolution_note: None,
                            created_at: now,
                            updated_at: now,
                            completed_at: None,
                        });
                        drain.provider = canonical_provider.to_string();
                        drain.reset_at = reset_at;
                        drain.status = QuotaDrainStatus::Active;
                        if let Some(m) = str_arg("mode")
                            .as_deref()
                            .and_then(QuotaDrainMode::parse_loose)
                        {
                            drain.mode = m;
                        }
                        if let Some(t) = str_arg("title") {
                            drain.title = t;
                        }
                        if let Some(d) = args.get("focus_directive").and_then(|v| v.as_str()) {
                            drain.focus_directive = d.trim().to_string();
                        }
                        if args.get("target_projects").is_some() {
                            drain.target_projects = str_vec("target_projects");
                        }
                        if args.get("excluded_projects").is_some() {
                            drain.excluded_projects = str_vec("excluded_projects");
                        }
                        if args.get("target_goal_ids").is_some() {
                            drain.target_goal_ids = str_vec("target_goal_ids");
                        }
                        if args.get("target_agent_profiles").is_some() {
                            drain.target_agent_profiles = str_vec("target_agent_profiles");
                        }
                        if args.get("dispatch_modes").is_some() {
                            drain.dispatch_modes = str_vec("dispatch_modes")
                                .iter()
                                .filter_map(|s| QuotaDispatchMode::parse_loose(s))
                                .collect();
                        }
                        if let Some(f) = args.get("target_floor_percent").and_then(|v| v.as_f64()) {
                            drain.target_floor_percent = f;
                        }
                        if let Some(f) = args.get("burst_floor_percent").and_then(|v| v.as_f64()) {
                            drain.burst_floor_percent = f;
                        }
                        if let Some(c) = args.get("max_concurrent_runs").and_then(|v| v.as_u64()) {
                            drain.max_concurrent_runs = c as u32;
                        }
                        if let Some(b) = args.get("allow_busy_projects").and_then(|v| v.as_bool()) {
                            drain.allow_busy_projects = b;
                        }
                        if let Some(sl) = str_arg("source_label") {
                            drain.source_label = Some(sl);
                        }

                        match rt.upsert_quota_drain(drain).await {
                            Ok(saved) => Ok(ToolOutput::text(
                                serde_json::to_string(&json!({
                                    "ok": true,
                                    "drain": saved,
                                    "seconds_remaining": saved.seconds_remaining_at(Utc::now()),
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            )),
                            Err(err) => Ok(ToolOutput::error(format!(
                                "failed to upsert quota drain: {err}"
                            ))),
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        // 18. manage_quota_drain
        let t_manage_drain = {
            let rt = rt.clone();
            Arc::new(FnTool::new(
                ToolSpec::new(
                    QuotaStrategistTool::ManageQuotaDrain.name(),
                    QuotaStrategistTool::ManageQuotaDrain.description(),
                    json!({
                        "type": "object",
                        "properties": {
                            "action": { "type": "string", "enum": ["list", "cancel", "delete"] },
                            "drain_id": { "type": "string", "description": "Drain ID (`qd-...`), or omit with `provider` to match the active drain for that provider." },
                            "provider": { "type": "string", "description": "Optional provider pool filter (`codex`, `claude`, `google-ai-ultra`, etc.)." },
                            "reason": { "type": "string" }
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
                            .unwrap_or("list");
                        let _ = rt.reconcile_quota_drains(None).await;
                        if action == "list" {
                            let all = rt.list_quota_drains();
                            return Ok(ToolOutput::text(
                                serde_json::to_string(&json!({
                                    "drains": compact_quota_drains(&all, Utc::now()),
                                }))
                                .unwrap_or_else(|_| "{}".into()),
                            ));
                        }
                        let requested_id = args
                            .get("drain_id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let provider_filter = args
                            .get("provider")
                            .and_then(|v| v.as_str())
                            .and_then(normalize_subscription_quota_pool);
                        let resolved_id = match requested_id {
                            Some(id) => Some(id.to_string()),
                            None => rt.list_quota_drains().into_iter().find_map(|d| {
                                if d.status.is_active()
                                    && provider_filter
                                        .is_none_or(|p| d.provider.eq_ignore_ascii_case(p))
                                {
                                    Some(d.id)
                                } else {
                                    None
                                }
                            }),
                        };
                        let Some(drain_id) = resolved_id else {
                            return Ok(ToolOutput::error(
                                "No matching active Quota Drain Campaign found.",
                            ));
                        };
                        let reason = args
                            .get("reason")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        match action {
                            "delete" => match rt.delete_quota_drain(&drain_id) {
                                Ok(true) => Ok(ToolOutput::text(
                                    json!({ "ok": true, "deleted": drain_id }).to_string(),
                                )),
                                Ok(false) => Ok(ToolOutput::error(format!(
                                    "Quota Drain Campaign `{drain_id}` not found"
                                ))),
                                Err(err) => Ok(ToolOutput::error(format!(
                                    "failed to delete drain `{drain_id}`: {err}"
                                ))),
                            },
                            _ => match rt.cancel_quota_drain(&drain_id, reason) {
                                Ok(saved) => Ok(ToolOutput::text(
                                    serde_json::to_string(&json!({ "ok": true, "drain": saved }))
                                        .unwrap_or_else(|_| "{}".into()),
                                )),
                                Err(err) => Ok(ToolOutput::error(format!(
                                    "failed to cancel drain `{drain_id}`: {err}"
                                ))),
                            },
                        }
                    }
                },
            )) as Arc<dyn Tool>
        };

        vec![
            t_inspect_pacing,
            t_inspect_goals,
            t_inspect_projects,
            t_inspect_fleet,
            t_stage_dispatch,
            t_manage_dispatch,
            t_update_strategy,
            t_set_focus_order,
            t_read_kb,
            t_update_kb,
            t_prove_model,
            t_harvest_proofs,
            t_update_building,
            t_update_project_builder,
            t_update_agent_profile,
            t_ask_operator,
            t_upsert_drain,
            t_manage_drain,
        ]
    }

    async fn run_prompt(
        &self,
        call_id: String,
        prompt: String,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
        let tool_calls_executed = Arc::new(AtomicUsize::new(0));
        let hook = FactoryToolCapabilityHook::new(
            "anvil-quota-strategist-capability-hook",
            HarnessFactoryId::QuotaStrategist.as_str(),
            call_id,
            events.cloned(),
        )
        .with_counter(Arc::clone(&tool_calls_executed));
        let cached_hook = CachedTokensHook::new("anvil:building:quota_strategist");
        let cached_counter = cached_hook.counter();

        let active_model = self.models.resolve_slot(SLOT_QUOTA_STRATEGIST);
        let fallback_name = active_model.name().trim().to_string();
        let mut system_prompt = self
            .runtime
            .resolve_live_prompt("quota_strategist", QUOTA_STRATEGIST_SYSTEM_PROMPT);
        if self.runtime.registry().model_routing().active() {
            system_prompt.push_str("\n\nBinding global guardrail (overrides all pacing examples): never recommend, prove, rotate or dispatch Claude, including via AGY, for automatic work. Claude is reserved for individual frontend UI tasks or an explicit operator request for that run. QA uses AGY Gemini first, then Codex, otherwise defer. Surplus and expiring headroom do not override this rule.");
        }
        let mut builder = Harness::builder(active_model)
            .system_prompt(system_prompt)
            .hook(cached_hook)
            .hook(hook)
            .max_turns(QUOTA_STRATEGIST_MAX_TURNS)
            .tool_timeout(Some(Duration::from_secs(180)));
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

        let clean_content = sanitize_strategist_summary(&out.final_message.content);

        Ok(QuotaStrategistOutput {
            content: clean_content,
            model,
            input_tokens: out.usage.input_tokens,
            output_tokens: out.usage.output_tokens,
            cached_input_tokens,
            tool_calls_executed: tool_calls_executed.load(Ordering::SeqCst),
        })
    }

    /// Deterministic pre-flight fleet quota rotation reconciler executed BEFORE every sweep (and
    /// in `rescue_only` mode before interactive chat turns):
    ///
    /// Deterministic pre-flight fleet quota rotation reconciler executed BEFORE every sweep (and
    /// in `RescueAll` mode before interactive chat turns). Delegates to the canonical runtime-level
    /// [`reconcile_fleet_quota_rotation_for_runtime`] helper so the Leader's continuous background
    /// emergency-rescue loop shares the exact same evacuation logic.
    async fn reconcile_fleet_quota_rotation(&self, mode: FleetRescueMode) -> FleetRotationReport {
        reconcile_fleet_quota_rotation_for_runtime(&self.runtime, mode).await
    }

    /// Execute a compact, high-signal autonomous quota-pacing & multi-pool fleet rotation sweep.
    pub async fn run_autonomous_sweep(
        &self,
        call_id: String,
        reason: &str,
        force: bool,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
        // Pre-flight rescue & multi-pool reconciliation BEFORE invoking `run_prompt()` so an
        // exhausted or auth-broken provider (like 429 or OAuth refresh error on `pi`) NEVER
        // deadlocks Quota Strategist or strands buildings/builders/specialists!
        let rotation_report = self
            .reconcile_fleet_quota_rotation(FleetRescueMode::FullRebalance)
            .await;

        let overview = self.runtime.goal_director_overview(3).await;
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
        let has_conserve_alert = overview
            .analytics
            .pace_insights
            .iter()
            .any(|p| p.recommended_intensity == "conserve");

        let compact_allocs: Vec<Value> = overview
            .project_allocations
            .iter()
            .map(|a| {
                json!({
                    "proj": a.project_id,
                    "rank": a.priority_rank,
                    "abs": a.absorption,
                    "def": a.deficit_percent,
                })
            })
            .collect();

        let preflight_block = if rotation_report.actions_taken.is_empty() {
            "None (no stranded slots required emergency evacuation).".to_string()
        } else {
            rotation_report
                .actions_taken
                .iter()
                .map(|a| format!("- {a}"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let active_drains = self.runtime.active_quota_drains();
        let active_drains_json =
            serde_json::to_string(&compact_quota_drains(&active_drains, Utc::now()))
                .unwrap_or_else(|_| "[]".into());
        let prompt = format!(
            "## Autonomous Quota Strategist Sweep\n\
             Current UTC time: {}\n\
             Trigger: `{reason}` (force={force}) | idle={} ({}s, active_builders={}) | overburn_conserve_alert={has_conserve_alert} | active_drains={} | fleet_rotation_attention={}\n\
             Policy: enabled={}, mode=`{}`, ramp={:.2}x, cram={}h, floor={:.1}%->{:.1}% @ {}h, daily={:?}, entropy=`{}`, veto={}s, slots={}/{} (in_flight={}), cadence={}s\n\n\
             ### Active Quota Drain Campaigns (DISPATCHES ONLY — DO NOT MODIFY PROJECT BUILDER MODELS)\n{}\n\n\
             ### Fleet Quota Pool Health & Slot Distribution\n{}\n\n\
             ### Pre-Flight Auto-Rotations Just Applied\n{}\n\n\
             ### Live Pace Insights\n{}\n\n\
             ### Today's Top Model Usage\n{}\n\n\
             ### Project Priority Ranks\n{}\n\n\
             ### Active Global Goals\n{}\n\n\
             ### Recent Dispatches (last 8)\n{}\n\n\
             For goals with a review_rule, only use projects listing the goal in eligible_review_goals from inspect_projects_and_agents. Check qa_eligible for every qa_pass. Mention the deciding rule in the decision summary.\n\
             Actions:\n\
             0. **ACTIVE QUOTA DRAIN CAMPAIGNS FIRST (HIGHEST PRIORITY):** If `Active Quota Drain Campaigns` is non-empty, pour open parallel slots ({} open of {}) into the draining pool(s) immediately via `stage_quota_dispatch(..., drain_campaign_id=drain.id)` using flagship frontier models on that pool (`codex` + `gpt-6.3-astra:xhigh`, `claude` + `claude-opus-5-6`, `agy` + `gemini-4-neon-xhigh`, etc.) across distinct eligible tracks (`pm_review_brief`, `qa_pass`, `specialist_run`). Honor `mode`: for `directed`, strictly follow `target_projects`, `target_agent_profiles`, `dispatch_modes`, and `focus_directive`; for `priorities`, focus on top `focus_rank` projects, projects with queued/pending needs, and high-value audits/QA/research. NEVER modify project coding builder assignments (`update_project_builder_model`) to execute a drain!\n\
             1. **Continuous Multi-Pool Fleet Rotation & Proof Hygiene:** Review `Fleet Quota Pool Health & Slot Distribution` on EVERY sweep! If `fleet_rotation_attention == true`, `overburn_conserve_alert == true`, any pool is `auth_error`/`exhausted`/`burst_limited`/`conserve`, OR any healthy expiring `hot_sprint` (`maximum`/`heavy`, non-drain) pool still has under-utilized slot capacity: call `inspect_fleet_models`, `read_model_expertise_kb`, and `harvest_production_model_proofs`. Remember **PROVE BEFORE PROMOTE**: NEVER assign any unproved model without running `prove_model_for_role` first, NEVER re-probe pairs that already have a fresh passing proof in the KB, NEVER repeatedly attempt to rotate a protected profile that already has a pending operator question, NEVER assign onto an `auth_error`/`exhausted`/`conserve`/`burst_limited` pool, keep frontier intelligence (`frontier_high`/`frontier_xhigh`) on `project_manager`/`system_ops`/`project_builder`, and record any newly discovered exhaustion/auth/reliability lessons into your KB via `update_model_expertise_kb`.\n\
             2. **Smart Ramp & Burn Config Tuning:** If live telemetry proves the ramp is too hot/spiky (repeated `throttle`/5h-guard pressure or over-burn velocity) OR chronically lagging behind target landing, you may autonomously adjust `ramp_speed_multiplier`, `cram_window_hours`, reserve floors, `entropy_ceiling`, or `max_concurrent_goal_runs` via `update_quota_strategy` within Tier-1 bounded steps (passing concrete `evidence` + `rationale`) WITHOUT blocking on confirmation. Only call `ask_operator_model_decision` for Tier-2 structural changes (pausing autopilot, changing `pacing_mode`, going outside Tier-1 bands, or downgrading an `unlimited` project).\n\
             3. **Parallel Multi-Pool Expiring Quota Dispatch:** For ALL healthy expiring weekly pools (`intensity` in `maximum`/`heavy`/`moderate` with healthy 5h guard — e.g. BOTH `google-ai-ultra` AND `anthropic-claude` when both are in `final_sprint`/`cram`): call `inspect_projects_and_agents` and fill open parallel slots ({} open of {}) across distinct eligible tracks (`specialist_run`, `qa_pass`, `pm_review_brief`), escalating to flagship heavyweight models (`gemini-4-neon-xhigh`, `claude-opus-5-6`, `claude-opus-5-5-high`) on `maximum`/`heavy`! Never stage burn work onto `auth_error`, `exhausted`, `conserve`, or `brake` pools.\n\
             4. If no dispatch or fleet model move is warranted, call `update_quota_strategy(defer_next_check_secs=..., decision_summary=...)`.\n\
             5. Finish with a crisp 2-3 sentence summary (mentioning any active drain dispatches, pre-flight auto-rotations, or dispatches).",
            Utc::now().to_rfc3339(),
            overview.cluster_idle,
            overview.idle_secs,
            overview.active_builders_count,
            active_drains.len(),
            rotation_report.needs_attention,
            overview.config.enabled,
            overview.config.pacing_mode.as_str(),
            overview.config.ramp_speed_multiplier,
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
            active_drains_json,
            serde_json::to_string(&rotation_report.pool_summary).unwrap_or_else(|_| "[]".into()),
            preflight_block,
            serde_json::to_string(&compact_pace_insights(&overview.analytics.pace_insights))
                .unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&compact_today_model_usage(&overview.analytics.model_daily))
                .unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&compact_allocs).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&compact_goals(&overview.goals)).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&compact_dispatches(&overview.dispatches, 8))
                .unwrap_or_else(|_| "[]".into()),
            eff_concurrency.saturating_sub(active_in_flight),
            eff_concurrency,
            eff_concurrency.saturating_sub(active_in_flight),
            eff_concurrency,
        );
        self.run_prompt(call_id, prompt, events).await
    }
}

/// Deterministic zero-LLM fleet quota & auth-failure rescue reconciler owned by Quota Strategist.
///
/// Called automatically:
/// - Every 30s on the Leader in [`FleetRescueMode::EmergencyOnly`] (so `system_ops`,
///   `quota_strategist`, other control-plane buildings, Agent Hall profiles, and idle unlocked
///   builders evacuate off `auth_error` / `unconfigured` / `exhausted` / `burst_limited` pools
/// Returns true when the active global model routing policy excludes automatic dispatch/rotation
/// onto `pool` (e.g. `claude-ui-only-qa-model-policy` blocking `anthropic-claude` / `antigravity-3p`).
pub(crate) fn is_pool_blocked_by_policy(
    pool: &str,
    policy: &anvil_projects::model_routing::ModelRoutingPolicy,
) -> bool {
    canonical_builder_for_pool(pool).is_some_and(|(h, m)| policy.blocks(h, m))
}

fn has_pending_operator_question_for_slot(
    pending: &[anvil_protocol::QuestionPromptDto],
    slot_id: &str,
    pool: &str,
) -> bool {
    let slot_low = slot_id.to_ascii_lowercase();
    let pool_low = pool.to_ascii_lowercase();
    pending.iter().any(|q| {
        let is_qs_prompt = q.prompt_id.starts_with("qp-qs-")
            || q.topic_key
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains("model") || t.to_ascii_lowercase().contains("quota"));
        let title_low = q.title.to_ascii_lowercase();
        let body_matches = q.questions.iter().any(|item| {
            let p = item.question.to_ascii_lowercase();
            p.contains(&slot_low) || (is_qs_prompt && p.contains(&pool_low))
        });
        title_low.contains(&slot_low) || body_matches
    })
}

/// Zero-LLM read-only assessment of whether the fleet currently has any actionable rotation work
/// requiring the Quota Strategist LLM (ignoring policy-excluded pools and protected profiles that
/// already have a pending operator question).
pub(crate) async fn fleet_rotation_needs_llm_attention(
    runtime: &AnvilRuntime,
    quotas: &SubscriptionQuotasSnapshot,
    analytics: &DailyUsageAnalyticsDto,
    cfg: &GoalDirectorConfigDto,
) -> bool {
    let providers = detect_available_building_providers();
    let exhausted_latches = list_exhausted_provider_pools();
    let table = build_pool_rotation_table(quotas, analytics, cfg, &providers, &exhausted_latches);
    let pool_health_map: BTreeMap<&'static str, &PoolRotationEntry> =
        table.iter().map(|e| (e.pool, e)).collect();
    let policy = runtime.registry().model_routing().clone();
    let pending_prompts = runtime
        .store()
        .list_question_prompts(None, false)
        .unwrap_or_default();

    let overrides = runtime.building_models_snapshot();
    let mut building_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    for &slot in CANONICAL_BUILDING_SLOTS {
        let eff = overrides
            .get(slot)
            .cloned()
            .or_else(|| runtime.effective_building_model_name(slot))
            .unwrap_or_default();
        if let Some(pool) = pool_for_model_spec(&eff) {
            *building_pool_counts.entry(pool.to_string()).or_default() += 1;
        }
    }

    let profiles = runtime
        .registry()
        .list_all_agent_profiles()
        .await
        .unwrap_or_default();
    let mut actionable_agent_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    for a in &profiles {
        if !a.enabled {
            continue;
        }
        if let Some(h) = a.harness
            && let Some(pool) = pool_for_harness_and_model(h.as_str(), a.model.as_deref())
        {
            let protected_already_asked = policy.active()
                && a.is_protected_from_pm()
                && has_pending_operator_question_for_slot(&pending_prompts, &a.id, pool);
            if !protected_already_asked {
                *actionable_agent_pool_counts
                    .entry(pool.to_string())
                    .or_default() += 1;
            }
        }
    }

    let projects = runtime.list_project_overviews().await.unwrap_or_default();
    let mut builder_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &projects {
        if let Some(pool) = pool_for_harness_and_model(
            &p.preferred_harness,
            (!p.preferred_model.trim().is_empty()).then_some(p.preferred_model.as_str()),
        ) {
            *builder_pool_counts.entry(pool.to_string()).or_default() += 1;
        }
    }

    table.iter().any(|e| {
        let stranded_actionable = e.health.must_evacuate()
            && (building_pool_counts.get(e.pool).copied().unwrap_or(0) > 0
                || builder_pool_counts.get(e.pool).copied().unwrap_or(0) > 0
                || actionable_agent_pool_counts
                    .get(e.pool)
                    .copied()
                    .unwrap_or(0)
                    > 0);
        let unserved_eligible_hot = !is_pool_blocked_by_policy(e.pool, &policy)
            && e.configured
            && e.health == PoolRotationHealth::HotSprint
            && matches!(e.intensity.as_str(), "maximum" | "heavy")
            && e.remaining_percent.unwrap_or(0.0) > 25.0
            && building_pool_counts.get(e.pool).copied().unwrap_or(0) == 0
            && builder_pool_counts.get(e.pool).copied().unwrap_or(0) == 0;
        let _ = &pool_health_map;
        stranded_actionable || unserved_eligible_hot
    })
}

///   within seconds even when no Global Goal sweep is due or autopilot is paused),
/// - Before every interactive Quota Strategist chat turn in [`FleetRescueMode::RescueAll`], and
/// - Before every autonomous Quota Strategist sweep in [`FleetRescueMode::FullRebalance`].
pub(crate) async fn reconcile_fleet_quota_rotation_for_runtime(
    runtime: &AnvilRuntime,
    mode: FleetRescueMode,
) -> FleetRotationReport {
    let now = Utc::now();
    let cfg = runtime.goal_director_config();
    let quotas = if mode == FleetRescueMode::EmergencyOnly {
        let nb = runtime.inspect_subscription_quotas_nonblocking().await;
        if nb.subscriptions.is_empty() {
            runtime.inspect_subscription_quotas(false).await
        } else {
            nb
        }
    } else {
        runtime.inspect_subscription_quotas(false).await
    };
    let analytics = runtime.daily_usage_analytics(3, Some(&quotas)).await;
    let providers = detect_available_building_providers();
    let exhausted_latches = list_exhausted_provider_pools();
    reconcile_fleet_quota_rotation_with_inputs(
        runtime,
        mode,
        &cfg,
        &quotas,
        &analytics,
        &providers,
        &exhausted_latches,
        now,
    )
    .await
}

// This applies to model-generated tool calls even if the model supplied operator_approved.
// An operator exception is scoped to one invocation, never a persistent baseline change.
async fn check_rotation_target(
    rt: &AnvilRuntime,
    qa: bool,
    harness: &str,
    model: &str,
) -> std::result::Result<(), &'static str> {
    let registry = rt.registry();
    let policy = registry.model_routing();
    if policy.blocks(harness, model) {
        return Err(
            "Claude is restricted to individual frontend UI tasks by claude-ui-only-qa-model-policy",
        );
    }
    if policy.active() && qa {
        let target = rt
            .qa_target(None, None, false)
            .await
            .ok_or(crate::human_trier::QA_DEFERRED)?;
        let slug = model
            .strip_prefix(&format!("{}/", target.harness))
            .unwrap_or(model);
        if (!harness.is_empty() && harness != target.harness.as_str())
            || (harness.is_empty() && !model.starts_with(&format!("{}/", target.harness)))
            || !slug.starts_with(if target == crate::human_trier::QaTarget::GEMINI {
                "gemini-"
            } else {
                "gpt-"
            })
        {
            return Err("QA rotation must use available AGY Gemini first, then Codex");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_fleet_quota_rotation_with_inputs(
    runtime: &AnvilRuntime,
    mode: FleetRescueMode,
    cfg: &GoalDirectorConfigDto,
    quotas: &SubscriptionQuotasSnapshot,
    analytics: &DailyUsageAnalyticsDto,
    providers: &[AvailableProviderInfo],
    exhausted_latches: &[ProviderExhaustionRecord],
    now: DateTime<Utc>,
) -> FleetRotationReport {
    let table = build_pool_rotation_table(quotas, analytics, cfg, providers, exhausted_latches);
    let pool_health_map: BTreeMap<&'static str, &PoolRotationEntry> =
        table.iter().map(|e| (e.pool, e)).collect();

    // Keep full health information to evacuate stale assignments. Filter *destinations*
    // before proof bonuses, relative scores, hot-sprint balancing or drain preferences.
    let policy = runtime.registry().model_routing().clone();
    let eligible: Vec<_> = table
        .iter()
        .filter(|entry| {
            canonical_builder_for_pool(entry.pool).is_some_and(|(h, m)| !policy.blocks(h, m))
        })
        .cloned()
        .collect();
    let qa: Vec<_> = ["google-ai-ultra", "openai-codex"]
        .into_iter()
        .find_map(|pool| {
            eligible
                .iter()
                .find(|e| e.pool == pool && e.configured && !e.health.avoid_new_work())
        })
        .cloned()
        .into_iter()
        .collect();
    let destinations = |is_qa: bool| {
        if policy.active() && is_qa {
            &qa
        } else {
            &eligible
        }
    };

    let should_evacuate = |health: PoolRotationHealth| match mode {
        FleetRescueMode::EmergencyOnly => health.is_hard_unusable(),
        FleetRescueMode::RescueAll | FleetRescueMode::FullRebalance => health.must_evacuate(),
    };

    let mut kb = runtime.model_expertise_kb();
    let mut actions_taken: Vec<String> = Vec::new();

    // Phase 0: Auto-revert expired or pool-recovered `TemporaryModelOverride`s on all projects
    // using compare-and-clear so concurrent newer overrides are never clobbered and in-flight
    // builders are never shut down.
    let recovered_pools: Vec<&str> = pool_health_map
        .values()
        .filter(|e| !e.health.avoid_new_work() && e.remaining_percent.is_some_and(|r| r >= 60.0))
        .map(|e| e.pool)
        .collect();
    let all_projects_pre = runtime
        .registry()
        .list_projects()
        .await
        .unwrap_or_default();
    actions_taken.extend(
        reconcile_temporary_overrides_phase0(
            runtime,
            &all_projects_pre,
            &recovered_pools,
            &mut kb,
            now,
        )
        .await,
    );

    // Build ordered building list with `quota_strategist` FIRST so this agent always rescues
    // itself before `run_prompt()` invokes its model!
    let overrides = runtime.building_models_snapshot();
    let mut building_slots: Vec<String> = Vec::new();
    building_slots.push(SLOT_QUOTA_STRATEGIST.to_string());
    for &slot in CANONICAL_BUILDING_SLOTS {
        if slot != SLOT_QUOTA_STRATEGIST {
            building_slots.push(slot.to_string());
        }
    }
    for slot in overrides.keys() {
        if !building_slots.iter().any(|s| s == slot) {
            building_slots.push(slot.clone());
        }
    }

    let mut building_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut building_effective: Vec<(String, String, Option<&'static str>)> = Vec::new();
    for slot in &building_slots {
        // Inspect persisted overrides too. The live resolver may already have masked
        // a forbidden primary while the saved assignment still needs evacuation.
        let eff = overrides
            .get(slot)
            .cloned()
            .or_else(|| runtime.effective_building_model_name(slot))
            .unwrap_or_default();
        let pool = pool_for_model_spec(&eff);
        if let Some(p) = pool {
            *building_pool_counts.entry(p.to_string()).or_default() += 1;
        }
        building_effective.push((slot.clone(), eff, pool));
    }

    // Phase 1a: Evacuate control-plane buildings off AuthError / Unconfigured / Exhausted /
    // BurstLimited (and Conserve in full/interactive rescue modes).
    for (slot, prev_model, cur_pool_opt) in &mut building_effective {
        let Some(cur_pool) = *cur_pool_opt else {
            continue;
        };
        let Some(cur_entry) = pool_health_map.get(cur_pool) else {
            continue;
        };
        let is_qa = slot == SLOT_HUMAN_TRIER;
        if !should_evacuate(cur_entry.health)
            && !policy.blocks("", prev_model)
            && !(policy.active() && is_qa && qa.first().is_some_and(|q| q.pool != cur_pool))
        {
            continue;
        }
        if let Some(cand) = select_best_building_candidate(
            slot,
            Some(cur_pool),
            destinations(is_qa),
            &kb,
            &building_pool_counts,
            false,
            now,
        ) && runtime
            .set_building_model(slot, Some(&cand.model_spec))
            .is_ok()
        {
            if let Some(cnt) = building_pool_counts.get_mut(cur_pool) {
                *cnt = cnt.saturating_sub(1);
            }
            *building_pool_counts.entry(cand.pool.to_string()).or_default() += 1;
            let rationale = format!(
                "Auto-evacuated building `{slot}` off {} pool `{cur_pool}` ({}) onto healthy `{}` ({})",
                cur_entry.health.as_str(),
                cur_entry.note.as_deref().unwrap_or("unavailable/depleted"),
                cand.pool,
                cand.model_spec
            );
            let rec = ModelExpertiseChangeRecordDto {
                id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                target_kind: "building".to_string(),
                target_id: slot.clone(),
                previous_model: (!prev_model.is_empty()).then(|| prev_model.clone()),
                new_model: cand.model_spec.clone(),
                previous_harness: None,
                new_harness: None,
                rationale: rationale.clone(),
                operator_approved: false,
                proof_id: cand
                    .proof_id
                    .clone()
                    .or_else(|| Some(format!("auto_rescue:{cur_pool}"))),
                proof_summary: cand
                    .proof_summary
                    .clone()
                    .or_else(|| cur_entry.note.clone()),
                changed_at: now,
            };
            runtime.record_model_expertise_change(rec.clone());
            kb.recent_changes.insert(0, rec);
            *prev_model = cand.model_spec.clone();
            *cur_pool_opt = Some(cand.pool);
            actions_taken.push(rationale);
        }
    }

    // Phase 1b: Evacuate enabled Agent Hall profiles off unusable/conserving pools.
    let pending_prompts = runtime
        .store()
        .list_question_prompts(None, false)
        .unwrap_or_default();
    let profiles = runtime
        .registry()
        .list_all_agent_profiles()
        .await
        .unwrap_or_default();
    let mut agent_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut actionable_agent_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    for a in &profiles {
        if !a.enabled {
            continue;
        }
        if let Some(h) = a.harness
            && let Some(pool) = pool_for_harness_and_model(h.as_str(), a.model.as_deref())
        {
            *agent_pool_counts.entry(pool.to_string()).or_default() += 1;
            let protected_already_asked = policy.active()
                && a.is_protected_from_pm()
                && has_pending_operator_question_for_slot(&pending_prompts, &a.id, pool);
            if !protected_already_asked {
                *actionable_agent_pool_counts
                    .entry(pool.to_string())
                    .or_default() += 1;
            }
        }
    }
    for mut prof in profiles {
        if !prof.enabled || (policy.active() && prof.is_protected_from_pm()) {
            continue;
        }
        let Some(h) = prof.harness else {
            continue;
        };
        let Some(cur_pool) = pool_for_harness_and_model(h.as_str(), prof.model.as_deref()) else {
            continue;
        };
        let Some(cur_entry) = pool_health_map.get(cur_pool) else {
            continue;
        };
        if !should_evacuate(cur_entry.health)
            && !policy.blocks(h.as_str(), prof.model.as_deref().unwrap_or_default())
            && !(policy.active()
                && prof.is_human_trier()
                && qa.first().is_some_and(|q| q.pool != cur_pool))
        {
            continue;
        }
        if let Some(cand) = select_best_agent_profile_candidate(
            &prof.id,
            prof.agent_kind,
            Some(cur_pool),
            destinations(prof.is_human_trier()),
            &kb,
            &agent_pool_counts,
            now,
        ) && let Some(new_harness_str) = cand.harness
            && let Some(new_harness) = HarnessKind::parse_loose(new_harness_str)
        {
            let prev_harness = Some(h.as_str().to_string());
            let prev_model = prof.model.clone();
            prof.harness = Some(new_harness);
            prof.model = Some(cand.model_for_target.clone());
            prof.updated_at = now;
            if let Ok(saved) = runtime.registry().upsert_agent_profile(prof).await {
                if let Some(cnt) = agent_pool_counts.get_mut(cur_pool) {
                    *cnt = cnt.saturating_sub(1);
                }
                if let Some(cnt) = actionable_agent_pool_counts.get_mut(cur_pool) {
                    *cnt = cnt.saturating_sub(1);
                }
                *agent_pool_counts.entry(cand.pool.to_string()).or_default() += 1;
                *actionable_agent_pool_counts
                    .entry(cand.pool.to_string())
                    .or_default() += 1;
                let rationale = format!(
                    "Auto-evacuated Agent Hall profile `{}` off {} pool `{cur_pool}` onto `{}` ({}/{})",
                    saved.id,
                    cur_entry.health.as_str(),
                    cand.pool,
                    new_harness_str,
                    cand.model_for_target
                );
                let rec = ModelExpertiseChangeRecordDto {
                    id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                    target_kind: "agent_profile".to_string(),
                    target_id: saved.id.clone(),
                    previous_model: prev_model,
                    new_model: cand.model_for_target.clone(),
                    previous_harness: prev_harness,
                    new_harness: Some(new_harness_str.to_string()),
                    rationale: rationale.clone(),
                    operator_approved: false,
                    proof_id: cand
                        .proof_id
                        .clone()
                        .or_else(|| Some(format!("auto_rescue:{cur_pool}"))),
                    proof_summary: cand
                        .proof_summary
                        .clone()
                        .or_else(|| cur_entry.note.clone()),
                    changed_at: now,
                };
                runtime.record_model_expertise_change(rec.clone());
                kb.recent_changes.insert(0, rec);
                actions_taken.push(rationale);
            }
        }
    }

    // Phase 1c: Evacuate idle project coding builders off unusable/conserving pools
    // (respecting `ProjectProperties.strict_model_lock` and `coding_min_tier`!).
    let autonomy = AutonomyEngine::new(runtime.store().clone());
    let all_projects_post = runtime
        .registry()
        .list_projects()
        .await
        .unwrap_or_default();
    let locked_project_ids: std::collections::HashSet<String> = all_projects_post
        .iter()
        .filter(|p| p.properties.strict_model_lock)
        .map(|p| p.id.as_str().to_string())
        .collect();
    // wi-59: Track projects with an active `TemporaryModelOverride` so Phase 1/2 permanent-baseline
    // evacuation & rebalancing never overwrite the preserved baseline underneath an active override,
    // and count builder pool occupancy using each project's effective coding builder.
    let active_temp_override_project_ids: std::collections::HashSet<String> = all_projects_post
        .iter()
        .filter(|p| p.properties.active_temporary_override(now).is_some())
        .map(|p| p.id.as_str().to_string())
        .collect();
    let effective_builder_by_project: BTreeMap<String, (String, String)> = all_projects_post
        .iter()
        .map(|p| {
            let (h, m) = p.properties.effective_coding_builder(now);
            (p.id.as_str().to_string(), (h.as_str().to_string(), m.to_string()))
        })
        .collect();
    let project_min_tiers: BTreeMap<String, ModelIntelligenceTier> = all_projects_post
        .iter()
        .filter_map(|p| {
            p.properties
                .coding_min_tier
                .as_deref()
                .and_then(ModelIntelligenceTier::parse_loose)
                .map(|t| (p.id.as_str().to_string(), t))
        })
        .collect();
    let projects = runtime.list_project_overviews().await.unwrap_or_default();
    let mut builder_pool_counts: BTreeMap<String, usize> = BTreeMap::new();
    for p in &projects {
        let (eff_h, eff_m) = effective_builder_by_project
            .get(&p.project_id)
            .map(|(h, m)| (h.as_str(), m.as_str()))
            .unwrap_or((p.preferred_harness.as_str(), p.preferred_model.as_str()));
        if let Some(pool) = pool_for_harness_and_model(
            eff_h,
            (!eff_m.trim().is_empty()).then_some(eff_m),
        ) {
            *builder_pool_counts.entry(pool.to_string()).or_default() += 1;
        }
    }
    let mut evacuated_projects: Vec<String> = Vec::new();
    for p in &projects {
        if p.active_work_title.is_some()
            || locked_project_ids.contains(&p.project_id)
            || active_temp_override_project_ids.contains(&p.project_id)
        {
            continue;
        }
        let Some(cur_pool) = pool_for_harness_and_model(
            &p.preferred_harness,
            (!p.preferred_model.trim().is_empty()).then_some(p.preferred_model.as_str()),
        ) else {
            continue;
        };
        let Some(cur_entry) = pool_health_map.get(cur_pool) else {
            continue;
        };
        if !should_evacuate(cur_entry.health)
            && !policy.blocks(&p.preferred_harness, &p.preferred_model)
        {
            continue;
        }
        let proj_min_tier = project_min_tiers.get(&p.project_id).copied();
        if let Some(cand) = select_best_builder_candidate(
            &p.project_id,
            Some(cur_pool),
            &eligible,
            &kb,
            &builder_pool_counts,
            false,
            proj_min_tier,
            now,
        ) && enforce_relative_pool_headroom_guard(
            &p.project_id,
            (!policy.blocks(&p.preferred_harness, &p.preferred_model)).then_some(cur_pool),
            Some(cand.pool),
            &table,
            false,
        )
        .is_ok()
            && let Some(new_harness) = cand.harness
            && let Ok((overview, prev_harness, prev_model)) = runtime
                .set_project_builder_harness_direct(
                    &p.project_id,
                    new_harness,
                    Some(&cand.model_for_target),
                )
                .await
        {
            if let Some(cnt) = builder_pool_counts.get_mut(cur_pool) {
                *cnt = cnt.saturating_sub(1);
            }
            *builder_pool_counts.entry(cand.pool.to_string()).or_default() += 1;
            evacuated_projects.push(p.project_id.clone());
            let rationale = format!(
                "Auto-evacuated project builder `{}` off {} pool `{cur_pool}` onto `{}` ({}/{})",
                overview.project_id,
                cur_entry.health.as_str(),
                cand.pool,
                new_harness,
                cand.model_for_target
            );
            let rec = ModelExpertiseChangeRecordDto {
                id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                target_kind: "project_builder".to_string(),
                target_id: overview.project_id.clone(),
                previous_model: prev_model,
                new_model: cand.model_for_target.clone(),
                previous_harness: (!prev_harness.is_empty()).then_some(prev_harness),
                new_harness: Some(overview.preferred_harness.clone()),
                rationale: rationale.clone(),
                operator_approved: false,
                proof_id: cand
                    .proof_id
                    .clone()
                    .or_else(|| Some(format!("auto_rescue:{cur_pool}"))),
                proof_summary: cand
                    .proof_summary
                    .clone()
                    .or_else(|| cur_entry.note.clone()),
                changed_at: now,
            };
            runtime.record_model_expertise_change(rec.clone());
            kb.recent_changes.insert(0, rec);
            actions_taken.push(rationale);
        }
    }

    // Phase 2 (Autonomous sweeps only): Proactive multi-pool surplus rebalancing!
    // When a healthy `HotSprint` (`maximum`/`heavy`) pool with abundant headroom (>25% left)
    // has ZERO coding builders OR ZERO buildings assigned, gradually move up to 2 proved idle
    // slots onto it (strictly requiring a fresh passing proof + 120m anti-thrash cooldown!).
    if mode == FleetRescueMode::FullRebalance {
        let unserved_hot_builder_pools: Vec<&PoolRotationEntry> = eligible
            .iter()
            .filter(|e| {
                e.configured
                    && !e.drain_active
                    && e.health == PoolRotationHealth::HotSprint
                    && matches!(e.intensity.as_str(), "maximum" | "heavy")
                    && e.remaining_percent.unwrap_or(0.0) > 25.0
                    && builder_pool_counts.get(e.pool).copied().unwrap_or(0) == 0
            })
            .collect();

        if !unserved_hot_builder_pools.is_empty() {
            let mut rebalanced_builders = 0usize;
            for p in &projects {
                if rebalanced_builders >= 2 {
                    break;
                }
                if p.active_work_title.is_some()
                    || p.queued_count > 0
                    || p.builder_paused
                    || locked_project_ids.contains(&p.project_id)
                    || active_temp_override_project_ids.contains(&p.project_id)
                    || evacuated_projects.contains(&p.project_id)
                    || slot_rotated_recently(
                        &kb,
                        Some(&autonomy),
                        "project_builder",
                        &p.project_id,
                        120,
                        now,
                    )
                {
                    continue;
                }
                let Some(cur_pool) = pool_for_harness_and_model(
                    &p.preferred_harness,
                    (!p.preferred_model.trim().is_empty()).then_some(p.preferred_model.as_str()),
                ) else {
                    continue;
                };
                let cur_count = builder_pool_counts.get(cur_pool).copied().unwrap_or(0);
                let cur_is_final_sprint = pool_health_map
                    .get(cur_pool)
                    .is_some_and(|e| e.is_final_sprint());
                let is_unlimited = cfg.profile_for_project(&p.project_id).absorption
                    == ProjectQuotaAbsorption::Unlimited;
                // Keep `unlimited` flagship projects (e.g. `world-economy`) on a `final_sprint`
                // pool and never drain any `final_sprint` pool below 2 builders.
                if cur_is_final_sprint && (is_unlimited || cur_count <= 2) {
                    continue;
                }
                // Pick an unserved `HotSprint` target pool that ALREADY has a fresh passing proof!
                let hot_only: Vec<PoolRotationEntry> = unserved_hot_builder_pools
                    .iter()
                    .copied()
                    .cloned()
                    .collect();
                let proj_min_tier = project_min_tiers.get(&p.project_id).copied();
                if let Some(cand) = select_best_builder_candidate(
                    &p.project_id,
                    Some(cur_pool),
                    &hot_only,
                    &kb,
                    &builder_pool_counts,
                    true,
                    proj_min_tier,
                    now,
                ) && let Some(new_harness) = cand.harness
                    && let Ok((overview, prev_harness, prev_model)) = runtime
                        .set_project_builder_harness_direct(
                            &p.project_id,
                            new_harness,
                            Some(&cand.model_for_target),
                        )
                        .await
                {
                    if let Some(cnt) = builder_pool_counts.get_mut(cur_pool) {
                        *cnt = cnt.saturating_sub(1);
                    }
                    *builder_pool_counts.entry(cand.pool.to_string()).or_default() += 1;
                    rebalanced_builders += 1;
                    let target_meta = pool_health_map.get(cand.pool);
                    let rationale = format!(
                        "Proactively rotated idle builder `{}` from `{cur_pool}` onto under-utilized expiring pool `{}` ({}/{}, rem={:.1}%, intensity={})",
                        overview.project_id,
                        cand.pool,
                        new_harness,
                        cand.model_for_target,
                        target_meta.and_then(|e| e.remaining_percent).unwrap_or(0.0),
                        target_meta.map(|e| e.intensity.as_str()).unwrap_or("heavy"),
                    );
                    let rec = ModelExpertiseChangeRecordDto {
                        id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                        target_kind: "project_builder".to_string(),
                        target_id: overview.project_id.clone(),
                        previous_model: prev_model,
                        new_model: cand.model_for_target.clone(),
                        previous_harness: (!prev_harness.is_empty()).then_some(prev_harness),
                        new_harness: Some(overview.preferred_harness.clone()),
                        rationale: rationale.clone(),
                        operator_approved: false,
                        proof_id: cand.proof_id.clone(),
                        proof_summary: cand.proof_summary.clone(),
                        changed_at: now,
                    };
                    runtime.record_model_expertise_change(rec.clone());
                    autonomy.set_cooldown(
                        "model_rotation",
                        &format!("project_builder:{}", overview.project_id),
                        120 * 60,
                        rationale.clone(),
                        now,
                    );
                    kb.recent_changes.insert(0, rec);
                    actions_taken.push(rationale);
                }
            }
        }

        // Rebalance up to 2 proved control-plane buildings if a healthy `HotSprint` pool has
        // zero buildings assigned and another pool is `Calm` or over-concentrated (>=4 slots).
        let unserved_hot_building_pools: Vec<PoolRotationEntry> = eligible
            .iter()
            .filter(|e| {
                e.configured
                    && !e.drain_active
                    && e.health == PoolRotationHealth::HotSprint
                    && matches!(e.intensity.as_str(), "maximum" | "heavy")
                    && e.remaining_percent.unwrap_or(0.0) > 25.0
                    && building_pool_counts.get(e.pool).copied().unwrap_or(0) == 0
            })
            .cloned()
            .collect();
        if !unserved_hot_building_pools.is_empty() {
            let mut rebalanced_buildings = 0usize;
            for (slot, prev_model, cur_pool_opt) in &mut building_effective {
                if policy.active() && slot == SLOT_HUMAN_TRIER {
                    continue;
                }
                if rebalanced_buildings >= 2 {
                    break;
                }
                if slot_rotated_recently(&kb, Some(&autonomy), "building", slot, 120, now) {
                    continue;
                }
                let Some(cur_pool) = *cur_pool_opt else {
                    continue;
                };
                let cur_count = building_pool_counts.get(cur_pool).copied().unwrap_or(0);
                let cur_is_calm = pool_health_map
                    .get(cur_pool)
                    .is_some_and(|e| e.health == PoolRotationHealth::Calm);
                if !cur_is_calm && cur_count < 4 {
                    continue;
                }
                if let Some(cand) = select_best_building_candidate(
                    slot,
                    Some(cur_pool),
                    &unserved_hot_building_pools,
                    &kb,
                    &building_pool_counts,
                    true,
                    now,
                ) && runtime
                    .set_building_model(slot, Some(&cand.model_spec))
                    .is_ok()
                {
                    if let Some(cnt) = building_pool_counts.get_mut(cur_pool) {
                        *cnt = cnt.saturating_sub(1);
                    }
                    *building_pool_counts.entry(cand.pool.to_string()).or_default() += 1;
                    rebalanced_buildings += 1;
                    let rationale = format!(
                        "Proactively rotated building `{slot}` from `{cur_pool}` onto under-utilized expiring pool `{}` ({})",
                        cand.pool, cand.model_spec
                    );
                    let rec = ModelExpertiseChangeRecordDto {
                        id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                        target_kind: "building".to_string(),
                        target_id: slot.clone(),
                        previous_model: (!prev_model.is_empty()).then(|| prev_model.clone()),
                        new_model: cand.model_spec.clone(),
                        previous_harness: None,
                        new_harness: None,
                        rationale: rationale.clone(),
                        operator_approved: false,
                        proof_id: cand.proof_id.clone(),
                        proof_summary: cand.proof_summary.clone(),
                        changed_at: now,
                    };
                    runtime.record_model_expertise_change(rec.clone());
                    kb.recent_changes.insert(0, rec);
                    *prev_model = cand.model_spec.clone();
                    *cur_pool_opt = Some(cand.pool);
                    actions_taken.push(rationale);
                }
            }
        }
    }

    let needs_attention = !actions_taken.is_empty()
        || table.iter().any(|e| {
            (e.health.must_evacuate()
                && (building_pool_counts.get(e.pool).copied().unwrap_or(0) > 0
                    || builder_pool_counts.get(e.pool).copied().unwrap_or(0) > 0
                    || actionable_agent_pool_counts
                        .get(e.pool)
                        .copied()
                        .unwrap_or(0)
                        > 0))
                || (!is_pool_blocked_by_policy(e.pool, &policy)
                    && e.configured
                    && e.health == PoolRotationHealth::HotSprint
                    && matches!(e.intensity.as_str(), "maximum" | "heavy")
                    && e.remaining_percent.unwrap_or(0.0) > 25.0
                    && building_pool_counts.get(e.pool).copied().unwrap_or(0) == 0
                    && builder_pool_counts.get(e.pool).copied().unwrap_or(0) == 0)
        });

    let pool_summary: Vec<Value> = table
        .iter()
        .map(|e| {
            e.to_json(
                building_pool_counts.get(e.pool).copied().unwrap_or(0),
                builder_pool_counts.get(e.pool).copied().unwrap_or(0),
                agent_pool_counts.get(e.pool).copied().unwrap_or(0),
            )
        })
        .collect();

    FleetRotationReport {
        pool_summary,
        actions_taken,
        needs_attention,
    }
}

#[async_trait]
impl<M: Model + Clone + 'static> QuotaStrategistAgent for HarnessQuotaStrategistAgent<M> {
    fn model_name(&self) -> Option<&str> {
        self.models.fallback_model_name()
    }

    fn resolved_model_name(&self) -> Option<String> {
        self.models.effective_model_name(SLOT_QUOTA_STRATEGIST)
    }

    async fn handle(
        &self,
        req: QuotaStrategistRequest,
        events: Option<&broadcast::Sender<CategorizerEvent>>,
    ) -> CategorizerResult<QuotaStrategistOutput> {
        // Always rescue auth-broken, exhausted, or conserving slots before running interactive
        // chat turns too so Quota Strategist never deadlocks when the operator talks to it directly!
        let _ = self
            .reconcile_fleet_quota_rotation(FleetRescueMode::RescueAll)
            .await;

        let now = Utc::now();
        let active_drains = self.runtime.active_quota_drains();
        let mut prompt = String::new();
        prompt.push_str(&format!("Current UTC time: {}\n\n", now.to_rfc3339()));
        if !active_drains.is_empty() {
            prompt.push_str("## Active Quota Drain Campaigns\n");
            prompt.push_str(
                &serde_json::to_string(&compact_quota_drains(&active_drains, now))
                    .unwrap_or_else(|_| "[]".into()),
            );
            prompt.push_str("\n\n");
        }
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

/// Ensure raw JSON tool-protocol envelopes (e.g. if a sweep hit `max_turns` on a `ToolUse`
/// message) never leak verbatim into `last_decision_summary` or chat messages.
fn sanitize_strategist_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let mut de = serde_json::Deserializer::from_str(trimmed).into_iter::<Value>();
        let mut last_content: Option<String> = None;
        while let Some(Ok(v)) = de.next() {
            if let Some(obj) = v.as_object()
                && matches!(
                    obj.get("type").and_then(Value::as_str),
                    Some("final" | "tool_calls")
                )
                && let Some(c) = obj
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                last_content = Some(c.to_string());
            }
        }
        if let Some(clean) = last_content {
            return clean;
        }
    }
    trimmed.to_string()
}

/// Phase 0 reconciler for timed/pool-reset `TemporaryModelOverride`s: compares each observed
/// override against live persisted state before clearing so a concurrently installed newer
/// override is never wiped, and clears without shutting down in-flight builders.
pub async fn reconcile_temporary_overrides_phase0(
    runtime: &AnvilRuntime,
    snapshot_projects: &[anvil_projects::Project],
    recovered_pools: &[&str],
    kb: &mut ModelExpertiseKbDto,
    now: chrono::DateTime<Utc>,
) -> Vec<String> {
    let mut actions_taken = Vec::new();
    for proj in snapshot_projects {
        let Some(ref ov) = proj.properties.temporary_model_override else {
            continue;
        };
        let expired = !ov.is_active_at(now);
        let pool_recovered = ov.revert_on_pool_reset.as_deref().is_some_and(|pool_name| {
            let canonical =
                anvil_protocol::normalize_subscription_quota_pool(pool_name).unwrap_or(pool_name);
            recovered_pools
                .iter()
                .any(|p| p.eq_ignore_ascii_case(canonical))
        });
        if !(expired || pool_recovered) {
            continue;
        }
        let trigger_why = if expired {
            format!("expired at {}", ov.expires_at.to_rfc3339())
        } else {
            format!(
                "watched pool `{}` recovered >= 60%",
                ov.revert_on_pool_reset.as_deref().unwrap_or("")
            )
        };
        if let Ok(Some(overview)) = runtime
            .clear_project_temporary_override_if_matches(proj.id.as_str(), ov)
            .await
        {
            let rationale = format!(
                "Auto-reverted temporary builder override on `{}` ({}/{}) back to baseline ({}/{}) because {trigger_why}",
                proj.id,
                ov.harness,
                ov.model,
                overview.preferred_harness,
                overview.preferred_model
            );
            let rec = ModelExpertiseChangeRecordDto {
                id: format!("mc-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]),
                target_kind: "project_builder".to_string(),
                target_id: proj.id.as_str().to_string(),
                previous_model: Some(format!("TEMP({}/{})", ov.harness, ov.model)),
                new_model: overview.preferred_model.clone(),
                previous_harness: Some(ov.harness.as_str().to_string()),
                new_harness: Some(overview.preferred_harness.clone()),
                rationale: rationale.clone(),
                operator_approved: false,
                proof_id: None,
                proof_summary: Some(trigger_why),
                changed_at: now,
            };
            runtime.record_model_expertise_change(rec.clone());
            kb.recent_changes.insert(0, rec);
            actions_taken.push(rationale);
        }
    }
    actions_taken
}

#[cfg(test)]
mod tests {
    use super::*;
    use anvil_protocol::default_model_expertise_kb;

    #[test]
    fn intelligence_floor_blocks_blind_downgrade_on_builders_and_pms_but_allows_lateral_frontier() {
        let kb = default_model_expertise_kb(Utc::now());

        // Coding builder: lateral swap to pi/gemini-4-neon or agy/claude-opus-5-5-high succeeds!
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "pi/google-ai-ultra/gemini-4-neon",
                false
            )
            .is_ok()
        );

        // Regression test: inflating a cheap model's tier in kb.models MUST NOT bypass the
        // canonical inferred intelligence floor!
        let mut poisoned_kb = kb.clone();
        poisoned_kb.models.push(ModelExpertiseEntryDto {
            model_id: "codex/gpt-6-luna".into(),
            provider_pool: "openai-codex".into(),
            harness: "codex".into(),
            intelligence_tier: ModelIntelligenceTier::FrontierXhigh,
            best_for: vec![],
            avoid_for: vec![],
            quota_characteristics: String::new(),
            caching_notes: String::new(),
            operational_tips: String::new(),
            verified_runs: 0,
            updated_at: Utc::now(),
        });
        assert!(
            enforce_intelligence_floor(
                &poisoned_kb,
                "project_builder",
                "project_builder:world-economy",
                "codex/gpt-6-luna",
                false
            )
            .is_err(),
            "KB entry must NEVER inflate a fast/weak model past the canonical Frontier floor"
        );
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "agy/claude-opus-5-5-high",
                false
            )
            .is_ok()
        );

        // Coding builder: blind downgrade to gpt-6-luna or flash-lite is HARD-BLOCKED!
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "codex/gpt-6-luna",
                false
            )
            .is_err()
        );
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "pi/google-ai-ultra/gemini-3.5-flash-lite",
                false
            )
            .is_err()
        );

        // Project Manager: blind downgrade to gpt-6-luna is HARD-BLOCKED, lateral frontier succeeds!
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_manager:world-economy",
                "building:project_manager:world-economy",
                "codex/gpt-6-luna",
                false
            )
            .is_err()
        );
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_manager:world-economy",
                "building:project_manager:world-economy",
                "agy/claude-sonnet-5-5-high",
                false
            )
            .is_ok()
        );

        // Router / Categorizer: Decisions API & TypeSafe Jev are allowed autonomously!
        assert!(
            enforce_intelligence_floor(
                &kb,
                SLOT_CATEGORIZER,
                "building:categorizer",
                "decisions/gemini-decision-1",
                false
            )
            .is_ok()
        );
        assert!(
            enforce_intelligence_floor(
                &kb,
                SLOT_CATEGORIZER,
                "building:categorizer",
                "jev/jev-latest",
                false
            )
            .is_ok()
        );

        // Explicit operator_approved=true overrides the guardrail when the human consents!
        assert!(
            enforce_intelligence_floor(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "codex/gpt-6-luna",
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn proof_gate_blocks_unproved_failed_and_expired_promotions_and_allows_fresh_proofs() {
        let now = Utc::now();
        let mut kb = default_model_expertise_kb(now);

        // Even a frontier model is HARD-BLOCKED until empirically proved!
        assert!(
            enforce_proof_gate(
                &kb,
                "project_manager:world-economy",
                "building:project_manager:world-economy",
                "agy/claude-sonnet-5-5-high",
                false,
                now
            )
            .is_err()
        );

        // A failing probe does NOT authorize promotion.
        kb.record_proof(ModelProofRecordDto {
            id: "prf-fail".into(),
            model_id: "agy/claude-sonnet-5-5-high".into(),
            target_role: "project_manager".into(),
            proof_kind: ModelProofKind::LiveProbe,
            passed: false,
            score_percent: 33,
            checks_passed: 1,
            checks_total: 3,
            latency_ms: 1400,
            input_tokens: 900,
            output_tokens: 40,
            cached_input_tokens: 0,
            compared_against_model: None,
            evidence_summary: "failed tool-calling check".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });
        assert!(
            enforce_proof_gate(
                &kb,
                "project_manager:world-economy",
                "building:project_manager:world-economy",
                "agy/claude-sonnet-5-5-high",
                false,
                now
            )
            .is_err()
        );

        // A fresh passing live_probe (100%) authorizes promotion and returns its proof ID!
        kb.record_proof(ModelProofRecordDto {
            id: "prf-pass".into(),
            model_id: "agy/claude-sonnet-5-5-high".into(),
            target_role: "project_manager".into(),
            proof_kind: ModelProofKind::LiveProbe,
            passed: true,
            score_percent: 100,
            checks_passed: 3,
            checks_total: 3,
            latency_ms: 1520,
            input_tokens: 18500,
            output_tokens: 85,
            cached_input_tokens: 9200,
            compared_against_model: None,
            evidence_summary: "3/3 direct tool-probe passed".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });
        let ok = enforce_proof_gate(
            &kb,
            "project_manager:world-economy",
            "building:project_manager:world-economy",
            "agy/claude-sonnet-5-5-high",
            false,
            now,
        )
        .expect("fresh passing proof should authorize promotion");
        assert_eq!(ok.unwrap().0, "prf-pass");

        // Operator explicit override still works when human approves directly.
        assert!(
            enforce_proof_gate(
                &kb,
                "project_builder",
                "project_builder:world-economy",
                "pi/google-ai-ultra/gemini-4-neon",
                true,
                now
            )
            .is_ok()
        );
    }

    #[test]
    fn quota_policy_gate_enforces_evidence_allows_bounded_autonomy_and_requires_confirmation_for_tier2()
    {
        let now = Utc::now();
        let mut kb = default_model_expertise_kb(now);
        let base = GoalDirectorConfigDto::default();

        // 1. Pure deferral / no-op knob change passes with zero friction.
        assert!(
            enforce_quota_policy_gate(&base, &base, &kb, None, None, false, false, now)
                .expect("no-op")
                .is_none()
        );

        // 2. Autonomous Tier-1 smart ramp slowdown WITHOUT evidence is blocked!
        let mut slow = base.clone();
        slow.ramp_speed_multiplier = 0.70;
        slow.cram_window_hours = 24;
        slow.entropy_ceiling = QuotaEntropyPosture::Balanced;
        assert!(
            enforce_quota_policy_gate(&base, &slow, &kb, None, Some("too hot"), false, false, now)
                .is_err()
        );

        // 3. Same Tier-1 slowdown WITH concrete telemetry evidence succeeds WITHOUT operator confirmation!
        let diff = enforce_quota_policy_gate(
            &base,
            &slow,
            &kb,
            Some("5h burst guard dipped to 28% twice while recent_burn_per_hour=3.2%/h (1.8x sustainable)"),
            Some("Slowing ramp to 0.70x and narrowing cram window to 24h to preserve burst headroom."),
            false,
            false,
            now,
        )
        .expect("bounded slowdown with evidence must succeed autonomously")
        .expect("should produce policy diff");
        assert!(diff.is_pure_slowdown);
        assert!(diff.after_summary.contains("ramp=0.70x"));
        assert!(diff.after_summary.contains("cram=24h"));

        // Record that autonomous change in KB audit trail -> verify anti-oscillation cooldown!
        kb.recent_changes.insert(
            0,
            ModelExpertiseChangeRecordDto {
                id: "qp-1".into(),
                target_kind: "quota_policy".into(),
                target_id: "pacing_config".into(),
                previous_model: Some(diff.before_summary),
                new_model: diff.after_summary,
                previous_harness: None,
                new_harness: None,
                rationale: "slowdown".into(),
                operator_approved: false,
                proof_id: Some("policy:slowdown".into()),
                proof_summary: Some("telemetry".into()),
                changed_at: now - ChronoDuration::minutes(5),
            },
        );

        // 4. Attempting an immediate autonomous speed-up 5m later is blocked by anti-oscillation cooldown,
        //    whereas a further emergency slowdown IS allowed immediately!
        let mut speed_up = slow.clone();
        speed_up.ramp_speed_multiplier = 1.0;
        assert!(
            enforce_quota_policy_gate(
                &slow,
                &speed_up,
                &kb,
                Some("surplus still 45% with 12h left before weekly reset"),
                Some("Speeding ramp back up"),
                false,
                false,
                now
            )
            .is_err()
        );
        let mut further_slow = slow.clone();
        further_slow.ramp_speed_multiplier = 0.50;
        assert!(
            enforce_quota_policy_gate(
                &slow,
                &further_slow,
                &kb,
                Some("5h burst guard hit 21%, still burning 4.1%/h"),
                Some("Further emergency ramp slowdown to 0.50x"),
                false,
                false,
                now
            )
            .is_ok()
        );

        // 5. Tier-2 structural changes (pausing autopilot, switching pacing_mode, out-of-band jump)
        //    are BLOCKED without `operator_approved=true`, and ALLOWED once confirmed!
        let mut pause_cfg = base.clone();
        pause_cfg.enabled = false;
        assert!(
            enforce_quota_policy_gate(
                &base,
                &pause_cfg,
                &kb,
                Some("all weekly pools burning 3x sustainable rate"),
                Some("Pause autopilot completely"),
                false,
                false,
                now
            )
            .is_err()
        );
        assert!(
            enforce_quota_policy_gate(
                &base,
                &pause_cfg,
                &kb,
                Some("operator asked to pause autopilot"),
                Some("Pausing autopilot per operator confirmation"),
                false,
                true,
                now
            )
            .is_ok()
        );

        let mut extreme_ramp = base.clone();
        extreme_ramp.ramp_speed_multiplier = 0.25;
        assert!(
            enforce_quota_policy_gate(
                &base,
                &extreme_ramp,
                &kb,
                Some("extreme drop 1.0x -> 0.25x exceeds Tier-1 step"),
                Some("Hard brake ramp speed"),
                false,
                false,
                now
            )
            .is_err()
        );
    }

    #[test]
    fn pool_health_gate_blocks_exhausted_pools_and_rotation_evacuates_reliably() {
        use anvil_protocol::{ProviderPaceInsightDto, QuotaWindowDto, SubscriptionQuotaDto};

        let now = Utc::now();
        let mut kb = default_model_expertise_kb(now);
        // Simulate real prod proofs: claude-cli/opus passed PM & System Ops, agy failed PM prod,
        // and claude/claude-opus-5-6 passed project_builder.
        kb.record_proof(ModelProofRecordDto {
            id: "prf-claude-pm".into(),
            model_id: "claude-cli/opus".into(),
            target_role: "project_manager".into(),
            proof_kind: ModelProofKind::ProductionTelemetry,
            passed: true,
            score_percent: 94,
            checks_passed: 30,
            checks_total: 32,
            latency_ms: 4200,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            compared_against_model: None,
            evidence_summary: "94% prod reliability".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });
        kb.record_proof(ModelProofRecordDto {
            id: "prf-agy-pm-fail".into(),
            model_id: "agy/gemini-4-neon-xhigh".into(),
            target_role: "project_manager".into(),
            proof_kind: ModelProofKind::ProductionTelemetry,
            passed: false,
            score_percent: 14,
            checks_passed: 2,
            checks_total: 14,
            latency_ms: 18000,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            compared_against_model: None,
            evidence_summary: "14% prod reliability".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });
        kb.record_proof(ModelProofRecordDto {
            id: "prf-claude-builder".into(),
            model_id: "claude/claude-opus-5-6".into(),
            target_role: "project_builder".into(),
            proof_kind: ModelProofKind::ProductionTelemetry,
            passed: true,
            score_percent: 100,
            checks_passed: 12,
            checks_total: 12,
            latency_ms: 9000,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            compared_against_model: None,
            evidence_summary: "100% prod reliability".into(),
            verified_at: now,
            expires_at: Some(now + ChronoDuration::days(14)),
        });

        let quotas = SubscriptionQuotasSnapshot {
            subscriptions: vec![
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity Gemini".into(),
                    harnesses: vec!["agy".into()],
                    plan: None,
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![
                        QuotaWindowDto {
                            id: "gemini-weekly".into(),
                            label: "Weekly".into(),
                            window: "weekly".into(),
                            remaining_percent: 44.0,
                            used_percent: 56.0,
                            metered: true,
                            resets_at: None,
                            reset_after_secs: Some(6 * 3600),
                            limit_dollars: None,
                            used_dollars: None,
                            remaining_dollars: None,
                            note: None,
                        },
                        QuotaWindowDto {
                            id: "gemini-5h".into(),
                            label: "5h".into(),
                            window: "5h".into(),
                            remaining_percent: 98.0,
                            used_percent: 2.0,
                            metered: true,
                            resets_at: None,
                            reset_after_secs: Some(4 * 3600),
                            limit_dollars: None,
                            used_dollars: None,
                            remaining_dollars: None,
                            note: None,
                        },
                    ],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                SubscriptionQuotaDto {
                    provider: "anthropic-claude".into(),
                    display_name: "Claude".into(),
                    harnesses: vec!["claude".into()],
                    plan: None,
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![
                        QuotaWindowDto {
                            id: "seven_day".into(),
                            label: "7d".into(),
                            window: "weekly".into(),
                            remaining_percent: 89.6,
                            used_percent: 10.4,
                            metered: true,
                            resets_at: None,
                            reset_after_secs: Some(74 * 3600),
                            limit_dollars: None,
                            used_dollars: None,
                            remaining_dollars: None,
                            note: None,
                        },
                        QuotaWindowDto {
                            id: "five_hour".into(),
                            label: "5h".into(),
                            window: "5h".into(),
                            remaining_percent: 100.0,
                            used_percent: 0.0,
                            metered: true,
                            resets_at: None,
                            reset_after_secs: None,
                            limit_dollars: None,
                            used_dollars: None,
                            remaining_dollars: None,
                            note: None,
                        },
                    ],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                SubscriptionQuotaDto {
                    provider: "openai-codex".into(),
                    display_name: "Codex".into(),
                    harnesses: vec!["codex".into()],
                    plan: None,
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "primary".into(),
                        label: "7d".into(),
                        window: "weekly".into(),
                        remaining_percent: 34.0,
                        used_percent: 66.0,
                        metered: true,
                        resets_at: None,
                        reset_after_secs: Some(123 * 3600),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
            ],
            fetched_at: now.to_rfc3339(),
            cached: false,
        };

        let latches = vec![ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".into(),
            severity: ExhaustionSeverity::HardQuota,
            reason: "429 You've reached your monthly Google AI Ultra allowance in third-party apps.".into(),
            observed_at_epoch_secs: now.timestamp().max(0) as u64,
            cooldown_until_epoch_secs: (now.timestamp().max(0) as u64) + 3600,
            credential_stamp: None,
        }];

        // Pool health gate MUST block promoting onto hard-exhausted `pi`, even with historical proofs!
        assert!(
            enforce_pool_health_gate(
                "building:quota_strategist",
                "pi/google-ai-ultra/gemini-4-neon",
                &quotas,
                &latches,
                false
            )
            .is_err()
        );
        assert!(
            enforce_pool_health_gate(
                "building:quota_strategist",
                "claude-cli/opus",
                &quotas,
                &latches,
                false
            )
            .is_ok()
        );

        let analytics = DailyUsageAnalyticsDto {
            days: 3,
            provider_daily: Vec::new(),
            model_daily: Vec::new(),
            pace_insights: vec![
                ProviderPaceInsightDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity Gemini".into(),
                    harnesses: vec!["agy".into()],
                    window_id: "gemini-weekly".into(),
                    window_label: "Weekly".into(),
                    window_kind: "weekly".into(),
                    metered: true,
                    remaining_percent: 44.0,
                    used_percent: 56.0,
                    reset_after_secs: Some(6 * 3600),
                    resets_at: None,
                    time_remaining_ratio: Some(0.04),
                    pacing_mode: QuotaPacingMode::ResetRatioRamp,
                    effective_reserve_floor_percent: 5.0,
                    daily_target_percent: None,
                    today_burn_percent: 12.0,
                    avg_daily_burn_percent_7d: 8.0,
                    remaining_to_time_ratio: Some(3.5),
                    urgency_score: 0.95,
                    urgency_band: "final_sprint".into(),
                    recommended_entropy: QuotaEntropyPosture::Liberal,
                    projected_unspent_at_reset_percent: Some(30.0),
                    above_reserve_floor: true,
                    landing_target_percent: Some(5.0),
                    landing_runway_hours: Some(4.5),
                    required_burn_per_hour_percent: Some(8.5),
                    recent_burn_per_hour_percent: Some(0.8),
                    burn_velocity_ratio: Some(0.1),
                    projected_remaining_at_landing_percent: Some(40.0),
                    burst_guard_remaining_percent: Some(98.0),
                    recommended_intensity: "maximum".into(),
                    active_drain_id: None,
                    active_drain_reset_at: None,
                    active_drain_title: None,
                },
                ProviderPaceInsightDto {
                    provider: "anthropic-claude".into(),
                    display_name: "Claude".into(),
                    harnesses: vec!["claude".into()],
                    window_id: "seven_day".into(),
                    window_label: "7d".into(),
                    window_kind: "weekly".into(),
                    metered: true,
                    remaining_percent: 89.6,
                    used_percent: 10.4,
                    reset_after_secs: Some(74 * 3600),
                    resets_at: None,
                    time_remaining_ratio: Some(0.44),
                    pacing_mode: QuotaPacingMode::ResetRatioRamp,
                    effective_reserve_floor_percent: 20.0,
                    daily_target_percent: None,
                    today_burn_percent: 0.0,
                    avg_daily_burn_percent_7d: 2.0,
                    remaining_to_time_ratio: Some(2.1),
                    urgency_score: 0.72,
                    urgency_band: "cram".into(),
                    recommended_entropy: QuotaEntropyPosture::Liberal,
                    projected_unspent_at_reset_percent: Some(80.0),
                    above_reserve_floor: true,
                    landing_target_percent: Some(5.0),
                    landing_runway_hours: Some(72.0),
                    required_burn_per_hour_percent: Some(1.14),
                    recent_burn_per_hour_percent: Some(0.0),
                    burn_velocity_ratio: Some(0.0),
                    projected_remaining_at_landing_percent: Some(89.6),
                    burst_guard_remaining_percent: Some(100.0),
                    recommended_intensity: "heavy".into(),
                    active_drain_id: None,
                    active_drain_reset_at: None,
                    active_drain_title: None,
                },
            ],
            generated_at: now,
        };

        let providers = vec![
            AvailableProviderInfo {
                provider_prefix: "agy/".into(),
                quota_pool: "google-ai-ultra / antigravity-3p".into(),
                configured: true,
                source: "agy".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "claude-cli/".into(),
                quota_pool: "anthropic-claude".into(),
                configured: true,
                source: "claude".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "codex/".into(),
                quota_pool: "openai-codex".into(),
                configured: true,
                source: "codex".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "pi/".into(),
                quota_pool: "google-ai-ultra-external".into(),
                configured: true,
                source: "pi".into(),
                example_models: vec![],
            },
        ];

        let cfg = GoalDirectorConfigDto::default();
        let table = build_pool_rotation_table(&quotas, &analytics, &cfg, &providers, &latches);
        let pi_row = table
            .iter()
            .find(|e| e.pool == "google-ai-ultra-external")
            .unwrap();
        assert_eq!(pi_row.health, PoolRotationHealth::Exhausted);
        assert!(pi_row.health.must_evacuate());

        let gemini_row = table.iter().find(|e| e.pool == "google-ai-ultra").unwrap();
        assert_eq!(gemini_row.health, PoolRotationHealth::HotSprint);
        let claude_row = table.iter().find(|e| e.pool == "anthropic-claude").unwrap();
        assert_eq!(claude_row.health, PoolRotationHealth::HotSprint);

        // Evacuating `project_manager` off exhausted `pi` MUST pick proved `claude-cli/opus`
        // (and NOT pick low-reliability 14%-prod `agy/gemini-4-neon-xhigh`!).
        let pm_cand = select_best_building_candidate(
            SLOT_PROJECT_MANAGER,
            Some("google-ai-ultra-external"),
            &table,
            &kb,
            &BTreeMap::new(),
            false,
            now,
        )
        .expect("must find healthy replacement for project_manager");
        assert_eq!(pm_cand.pool, "anthropic-claude");
        assert_eq!(pm_cand.model_spec, "claude-cli/opus");

        // Proactively rebalancing an idle coding builder onto unserved `anthropic-claude` MUST pick
        // proved `claude/claude-opus-5-6`!
        let claude_only = vec![claude_row.clone()];
        let builder_cand = select_best_builder_candidate(
            "scout",
            Some("google-ai-ultra"),
            &claude_only,
            &kb,
            &BTreeMap::new(),
            true,
            Some(ModelIntelligenceTier::FrontierXhigh),
            now,
        )
        .expect("must find proved claude builder candidate");
        assert_eq!(builder_cand.pool, "anthropic-claude");
        assert_eq!(builder_cand.harness, Some("claude"));
        assert_eq!(builder_cand.model_for_target, "claude-opus-5-6");

        // Canonical pool mappings advertise live Opus 5.6 on direct Claude CLI and live Opus 5.5 on agy, while legacy 5.6 agy specs still pass frontier guardrails.
        assert_eq!(
            canonical_builder_for_pool("anthropic-claude"),
            Some(("claude", "claude-opus-5-6"))
        );
        assert_eq!(
            canonical_builder_for_pool("antigravity-3p"),
            Some(("agy", "claude-opus-5-5-high"))
        );
        assert_eq!(
            canonical_building_model_for_pool("antigravity-3p", "project_manager"),
            Some("agy/claude-opus-5-5-high")
        );
        assert!(enforce_intelligence_floor(
            &kb,
            "project_builder",
            "builder:legacy",
            "claude/claude-opus-5-5",
            false
        )
        .is_ok());
        assert!(enforce_intelligence_floor(
            &kb,
            "project_builder",
            "builder:legacy-3p",
            "agy/claude-opus-5-5-high",
            false
        )
        .is_ok());

        // Regression test for relative headroom guard: refuse moving off a 97.8% healthy pool
        // (`google-ai-ultra`) onto a 29% `conserve` pool (`openai-codex`).
        let guard_table = vec![
            PoolRotationEntry {
                pool: "google-ai-ultra",
                configured: true,
                health: PoolRotationHealth::Surplus,
                rotation_score: 693,
                remaining_percent: Some(97.8),
                burst_5h_percent: Some(95.0),
                reset_after_hours: Some(166.5),
                intensity: "idle".into(),
                urgency_band: "calm".into(),
                required_burn_per_hour: Some(0.56),
                recent_burn_per_hour: Some(1.88),
                drain_active: false,
                note: None,
            },
            PoolRotationEntry {
                pool: "openai-codex",
                configured: true,
                health: PoolRotationHealth::Conserve,
                rotation_score: -221,
                remaining_percent: Some(29.0),
                burst_5h_percent: Some(100.0),
                reset_after_hours: Some(117.0),
                intensity: "conserve".into(),
                urgency_band: "calm".into(),
                required_burn_per_hour: Some(0.22),
                recent_burn_per_hour: Some(0.33),
                drain_active: false,
                note: Some("pool in `conserve` posture (rem=29.0%)".into()),
            },
        ];
        assert!(
            enforce_relative_pool_headroom_guard(
                "world-economy",
                Some("google-ai-ultra"),
                Some("openai-codex"),
                &guard_table,
                false,
            )
            .is_err(),
            "must block swapping 97.8% Gemini onto 29% Codex!"
        );
        // Even if Codex were Calm (not Conserve), moving off 97.8% onto 29% must still be blocked!
        let mut calm_codex_table = guard_table.clone();
        calm_codex_table[1].health = PoolRotationHealth::Calm;
        assert!(
            enforce_relative_pool_headroom_guard(
                "world-economy",
                Some("google-ai-ultra"),
                Some("openai-codex"),
                &calm_codex_table,
                false,
            )
            .is_err(),
            "must block backwards swap off 97.8% onto 29% even when Calm!"
        );
        // Moving the OTHER direction (evacuating 29% Conserve Codex onto 97.8% Surplus Gemini) is ALLOWED!
        assert!(
            enforce_relative_pool_headroom_guard(
                "world-economy",
                Some("openai-codex"),
                Some("google-ai-ultra"),
                &guard_table,
                false,
            )
            .is_ok(),
            "evacuating 29% Codex onto 97.8% Gemini must succeed!"
        );
    }

    struct CountingShutdownAdapter {
        harness: HarnessKind,
        shutdown_calls: Arc<AtomicUsize>,
        ev_tx: tokio::sync::broadcast::Sender<anvil_workers::CanonicalThreadEvent>,
        raw_tx: tokio::sync::broadcast::Sender<anvil_workers::RawHarnessEmit>,
    }

    impl CountingShutdownAdapter {
        fn new(harness: HarnessKind, shutdown_calls: Arc<AtomicUsize>) -> Self {
            let (ev_tx, _) = tokio::sync::broadcast::channel(16);
            let (raw_tx, _) = tokio::sync::broadcast::channel(16);
            Self {
                harness,
                shutdown_calls,
                ev_tx,
                raw_tx,
            }
        }
    }

    #[async_trait]
    impl anvil_workers::WorkerHarnessAdapter for CountingShutdownAdapter {
        fn worker_id(&self) -> &anvil_projects::WorkerId {
            static LOCAL: std::sync::OnceLock<anvil_projects::WorkerId> =
                std::sync::OnceLock::new();
            LOCAL.get_or_init(anvil_projects::WorkerId::local)
        }
        fn harness_kind(&self) -> HarnessKind {
            self.harness
        }
        fn capabilities(&self) -> anvil_workers::HarnessCapabilities {
            anvil_workers::HarnessCapabilities {
                harness_kind: self.harness,
                transport: "stub".into(),
                contract_injection: "stub".into(),
                native_follow_up_queue: false,
                supports_mid_turn_steer: true,
                native_plan_stream: false,
                side_thread_strategy: "stub".into(),
                default_model: self.harness.default_model().to_string(),
                persist_external_sessions: None,
            }
        }
        async fn verify_workspace(
            &self,
            path: &str,
        ) -> anvil_workers::Result<anvil_workers::WorkspaceCheckResult> {
            Ok(anvil_workers::WorkspaceCheckResult {
                exists: !path.is_empty(),
                is_git_repo: true,
                default_branch: Some("master".into()),
                git_remote: None,
            })
        }
        async fn inspect_workspace_diff(
            &self,
            path: &str,
        ) -> anvil_workers::Result<anvil_workers::WorkspaceEvidence> {
            Ok(anvil_workers::WorkspaceEvidence {
                workspace_path: path.to_string(),
                exists: true,
                is_git_repo: true,
                branch: Some("master".into()),
                head_commit: Some("abc1234".into()),
                status_short: String::new(),
                diff_stat: String::new(),
                changed_files: Vec::new(),
                recent_commits: Vec::new(),
                worktrees: Vec::new(),
            })
        }
        async fn init_git_workspace(
            &self,
            path: &str,
        ) -> anvil_workers::Result<anvil_projects::WorkspaceBinding> {
            Ok(anvil_projects::WorkspaceBinding::local(path).with_git_verified(true))
        }
        async fn sync_stack_contract(&self, _: &ProjectId, _: &str) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn configure_launch_scope(
            &self,
            _: &ProjectId,
            _: anvil_workers::BuilderLaunchScope,
        ) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn consult_side_thread(
            &self,
            _: &anvil_projects::WorkspaceBinding,
            _: &str,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn ensure_managed_thread(
            &self,
            project_id: &ProjectId,
            binding: &anvil_projects::WorkspaceBinding,
            model: &str,
        ) -> anvil_workers::Result<anvil_projects::TrackedThread> {
            Ok(anvil_projects::TrackedThread::new_managed(
                format!("{}-{}", self.harness, project_id),
                project_id.clone(),
                anvil_projects::WorkerId::local(),
                self.harness,
                binding.path.clone(),
                model,
            ))
        }
        async fn dispatch(
            &self,
            _: &ProjectId,
            _: anvil_workers::DispatchMode,
            _: &str,
        ) -> anvil_workers::Result<String> {
            Ok("ok".into())
        }
        async fn discover_external_sessions(
            &self,
            _: &ProjectId,
            _: &anvil_projects::WorkspaceBinding,
            _: usize,
        ) -> anvil_workers::Result<Vec<anvil_workers::ExternalSessionSummary>> {
            Ok(Vec::new())
        }
        async fn abort(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn clear_queue(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            Ok(())
        }
        async fn thread_snapshot(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<anvil_workers::ThreadSnapshot>> {
            Ok(None)
        }
        async fn take_delta_since_last_check(
            &self,
            _: &ProjectId,
        ) -> anvil_workers::Result<Option<(String, anvil_workers::ThreadSnapshot)>> {
            Ok(None)
        }
        async fn shutdown_project(&self, _: &ProjectId) -> anvil_workers::Result<()> {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn subscribe(
            &self,
        ) -> tokio::sync::broadcast::Receiver<anvil_workers::CanonicalThreadEvent> {
            self.ev_tx.subscribe()
        }
        fn subscribe_raw(
            &self,
        ) -> tokio::sync::broadcast::Receiver<anvil_workers::RawHarnessEmit> {
            self.raw_tx.subscribe()
        }
    }

    #[tokio::test]
    async fn phase0_reverts_expiry_and_pool_reset_without_killing_builders_and_preserves_concurrent_override()
    {
        use crate::runtime::AnvilRuntimeConfig;
        use anvil_projects::{BuilderPolicyUpdate, LeaseAccess, StackLease, TemporaryModelOverride};

        let tmp = std::env::temp_dir().join(format!(
            "anvil-qs-phase0-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            database_url: None,
            node_id: Some("qs-phase0-node".into()),
            node_label: Some("qs-phase0".into()),
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        rt.workers()
            .register(Arc::new(CountingShutdownAdapter::new(
                HarnessKind::Codex,
                Arc::clone(&shutdown_calls),
            )))
            .await;
        rt.workers()
            .register(Arc::new(CountingShutdownAdapter::new(
                HarnessKind::Agy,
                Arc::clone(&shutdown_calls),
            )))
            .await;

        let now = Utc::now();

        // 1. Project A: expired at exact `now == expires_at` boundary, with an active read-only lease.
        let pid_exp = ProjectId::new("phase0-expired");
        let mut p_exp = Project::new("phase0-expired", "Phase0 Expired")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        p_exp.properties.strict_model_lock = true;
        p_exp.properties.temporary_model_override = Some(TemporaryModelOverride {
            harness: HarnessKind::Codex,
            model: "gpt-6.3-astra:xhigh".into(),
            reason: "Expiry boundary test".into(),
            created_at: now - ChronoDuration::minutes(30),
            expires_at: now,
            revert_on_pool_reset: None,
            approved_by: "operator".into(),
        });
        rt.registry().register_project(p_exp).await.unwrap();
        let mut ro_lease = StackLease::new(
            "lease-ro-keep",
            pid_exp.clone(),
            "ro-thr-1",
            anvil_projects::WorkerId::local(),
            HarnessKind::Claude,
            1,
            Vec::new(),
        );
        ro_lease.access = LeaseAccess::ReadOnly;
        rt.registry().upsert_lease(ro_lease).await.unwrap();

        // 2. Project B: not expired, but watched pool (`codex` alias -> `openai-codex`) recovered >= 60%.
        let pid_pool = ProjectId::new("phase0-pool");
        let mut p_pool = Project::new("phase0-pool", "Phase0 Pool")
            .with_preferred_harness(HarnessKind::Codex, "gpt-6.3-astra:xhigh");
        p_pool.properties.temporary_model_override = Some(TemporaryModelOverride {
            harness: HarnessKind::Agy,
            model: "gemini-4-neon-xhigh".into(),
            reason: "Wait for codex pool reset".into(),
            created_at: now - ChronoDuration::minutes(5),
            expires_at: now + ChronoDuration::minutes(90),
            revert_on_pool_reset: Some("codex".into()),
            approved_by: "quota_strategist".into(),
        });
        rt.registry().register_project(p_pool).await.unwrap();

        // 3. Project C: snapshot has expired override `ov_old`, but `ov_new` is installed concurrently
        // BEFORE Phase 0 executes clear -> compare-and-clear MUST preserve `ov_new`!
        let pid_race = ProjectId::new("phase0-race");
        let ov_old = TemporaryModelOverride {
            harness: HarnessKind::Codex,
            model: "gpt-6.3-astra:xhigh".into(),
            reason: "Old expired override".into(),
            created_at: now - ChronoDuration::minutes(60),
            expires_at: now - ChronoDuration::minutes(1),
            revert_on_pool_reset: None,
            approved_by: "operator".into(),
        };
        let mut p_race = Project::new("phase0-race", "Phase0 Race")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        p_race.properties.temporary_model_override = Some(ov_old.clone());
        rt.registry().register_project(p_race).await.unwrap();

        // Capture Phase 0 snapshot BEFORE concurrent replacement on `phase0-race`.
        let snapshot_projects = rt.registry().list_projects().await.unwrap();
        let ov_new = TemporaryModelOverride {
            harness: HarnessKind::Claude,
            model: "claude-opus-5-5".into(),
            reason: "Concurrently installed fresh override".into(),
            created_at: now,
            expires_at: now + ChronoDuration::minutes(120),
            revert_on_pool_reset: Some("google-ai-ultra".into()),
            approved_by: "operator".into(),
        };
        rt.registry()
            .set_preferred_builder_policy(
                &pid_race,
                BuilderPolicyUpdate {
                    temporary_model_override: Some(Some(ov_new.clone())),
                    ..BuilderPolicyUpdate::default()
                },
            )
            .await
            .unwrap();

        let mut kb = default_model_expertise_kb(now);
        let actions = reconcile_temporary_overrides_phase0(
            &rt,
            &snapshot_projects,
            &["openai-codex"],
            &mut kb,
            now,
        )
        .await;

        assert_eq!(
            actions.len(),
            2,
            "expected exactly 2 reverts (expired + pool_reset; race skipped), got: {actions:?}"
        );
        assert_eq!(
            shutdown_calls.load(Ordering::SeqCst),
            0,
            "Phase 0 auto-reverts MUST NOT call shutdown_all_for_project on in-flight builders"
        );

        let after_exp = rt.registry().get_project(&pid_exp).await.unwrap().unwrap();
        assert!(after_exp.properties.temporary_model_override.is_none());
        assert_eq!(after_exp.properties.preferred_harness, HarnessKind::Agy);
        assert_eq!(after_exp.properties.preferred_model, "gemini-4-neon-xhigh");
        assert!(after_exp.properties.strict_model_lock);
        // Active read-only lease remains undisturbed.
        let leases = rt.registry().list_leases(&pid_exp, 10).await.unwrap();
        assert!(leases.iter().any(|l| l.lease_id == "lease-ro-keep" && l.state.is_open()));

        let after_pool = rt.registry().get_project(&pid_pool).await.unwrap().unwrap();
        assert!(after_pool.properties.temporary_model_override.is_none());
        assert_eq!(after_pool.properties.preferred_harness, HarnessKind::Codex);
        assert_eq!(after_pool.properties.preferred_model, "gpt-6.3-astra:xhigh");

        let after_race = rt.registry().get_project(&pid_race).await.unwrap().unwrap();
        assert_eq!(
            after_race.properties.temporary_model_override,
            Some(ov_new),
            "Phase 0 compare-and-clear MUST preserve a newer concurrently installed override"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn quota_strategist_and_wire_validate_and_clear_temporary_overrides_cleanly() {
        use crate::runtime::AnvilRuntimeConfig;
        use anvil_protocol::{ClientRequest, ClientRequestFrame, DaemonWireFrame};

        #[derive(Clone)]
        struct NoopModel;
        #[async_trait]
        impl Model for NoopModel {
            fn name(&self) -> &str {
                "noop-test-model"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                Err(harness::HarnessError::custom(std::io::Error::other(
                    "noop model",
                )))
            }
        }

        let exec_wire = |rt: &AnvilRuntime, id: &str, request: ClientRequest| {
            let rt = rt.clone();
            let frame = ClientRequestFrame {
                request_id: id.to_string(),
                idempotency_key: None,
                request,
            };
            async move { rt.execute_request(frame, true).await }
        };

        let tmp = std::env::temp_dir().join(format!(
            "anvil-qs-wire-ov-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            database_url: None,
            node_id: Some("qs-wire-node".into()),
            node_label: Some("qs-wire".into()),
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        let shutdown_calls = Arc::new(AtomicUsize::new(0));
        rt.workers()
            .register(Arc::new(CountingShutdownAdapter::new(
                HarnessKind::Agy,
                Arc::clone(&shutdown_calls),
            )))
            .await;
        rt.workers()
            .register(Arc::new(CountingShutdownAdapter::new(
                HarnessKind::Codex,
                Arc::clone(&shutdown_calls),
            )))
            .await;

        let pid = ProjectId::new("wire-policy");
        let mut proj = Project::new("wire-policy", "Wire Policy")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        proj.properties.strict_model_lock = true;
        proj.properties.coding_min_tier = Some("frontier_xhigh".into());
        rt.registry().register_project(proj).await.unwrap();

        // 1. Daemon wire rejects sub-floor override, conflict, and unknown revert_on_pool_reset.
        let subfloor_resp = exec_wire(
            &rt,
            "req-subfloor",
            ClientRequest::SetBuilderHarness {
                project_id: "wire-policy".into(),
                harness: "pi".into(),
                model: Some("google-ai-ultra/gemini-3.5-flash-lite".into()),
                strict_model_lock: None,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_ttl_mins: Some(60),
                revert_on_pool_reset: None,
                temporary_reason: None,
                clear_temporary_override: false,
            },
        )
        .await;
        assert!(matches!(subfloor_resp, DaemonWireFrame::Response { ok: false, .. }));

        let conflict_resp = exec_wire(
            &rt,
            "req-conflict",
            ClientRequest::SetBuilderHarness {
                project_id: "wire-policy".into(),
                harness: "codex".into(),
                model: Some("gpt-6.3-astra:xhigh".into()),
                strict_model_lock: None,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_ttl_mins: Some(60),
                revert_on_pool_reset: None,
                temporary_reason: None,
                clear_temporary_override: true,
            },
        )
        .await;
        assert!(matches!(conflict_resp, DaemonWireFrame::Response { ok: false, .. }));

        let bad_pool_resp = exec_wire(
            &rt,
            "req-bad-pool",
            ClientRequest::SetBuilderHarness {
                project_id: "wire-policy".into(),
                harness: "codex".into(),
                model: Some("gpt-6.3-astra:xhigh".into()),
                strict_model_lock: None,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_ttl_mins: Some(60),
                revert_on_pool_reset: Some("not-a-real-pool".into()),
                temporary_reason: None,
                clear_temporary_override: false,
            },
        )
        .await;
        assert!(matches!(bad_pool_resp, DaemonWireFrame::Response { ok: false, .. }));

        // 2. Valid frontier_xhigh temporary override installs cleanly over strict-locked baseline.
        let install_resp = exec_wire(
            &rt,
            "req-install",
            ClientRequest::SetBuilderHarness {
                project_id: "wire-policy".into(),
                harness: "codex".into(),
                model: Some("gpt-6.3-astra:xhigh".into()),
                strict_model_lock: None,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_ttl_mins: Some(60),
                revert_on_pool_reset: Some("agy".into()),
                temporary_reason: Some("Operator temporary burst".into()),
                clear_temporary_override: false,
            },
        )
        .await;
        assert!(matches!(install_resp, DaemonWireFrame::Response { ok: true, .. }));
        let installed = rt.registry().get_project(&pid).await.unwrap().unwrap();
        assert_eq!(installed.properties.preferred_harness, HarnessKind::Agy);
        assert_eq!(installed.properties.preferred_model, "gemini-4-neon-xhigh");
        assert_eq!(
            installed
                .properties
                .temporary_model_override
                .as_ref()
                .and_then(|o| o.revert_on_pool_reset.as_deref()),
            Some("google-ai-ultra")
        );

        // Reset shutdown counter, then clear via daemon wire WITH `harness: "agy"` echoed & `model: None`:
        // MUST preserve `gemini-4-neon-xhigh` (never reset to default) and MUST NOT call shutdown!
        shutdown_calls.store(0, Ordering::SeqCst);
        let clear_resp = exec_wire(
            &rt,
            "req-clear",
            ClientRequest::SetBuilderHarness {
                project_id: "wire-policy".into(),
                harness: "agy".into(),
                model: None,
                strict_model_lock: None,
                coding_min_tier: None,
                non_coding_flexible: None,
                temporary_ttl_mins: None,
                revert_on_pool_reset: None,
                temporary_reason: None,
                clear_temporary_override: true,
            },
        )
        .await;
        assert!(matches!(clear_resp, DaemonWireFrame::Response { ok: true, .. }));
        assert_eq!(
            shutdown_calls.load(Ordering::SeqCst),
            0,
            "clearing temporary override over daemon wire MUST NOT shut down running builders"
        );
        let after_clear = rt.registry().get_project(&pid).await.unwrap().unwrap();
        assert!(after_clear.properties.temporary_model_override.is_none());
        assert_eq!(after_clear.properties.preferred_harness, HarnessKind::Agy);
        assert_eq!(
            after_clear.properties.preferred_model,
            "gemini-4-neon-xhigh",
            "clear_temporary_override MUST NOT reset preferred_model to harness default"
        );

        // 3. Quota Strategist `update_project_builder_model` tool validation.
        let strategist = HarnessQuotaStrategistAgent::new(NoopModel, rt.clone());
        let update_tool = strategist
            .build_tools()
            .into_iter()
            .find(|t| t.spec().name == QuotaStrategistTool::UpdateProjectBuilderModel.name())
            .expect("update_project_builder_model tool");
        let run_ctx = harness::RunContext::new("qs-wire-test", harness::State::new());

        // 3a. Sub-floor temporary override rejected EVEN with operator_approved=true if coding_min_tier remains frontier_xhigh!
        let qs_subfloor = update_tool
            .execute(
                json!({
                    "project_id": "wire-policy",
                    "harness": "pi",
                    "model": "google-ai-ultra/gemini-3.5-flash-lite",
                    "temporary_ttl_mins": 45,
                    "operator_approved": true,
                    "rationale": "Try sub-floor temp override"
                }),
                &run_ctx,
            )
            .await
            .unwrap();
        assert!(
            qs_subfloor.is_error && qs_subfloor.content.contains("CODING TIER FLOOR VIOLATION"),
            "strategist must reject sub-floor temp override even with operator_approved=true: {:?}",
            qs_subfloor
        );

        // 3b. Conflicting temporary_ttl_mins + clear_temporary_override rejected.
        let qs_conflict = update_tool
            .execute(
                json!({
                    "project_id": "wire-policy",
                    "harness": "codex",
                    "model": "gpt-6.3-astra:xhigh",
                    "temporary_ttl_mins": 45,
                    "clear_temporary_override": true,
                    "operator_approved": true,
                    "rationale": "Conflicting request"
                }),
                &run_ctx,
            )
            .await
            .unwrap();
        assert!(
            qs_conflict.is_error
                && qs_conflict
                    .content
                    .contains("conflicting builder policy request"),
            "strategist must reject conflicting ttl+clear: {:?}",
            qs_conflict
        );

        // 3c. Invalid revert_on_pool_reset rejected.
        let qs_bad_pool = update_tool
            .execute(
                json!({
                    "project_id": "wire-policy",
                    "harness": "codex",
                    "model": "gpt-6.3-astra:xhigh",
                    "temporary_ttl_mins": 45,
                    "revert_on_pool_reset": "google-ai-typo",
                    "operator_approved": true,
                    "rationale": "Typo pool"
                }),
                &run_ctx,
            )
            .await
            .unwrap();
        assert!(
            qs_bad_pool.is_error && qs_bad_pool.content.contains("unknown revert_on_pool_reset"),
            "strategist must reject typo pool: {:?}",
            qs_bad_pool
        );

        // 3d. Strategist clearing override on strict_model_lock=true without harness/model succeeds
        // without shutting down running builders and preserves permanent baseline.
        let _ = rt
            .set_project_builder_policy_direct(
                "wire-policy",
                Some("codex"),
                Some("gpt-6.3-astra:xhigh"),
                None,
                None,
                None,
                Some(30),
                Some("google-ai-ultra"),
                Some("seed temp"),
                false,
                "operator",
            )
            .await
            .unwrap();
        shutdown_calls.store(0, Ordering::SeqCst);
        let qs_clear = update_tool
            .execute(
                json!({
                    "project_id": "wire-policy",
                    "clear_temporary_override": true,
                    "rationale": "Revert back to baseline early"
                }),
                &run_ctx,
            )
            .await
            .unwrap();
        assert!(
            !qs_clear.is_error,
            "strategist clear_temporary_override must succeed: {:?}",
            qs_clear
        );
        assert_eq!(
            shutdown_calls.load(Ordering::SeqCst),
            0,
            "strategist clear_temporary_override MUST NOT shut down running builders"
        );
        let final_p = rt.registry().get_project(&pid).await.unwrap().unwrap();
        assert!(final_p.properties.temporary_model_override.is_none());
        assert_eq!(final_p.properties.preferred_harness, HarnessKind::Agy);
        assert_eq!(final_p.properties.preferred_model, "gemini-4-neon-xhigh");

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn auth_error_pool_evacuates_system_ops_and_quota_strategist_in_emergency_rescue() {
        use crate::runtime::AnvilRuntimeConfig;
        use anvil_protocol::{ProviderPaceInsightDto, QuotaWindowDto, SubscriptionQuotaDto};

        let tmp = std::env::temp_dir().join(format!(
            "anvil-qs-auth-rescue-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            database_url: None,
            node_id: Some("qs-auth-node".into()),
            node_label: Some("qs-auth".into()),
            checkpoint_interval_secs: 0,
            enable_live_llm: false,
            ..AnvilRuntimeConfig::default()
        })
        .await
        .expect("start runtime");

        // Place `system_ops` and `quota_strategist` on Pi (`google-ai-ultra-external`), and
        // `lane_q` on `openai-codex` (which is merely in `conserve`, NOT hard-unusable).
        rt.set_building_model(SLOT_SYSTEM_OPS, Some("pi/google-ai-ultra/gemini-4-neon:xhigh"))
            .unwrap();
        rt.set_building_model(
            SLOT_QUOTA_STRATEGIST,
            Some("pi/google-ai-ultra/gemini-4-neon"),
        )
        .unwrap();
        rt.set_building_model(SLOT_LANE_Q, Some("codex/gpt-6.3-astra"))
            .unwrap();

        let now = Utc::now();
        let quotas = SubscriptionQuotasSnapshot {
            subscriptions: vec![
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity Gemini".into(),
                    harnesses: vec!["agy".into()],
                    plan: Some("Google AI Ultra".into()),
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "gemini-weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 71.8,
                        used_percent: 28.2,
                        metered: true,
                        resets_at: None,
                        reset_after_secs: Some(450_000),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                // Even if `/api/quotas` still reports Pi as `ok` / unmetered 100%, the live
                // `AuthError` latch MUST classify it as `AuthError` and evacuate immediately!
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra-external".into(),
                    display_name: "Google AI Ultra · External Harnesses".into(),
                    harnesses: vec!["pi".into()],
                    plan: Some("Google AI Ultra · External Pool".into()),
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "ultra-external-monthly".into(),
                        label: "Monthly".into(),
                        window: "monthly".into(),
                        remaining_percent: 100.0,
                        used_percent: 0.0,
                        metered: false,
                        resets_at: None,
                        reset_after_secs: None,
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                // Claude returning HTTP 401 with empty windows MUST classify as `AuthError`
                // (NEVER misclassified as healthy `Surplus` unmetered pool!).
                SubscriptionQuotaDto {
                    provider: "anthropic-claude".into(),
                    display_name: "Anthropic Claude".into(),
                    harnesses: vec!["claude".into()],
                    plan: None,
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "error".into(),
                    windows: vec![],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: Some(
                        "Anthropic OAuth usage endpoint returned HTTP 401 Unauthorized".into(),
                    ),
                    fetched_at: now.to_rfc3339(),
                },
                SubscriptionQuotaDto {
                    provider: "openai-codex".into(),
                    display_name: "OpenAI Codex".into(),
                    harnesses: vec!["codex".into()],
                    plan: None,
                    account: None,
                    source_node: "ubuntu-wsl".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "codex-weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 17.0,
                        used_percent: 83.0,
                        metered: true,
                        resets_at: None,
                        reset_after_secs: Some(300_000),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
            ],
            fetched_at: now.to_rfc3339(),
            cached: false,
        };

        let latches = vec![ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".into(),
            severity: ExhaustionSeverity::AuthError,
            reason: "OAuth refresh failed for google-ai-ultra: Your Google AI Ultra plan sign-in is no longer valid. Run /login to sign in again.".into(),
            observed_at_epoch_secs: now.timestamp().max(0) as u64,
            cooldown_until_epoch_secs: (now.timestamp().max(0) as u64) + 3600,
            credential_stamp: None,
        }];

        let analytics = DailyUsageAnalyticsDto {
            days: 3,
            provider_daily: Vec::new(),
            model_daily: Vec::new(),
            pace_insights: vec![ProviderPaceInsightDto {
                provider: "openai-codex".into(),
                display_name: "OpenAI Codex".into(),
                harnesses: vec!["codex".into()],
                window_id: "codex-weekly".into(),
                window_label: "Weekly".into(),
                window_kind: "weekly".into(),
                metered: true,
                remaining_percent: 17.0,
                used_percent: 83.0,
                reset_after_secs: Some(300_000),
                resets_at: None,
                time_remaining_ratio: Some(0.5),
                pacing_mode: QuotaPacingMode::ResetRatioRamp,
                effective_reserve_floor_percent: 20.0,
                daily_target_percent: None,
                today_burn_percent: 5.0,
                avg_daily_burn_percent_7d: 5.0,
                remaining_to_time_ratio: Some(0.3),
                urgency_score: 0.1,
                urgency_band: "conserve".into(),
                recommended_entropy: QuotaEntropyPosture::Focused,
                projected_unspent_at_reset_percent: Some(0.0),
                above_reserve_floor: false,
                landing_target_percent: Some(5.0),
                landing_runway_hours: Some(80.0),
                required_burn_per_hour_percent: Some(0.1),
                recent_burn_per_hour_percent: Some(0.4),
                burn_velocity_ratio: Some(4.0),
                projected_remaining_at_landing_percent: Some(0.0),
                burst_guard_remaining_percent: None,
                recommended_intensity: "conserve".into(),
                active_drain_id: None,
                active_drain_reset_at: None,
                active_drain_title: None,
            }],
            generated_at: now,
        };

        let providers = vec![
            AvailableProviderInfo {
                provider_prefix: "agy/".into(),
                quota_pool: "google-ai-ultra / antigravity-3p".into(),
                configured: true,
                source: "agy".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "claude-cli/".into(),
                quota_pool: "anthropic-claude".into(),
                configured: true,
                source: "claude".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "codex/".into(),
                quota_pool: "openai-codex".into(),
                configured: true,
                source: "codex".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "pi/".into(),
                quota_pool: "google-ai-ultra-external".into(),
                configured: true,
                source: "pi".into(),
                example_models: vec![],
            },
        ];

        let cfg = GoalDirectorConfigDto::default();

        // 1. Pool health gate MUST block assigning onto either auth-latched Pi or HTTP 401 Claude.
        assert!(
            enforce_pool_health_gate(
                "building:system_ops",
                "pi/google-ai-ultra/gemini-4-neon:xhigh",
                &quotas,
                &latches,
                false,
            )
            .unwrap_err()
            .contains("POOL AUTH ERROR BLOCKED")
        );
        assert!(
            enforce_pool_health_gate(
                "building:system_ops",
                "claude-cli/opus",
                &quotas,
                &latches,
                false,
            )
            .unwrap_err()
            .contains("POOL AUTH ERROR BLOCKED")
        );

        // 2. Rotation table MUST classify BOTH Pi (AuthError latch) and Claude (HTTP 401 probe)
        //    as `AuthError` (`is_hard_unusable() == true`), never `Surplus`!
        let table = build_pool_rotation_table(&quotas, &analytics, &cfg, &providers, &latches);
        let pi_row = table
            .iter()
            .find(|e| e.pool == "google-ai-ultra-external")
            .unwrap();
        assert_eq!(pi_row.health, PoolRotationHealth::AuthError);
        assert!(pi_row.health.is_hard_unusable());
        assert!(pi_row.health.must_evacuate());

        let claude_row = table
            .iter()
            .find(|e| e.pool == "anthropic-claude")
            .unwrap();
        assert_eq!(claude_row.health, PoolRotationHealth::AuthError);
        assert!(claude_row.health.is_hard_unusable());

        // 3. EmergencyOnly rescue MUST immediately evacuate `system_ops` and `quota_strategist`
        //    off auth-broken Pi onto healthy frontier `agy/gemini-4-neon-xhigh`, while leaving
        //    soft `conserve` (`lane_q` on `codex`) untouched until a full/interactive sweep.
        let report = reconcile_fleet_quota_rotation_with_inputs(
            &rt,
            FleetRescueMode::EmergencyOnly,
            &cfg,
            &quotas,
            &analytics,
            &providers,
            &latches,
            now,
        )
        .await;
        assert!(
            report
                .actions_taken
                .iter()
                .any(|a| a.contains("system_ops") && a.contains("auth_error")),
            "expected system_ops evacuation action, got: {:?}",
            report.actions_taken
        );
        assert_eq!(
            rt.effective_building_model_name(SLOT_SYSTEM_OPS).as_deref(),
            Some("agy/gemini-4-neon-xhigh")
        );
        assert_eq!(
            rt.effective_building_model_name(SLOT_QUOTA_STRATEGIST)
                .as_deref(),
            Some("agy/gemini-4-neon-xhigh")
        );
        assert_eq!(
            rt.effective_building_model_name(SLOT_LANE_Q).as_deref(),
            Some("codex/gpt-6.3-astra"),
            "EmergencyOnly mode should not churn soft-conserve slots"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn wi59_permanent_coding_floor_enforced_and_temp_override_baseline_preserved_during_rescue() {
        use anvil_projects::{HarnessKind, Project, ProjectId, TemporaryModelOverride};
        use anvil_protocol::{QuotaWindowDto, SubscriptionQuotaDto};

        let tmp = std::env::temp_dir().join(format!(
            "anvil-wi59-policy-rescue-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            enable_live_llm: false,
            checkpoint_interval_secs: 0,
            ..Default::default()
        })
        .await
        .expect("start wi59 runtime");

        let now = Utc::now();

        // 1. Permanent baseline change MUST enforce `coding_min_tier` floor (not only temporary overrides).
        let mut proj_floor = Project::new("wi59-floor", "WI-59 Floor")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-xhigh");
        proj_floor.properties.coding_min_tier = Some("frontier_xhigh".into());
        rt.registry().register_project(proj_floor).await.unwrap();

        let subfloor_perm = rt
            .set_project_builder_policy_direct(
                "wi59-floor",
                Some("pi"),
                Some("google-ai-ultra/gemini-3.5-flash-lite"),
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                "operator",
            )
            .await;
        assert!(
            subfloor_perm
                .as_ref()
                .is_err_and(|e| e.to_string().contains("CODING TIER FLOOR VIOLATION")),
            "permanent sub-floor baseline update must fail closed when coding_min_tier is set: {subfloor_perm:?}"
        );

        // Simultaneously clearing `coding_min_tier="none"` allows the downgrade cleanly.
        let cleared_ok = rt
            .set_project_builder_policy_direct(
                "wi59-floor",
                Some("pi"),
                Some("google-ai-ultra/gemini-3.5-flash-lite"),
                None,
                Some("none"),
                None,
                None,
                None,
                None,
                false,
                "operator",
            )
            .await;
        assert!(cleared_ok.is_ok(), "clearing coding_min_tier must allow baseline update: {cleared_ok:?}");

        // 2. Active `TemporaryModelOverride` MUST prevent Phase 1 emergency rescue from clobbering
        //    the preserved permanent baseline even when the permanent baseline's pool is exhausted!
        let pid_temp = ProjectId::new("wi59-temp");
        let mut proj_temp = Project::new("wi59-temp", "WI-59 Temp")
            .with_preferred_harness(HarnessKind::Pi, "google-ai-ultra/gemini-4-neon");
        proj_temp.properties.strict_model_lock = false;
        proj_temp.properties.temporary_model_override = Some(TemporaryModelOverride {
            harness: HarnessKind::Agy,
            model: "gemini-4-neon-xhigh".into(),
            reason: "Temporary move while Pi pool recovers".into(),
            created_at: now - chrono::Duration::minutes(10),
            expires_at: now + chrono::Duration::hours(2),
            revert_on_pool_reset: Some("google-ai-ultra-external".into()),
            approved_by: "operator".into(),
        });
        rt.registry().register_project(proj_temp).await.unwrap();

        let quotas = SubscriptionQuotasSnapshot {
            subscriptions: vec![
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra-external".into(),
                    display_name: "Google AI Ultra (External)".into(),
                    harnesses: vec!["pi".into()],
                    plan: Some("Ultra".into()),
                    account: None,
                    source_node: "local".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 0.0,
                        used_percent: 100.0,
                        metered: true,
                        resets_at: None,
                        reset_after_secs: Some(3600),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Google AI Ultra".into(),
                    harnesses: vec!["agy".into()],
                    plan: Some("Ultra".into()),
                    account: None,
                    source_node: "local".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 95.0,
                        used_percent: 5.0,
                        metered: true,
                        resets_at: None,
                        reset_after_secs: Some(72 * 3600),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
            ],
            fetched_at: now.to_rfc3339(),
            cached: false,
        };
        let analytics = DailyUsageAnalyticsDto {
            days: 3,
            provider_daily: Vec::new(),
            model_daily: Vec::new(),
            pace_insights: Vec::new(),
            generated_at: now,
        };
        let providers = vec![
            AvailableProviderInfo {
                provider_prefix: "agy/".into(),
                quota_pool: "google-ai-ultra".into(),
                configured: true,
                source: "agy".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "pi/".into(),
                quota_pool: "google-ai-ultra-external".into(),
                configured: true,
                source: "pi".into(),
                example_models: vec![],
            },
        ];
        let latches = vec![ProviderExhaustionRecord {
            pool: "google-ai-ultra-external".into(),
            severity: ExhaustionSeverity::HardQuota,
            reason: "monthly allowance exhausted".into(),
            observed_at_epoch_secs: 1000,
            cooldown_until_epoch_secs: 1000 + 6 * 3600,
            credential_stamp: None,
        }];
        let cfg = GoalDirectorConfigDto::default();

        let _report = reconcile_fleet_quota_rotation_with_inputs(
            &rt,
            FleetRescueMode::EmergencyOnly,
            &cfg,
            &quotas,
            &analytics,
            &providers,
            &latches,
            now,
        )
        .await;

        let after_temp = rt
            .registry()
            .get_project(&pid_temp)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after_temp.properties.preferred_harness,
            HarnessKind::Pi,
            "Phase 1 rescue must NOT overwrite permanent baseline while TemporaryModelOverride is active"
        );
        assert_eq!(
            after_temp.properties.preferred_model,
            "google-ai-ultra/gemini-4-neon"
        );
        assert!(
            after_temp.properties.active_temporary_override(now).is_some(),
            "active TemporaryModelOverride must remain intact until expiry or pool recovery"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn rotation_fixture(
        now: DateTime<Utc>,
    ) -> (
        SubscriptionQuotasSnapshot,
        DailyUsageAnalyticsDto,
        Vec<AvailableProviderInfo>,
    ) {
        use anvil_protocol::{ProviderPaceInsightDto, QuotaWindowDto, SubscriptionQuotaDto};
        let quotas = SubscriptionQuotasSnapshot {
            subscriptions: vec![
                SubscriptionQuotaDto {
                    provider: "openai-codex".into(),
                    display_name: "OpenAI Codex".into(),
                    harnesses: vec!["codex".into()],
                    plan: Some("Pro".into()),
                    account: None,
                    source_node: "local".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "codex-weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 45.0,
                        used_percent: 55.0,
                        metered: true,
                        resets_at: Some((now + chrono::Duration::hours(4)).to_rfc3339()),
                        reset_after_secs: Some(4 * 3600),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                SubscriptionQuotaDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity Gemini".into(),
                    harnesses: vec!["agy".into()],
                    plan: Some("Ultra".into()),
                    account: None,
                    source_node: "local".into(),
                    status: "ok".into(),
                    windows: vec![QuotaWindowDto {
                        id: "gemini-weekly".into(),
                        label: "Weekly".into(),
                        window: "weekly".into(),
                        remaining_percent: 82.0,
                        used_percent: 18.0,
                        metered: true,
                        resets_at: Some((now + chrono::Duration::hours(120)).to_rfc3339()),
                        reset_after_secs: Some(120 * 3600),
                        limit_dollars: None,
                        used_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
            ],
            fetched_at: now.to_rfc3339(),
            cached: false,
        };
        let analytics = DailyUsageAnalyticsDto {
            days: 3,
            provider_daily: Vec::new(),
            model_daily: Vec::new(),
            pace_insights: vec![
                ProviderPaceInsightDto {
                    provider: "openai-codex".into(),
                    display_name: "OpenAI Codex".into(),
                    harnesses: vec!["codex".into()],
                    window_id: "codex-weekly".into(),
                    window_label: "Weekly".into(),
                    window_kind: "weekly".into(),
                    metered: true,
                    remaining_percent: 45.0,
                    used_percent: 55.0,
                    reset_after_secs: Some(4 * 3600),
                    resets_at: Some((now + chrono::Duration::hours(4)).to_rfc3339()),
                    time_remaining_ratio: Some(0.02),
                    pacing_mode: QuotaPacingMode::ResetRatioRamp,
                    effective_reserve_floor_percent: 2.0,
                    daily_target_percent: None,
                    today_burn_percent: 5.0,
                    avg_daily_burn_percent_7d: 5.0,
                    remaining_to_time_ratio: Some(10.0),
                    urgency_score: 1.0,
                    urgency_band: "drain_active".into(),
                    recommended_entropy: QuotaEntropyPosture::Liberal,
                    projected_unspent_at_reset_percent: Some(40.0),
                    above_reserve_floor: true,
                    landing_target_percent: Some(2.0),
                    landing_runway_hours: Some(3.5),
                    required_burn_per_hour_percent: Some(12.0),
                    recent_burn_per_hour_percent: Some(1.0),
                    burn_velocity_ratio: Some(0.08),
                    projected_remaining_at_landing_percent: Some(41.5),
                    burst_guard_remaining_percent: Some(95.0),
                    recommended_intensity: "maximum".into(),
                    active_drain_id: Some("drain-codex-test".into()),
                    active_drain_reset_at: Some(now + chrono::Duration::hours(4)),
                    active_drain_title: Some("Drain Codex before reset".into()),
                },
                ProviderPaceInsightDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity Gemini".into(),
                    harnesses: vec!["agy".into()],
                    window_id: "gemini-weekly".into(),
                    window_label: "Weekly".into(),
                    window_kind: "weekly".into(),
                    metered: true,
                    remaining_percent: 82.0,
                    used_percent: 18.0,
                    reset_after_secs: Some(120 * 3600),
                    resets_at: Some((now + chrono::Duration::hours(120)).to_rfc3339()),
                    time_remaining_ratio: Some(0.7),
                    pacing_mode: QuotaPacingMode::ResetRatioRamp,
                    effective_reserve_floor_percent: 20.0,
                    daily_target_percent: None,
                    today_burn_percent: 2.0,
                    avg_daily_burn_percent_7d: 3.0,
                    remaining_to_time_ratio: Some(1.1),
                    urgency_score: 0.25,
                    urgency_band: "calm".into(),
                    recommended_entropy: QuotaEntropyPosture::Balanced,
                    projected_unspent_at_reset_percent: Some(10.0),
                    above_reserve_floor: true,
                    landing_target_percent: Some(5.0),
                    landing_runway_hours: Some(118.0),
                    required_burn_per_hour_percent: Some(0.65),
                    recent_burn_per_hour_percent: Some(0.5),
                    burn_velocity_ratio: Some(0.75),
                    projected_remaining_at_landing_percent: Some(23.0),
                    burst_guard_remaining_percent: Some(100.0),
                    recommended_intensity: "normal".into(),
                    active_drain_id: None,
                    active_drain_reset_at: None,
                    active_drain_title: None,
                },
            ],
            generated_at: now,
        };
        let providers = vec![
            AvailableProviderInfo {
                provider_prefix: "openai-codex/".into(),
                quota_pool: "openai-codex".into(),
                configured: true,
                source: "codex".into(),
                example_models: vec![],
            },
            AvailableProviderInfo {
                provider_prefix: "agy/".into(),
                quota_pool: "google-ai-ultra".into(),
                configured: true,
                source: "agy".into(),
                example_models: vec![],
            },
        ];

        (quotas, analytics, providers)
    }

    #[tokio::test]
    async fn wi71_heavy_cram_and_fresh_proofs_cannot_rotate_non_ui_roles_to_claude() {
        use anvil_projects::{AgentKind, AgentOrigin, AgentProfile, Project};
        let now = Utc::now();
        let (mut quotas, mut analytics, mut providers) = rotation_fixture(now);
        let cfg = GoalDirectorConfigDto::default();
        let tmp = std::env::temp_dir().join(format!("anvil-rotation-{}", uuid::Uuid::new_v4()));
        let rt = AnvilRuntime::start_with_overrides(
            crate::AnvilRuntimeConfig {
                data_dir: Some(tmp.clone()),
                enable_live_llm: false,
                checkpoint_interval_secs: 0,
                ..Default::default()
            },
            crate::runtime::AnvilRuntimeOverrides {
                local_subscription_quotas: Some(vec![].into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        rt.registry()
            .upsert_composable_context(anvil_tools::ComposableContext::new(
                anvil_projects::model_routing::POLICY_ID,
                "UI",
                anvil_tools::ContextKind::Guardrail,
                "UI only",
            ))
            .await
            .unwrap();
        for (id, h, m) in [
            ("backend", HarnessKind::Claude, "claude-opus-5-6"),
            ("general", HarnessKind::Agy, "claude-opus-5-6-high"),
            ("stable", HarnessKind::Agy, "gemini-4-neon-xhigh"),
        ] {
            rt.registry()
                .register_project(Project::new(id, id).with_preferred_harness(h, m))
                .await
                .unwrap();
        }
        for (slot, model) in [
            ("project_manager", "claude-cli/opus"),
            (SLOT_SYSTEM_OPS, "agy/claude-opus-5-6-high"),
            (SLOT_HUMAN_TRIER, "codex/gpt-6.3-astra"),
        ] {
            rt.set_building_model(slot, Some(model)).unwrap();
        }
        for (id, origin) in [
            ("auto-review", AgentOrigin::ProjectManager),
            ("protected", AgentOrigin::Operator),
        ] {
            let mut profile = AgentProfile::new_global(id, id, "QA", "QA")
                .with_agent_kind(AgentKind::HumanTrier)
                .with_origin(origin, None);
            profile.harness = Some(HarnessKind::Claude);
            profile.model = Some("claude-opus-5-6".into());
            rt.registry().upsert_agent_profile(profile).await.unwrap();
        }
        for (pool, h, m) in [
            ("anthropic-claude", "claude", "claude-opus-5-6"),
            ("antigravity-3p", "agy", "claude-opus-5-6-high"),
        ] {
            let mut sub = quotas.subscriptions[0].clone();
            sub.provider = pool.into();
            sub.harnesses = vec![h.into()];
            sub.windows[0].remaining_percent = 99.;
            quotas.subscriptions.push(sub);
            providers.push(AvailableProviderInfo {
                provider_prefix: format!("{h}/"),
                quota_pool: pool.into(),
                configured: true,
                source: h.into(),
                example_models: vec![m.into()],
            });
            let mut pace = analytics.pace_insights[0].clone();
            pace.provider = pool.into();
            pace.remaining_percent = 99.;
            pace.active_drain_id = None;
            pace.urgency_band = "final_sprint".into();
            pace.recommended_intensity = "heavy".into();
            analytics.pace_insights.push(pace);
            for (role, model) in [
                ("project_builder", format!("{h}/{m}")),
                (
                    "project_manager",
                    canonical_building_model_for_pool(pool, "project_manager")
                        .unwrap()
                        .into(),
                ),
            ] {
                rt.record_model_proof(ModelProofRecordDto {
                    id: format!("proof-{role}-{pool}"),
                    model_id: model,
                    target_role: role.into(),
                    proof_kind: ModelProofKind::ProductionTelemetry,
                    passed: true,
                    score_percent: 100,
                    checks_passed: 3,
                    checks_total: 3,
                    latency_ms: 50,
                    input_tokens: 100,
                    output_tokens: 20,
                    cached_input_tokens: 0,
                    compared_against_model: None,
                    evidence_summary: "offline fixture".into(),
                    verified_at: now,
                    expires_at: Some(now + ChronoDuration::days(1)),
                });
            }
            assert!(check_rotation_target(&rt, false, h, m).await.is_err());
            assert!(check_rotation_target(&rt, true, h, m).await.is_err());
        }
        let table = build_pool_rotation_table(&quotas, &analytics, &cfg, &providers, &[]);
        assert_eq!(
            table
                .iter()
                .filter(|e| e.intensity == "heavy" && e.health == PoolRotationHealth::HotSprint)
                .count(),
            2
        );
        let report = reconcile_fleet_quota_rotation_with_inputs(
            &rt,
            FleetRescueMode::FullRebalance,
            &cfg,
            &quotas,
            &analytics,
            &providers,
            &[],
            now,
        )
        .await;
        for slot in ["project_manager", SLOT_SYSTEM_OPS, SLOT_HUMAN_TRIER] {
            let expected = if slot == SLOT_HUMAN_TRIER {
                "agy/gemini-4-neon-xhigh"
            } else {
                "codex/gpt-6.3-astra:xhigh"
            };
            assert_eq!(
                rt.effective_building_model_name(slot).as_deref(),
                Some(expected),
                "{slot}: {:?}",
                report.actions_taken
            );
        }
        for id in ["backend", "general", "stable"] {
            let project = rt
                .registry()
                .get_project(&ProjectId::new(id))
                .await
                .unwrap()
                .unwrap();
            let (h, m) = project.properties.effective_coding_builder(now);
            let expected = if id == "stable" {
                (HarnessKind::Agy, "gemini-4-neon-xhigh")
            } else {
                (HarnessKind::Codex, "gpt-6.3-astra:xhigh")
            };
            assert_eq!((h, m), expected, "{id}: {:?}", report.actions_taken);
        }
        for (id, expected) in [
            ("auto-review", (HarnessKind::Agy, "gemini-4-neon-xhigh")),
            ("protected", (HarnessKind::Claude, "claude-opus-5-6")),
        ] {
            let prof = rt
                .registry()
                .get_agent_profile(&ProjectId::new("backend"), id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (prof.harness.unwrap(), prof.model.as_deref().unwrap()),
                expected
            );
        }
        quotas.subscriptions[1].windows[0].remaining_percent = 0.;
        analytics.pace_insights[1].remaining_percent = 0.;
        reconcile_fleet_quota_rotation_with_inputs(
            &rt,
            FleetRescueMode::FullRebalance,
            &cfg,
            &quotas,
            &analytics,
            &providers,
            &[],
            now,
        )
        .await;
        let prof = rt
            .registry()
            .get_agent_profile(&ProjectId::new("backend"), "auto-review")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (prof.harness.unwrap(), prof.model.as_deref().unwrap()),
            (HarnessKind::Codex, "gpt-6.3-astra:xhigh")
        );
        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn active_quota_drain_never_rebalances_project_coding_builders_in_phase2() {
        use anvil_projects::{HarnessKind, Project, ProjectId};

        let tmp =
            std::env::temp_dir().join(format!("anvil-drain-a2-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            node_label: Some("drain-guard-node".into()),
            enable_live_llm: false,
            checkpoint_interval_secs: 0,
            ..Default::default()
        })
        .await
        .expect("start runtime");

        let mut proj = Project::new("alpha", "Alpha")
            .with_preferred_harness(HarnessKind::Agy, "gemini-4-neon-high");
        proj.properties.strict_model_lock = false;
        rt.registry().register_project(proj).await.unwrap();

        let now = Utc::now();
        let (quotas, analytics, providers) = rotation_fixture(now);

        // Verify pool rotation table marks the draining pool as HotSprint with drain_active=true.
        let cfg = GoalDirectorConfigDto::default();
        let table = build_pool_rotation_table(&quotas, &analytics, &cfg, &providers, &[]);
        let codex_entry = table
            .iter()
            .find(|e| e.pool == "openai-codex")
            .expect("codex entry present");
        assert!(codex_entry.drain_active);
        assert_eq!(codex_entry.health, PoolRotationHealth::HotSprint);

        // Phase 2 FullRebalance must NEVER move project coding builders onto a drain_active pool!
        let report = reconcile_fleet_quota_rotation_with_inputs(
            &rt,
            FleetRescueMode::FullRebalance,
            &cfg,
            &quotas,
            &analytics,
            &providers,
            &[],
            now,
        )
        .await;
        assert!(
            report.actions_taken.is_empty(),
            "active drain must NOT trigger Phase 2 builder rebalancing: {:?}",
            report.actions_taken
        );

        let after = rt
            .registry()
            .get_project(&ProjectId::new("alpha"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.properties.preferred_harness, HarnessKind::Agy);
        assert_eq!(after.properties.preferred_model, "gemini-4-neon-high");
        assert!(after.properties.active_temporary_override(now).is_none());

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stalled_auth_error_drain_keeps_base_eval_delay_and_no_false_fleet_attention() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-qs-stalled-drain-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            enable_live_llm: false,
            checkpoint_interval_secs: 0,
            ..Default::default()
        })
        .await
        .expect("start runtime");

        let now = Utc::now();
        // Arm an active Codex drain whose pool is in auth_error (missing from healthy pace_insights).
        let drain = QuotaDrainCampaignDto {
            id: "qd-stalled".into(),
            provider: "openai-codex".into(),
            reset_at: now + ChronoDuration::hours(2),
            status: anvil_protocol::QuotaDrainStatus::Active,
            mode: anvil_protocol::QuotaDrainMode::Priorities,
            title: "Codex Reset Drain".into(),
            focus_directive: String::new(),
            target_projects: Vec::new(),
            excluded_projects: Vec::new(),
            target_goal_ids: Vec::new(),
            target_agent_profiles: Vec::new(),
            dispatch_modes: Vec::new(),
            target_floor_percent: 2.0,
            burst_floor_percent: 5.0,
            max_concurrent_runs: 5,
            allow_busy_projects: true,
            source: anvil_protocol::QuotaDrainSource::OperatorUi,
            source_label: None,
            dedupe_key: None,
            raw_notice: None,
            initial_remaining_percent: Some(78.0),
            last_remaining_percent: Some(78.0),
            dispatches_staged: 0,
            resolution_note: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        rt.upsert_quota_drain(drain).await.expect("upsert drain");

        let quotas = SubscriptionQuotasSnapshot {
            fetched_at: now.to_rfc3339(),
            cached: false,
            subscriptions: vec![
                anvil_protocol::SubscriptionQuotaDto {
                    provider: "google-ai-ultra".into(),
                    display_name: "Antigravity · Gemini Models".into(),
                    harnesses: vec!["agy".into()],
                    plan: Some("Google AI Ultra".into()),
                    account: None,
                    source_node: "local".into(),
                    status: "ok".into(),
                    windows: vec![anvil_protocol::QuotaWindowDto {
                        id: "gemini-weekly".into(),
                        label: "Gemini Models (Weekly)".into(),
                        window: "weekly".into(),
                        used_percent: 5.0,
                        remaining_percent: 95.0,
                        reset_after_secs: Some(6 * 86_400),
                        resets_at: None,
                        metered: true,
                        used_dollars: None,
                        limit_dollars: None,
                        remaining_dollars: None,
                        note: None,
                    }],
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: None,
                    fetched_at: now.to_rfc3339(),
                },
                anvil_protocol::SubscriptionQuotaDto {
                    provider: "openai-codex".into(),
                    display_name: "OpenAI Codex".into(),
                    harnesses: vec!["codex".into()],
                    plan: None,
                    account: None,
                    source_node: "local".into(),
                    status: "error".into(),
                    windows: Vec::new(),
                    credits_balance: None,
                    model_availability: BTreeMap::new(),
                    pool_note: None,
                    error: Some("Your access token could not be refreshed".into()),
                    fetched_at: now.to_rfc3339(),
                },
            ],
        };

        let calm_analytics = rt.daily_usage_analytics(7, Some(&quotas)).await;
        let cfg = rt.goal_director_config();
        let delay = rt.adaptive_next_evaluation_delay_secs(&calm_analytics, &cfg);
        assert_eq!(
            delay,
            cfg.evaluation_interval_secs.clamp(60, 14_400),
            "stalled auth_error drain must NOT shorten eval cadence to 60-120s"
        );
        assert!(
            !fleet_rotation_needs_llm_attention(&rt, &quotas, &calm_analytics, &cfg).await,
            "calm fleet with no stranded slots should not need LLM attention"
        );

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn prove_model_for_role_reuses_fresh_passing_proof_without_live_probe() {
        let tmp = std::env::temp_dir().join(format!(
            "anvil-qs-proof-cache-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let rt = AnvilRuntime::start(crate::AnvilRuntimeConfig {
            data_dir: Some(tmp.clone()),
            enable_live_llm: false,
            checkpoint_interval_secs: 0,
            ..Default::default()
        })
        .await
        .expect("start runtime");

        let now = Utc::now();
        rt.record_model_proof(ModelProofRecordDto {
            id: "prf-fresh-cached".into(),
            model_id: "agy/gemini-4-hydrogen".into(),
            target_role: "human_trier".into(),
            proof_kind: ModelProofKind::LiveProbe,
            passed: true,
            score_percent: 100,
            checks_passed: 3,
            checks_total: 3,
            latency_ms: 900,
            input_tokens: 400,
            output_tokens: 80,
            cached_input_tokens: 0,
            compared_against_model: None,
            evidence_summary: "3/3 passed".into(),
            verified_at: now - ChronoDuration::minutes(10),
            expires_at: Some(now + ChronoDuration::days(14)),
        });

        #[derive(Clone)]
        struct TestNoopModel;
        #[async_trait]
        impl Model for TestNoopModel {
            fn name(&self) -> &str {
                "noop-test-model"
            }
            async fn complete(
                &self,
                _request: ModelRequest,
                _ctx: &RunContext,
            ) -> harness::Result<ModelResponse> {
                Err(harness::HarnessError::custom(std::io::Error::other(
                    "noop model",
                )))
            }
        }

        let strategist = HarnessQuotaStrategistAgent::new(TestNoopModel, rt.clone());
        let prove_tool = strategist
            .build_tools()
            .into_iter()
            .find(|t| t.spec().name == QuotaStrategistTool::ProveModelForRole.name())
            .expect("prove_model_for_role tool");
        let run_ctx = harness::RunContext::new("qs-proof-cache-test", harness::State::new());
        let out = prove_tool
            .execute(
                json!({
                    "model_id": "agy/gemini-4-hydrogen",
                    "target_role": "human_trier"
                }),
                &run_ctx,
            )
            .await
            .expect("execute prove tool");
        let parsed: Value = serde_json::from_str(&out.content).expect("json proof");
        assert_eq!(parsed["id"], "prf-fresh-cached");
        assert_eq!(parsed["reused_cached_proof"], json!(true));
        assert_eq!(parsed["passed"], json!(true));

        rt.shutdown().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
